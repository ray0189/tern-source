use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use tern_store::Profile;
use url::Url;

use crate::dnr::{self, Decision, RequestInfo, ResourceType, Rule, RuleSet};
use crate::manifest::{Manifest, Messages, RunAt};
use crate::package;
use crate::pattern::{Glob, MatchPattern};
use crate::permissions::{self, ActiveTabGrants, ApiPermission, Requirement};
use crate::storage::{Area, Storage};
use crate::{Registry, id, shim};

fn u(s: &str) -> Url {
    Url::parse(s).unwrap()
}

fn parse(v: Value) -> Result<Manifest, String> {
    Manifest::parse(&v.to_string(), &Messages::default()).map_err(|e| e.0)
}

fn minimal() -> Value {
    json!({"manifest_version": 3, "name": "Test", "version": "1.0"})
}

// ----- match patterns ---------------------------------------------------------------------

#[test]
fn patterns_basic() {
    let p = MatchPattern::parse("*://*.example.com/*").unwrap();
    assert!(p.matches(&u("https://example.com/")));
    assert!(p.matches(&u("http://a.b.example.com/x?y=1")));
    assert!(!p.matches(&u("https://notexample.com/")));
    assert!(!p.matches(&u("ftp://example.com/")));
    assert!(!p.matches(&u("file:///example.com/")));

    let p = MatchPattern::parse("https://example.com/foo*bar").unwrap();
    assert!(p.matches(&u("https://example.com/foo/xx/bar")));
    assert!(p.matches(&u("https://example.com/foobar")));
    assert!(!p.matches(&u("https://example.com/foo/bar/baz")));
    assert!(!p.matches(&u("http://example.com/foobar")));

    let all = MatchPattern::parse("<all_urls>").unwrap();
    assert!(all.matches(&u("https://x.org/")) && all.matches(&u("file:///tmp/a")) && all.matches(&u("ws://h/")));
    assert!(!all.matches(&u("chrome-extension://abc/x")) && !all.matches(&u("about:blank")) && !all.matches(&u("data:text/plain,x")));
    assert!(all.matches_all_hosts());
    assert!(MatchPattern::parse("*://*/*").unwrap().matches_all_hosts());
    assert!(!p.matches_all_hosts());
}

#[test]
fn patterns_ports_and_query_and_file() {
    let p = MatchPattern::parse("http://127.0.0.1:8080/*").unwrap();
    assert!(p.matches(&u("http://127.0.0.1:8080/a")));
    assert!(!p.matches(&u("http://127.0.0.1:9090/a")));
    let any_port = MatchPattern::parse("http://localhost/*").unwrap();
    assert!(any_port.matches(&u("http://localhost:1234/")));
    let q = MatchPattern::parse("https://e.com/*?id=*").unwrap();
    assert!(q.matches(&u("https://e.com/page?id=7")));
    assert!(!q.matches(&u("https://e.com/page")));
    let f = MatchPattern::parse("file:///home/*").unwrap();
    assert!(f.matches(&u("file:///home/me/a.html")));
    assert!(!f.matches(&u("file:///etc/passwd")));
    let v6 = MatchPattern::parse("http://[::1]:8000/*").unwrap();
    assert!(v6.matches(&u("http://[::1]:8000/x")));
}

#[test]
fn patterns_invalid() {
    for bad in ["example.com", "https://*foo.com/*", "https://foo.*.com/*", "https://example.com", "chrome://x/*", "http:///x", "file://host/x", "http://h:abc/*"] {
        assert!(MatchPattern::parse(bad).is_err(), "{bad} should be rejected");
    }
}

#[test]
fn patterns_cover_and_origin() {
    let all = MatchPattern::parse("<all_urls>").unwrap();
    let sub = MatchPattern::parse("https://*.example.com/*").unwrap();
    let one = MatchPattern::parse("https://a.example.com/*").unwrap();
    assert!(all.covers(&sub) && sub.covers(&one) && !one.covers(&sub) && !sub.covers(&all));
    let o = MatchPattern::for_origin(&u("https://news.site.org:8443/a/b?c")).unwrap();
    assert_eq!(o.as_str(), "https://news.site.org:8443/*");
    assert!(o.matches(&u("https://news.site.org:8443/other")));
    assert!(!o.matches(&u("https://news.site.org/other")));
}

#[test]
fn globs() {
    let g = Glob::with_question("https://*.example.com/a?c*");
    assert!(g.matches("https://x.example.com/abc/def"));
    assert!(!g.matches("https://x.example.com/ac"));
    assert!(Glob::new("*").matches(""));
    assert!(Glob::new("a*b*c").matches("aXXbYYc"));
    assert!(!Glob::new("a*b*c").matches("aXXbYY"));
}

