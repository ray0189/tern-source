/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tern patch: certificate revocation from CRLs.
//!
//! The macOS trust evaluation (via rustls-platform-verifier) uses stapled OCSP and Apple's own
//! revocation data, but does not download CRLs, and since Let's Encrypt ended OCSP (2025) CRLs
//! are the only revocation source for a large share of sites: revoked.badssl.com was accepted.
//! After the platform verifier accepts a chain, this fetches the leaf certificate's CRL
//! (its CRL distribution point; cached), and rustls/webpki checks it, including the CRL's
//! signature by the issuer. Soft-fail: only a definite "revoked" fails the connection; no
//! distribution point, an unreachable or invalid CRL, or an unknown status do not.
//! `TERN_CRL_CHECK=0` disables it (diagnostics).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::ServerCertVerifier;
use rustls_pki_types::{CertificateDer, CertificateRevocationListDer, ServerName, UnixTime};

const FETCH_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_CRL_BYTES: usize = 16 * 1024 * 1024;
const CACHE_OK: Duration = Duration::from_secs(6 * 3600);
const CACHE_FAILED: Duration = Duration::from_secs(10 * 60);

type Entry = Arc<Mutex<Option<(Instant, Option<Arc<Vec<u8>>>)>>>;

static CACHE: LazyLock<Mutex<HashMap<String, Entry>>> = LazyLock::new(Default::default);

static ROOTS: LazyLock<Arc<rustls::RootCertStore>> = LazyLock::new(|| {
    Arc::new(rustls::RootCertStore::from_iter(
        webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
    ))
});

/// `Err(Revoked)` when the leaf's CRL lists it; `Ok` otherwise (including unknown status).
pub(crate) fn check(
    end_entity: &CertificateDer<'_>,
    intermediates: &[CertificateDer<'_>],
    server_name: &ServerName<'_>,
    now: UnixTime,
    provider: &Arc<rustls::crypto::CryptoProvider>,
) -> Result<(), rustls::Error> {
    if std::env::var("TERN_CRL_CHECK").is_ok_and(|v| v == "0") {
        return Ok(());
    }
    let Some(url) = crl_distribution_point(end_entity) else {
        return Ok(());
    };
    let Some(crl) = cached_crl(&url) else {
        return Ok(());
    };
    let Ok(verifier) = WebPkiServerVerifier::builder_with_provider(ROOTS.clone(), provider.clone())
        .with_crls([CertificateRevocationListDer::from(crl.as_slice().to_vec())])
        .only_check_end_entity_revocation()
        .allow_unknown_revocation_status()
        .build()
    else {
        return Ok(());
    };
    match verifier.verify_server_cert(end_entity, intermediates, server_name, &[], now) {
        Err(error @ rustls::Error::InvalidCertificate(rustls::CertificateError::Revoked)) => {
            log::warn!("certificate for {server_name:?} is revoked (CRL {url})");
            Err(error)
        },
        // Chains webpki cannot build (enterprise roots) or other differences from the
        // platform verifier are not revocation answers.
        _ => Ok(()),
    }
}

fn cached_crl(url: &str) -> Option<Arc<Vec<u8>>> {
    let entry = CACHE.lock().ok()?.entry(url.to_owned()).or_default().clone();
    // One fetch per URL at a time; other URLs are not blocked.
    let mut slot = entry.lock().ok()?;
    if let Some((at, crl)) = &*slot {
        let ttl = if crl.is_some() { CACHE_OK } else { CACHE_FAILED };
        if at.elapsed() < ttl {
            return crl.clone();
        }
    }
    let crl = fetch(url).map(Arc::new);
    *slot = Some((Instant::now(), crl.clone()));
    crl
}

/// Plain HTTP GET (CRL distribution points are `http:` by design: CRLs are signed).
fn fetch(url: &str) -> Option<Vec<u8>> {
    let rest = url.strip_prefix("http://")?;
    let (host_port, path) = rest.split_once('/').map(|(h, p)| (h, format!("/{p}"))).unwrap_or((rest, "/".into()));
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().ok()?),
        None => (host_port, 80u16),
    };
    let deadline = Instant::now() + FETCH_TIMEOUT;
    let addr = (host, port).to_socket_addrs().ok()?.next()?;
    let mut stream = TcpStream::connect_timeout(&addr, FETCH_TIMEOUT).ok()?;
    stream.set_read_timeout(Some(FETCH_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(FETCH_TIMEOUT)).ok()?;
    write!(stream, "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: Tern\r\nAccept: application/pkix-crl\r\nConnection: close\r\n\r\n").ok()?;
    let mut response = Vec::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        if Instant::now() > deadline || response.len() > MAX_CRL_BYTES {
            return None;
        }
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => response.extend_from_slice(&buf[..n]),
            Err(_) => return None,
        }
    }
    let split = response.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&response[..split]).ok()?.to_ascii_lowercase();
    if !head.starts_with("http/1.1 200") && !head.starts_with("http/1.0 200") {
        return None;
    }
    let body = &response[split + 4..];
    if head.contains("transfer-encoding: chunked") {
        dechunk(body)
    } else {
        Some(body.to_vec())
    }
}

fn dechunk(mut body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = body.windows(2).position(|w| w == b"\r\n")?;
        let size_text = std::str::from_utf8(&body[..line_end]).ok()?;
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(body.get(..size)?);
        body = body.get(size + 2..)?;
    }
}

/// The first `http:` URI of the certificate's CRL distribution points extension
/// (OID 2.5.29.31). A minimal scan of the DER: the extension's value is a sequence of
/// DistributionPoints whose fullName GeneralNames hold `[6] IA5String` URIs.
pub(crate) fn crl_distribution_point(cert: &[u8]) -> Option<String> {
    const OID: [u8; 5] = [0x06, 0x03, 0x55, 0x1d, 0x1f];
    let start = cert.windows(OID.len()).position(|w| w == OID)? + OID.len();
    let region = &cert[start..cert.len().min(start + 512)];
    let mut i = 0;
    while i + 2 < region.len() {
        if region[i] == 0x86 {
            let len = region[i + 1] as usize;
            if len < 0x80 {
                if let Some(uri) = region.get(i + 2..i + 2 + len) {
                    if let Ok(uri) = std::str::from_utf8(uri) {
                        if uri.starts_with("http://") {
                            return Some(uri.to_owned());
                        }
                    }
                }
            }
        }
        i += 1;
    }
    None
}
