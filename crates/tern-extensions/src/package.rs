//! Extension packages: `.zip` archives and CRX3 (`.crx`) files.
//!
//! The ZIP reader is deliberately small: stored and deflated entries only, no ZIP64, no
//! encryption. Every entry name is validated (no absolute paths, no `..`, no backslashes,
//! no drive letters) so an archive cannot write outside the target directory, and total
//! uncompressed size and entry count are capped to stop decompression bombs.
//!
//! CRX3 (<https://chromium.googlesource.com/chromium/src/+/main/components/crx_file/crx3.proto>):
//! `"Cr24"`, version 3 (u32 LE), header length (u32 LE), a protobuf `CrxFileHeader`, then the
//! ZIP. Each `AsymmetricKeyProof` signs `"CRX3 SignedData\0" || u32le(len(signed_header_data))
//! || signed_header_data || zip`. We require every proof to verify and one RSA proof whose key
//! hashes to the declared `crx_id`; that key determines the extension ID.

use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use aws_lc_rs::signature;

use crate::id;

pub const MAX_UNPACKED_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 20_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageError(pub String);

impl fmt::Display for PackageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PackageError {}

fn err<T>(msg: impl Into<String>) -> Result<T, PackageError> {
    Err(PackageError(msg.into()))
}

/// What a CRX header told us.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrxInfo {
    /// Extension ID derived from the developer key (verified).
    pub id: String,
    /// The developer public key (SubjectPublicKeyInfo DER).
    pub public_key: Vec<u8>,
    pub rsa_proofs: usize,
    pub ecdsa_proofs: usize,
}

/// Parse and verify a CRX3 file. Returns the verified header info and the embedded ZIP.
pub fn verify_crx3(data: &[u8]) -> Result<(CrxInfo, &[u8]), PackageError> {
    if data.len() < 12 || &data[..4] != b"Cr24" {
        return err("not a CRX file (missing Cr24 magic)");
    }
    let version = u32::from_le_bytes(data[4..8].try_into().unwrap());
    if version == 2 {
        return err("CRX2 packages are not supported (Chrome dropped them too); repack as CRX3");
    }
    if version != 3 {
        return err(format!("unsupported CRX version {version}"));
    }
    let header_len = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
    let header = data.get(12..12 + header_len).ok_or_else(|| PackageError("truncated CRX header".into()))?;
    let archive = &data[12 + header_len..];

    let mut rsa = Vec::new();
    let mut ecdsa = Vec::new();
    let mut signed_header_data = None;
    for field in proto_fields(header)? {
        match field {
            (2, ProtoValue::Bytes(b)) => rsa.push(parse_proof(b)?),
            (3, ProtoValue::Bytes(b)) => ecdsa.push(parse_proof(b)?),
            (10000, ProtoValue::Bytes(b)) => signed_header_data = Some(b),
            _ => {},
        }
    }
    let signed_header_data = signed_header_data.ok_or_else(|| PackageError("CRX header has no signed data".into()))?;
    let mut crx_id = None;
    for field in proto_fields(signed_header_data)? {
        if let (1, ProtoValue::Bytes(b)) = field {
            crx_id = Some(b);
        }
    }
    let crx_id = crx_id.filter(|b| b.len() == 16).ok_or_else(|| PackageError("CRX signed data has no 16-byte crx_id".into()))?;
    if rsa.is_empty() && ecdsa.is_empty() {
        return err("CRX file is not signed");
    }

    let mut message = Vec::with_capacity(archive.len() + signed_header_data.len() + 20);
    message.extend_from_slice(b"CRX3 SignedData\x00");
    message.extend_from_slice(&(signed_header_data.len() as u32).to_le_bytes());
    message.extend_from_slice(signed_header_data);
    message.extend_from_slice(archive);

    let mut developer_key = None;
    for (key, sig) in &rsa {
        let spki = rsa_public_key_from_spki(key).ok_or_else(|| PackageError("CRX RSA key is not a valid SubjectPublicKeyInfo".into()))?;
        signature::UnparsedPublicKey::new(&signature::RSA_PKCS1_2048_8192_SHA256, spki)
            .verify(&message, sig)
            .map_err(|_| PackageError("CRX RSA signature does not verify".into()))?;
        let hash = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, key);
        if &hash.as_ref()[..16] == crx_id {
            developer_key = Some(key.clone());
        }
    }
    for (key, sig) in &ecdsa {
        let point = ec_point_from_spki(key).ok_or_else(|| PackageError("CRX ECDSA key is not a P-256 SubjectPublicKeyInfo".into()))?;
        signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, point)
            .verify(&message, sig)
            .map_err(|_| PackageError("CRX ECDSA signature does not verify".into()))?;
    }
    let public_key = developer_key.ok_or_else(|| PackageError("no CRX signature matches the declared extension ID".into()))?;
    let info = CrxInfo { id: id::id_from_hash_prefix(crx_id), public_key, rsa_proofs: rsa.len(), ecdsa_proofs: ecdsa.len() };
    Ok((info, archive))
}

