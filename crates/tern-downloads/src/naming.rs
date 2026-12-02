//! Choosing a safe file name: `Content-Disposition` parsing (RFC 6266 / RFC 5987), URL
//! fallbacks, sanitising and de-duplication.

use std::path::{Path, PathBuf};

use percent_encoding::percent_decode_str;

/// What a `Content-Disposition` header says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Disposition {
    /// `attachment` (as opposed to `inline` or absent).
    pub attachment: bool,
    pub filename: Option<String>,
}

/// Parse a `Content-Disposition` value. `filename*` (RFC 5987, UTF-8 or ISO-8859-1) wins over
/// `filename`. Malformed parameters are ignored rather than rejected.
pub fn parse_content_disposition(value: &str) -> Disposition {
    let mut parts = split_params(value).into_iter();
    let kind = parts.next().unwrap_or_default();
    let mut plain = None;
    let mut extended = None;
    for part in parts {
        let Some((key, val)) = part.split_once('=') else { continue };
        let key = key.trim().to_ascii_lowercase();
        let val = val.trim();
        match key.as_str() {
            "filename*" => extended = decode_ext_value(val).or(extended),
            "filename" => plain = Some(unquote(val)),
            _ => {},
        }
    }
    Disposition {
        attachment: kind.trim().eq_ignore_ascii_case("attachment"),
        filename: extended.or(plain).filter(|f| !f.trim().is_empty()),
    }
}