// ----- manifest ---------------------------------------------------------------------------

#[test]
fn manifest_minimal_and_versions() {
    let m = parse(minimal()).unwrap();
    assert_eq!(m.name, "Test");
    assert_eq!(m.csp_extension_pages, crate::manifest::DEFAULT_CSP);
    for v in ["1", "1.2.3.4", "0.0.1", "65535.0"] {
        let mut j = minimal();
        j["version"] = json!(v);
        assert!(parse(j).is_ok(), "{v}");
    }
    for v in ["", "1.2.3.4.5", "01.2", "1.a", "65536", "1..2", "-1"] {
        let mut j = minimal();
        j["version"] = json!(v);
        assert!(parse(j).is_err(), "{v} should be rejected");
    }
}

#[test]
fn manifest_rejects_mv2_and_missing_fields() {
    let mut j = minimal();
    j["manifest_version"] = json!(2);
    assert!(parse(j).unwrap_err().contains("Manifest V2"));
    let mut j = minimal();
    j.as_object_mut().unwrap().remove("name");
    assert!(parse(j).unwrap_err().contains("name"));
    assert!(parse(json!({"name": "x", "version": "1"})).is_err());
    assert!(Manifest::parse("not json", &Messages::default()).is_err());
}

#[test]
fn manifest_full() {
    let j = json!({
        "manifest_version": 3,
        "name": "Full",
        "version": "2.1",
        "description": "d",
        "icons": {"16": "i16.png", "128": "i128.png"},
        "action": {"default_popup": "popup.html", "default_title": "T", "default_icon": {"32": "a32.png"}},
        "background": {"service_worker": "sw.js", "type": "module"},
        "content_scripts": [{"matches": ["https://*.example.com/*"], "js": ["a.js", "b.js"], "css": ["c.css"], "run_at": "document_start", "all_frames": true}],
        "permissions": ["storage", "tabs", "activeTab", "webRequest", "bogus"],
        "optional_permissions": ["alarms"],
        "host_permissions": ["https://api.example.org/*"],
        "web_accessible_resources": [{"resources": ["img/*.png"], "matches": ["<all_urls>"]}],
        "declarative_net_request": {"rule_resources": [{"id": "r1", "enabled": true, "path": "rules.json"}]},
        "options_ui": {"page": "options.html"},
        "commands": {}
    });
    let m = parse(j).unwrap();
    assert!(matches!(m.background, Some(crate::manifest::Background::ServiceWorker { module: true, .. })));
    assert_eq!(m.content_scripts[0].run_at, RunAt::DocumentStart);
    assert!(m.content_scripts[0].all_frames);
    assert_eq!(m.permissions, vec![ApiPermission::Storage, ApiPermission::Tabs, ApiPermission::ActiveTab, ApiPermission::WebRequest]);
    assert_eq!(m.optional_permissions, vec![ApiPermission::Alarms]);
    assert_eq!(m.options_page.as_deref(), Some("options.html"));
    assert_eq!(m.icon_for(16), Some("a32.png"));
    // Content-script matches count as requested hosts.
    let requested = m.requested_hosts();
    let hosts: Vec<&str> = requested.iter().map(MatchPattern::as_str).collect();
    assert_eq!(hosts, vec!["https://api.example.org/*", "https://*.example.com/*"]);
    let w = m.warnings.join("\n");
    assert!(w.contains("webRequest") && w.contains("bogus") && w.contains("commands"), "{w}");
    assert!(crate::manifest::is_web_accessible(&m, "/img/a.png", Some(&u("https://x.org/")), None));
    assert!(!crate::manifest::is_web_accessible(&m, "popup.html", Some(&u("https://x.org/")), None));
}

#[test]
fn manifest_rejects_remote_code_csp_and_bad_paths() {
    let mut j = minimal();
    j["content_security_policy"] = json!({"extension_pages": "script-src 'self' https://cdn.example.com; object-src 'self'"});
    assert!(parse(j).unwrap_err().contains("not allowed"));
    let mut j = minimal();
    j["content_security_policy"] = json!({"extension_pages": "script-src 'self' 'unsafe-eval'"});
    assert!(parse(j).is_err());
    let mut j = minimal();
    j["content_security_policy"] = json!({"extension_pages": "script-src 'self' 'wasm-unsafe-eval'; object-src 'self'"});
    assert!(parse(j).is_ok());
    let mut j = minimal();
    j["content_security_policy"] = json!("script-src 'self'");
    assert!(parse(j).is_err());
    let mut j = minimal();
    j["background"] = json!({"service_worker": "../escape.js"});
    assert!(parse(j).is_err());
    let mut j = minimal();
    j["content_scripts"] = json!([{"matches": ["https://a.com/*"], "js": ["/abs/../../x.js"]}]);
    assert!(parse(j).is_err());
    let mut j = minimal();
    j["content_scripts"] = json!([{"matches": ["not a pattern"], "js": ["a.js"]}]);
    assert!(parse(j).is_err());
    let mut j = minimal();
    j["background"] = json!({"page": "bg.html"});
    assert!(parse(j).is_err());
    let mut j = minimal();
    j["web_accessible_resources"] = json!(["a.png"]);
    assert!(parse(j).is_err());
}