fn parse_proof(data: &[u8]) -> Result<(Vec<u8>, Vec<u8>), PackageError> {
    let (mut key, mut sig) = (None, None);
    for field in proto_fields(data)? {
        match field {
            (1, ProtoValue::Bytes(b)) => key = Some(b.to_vec()),
            (2, ProtoValue::Bytes(b)) => sig = Some(b.to_vec()),
            _ => {},
        }
    }
    match (key, sig) {
        (Some(k), Some(s)) => Ok((k, s)),
        _ => err("CRX key proof is missing its key or signature"),
    }
}

enum ProtoValue<'a> {
    Varint(#[allow(dead_code)] u64),
    Bytes(&'a [u8]),
}

/// Minimal protobuf wire-format reader (varint, 64-bit, length-delimited, 32-bit).
fn proto_fields(mut data: &[u8]) -> Result<Vec<(u64, ProtoValue<'_>)>, PackageError> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let key = read_varint(&mut data)?;
        let (field, wire) = (key >> 3, key & 7);
        let value = match wire {
            0 => ProtoValue::Varint(read_varint(&mut data)?),
            1 => {
                data = data.get(8..).ok_or_else(|| PackageError("truncated protobuf".into()))?;
                continue;
            },
            2 => {
                let len = read_varint(&mut data)? as usize;
                let bytes = data.get(..len).ok_or_else(|| PackageError("truncated protobuf".into()))?;
                data = &data[len..];
                ProtoValue::Bytes(bytes)
            },
            5 => {
                data = data.get(4..).ok_or_else(|| PackageError("truncated protobuf".into()))?;
                continue;
            },
            _ => return err("unsupported protobuf wire type"),
        };
        out.push((field, value));
    }
    Ok(out)
}

fn read_varint(data: &mut &[u8]) -> Result<u64, PackageError> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let (&b, rest) = data.split_first().ok_or_else(|| PackageError("truncated varint".into()))?;
        *data = rest;
        value |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            return Ok(value);
        }
    }
    err("varint too long")
}

// ----- DER (just enough to unwrap SubjectPublicKeyInfo) -----------------------------------

/// Read one DER TLV; returns (tag, contents, rest).
fn der_tlv(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = data.split_first()?;
    let (&len0, mut rest) = rest.split_first()?;
    let len = if len0 & 0x80 == 0 {
        len0 as usize
    } else {
        let n = (len0 & 0x7f) as usize;
        if n == 0 || n > 4 {
            return None;
        }
        let mut len = 0usize;
        for &b in rest.get(..n)? {
            len = (len << 8) | b as usize;
        }
        rest = &rest[n..];
        len
    };
    let contents = rest.get(..len)?;
    Some((tag, contents, &rest[len..]))
}

/// SPKI = SEQUENCE { AlgorithmIdentifier SEQUENCE { OID, params }, BIT STRING key }.
fn spki_parts(spki: &[u8]) -> Option<(&[u8], &[u8])> {
    let (tag, seq, _) = der_tlv(spki)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, alg, rest) = der_tlv(seq)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, oid, _) = der_tlv(alg)?;
    if tag != 0x06 {
        return None;
    }
    let (tag, bits, _) = der_tlv(rest)?;
    if tag != 0x03 || bits.first() != Some(&0) {
        return None;
    }
    Some((oid, &bits[1..]))
}

const OID_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const OID_EC: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];

/// The PKCS#1 `RSAPublicKey` inside an RSA SPKI.
fn rsa_public_key_from_spki(spki: &[u8]) -> Option<&[u8]> {
    let (oid, key) = spki_parts(spki)?;
    (oid == OID_RSA).then_some(key)
}

/// The uncompressed EC point inside an EC SPKI.
fn ec_point_from_spki(spki: &[u8]) -> Option<&[u8]> {
    let (oid, key) = spki_parts(spki)?;
    (oid == OID_EC && key.len() == 65 && key[0] == 4).then_some(key)
}

// ----- ZIP ----------------------------------------------------------------------------------

pub struct ZipEntry {
    pub name: String,
    pub data: Vec<u8>,
}

