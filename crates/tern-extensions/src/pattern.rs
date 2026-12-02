//! Chrome match patterns (`<all_urls>`, `*://*.example.com/*`, `file:///*`) and the simpler
//! `include_globs` / `exclude_globs` globs.
//!
//! Follows <https://developer.chrome.com/docs/extensions/develop/concepts/match-patterns>:
//! `*` as a scheme means `http` or `https`; a host of `*` matches any host and `*.` before a
//! host matches it and its subdomains; the path is a glob where `*` matches anything. A port
//! may be given (`http://localhost:8080/*`); without one any port matches.

use std::fmt;

use url::Url;

/// Schemes `<all_urls>` covers (Chrome also lists `ftp`; Servo has no FTP).
const ALL_URLS_SCHEMES: [&str; 5] = ["http", "https", "ws", "wss", "file"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchPattern {
    source: String,
    kind: Kind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    AllUrls,
    Parts { scheme: SchemeMatch, host: HostMatch, port: Option<u16>, path: Glob },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SchemeMatch {
    /// `*`: http or https (and ws/wss, as in Chrome).
    AnyWeb,
    Exact(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HostMatch {
    Any,
    /// `*.example.com`: the domain and every subdomain.
    Domain(String),
    Exact(String),
    /// `file:` URLs have no host.
    None,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternError(pub String);

impl fmt::Display for PatternError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PatternError {}

impl MatchPattern {
    pub fn parse(source: &str) -> Result<Self, PatternError> {
        let err = |why: &str| Err(PatternError(format!("invalid match pattern '{source}': {why}")));
        if source == "<all_urls>" {
            return Ok(Self { source: source.into(), kind: Kind::AllUrls });
        }
        let Some((scheme, rest)) = source.split_once("://") else { return err("missing '://'") };
        let scheme = match scheme {
            "*" => SchemeMatch::AnyWeb,
            "http" | "https" | "ws" | "wss" | "file" | "ftp" | "urn" | "data" => SchemeMatch::Exact(scheme.into()),
            _ => return err("unsupported scheme"),
        };
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => return err("missing path (add '/*')"),
        };
        let is_file = scheme == SchemeMatch::Exact("file".into());
        let (host, port) = if is_file {
            if !authority.is_empty() {
                return err("file patterns have no host");
            }
            (HostMatch::None, None)
        } else {
            if authority.is_empty() {
                return err("empty host");
            }
            let (host, port) = split_port(authority).ok_or_else(|| PatternError(format!("invalid match pattern '{source}': bad port")))?;
            let host = host.to_ascii_lowercase();
            let host = if host == "*" {
                HostMatch::Any
            } else if let Some(domain) = host.strip_prefix("*.") {
                if domain.is_empty() || domain.contains('*') {
                    return err("'*' may only be the first label of the host");
                }
                HostMatch::Domain(domain.into())
            } else if host.contains('*') {
                return err("'*' may only be the first label of the host");
            } else {
                HostMatch::Exact(host)
            };
            (host, port)
        };
        Ok(Self { source: source.into(), kind: Kind::Parts { scheme, host, port, path: Glob::new(path) } })
    }

    pub fn as_str(&self) -> &str {
        &self.source
    }

    /// True for `<all_urls>`, `*://*/*` and similar patterns that grant every site.
    pub fn matches_all_hosts(&self) -> bool {
        match &self.kind {
            Kind::AllUrls => true,
            Kind::Parts { host, path, .. } => *host == HostMatch::Any && path.0 == "/*",
        }
    }

    pub fn matches_str(&self, url: &str) -> bool {
        Url::parse(url).is_ok_and(|u| self.matches(&u))
    }

    pub fn matches(&self, url: &Url) -> bool {
        match &self.kind {
            Kind::AllUrls => ALL_URLS_SCHEMES.contains(&url.scheme()),
            Kind::Parts { scheme, host, port, path } => {
                let scheme_ok = match scheme {
                    SchemeMatch::AnyWeb => matches!(url.scheme(), "http" | "https" | "ws" | "wss"),
                    SchemeMatch::Exact(s) => url.scheme() == s,
                };
                if !scheme_ok {
                    return false;
                }
                let url_host = url.host_str().unwrap_or("").trim_end_matches('.').to_ascii_lowercase();
                let url_host = url_host.trim_start_matches('[').trim_end_matches(']');
                let host_ok = match host {
                    HostMatch::Any => true,
                    HostMatch::None => url_host.is_empty(),
                    HostMatch::Exact(h) => url_host == h.trim_start_matches('[').trim_end_matches(']'),
                    HostMatch::Domain(d) => url_host == d || url_host.ends_with(&format!(".{d}")),
                };
                if !host_ok {
                    return false;
                }
                if let Some(p) = port {
                    if url.port_or_known_default() != Some(*p) {
                        return false;
                    }
                }
                // Chrome matches the path together with the query string.
                let mut full = url.path().to_owned();
                if let Some(q) = url.query() {
                    full.push('?');
                    full.push_str(q);
                }
                path.matches(&full)
            },
        }
    }

    /// The origin-level pattern (`scheme://host/*`) a URL belongs to; used for `activeTab`.
    pub fn for_origin(url: &Url) -> Option<Self> {
        let host = url.host_str()?;
        let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
        Self::parse(&format!("{}://{host}{port}/*", url.scheme())).ok()
    }

    /// Could this pattern match some URL that `other` matches? Used to decide whether a
    /// requested host permission is covered by a granted one (conservatively: equal or broader).
    pub fn covers(&self, other: &MatchPattern) -> bool {
        match (&self.kind, &other.kind) {
            (Kind::AllUrls, _) => true,
            (_, Kind::AllUrls) => false,
            (Kind::Parts { scheme: s1, host: h1, port: p1, path: g1 }, Kind::Parts { scheme: s2, host: h2, port: p2, path: g2 }) => {
                let scheme = s1 == s2 || (*s1 == SchemeMatch::AnyWeb && matches!(s2, SchemeMatch::Exact(s) if s == "http" || s == "https"));
                let host = match (h1, h2) {
                    (HostMatch::Any, _) => true,
                    (HostMatch::Domain(d), HostMatch::Exact(h)) => h == d || h.ends_with(&format!(".{d}")),
                    (HostMatch::Domain(d), HostMatch::Domain(e)) => e == d || e.ends_with(&format!(".{d}")),
                    (a, b) => a == b,
                };
                let port = p1.is_none() || p1 == p2;
                let path = g1.0 == "/*" || g1 == g2;
                scheme && host && port && path
            },
        }
    }
}

impl fmt::Display for MatchPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.source)
    }
}

fn split_port(authority: &str) -> Option<(&str, Option<u16>)> {
    // IPv6 literal: [::1]:8080
    if authority.starts_with('[') {
        let end = authority.find(']')?;
        let (host, rest) = authority.split_at(end + 1);
        return match rest.strip_prefix(':') {
            Some(p) => Some((host, Some(p.parse().ok()?))),
            None if rest.is_empty() => Some((host, None)),
            None => None,
        };
    }
    match authority.rsplit_once(':') {
        Some((host, "*")) => Some((host, None)),
        Some((host, port)) => Some((host, Some(port.parse().ok()?))),
        None => Some((authority, None)),
    }
}

/// A glob where `*` matches any run of characters and `?` (only in [`Glob::with_question`])
/// matches one character. Match patterns only know `*`; `include_globs` know both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Glob(String, bool);

impl Glob {
    pub fn new(pattern: &str) -> Self {
        Self(pattern.into(), false)
    }

    pub fn with_question(pattern: &str) -> Self {
        Self(pattern.into(), true)
    }

    pub fn matches(&self, text: &str) -> bool {
        glob_match(self.0.as_bytes(), text.as_bytes(), self.1)
    }
}

/// Iterative wildcard matching with single-star backtracking (linear in practice).
fn glob_match(p: &[u8], t: &[u8], question: bool) -> bool {
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == t[ti] || (question && p[pi] == b'?')) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

/// A set of patterns; matches if any pattern matches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PatternSet(pub Vec<MatchPattern>);

impl PatternSet {
    pub fn parse<'a>(sources: impl IntoIterator<Item = &'a str>) -> Result<Self, PatternError> {
        sources.into_iter().map(MatchPattern::parse).collect::<Result<Vec<_>, _>>().map(Self)
    }

    pub fn matches(&self, url: &Url) -> bool {
        self.0.iter().any(|p| p.matches(url))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &MatchPattern> {
        self.0.iter()
    }
}