#[test]
fn manifest_i18n_and_comments() {
    let messages = Messages::from_pairs(&[("appName", "Localised $1"), ("desc", "Hello")]);
    let text = r#"{
        // comment
        "manifest_version": 3, /* block */ "name": "__MSG_appName__", "version": "1",
        "description": "x __MSG_DESC__ y", "default_locale": "en"
    }"#;
    let m = Manifest::parse(text, &messages).unwrap();
    assert_eq!(m.name, "Localised $1");
    assert_eq!(m.description, "x Hello y");
    assert_eq!(m.raw["name"], "Localised $1");
}

#[test]
fn messages_load_with_fallback() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("_locales/en")).unwrap();
    fs::create_dir_all(dir.path().join("_locales/de")).unwrap();
    fs::write(dir.path().join("_locales/en/messages.json"), r#"{"a":{"message":"A-en"},"b":{"message":"B-en"}}"#).unwrap();
    fs::write(dir.path().join("_locales/de/messages.json"), r#"{"a":{"message":"A-de"}}"#).unwrap();
    let m = Messages::load(dir.path(), Some("en"), "de-DE");
    assert_eq!(m.get("a"), Some("A-de"));
    assert_eq!(m.get("B"), Some("B-en"));
}

// ----- permissions ------------------------------------------------------------------------

#[test]
fn permission_requirements() {
    assert_eq!(permissions::requirement("storage.get"), Requirement::Api(ApiPermission::Storage));
    assert_eq!(permissions::requirement("runtime.sendMessage"), Requirement::None);
    assert_eq!(permissions::requirement("tabs.query"), Requirement::ExtensionPagesOnly(None));
    assert_eq!(permissions::requirement("scripting.executeScript"), Requirement::ExtensionPagesOnly(Some(ApiPermission::Scripting)));
    assert_eq!(permissions::requirement("cookies.getAll"), Requirement::Unsupported);
    assert_eq!(permissions::requirement("totally.unknown"), Requirement::Unsupported);
    assert!(ApiPermission::Storage.is_supported());
    assert!(!ApiPermission::WebRequest.is_supported());
    assert_eq!(permissions::parse_api("menus"), Some(ApiPermission::ContextMenus));
}

#[test]
fn consent_text() {
    let all = crate::pattern::PatternSet::parse(["<all_urls>"]).unwrap();
    let lines = permissions::consent_lines(&[ApiPermission::Tabs, ApiPermission::Storage], &all);
    assert_eq!(lines[0], "Read and change all your data on all websites");
    assert!(lines.iter().any(|l| l.contains("browsing history")));
    assert_eq!(lines.len(), 2, "storage needs no warning: {lines:?}");
    let some = crate::pattern::PatternSet::parse(["https://a.com/*", "https://*.b.org/*"]).unwrap();
    let lines = permissions::consent_lines(&[], &some);
    assert_eq!(lines, vec!["Read and change your data on a.com, all subdomains of b.org"]);
}

#[test]
fn active_tab_grants() {
    let mut g = ActiveTabGrants::default();
    g.grant(7, &u("https://site.com/page"));
    assert!(g.allows(7, &u("https://site.com/other")));
    assert!(!g.allows(8, &u("https://site.com/other")));
    assert!(!g.allows(7, &u("https://evil.com/")));
    g.on_navigate(7, &u("https://site.com/next"));
    assert!(g.allows(7, &u("https://site.com/")));
    g.on_navigate(7, &u("https://elsewhere.com/"));
    assert!(!g.allows(7, &u("https://site.com/")));
}

// ----- ids, packages ----------------------------------------------------------------------

#[test]
fn extension_ids() {
    let id = id::id_from_bytes(b"/path/to/ext");
    assert!(id::is_valid_id(&id));
    assert_eq!(id, id::id_from_bytes(b"/path/to/ext"));
    assert_ne!(id, id::id_from_bytes(b"/path/to/other"));
    assert_eq!(id::id_from_hash_prefix(&[0x01, 0xfe]), "abpo");
    assert_eq!(id::base64_decode(&id::base64_encode(b"hello world!?")).unwrap(), b"hello world!?");
    assert_eq!(id::base64_decode("aGk=").unwrap(), b"hi");
    // A manifest `key` (base64 SPKI) decodes and yields a valid ID.
    let key = "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAj5k1vXTH3qlhNwpqk6v9X9MFdpd0P7ZK+tlz9a6ZRYrLM7YD6ltTskVMl0dlonM5ddHdwQXA2a1WnF0V2X8OVWl9V2pJkPVXZJGqv5k1pGdj6OXV7CsGQ8yTaVTNhJbL5aFZK6kJXeJNyD5xD0Mzx7mzwZx2vcZK4o4oRjXV3zCWBIiNxMRhUZT6rCRMx6YrUaW3hS2Oe+WTEMf+xHxrKWWBfUQoEXmdDEkGmKpI0R2s6yQRUGaVY1RVZXlbsl0Qhx1bDWdtNBP5O9t0f2FBGTW1o5PLJA9jGv/VGjBx1nVHwrQJSXa0KPGcVDDtTWfFLEgABRVpz5wSc2l2vjIQyjQIDAQAB";
    let id = id::id_from_bytes(&id::base64_decode(key).unwrap());
    assert!(id::is_valid_id(&id));
}

#[test]
fn zip_roundtrip_and_safety() {
    let zip = package::write_zip(&[("manifest.json", b"{}"), ("js/a.js", b"console.log(1)")]);
    let entries = package::read_zip(&zip).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].name, "js/a.js");
    assert_eq!(entries[1].data, b"console.log(1)");
    for bad in ["../evil.js", "/etc/passwd", "a/../../b", "C:\\x", "a\\b"] {
        let zip = package::write_zip(&[(bad, b"x")]);
        assert!(package::read_zip(&zip).is_err(), "{bad} must be rejected");
    }
    assert!(package::read_zip(b"not a zip at all, definitely not").is_err());
    let nested = package::write_zip(&[("ext/manifest.json", b"{}"), ("ext/a.js", b"")]);
    assert_eq!(package::single_root(&package::read_zip(&nested).unwrap()).as_deref(), Some("ext"));
}