/// Read every file in a ZIP archive into memory, validating names and sizes.
pub fn read_zip(data: &[u8]) -> Result<Vec<ZipEntry>, PackageError> {
    // End of central directory: signature 0x06054b50, searched backwards over the comment.
    let min = data.len().saturating_sub(22 + 65535);
    let eocd = (min..data.len().saturating_sub(21))
        .rev()
        .find(|&i| data[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
        .ok_or_else(|| PackageError("not a ZIP archive (no end of central directory)".into()))?;
    let u16_at = |i: usize| -> Result<usize, PackageError> {
        data.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize).ok_or_else(|| PackageError("truncated ZIP".into()))
    };
    let u32_at = |i: usize| -> Result<usize, PackageError> {
        data.get(i..i + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
            .ok_or_else(|| PackageError("truncated ZIP".into()))
    };
    let count = u16_at(eocd + 10)?;
    let cd_offset = u32_at(eocd + 16)?;
    if count == 0xffff || cd_offset == 0xffff_ffff {
        return err("ZIP64 archives are not supported");
    }
    if count > MAX_ENTRIES {
        return err("too many files in archive");
    }
    let mut entries = Vec::new();
    let mut total: u64 = 0;
    let mut p = cd_offset;
    for _ in 0..count {
        if u32_at(p)? != 0x0201_4b50 {
            return err("corrupt ZIP central directory");
        }
        let flags = u16_at(p + 8)?;
        let method = u16_at(p + 10)?;
        let compressed = u32_at(p + 20)?;
        let size = u32_at(p + 24)?;
        let name_len = u16_at(p + 28)?;
        let extra_len = u16_at(p + 30)?;
        let comment_len = u16_at(p + 32)?;
        let local = u32_at(p + 42)?;
        let name_bytes = data.get(p + 46..p + 46 + name_len).ok_or_else(|| PackageError("truncated ZIP".into()))?;
        let name = String::from_utf8(name_bytes.to_vec()).map_err(|_| PackageError("ZIP entry name is not UTF-8".into()))?;
        p += 46 + name_len + extra_len + comment_len;
        if name.ends_with('/') {
            continue; // directory
        }
        safe_relative_path(&name)?;
        if flags & 1 != 0 {
            return err(format!("{name}: encrypted ZIP entries are not supported"));
        }
        total += size as u64;
        if total > MAX_UNPACKED_BYTES {
            return err("archive is too large when unpacked");
        }
        if u32_at(local)? != 0x0403_4b50 {
            return err("corrupt ZIP local header");
        }
        let start = local + 30 + u16_at(local + 26)? + u16_at(local + 28)?;
        let raw = data.get(start..start + compressed).ok_or_else(|| PackageError("truncated ZIP entry".into()))?;
        let content = match method {
            0 => raw.to_vec(),
            8 => {
                let mut out = Vec::with_capacity(size);
                flate2::read::DeflateDecoder::new(raw)
                    .take(size as u64 + 1)
                    .read_to_end(&mut out)
                    .map_err(|e| PackageError(format!("{name}: {e}")))?;
                out
            },
            m => return err(format!("{name}: unsupported compression method {m}")),
        };
        if content.len() != size {
            return err(format!("{name}: size mismatch"));
        }
        entries.push(ZipEntry { name, data: content });
    }
    Ok(entries)
}

/// Reject names that could escape the destination directory.
pub fn safe_relative_path(name: &str) -> Result<PathBuf, PackageError> {
    if name.is_empty() || name.contains('\\') || name.contains('\0') || name.starts_with('/') || name.contains(':') {
        return err(format!("unsafe path in archive: {name:?}"));
    }
    let path = Path::new(name);
    for c in path.components() {
        match c {
            Component::Normal(_) | Component::CurDir => {},
            _ => return err(format!("unsafe path in archive: {name:?}")),
        }
    }
    Ok(path.to_path_buf())
}

/// Write archive entries below `dest` (which must not exist yet).
pub fn extract(entries: &[ZipEntry], dest: &Path) -> Result<(), PackageError> {
    fs::create_dir_all(dest).map_err(|e| PackageError(format!("{}: {e}", dest.display())))?;
    for e in entries {
        let rel = safe_relative_path(&e.name)?;
        let target = dest.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| PackageError(format!("{}: {e}", parent.display())))?;
        }
        fs::write(&target, &e.data).map_err(|e| PackageError(format!("{}: {e}", target.display())))?;
    }
    Ok(())
}

/// If the archive has everything inside one top-level folder (common for zipped source
/// trees), return that folder's name so the manifest is found.
pub fn single_root(entries: &[ZipEntry]) -> Option<String> {
    if entries.iter().any(|e| e.name == "manifest.json") {
        return None;
    }
    let first = entries.first()?.name.split('/').next()?.to_owned();
    let all_inside = entries.iter().all(|e| e.name.starts_with(&format!("{first}/")));
    (all_inside && entries.iter().any(|e| e.name == format!("{first}/manifest.json"))).then_some(first)
}

/// Write a stored (uncompressed) ZIP. Used by tests and to build fixtures.
pub fn write_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in files {
        let crc = crc32(data);
        let offset = out.len() as u32;
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0; 12]);
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}