/// Split on `;` outside quoted strings.
fn split_params(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut escape = false;
    for c in value.chars() {
        if escape {
            cur.push(c);
            escape = false;
            continue;
        }
        match c {
            '\\' if quoted => {
                cur.push(c);
                escape = true;
            },
            '"' => {
                quoted = !quoted;
                cur.push(c);
            },
            ';' if !quoted => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

fn unquote(v: &str) -> String {
    let v = v.trim();
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        let inner = &v[1..v.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else {
                out.push(c);
            }
        }
        out
    } else {
        // Many servers send unquoted, percent-encoded names; decode when it is valid UTF-8.
        percent_decode_str(v).decode_utf8().map(|s| s.into_owned()).unwrap_or_else(|_| v.to_owned())
    }
}

/// `charset'lang'percent-encoded`
fn decode_ext_value(v: &str) -> Option<String> {
    let v = unquote_raw(v);
    let mut it = v.splitn(3, '\'');
    let charset = it.next()?.to_ascii_lowercase();
    let _lang = it.next()?;
    let encoded = it.next()?;
    let bytes: Vec<u8> = percent_decode_str(encoded).collect();
    match charset.as_str() {
        "utf-8" => String::from_utf8(bytes).ok(),
        "iso-8859-1" | "latin1" => Some(bytes.iter().map(|&b| b as char).collect()),
        _ => None,
    }
}

fn unquote_raw(v: &str) -> &str {
    v.trim().trim_matches('"')
}

/// The last non-empty path segment of a URL, percent-decoded.
pub fn filename_from_url(url: &url::Url) -> Option<String> {
    let seg = url.path_segments()?.filter(|s| !s.is_empty()).next_back()?;
    let name = percent_decode_str(seg).decode_utf8().ok()?.into_owned();
    Some(name).filter(|n| !n.trim().is_empty())
}

/// Characters that are unsafe in file names on macOS, Linux or Windows.
const FORBIDDEN: &[char] = &['/', '\\', ':', '*', '?', '"', '<', '>', '|'];
const WINDOWS_RESERVED: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1",
    "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];
const MAX_NAME_BYTES: usize = 200;

/// Make a server- or page-supplied name safe to create in the downloads folder: no path
/// components, no control or reserved characters, no leading dots (hidden files), bounded
/// length. Returns `"download"` if nothing usable is left.
pub fn sanitize_filename(name: &str) -> String {
    // Only the last path component counts: "../../etc/passwd" -> "passwd".
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut out: String = last
        .chars()
        .map(|c| if c.is_control() || FORBIDDEN.contains(&c) { '_' } else { c })
        .collect();
    out = out.trim().trim_start_matches('.').trim_end_matches(['.', ' ']).to_owned();
    let stem = out.split('.').next().unwrap_or("").to_ascii_lowercase();
    if WINDOWS_RESERVED.contains(&stem.as_str()) {
        out.insert(0, '_');
    }
    if out.len() > MAX_NAME_BYTES {
        let (stem, ext) = split_ext(&out);
        let ext = if ext.len() < 20 { ext } else { "" };
        let mut cut = MAX_NAME_BYTES.saturating_sub(ext.len());
        while !stem.is_char_boundary(cut.min(stem.len())) {
            cut -= 1;
        }
        out = format!("{}{}", &stem[..cut.min(stem.len())], ext);
    }
    if out.is_empty() { "download".to_owned() } else { out }
}

/// `("archive.tar", ".gz")` style split on the last dot; dotless names have an empty extension.
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// Extension for common MIME types, used when a name has none.
pub fn extension_for_mime(mime: &str) -> Option<&'static str> {
    let essence = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    Some(match essence.as_str() {
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "application/gzip" | "application/x-gzip" => "gz",
        "application/json" => "json",
        "application/x-apple-diskimage" => "dmg",
        "application/vnd.debian.binary-package" => "deb",
        "text/plain" => "txt",
        "text/csv" => "csv",
        "text/html" => "html",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "audio/mpeg" => "mp3",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        _ => return None,
    })
}

/// Pick the display name for a download, in priority order: the server's
/// `Content-Disposition` name, the page's suggestion (`<a download=..>`), the URL, then
/// "download". An extension is added from the MIME type when the result has none.
pub fn choose_filename(
    disposition: Option<&str>,
    suggested: Option<&str>,
    url: Option<&url::Url>,
    mime: Option<&str>,
) -> String {
    let from_header = disposition.and_then(|d| parse_content_disposition(d).filename);
    let raw = from_header
        .or_else(|| suggested.map(str::to_owned).filter(|s| !s.trim().is_empty()))
        .or_else(|| url.and_then(filename_from_url))
        .unwrap_or_else(|| "download".to_owned());
    let mut name = sanitize_filename(&raw);
    if split_ext(&name).1.is_empty() {
        if let Some(ext) = mime.and_then(extension_for_mime) {
            name = format!("{name}.{ext}");
        }
    }
    name
}

/// Suffix used for data still being written.
pub const PART_SUFFIX: &str = ".part";

pub fn part_path(final_path: &Path) -> PathBuf {
    let mut s = final_path.as_os_str().to_owned();
    s.push(PART_SUFFIX);
    PathBuf::from(s)
}

/// A path in `dir` for `name` that is not taken: `name`, then `stem (1).ext`, `stem (2).ext`...
/// A name counts as taken if the file or its `.part` exists, or if `reserved` says so.
pub fn unique_path(dir: &Path, name: &str, reserved: impl Fn(&Path) -> bool) -> PathBuf {
    let (stem, ext) = split_ext(name);
    // Treat ".tar.gz" as one extension so we get "a (1).tar.gz", not "a.tar (1).gz".
    let (stem, ext) = match stem.strip_suffix(".tar") {
        Some(s) if !s.is_empty() => (s, format!(".tar{ext}")),
        _ => (stem, ext.to_owned()),
    };
    let taken = |p: &Path| p.exists() || part_path(p).exists() || reserved(p);
    let first = dir.join(name);
    if !taken(&first) {
        return first;
    }
    for n in 1u32.. {
        let p = dir.join(format!("{stem} ({n}){ext}"));
        if !taken(&p) {
            return p;
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_disposition_forms() {
        let d = parse_content_disposition("attachment; filename=\"report 2026.pdf\"");
        assert!(d.attachment);
        assert_eq!(d.filename.as_deref(), Some("report 2026.pdf"));

        let d = parse_content_disposition("inline; filename=plain.txt");
        assert!(!d.attachment);
        assert_eq!(d.filename.as_deref(), Some("plain.txt"));

        // RFC 5987 wins over the ASCII fallback, wherever it appears.
        let d = parse_content_disposition(
            "attachment; filename*=UTF-8''%E2%82%AC%20rates.csv; filename=\"EUR rates.csv\"",
        );
        assert_eq!(d.filename.as_deref(), Some("€ rates.csv"));
        let d = parse_content_disposition("ATTACHMENT; filename*=iso-8859-1'en'%A3%20rates");
        assert!(d.attachment);
        assert_eq!(d.filename.as_deref(), Some("£ rates"));

        // Quoted ';' and escaped quotes.
        let d = parse_content_disposition(r#"attachment; filename="a;b \"c\".txt""#);
        assert_eq!(d.filename.as_deref(), Some(r#"a;b "c".txt"#));

        assert_eq!(parse_content_disposition("attachment").filename, None);
        assert_eq!(parse_content_disposition("").attachment, false);
        assert_eq!(parse_content_disposition("attachment; filename=\"\"").filename, None);
    }

    #[test]
    fn sanitising_blocks_traversal_and_hidden_files() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("..\\..\\boot.ini"), "boot.ini");
        assert_eq!(sanitize_filename(".bashrc"), "bashrc");
        assert_eq!(sanitize_filename("a:b*c?.txt"), "a_b_c_.txt");
        assert_eq!(sanitize_filename("evil\u{0}\n.exe"), "evil__.exe");
        assert_eq!(sanitize_filename("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_filename("trailing. . "), "trailing");
        assert_eq!(sanitize_filename(""), "download");
        assert_eq!(sanitize_filename("..."), "download");
        let long = format!("{}.zip", "é".repeat(300));
        let s = sanitize_filename(&long);
        assert!(s.len() <= MAX_NAME_BYTES && s.ends_with(".zip"), "{s}");
    }

    #[test]
    fn filename_priority() {
        let url = url::Url::parse("https://example.com/files/My%20Doc.pdf?x=1").unwrap();
        assert_eq!(choose_filename(None, None, Some(&url), None), "My Doc.pdf");
        assert_eq!(choose_filename(None, Some("chosen.pdf"), Some(&url), None), "chosen.pdf");
        assert_eq!(
            choose_filename(Some("attachment; filename=server.pdf"), Some("chosen.pdf"), Some(&url), None),
            "server.pdf"
        );
        let bare = url::Url::parse("https://example.com/").unwrap();
        assert_eq!(choose_filename(None, None, Some(&bare), Some("application/zip")), "download.zip");
        assert_eq!(choose_filename(None, None, Some(&bare), Some("application/x-unknown")), "download");
    }

    #[test]
    fn unique_names_skip_existing_and_reserved() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"x").unwrap();
        std::fs::write(dir.path().join("a (1).txt.part"), b"x").unwrap();
        let reserved = dir.path().join("a (2).txt");
        let p = unique_path(dir.path(), "a.txt", |p| p == reserved);
        assert_eq!(p, dir.path().join("a (3).txt"));
        std::fs::write(dir.path().join("src.tar.gz"), b"x").unwrap();
        assert_eq!(unique_path(dir.path(), "src.tar.gz", |_| false), dir.path().join("src (1).tar.gz"));
        assert_eq!(unique_path(dir.path(), "new", |_| false), dir.path().join("new"));
    }
}