#[test]
fn deflated_zip_entry() {
    use std::io::Write;
    let body = b"hello hello hello hello hello hello".repeat(20);
    let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&body).unwrap();
    let compressed = enc.finish().unwrap();
    // Build a zip with method 8 by patching a stored one.
    let mut zip = package::write_zip(&[("a.txt", &compressed)]);
    // local header: method at 8, uncompressed size at 22; central: method at +10, size at +24
    zip[8] = 8;
    zip[22..26].copy_from_slice(&(body.len() as u32).to_le_bytes());
    let cd = zip.len() - 22 - (46 + 5);
    zip[cd + 10] = 8;
    zip[cd + 24..cd + 28].copy_from_slice(&(body.len() as u32).to_le_bytes());
    let entries = package::read_zip(&zip).unwrap();
    assert_eq!(entries[0].data, body);
}

#[test]
fn crx3_rejects_garbage() {
    assert!(package::verify_crx3(b"PK\x03\x04").is_err());
    let mut crx2 = b"Cr24".to_vec();
    crx2.extend_from_slice(&2u32.to_le_bytes());
    crx2.extend_from_slice(&[0; 8]);
    assert!(package::verify_crx3(&crx2).unwrap_err().0.contains("CRX2"));
    // A CRX3 header that claims a signature which does not verify.
    let mut header = Vec::new();
    let proof = proto_bytes(&[(1, b"not a key".to_vec()), (2, b"sig".to_vec())]);
    header.extend(proto_field(2, &proof));
    header.extend(proto_field(10000, &proto_field(1, &[7u8; 16])));
    let mut crx = b"Cr24".to_vec();
    crx.extend_from_slice(&3u32.to_le_bytes());
    crx.extend_from_slice(&(header.len() as u32).to_le_bytes());
    crx.extend(header);
    crx.extend(package::write_zip(&[("manifest.json", b"{}")]));
    assert!(package::verify_crx3(&crx).is_err());
}

#[test]
fn crx3_signed_fixture_verifies_and_tampering_fails() {
    // tests/fixtures/sample.crx is generated by tests/make-crx.py (RSA-2048 developer key).
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.crx");
    let data = fs::read(&path).expect("fixture");
    let (info, archive) = package::verify_crx3(&data).expect("valid CRX3");
    assert!(id::is_valid_id(&info.id));
    assert_eq!(info.id, id::id_from_bytes(&info.public_key));
    assert_eq!(info.rsa_proofs, 1);
    assert!(package::read_zip(archive).unwrap().iter().any(|e| e.name == "manifest.json"));
    let expected_id = fs::read_to_string(path.with_extension("id")).unwrap();
    assert_eq!(info.id, expected_id.trim());
    let mut tampered = data.clone();
    let n = tampered.len();
    tampered[n - 30] ^= 0x55;
    assert!(package::verify_crx3(&tampered).is_err(), "a modified archive must fail verification");
}

fn proto_varint(mut v: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return out;
        }
        out.push(b | 0x80);
    }
}
fn proto_field(n: u64, data: &[u8]) -> Vec<u8> {
    let mut out = proto_varint(n << 3 | 2);
    out.extend(proto_varint(data.len() as u64));
    out.extend_from_slice(data);
    out
}
fn proto_bytes(fields: &[(u64, Vec<u8>)]) -> Vec<u8> {
    fields.iter().flat_map(|(n, d)| proto_field(*n, d)).collect()
}

// ----- storage ----------------------------------------------------------------------------

#[test]
fn storage_areas() {
    let profile = Profile::ephemeral().unwrap();
    let mut s = Storage::default();
    let ch = s.set(&profile, "ext", Area::Local, &json!({"a": 1, "b": {"x": [1, 2]}}), false).unwrap();
    assert_eq!(ch["a"], json!({"newValue": 1}));
    let ch = s.set(&profile, "ext", Area::Local, &json!({"a": 2, "b": {"x": [1, 2]}}), false).unwrap();
    assert_eq!(ch.len(), 1, "unchanged values produce no change record");
    assert_eq!(ch["a"], json!({"oldValue": 1, "newValue": 2}));
    assert_eq!(s.get(&profile, "ext", Area::Local, &json!("a")).unwrap(), json!({"a": 2}));
    assert_eq!(s.get(&profile, "ext", Area::Local, &json!(null)).unwrap(), json!({"a": 2, "b": {"x": [1, 2]}}));
    assert_eq!(s.get(&profile, "ext", Area::Local, &json!({"a": 0, "zz": "d"})).unwrap(), json!({"a": 2, "zz": "d"}));
    // Isolation between extensions and areas.
    assert_eq!(s.get(&profile, "other", Area::Local, &json!(null)).unwrap(), json!({}));
    assert_eq!(s.get(&profile, "ext", Area::Sync, &json!(null)).unwrap(), json!({}));
    let ch = s.remove(&profile, "ext", Area::Local, &json!(["a", "missing"])).unwrap();
    assert_eq!(ch["a"], json!({"oldValue": 2}));
    assert!(s.bytes_in_use(&profile, "ext", Area::Local, &json!(null)) > 0);
    s.clear(&profile, "ext", Area::Local).unwrap();
    assert_eq!(s.get(&profile, "ext", Area::Local, &json!(null)).unwrap(), json!({}));
    // Session is in memory only.
    s.set(&profile, "ext", Area::Session, &json!({"k": "v"}), false).unwrap();
    assert!(profile.ext_storage_all("ext", "session").unwrap().is_empty());
    s.drop_session("ext");
    assert_eq!(s.get(&profile, "ext", Area::Session, &json!(null)).unwrap(), json!({}));
}

#[test]
fn storage_quotas() {
    let profile = Profile::ephemeral().unwrap();
    let mut s = Storage::default();
    let big = "x".repeat(9000);
    assert!(s.set(&profile, "e", Area::Sync, &json!({"k": big}), false).unwrap_err().contains("PER_ITEM"));
    let huge = "x".repeat(crate::storage::LOCAL_QUOTA + 10);
    assert!(s.set(&profile, "e", Area::Local, &json!({"k": huge}), false).is_err());
    assert!(s.set(&profile, "e", Area::Local, &json!({"k": huge}), true).is_ok(), "unlimitedStorage lifts the quota");
}

// ----- declarativeNetRequest --------------------------------------------------------------

fn req<'a>(url: &'a Url, initiator: Option<&'a Url>, t: ResourceType) -> RequestInfo<'a> {
    RequestInfo { url, initiator, resource_type: t, method: "get", tab_id: Some(1) }
}

#[test]
fn dnr_url_filters() {
    let re = dnr::url_filter_regex("||ads.example.com^", false).unwrap();
    assert!(re.is_match("https://ads.example.com/x"));
    assert!(re.is_match("https://sub.ads.example.com:8080/"));
    assert!(!re.is_match("https://badads.example.com/"));
    assert!(!re.is_match("https://ads.example.com.evil.org/"));
    let re = dnr::url_filter_regex("|https://a.com/x|", false).unwrap();
    assert!(re.is_match("https://a.com/x") && !re.is_match("https://a.com/xy"));
    let re = dnr::url_filter_regex("/track*.gif", false).unwrap();
    assert!(re.is_match("https://a.com/TRACKER/1.gif"));
    assert!(!dnr::url_filter_regex("/track", true).unwrap().is_match("https://a.com/TRACK"));
}

#[test]
fn dnr_rules_and_priorities() {
    let rules = vec![
        Rule::parse(&json!({"id": 1, "priority": 1, "action": {"type": "block"}, "condition": {"urlFilter": "||tracker.test^"}})).unwrap(),
        Rule::parse(&json!({"id": 2, "priority": 1, "action": {"type": "allow"}, "condition": {"urlFilter": "||tracker.test/ok", "resourceTypes": ["script"]}})).unwrap(),
        Rule::parse(&json!({"id": 3, "priority": 2, "action": {"type": "redirect", "redirect": {"extensionPath": "/blank.js"}}, "condition": {"urlFilter": "lib.js", "resourceTypes": ["script"]}})).unwrap(),
        Rule::parse(&json!({"id": 4, "action": {"type": "upgradeScheme"}, "condition": {"requestDomains": ["secure.test"], "resourceTypes": ["main_frame"]}})).unwrap(),
        Rule::parse(&json!({"id": 5, "action": {"type": "block"}, "condition": {"urlFilter": "3p", "domainType": "thirdParty"}})).unwrap(),
    ];
    let set = RuleSet { static_sets: vec![("s".into(), true, rules)], ..Default::default() };
    let page = u("https://page.test/");
    let t = u("https://tracker.test/pixel.gif");
    assert_eq!(set.evaluate(&req(&t, Some(&page), ResourceType::Image)).unwrap().id, 1);
    let ok = u("https://tracker.test/ok.js");
    assert_eq!(set.evaluate(&req(&ok, Some(&page), ResourceType::Script)).unwrap().id, 2, "allow wins a priority tie");
    let lib = u("https://tracker.test/lib.js");
    let r = set.evaluate(&req(&lib, Some(&page), ResourceType::Script)).unwrap();
    assert_eq!(r.id, 3, "higher priority wins");
    assert_eq!(r.redirect_target(&lib, "chrome-extension://abc/").unwrap().as_str(), "chrome-extension://abc/blank.js");
    // main_frame only when listed.
    assert!(set.evaluate(&req(&t, None, ResourceType::MainFrame)).is_none());
    let http = u("http://www.secure.test/a?b");
    let r = set.evaluate(&req(&http, None, ResourceType::MainFrame)).unwrap();
    assert_eq!(r.redirect_target(&http, "").unwrap().as_str(), "https://www.secure.test/a?b");
    let same = u("https://cdn.page.test/3p.js");
    assert!(set.evaluate(&req(&same, Some(&page), ResourceType::Script)).is_none(), "first party");
    let third = u("https://other.test/3p.js");
    assert_eq!(set.evaluate(&req(&third, Some(&page), ResourceType::Script)).unwrap().id, 5);
}

#[test]
fn dnr_regex_substitution_and_validation() {
    let r = Rule::parse(&json!({"id": 1, "action": {"type": "redirect", "redirect": {"regexSubstitution": "https://mirror.test/\\1"}},
        "condition": {"regexFilter": "^https://orig\\.test/(.*)$", "resourceTypes": ["main_frame"]}})).unwrap();
    let url = u("https://orig.test/path/x?y=1");
    assert!(r.matches(&req(&url, None, ResourceType::MainFrame)));
    assert_eq!(r.redirect_target(&url, "").unwrap().as_str(), "https://mirror.test/path/x?y=1");
    assert!(Rule::parse(&json!({"id": 0, "action": {"type": "block"}})).is_err());
    assert!(Rule::parse(&json!({"id": 1, "action": {"type": "modifyHeaders"}})).unwrap_err().contains("not supported"));
    assert!(Rule::parse(&json!({"id": 1, "action": {"type": "redirect", "redirect": {"url": "javascript:alert(1)"}}})).is_err());
    assert!(Rule::parse(&json!({"id": 1, "action": {"type": "block"}, "condition": {"urlFilter": "a", "regexFilter": "b"}})).is_err());
    let (rules, errors) = dnr::parse_ruleset(r#"[{"id":1,"action":{"type":"block"},"condition":{"urlFilter":"x"}},{"id":1,"action":{"type":"block"}},{"bad":true}]"#);
    assert_eq!(rules.len(), 1);
    assert_eq!(errors.len(), 2);
}

#[test]
fn dnr_dynamic_updates() {
    let mut list = Vec::new();
    RuleSet::update(&mut list, &[], &[json!({"id": 1, "action": {"type": "block"}, "condition": {"urlFilter": "a"}})], 10).unwrap();
    assert!(RuleSet::update(&mut list, &[], &[json!({"id": 1, "action": {"type": "block"}})], 10).is_err(), "duplicate id");
    RuleSet::update(&mut list, &[1], &[json!({"id": 1, "action": {"type": "allow"}})], 10).unwrap();
    assert_eq!(list[0].action, dnr::RuleAction::Allow);
    assert!(RuleSet::update(&mut list, &[], &[json!({"id": 2, "action": {"type": "block"}})], 1).is_err(), "limit");
    assert_eq!(list.len(), 1, "failed updates change nothing");
}

#[test]
fn dnr_combine() {
    let b = Rule::parse(&json!({"id": 9, "action": {"type": "block"}})).unwrap();
    let r = Rule::parse(&json!({"id": 3, "action": {"type": "redirect", "redirect": {"url": "https://x.test/"}}})).unwrap();
    let to = Some(u("https://x.test/"));
    assert_eq!(dnr::combine(vec![("a".into(), &r, to.clone()), ("b".into(), &b, None)]), Decision::Block { extension: "b".into(), rule: 9 });
    assert!(matches!(dnr::combine(vec![("a".into(), &r, to)]), Decision::Redirect { rule: 3, .. }));
    assert_eq!(dnr::combine(vec![]), Decision::None);
}

// ----- registry ---------------------------------------------------------------------------

fn write_ext(dir: &Path, manifest: Value, files: &[(&str, &str)]) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    for (name, body) in files {
        let p = dir.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }
}

#[test]
fn registry_install_flow() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::ephemeral().unwrap();
    let ext_dir = tmp.path().join("ext");
    write_ext(
        &ext_dir,
        json!({"manifest_version": 3, "name": "Mod", "version": "1",
               "permissions": ["storage", "declarativeNetRequest"],
               "content_scripts": [{"matches": ["https://*.example.com/*"], "js": ["cs.js"]},
                                    {"matches": ["<all_urls>"], "js": ["frames.js"], "all_frames": true}],
               "declarative_net_request": {"rule_resources": [{"id": "r", "enabled": true, "path": "rules.json"}]}}),
        &[("cs.js", "document.title='x'"), ("frames.js", "1"), ("rules.json", r#"[{"id":1,"action":{"type":"block"},"condition":{"urlFilter":"||ads.test^"}}]"#)],
    );
    let mut reg = Registry::new(Some(tmp.path().join("Extensions")));
    let pending = reg.prepare(&ext_dir).unwrap();
    assert!(pending.consent.iter().any(|l| l.contains("all websites")));
    let id = reg.commit(pending, &profile).unwrap();
    let ext = reg.get(&id).unwrap();
    assert!(ext.has_api(ApiPermission::Storage));
    assert_eq!(ext.rules.rule_count(), 1);
    // Content scripts: matching + frames + host grants.
    let top = reg.content_scripts_for(&u("https://www.example.com/"), true);
    assert_eq!(top, vec![(id.clone(), 0), (id.clone(), 1)]);
    let frame = reg.content_scripts_for(&u("https://www.example.com/"), false);
    assert_eq!(frame, vec![(id.clone(), 1)]);
    // Revoking the host grant stops injection and host access.
    reg.get_mut(&id).unwrap().granted.revoke_host("<all_urls>");
    assert_eq!(reg.content_scripts_for(&u("https://other.org/"), true), vec![]);
    assert!(!reg.can_access(&id, Some(1), &u("https://other.org/")));
    // DNR block works without host permissions.
    let ad = u("https://ads.test/x.js");
    let page = u("https://news.test/");
    assert!(matches!(reg.dnr_decide(&req(&ad, Some(&page), ResourceType::Script)), Decision::Block { .. }));
    // Disabled extensions do nothing.
    reg.set_enabled(&id, false, &profile);
    assert_eq!(reg.dnr_decide(&req(&ad, Some(&page), ResourceType::Script)), Decision::None);
    assert!(reg.content_scripts_for(&u("https://www.example.com/"), true).is_empty());
    // Persisted and reloadable.
    let mut again = Registry::new(None);
    again.load(&profile);
    assert_eq!(again.extensions.len(), 1);
    assert!(!again.extensions[0].enabled);
    reg.uninstall(&id, &profile);
    assert!(profile.extension_records().unwrap().is_empty());
}

#[test]
fn registry_rejects_missing_files_and_installs_zip() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = Profile::ephemeral().unwrap();
    let bad = tmp.path().join("bad");
    write_ext(&bad, json!({"manifest_version": 3, "name": "B", "version": "1", "background": {"service_worker": "sw.js"}}), &[]);
    let mut reg = Registry::new(Some(tmp.path().join("Extensions")));
    assert!(reg.prepare(&bad).err().unwrap().contains("sw.js"));

    let manifest = json!({"manifest_version": 3, "name": "Z", "version": "1", "background": {"service_worker": "sw.js"}}).to_string();
    let zip = package::write_zip(&[("z/manifest.json", manifest.as_bytes()), ("z/sw.js", b"// sw")]);
    let zpath = tmp.path().join("z.zip");
    fs::write(&zpath, zip).unwrap();
    let pending = reg.prepare(&zpath).unwrap();
    let id = reg.commit(pending, &profile).unwrap();
    let ext = reg.get(&id).unwrap();
    assert!(ext.root.starts_with(tmp.path().join("Extensions").join(&id)), "{:?}", ext.root);
    assert!(ext.resolve("sw.js").is_some());
    assert!(ext.resolve("../manifest.json").is_none());
    assert!(ext.resolve("%2e%2e/%2e%2e/etc/passwd").is_none());
    reg.uninstall(&id, &profile);
    assert!(!tmp.path().join("Extensions").join(&id).exists(), "packed files are removed");
}

// ----- shim -------------------------------------------------------------------------------

#[test]
fn shim_generation() {
    assert!(shim::js_string("a</script>\u{2028}").contains("<\\/script>"));
    assert!(shim::js_string("a\u{2028}").contains("\\u2028"));
    assert_eq!(shim::static_imports("importScripts('lib/a.js', \"b.js\");\nimportScripts('../x.js')"), vec!["lib/a.js", "b.js"]);
    let page = shim::background_page(&["sw.js".into()], false, Some("importScripts('lib.js')"));
    assert!(page.contains("src=\"/lib.js\"") && page.contains("src=\"/sw.js\""));
    let tmp = tempfile::tempdir().unwrap();
    write_ext(tmp.path(), json!({"manifest_version": 3, "name": "S", "version": "1",
        "content_scripts": [{"matches": ["<all_urls>"], "js": ["a.js"], "css": ["a.css"], "run_at": "document_end"}]}),
        &[("a.js", "var x = 1;"), ("a.css", "body{color:red}")]);
    let profile = Profile::ephemeral().unwrap();
    let mut reg = Registry::new(None);
    let id = reg.commit(reg.prepare(tmp.path()).unwrap(), &profile).unwrap();
    let boot = shim::content_bootstrap(reg.get(&id).unwrap(), "KEY").unwrap();
    assert!(boot.contains("var x = 1;") && boot.contains("body{color:red}") && boot.contains("\"KEY\""));
    let page = shim::extension_page_script(reg.get(&id).unwrap(), "PAGEKEY");
    assert!(page.contains("PAGEKEY") && page.contains(&id) && page.contains("register-page"));
}

#[test]
fn shim_js_is_syntactically_valid() {
    // Use node if available (CI and dev machines); skip otherwise.
    let Ok(out) = std::process::Command::new("node").arg("--version").output() else { return };
    if !out.status.success() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    for (name, src) in [("shim.js", format!("({})", shim::SHIM_JS)), ("natives.js", format!("({})", shim::NATIVES_JS))] {
        let p = dir.path().join(name);
        fs::write(&p, src).unwrap();
        let status = std::process::Command::new("node").arg("--check").arg(&p).status().unwrap();
        assert!(status.success(), "{name} has a syntax error");
    }
}

#[test]
fn served_csp_expands_self_and_allows_bridge() {
    use crate::manifest::served_csp;
    let id = "abcdefghijklmnopabcdefghijklmnop";
    assert_eq!(
        served_csp("script-src 'self' 'wasm-unsafe-eval'; object-src 'self';", id),
        format!("script-src 'self' chrome-extension://{id} 'wasm-unsafe-eval'; object-src 'self' chrome-extension://{id}")
    );
    assert_eq!(
        served_csp("default-src 'self'", id),
        format!("default-src 'self' chrome-extension://{id}; connect-src 'self' chrome-extension://{id} tern-ext:")
    );
    assert_eq!(served_csp("script-src 'self'; connect-src 'none'", id), format!("script-src 'self' chrome-extension://{id}; connect-src tern-ext:"));
    assert_eq!(served_csp("script-src 'self'; connect-src https://a.example", id), format!("script-src 'self' chrome-extension://{id}; connect-src https://a.example tern-ext:"));
}
