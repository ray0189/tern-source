//! Manifest V3 parsing and validation.
//!
//! Errors reject the extension (as Chrome does: wrong `manifest_version`, bad `version`,
//! invalid match patterns, a CSP that allows remote code, paths escaping the package).
//! Anything Tern does not implement becomes a *warning* that the Extensions panel shows, so
//! the user knows which parts of an extension will not work.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path};

use serde_json::{Map, Value};

use crate::pattern::{Glob, MatchPattern, PatternSet};
use crate::permissions::{self, ApiPermission};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestError(pub String);

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ManifestError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RunAt {
    DocumentStart,
    DocumentEnd,
    DocumentIdle,
}

impl RunAt {
    pub fn as_str(self) -> &'static str {
        match self {
            RunAt::DocumentStart => "document_start",
            RunAt::DocumentEnd => "document_end",
            RunAt::DocumentIdle => "document_idle",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ContentScript {
    pub matches: PatternSet,
    pub exclude_matches: PatternSet,
    pub include_globs: Vec<Glob>,
    pub exclude_globs: Vec<Glob>,
    pub js: Vec<String>,
    pub css: Vec<String>,
    pub run_at: RunAt,
    pub all_frames: bool,
    pub match_about_blank: bool,
}

impl ContentScript {
    /// Does this entry apply to `url` (ignoring frame and permission checks)?
    pub fn applies_to(&self, url: &url::Url) -> bool {
        if !self.matches.matches(url) || self.exclude_matches.matches(url) {
            return false;
        }
        let s = url.as_str();
        if !self.include_globs.is_empty() && !self.include_globs.iter().any(|g| g.matches(s)) {
            return false;
        }
        !self.exclude_globs.iter().any(|g| g.matches(s))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Action {
    pub default_popup: Option<String>,
    pub default_title: Option<String>,
    /// Icon paths by size.
    pub default_icon: BTreeMap<u32, String>,
}

#[derive(Clone, Debug)]
pub enum Background {
    /// `background.service_worker` (Chrome). `module` when `type: "module"`.
    ServiceWorker { script: String, module: bool },
    /// `background.scripts` (the Firefox MV3 form): classic scripts loaded in order.
    Scripts(Vec<String>),
}

#[derive(Clone, Debug)]
pub struct WebAccessible {
    pub resources: Vec<Glob>,
    pub matches: PatternSet,
    pub extension_ids: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct RuleResource {
    pub id: String,
    pub enabled: bool,
    pub path: String,
}

#[derive(Clone, Debug)]
pub struct Manifest {
    pub name: String,
    pub short_name: Option<String>,
    pub version: String,
    pub version_name: Option<String>,
    pub description: String,
    pub default_locale: Option<String>,
    pub icons: BTreeMap<u32, String>,
    pub action: Option<Action>,
    pub background: Option<Background>,
    pub content_scripts: Vec<ContentScript>,
    pub permissions: Vec<ApiPermission>,
    pub optional_permissions: Vec<ApiPermission>,
    pub host_permissions: PatternSet,
    pub optional_host_permissions: PatternSet,
    /// Effective CSP for extension pages (manifest value or the MV3 default).
    pub csp_extension_pages: String,
    pub web_accessible_resources: Vec<WebAccessible>,
    pub rule_resources: Vec<RuleResource>,
    pub options_page: Option<String>,
    pub key: Option<String>,
    pub homepage_url: Option<String>,
    pub warnings: Vec<String>,
    /// The manifest as written (with `__MSG_*__` resolved), for `runtime.getManifest()`.
    pub raw: Value,
}

/// Chrome's MV3 default.
pub const DEFAULT_CSP: &str = "script-src 'self' 'wasm-unsafe-eval'; object-src 'self';";

const KNOWN_KEYS: &[&str] = &[
    "manifest_version", "name", "short_name", "version", "version_name", "description", "default_locale", "icons",
    "action", "background", "content_scripts", "permissions", "optional_permissions", "host_permissions",
    "optional_host_permissions", "content_security_policy", "web_accessible_resources", "declarative_net_request",
    "options_page", "options_ui", "key", "homepage_url", "author", "minimum_chrome_version",
    "browser_specific_settings", "update_url", "offline_enabled", "$schema",
];

/// Keys Tern recognises but does not implement.
const UNSUPPORTED_KEYS: &[(&str, &str)] = &[
    ("commands", "keyboard shortcuts (commands) are not supported"),
    ("side_panel", "the side panel is not supported"),
    ("devtools_page", "devtools pages are not supported"),
    ("chrome_url_overrides", "new tab/history page overrides are not supported"),
    ("omnibox", "omnibox keywords are not supported"),
    ("externally_connectable", "messaging from web pages is not supported"),
    ("sandbox", "sandboxed pages are not supported"),
    ("storage", "managed storage schemas are not supported"),
    ("oauth2", "identity/OAuth is not supported"),
    ("file_browser_handlers", "file handlers are not supported"),
    ("tts_engine", "text-to-speech engines are not supported"),
    ("input_components", "input methods are not supported"),
    ("incognito", "the incognito setting is ignored; extensions do not run in private windows"),
];

impl Manifest {
    /// Parse `manifest.json` text. `messages` resolves `__MSG_name__` placeholders.
    pub fn parse(text: &str, messages: &Messages) -> Result<Self, ManifestError> {
        let text = text.trim_start_matches('\u{feff}');
        let mut raw: Value = serde_json::from_str(text)
            .or_else(|_| serde_json::from_str(&strip_json_comments(text)))
            .map_err(|e| ManifestError(format!("manifest.json is not valid JSON: {e}")))?;
        messages.resolve_value(&mut raw);
        let obj = raw.as_object().ok_or_else(|| ManifestError("manifest.json must be an object".into()))?;
        let mut warnings = Vec::new();

        match obj.get("manifest_version").and_then(Value::as_u64) {
            Some(3) => {},
            Some(2) => {
                return Err(ManifestError(
                    "Manifest V2 extensions are not supported; Tern runs Manifest V3 only".into(),
                ));
            },
            Some(v) => return Err(ManifestError(format!("unsupported manifest_version {v}"))),
            None => return Err(ManifestError("manifest_version is missing".into())),
        }
        let name = req_string(obj, "name")?;
        if name.trim().is_empty() || name.chars().count() > 75 {
            return Err(ManifestError("name must be 1–75 characters".into()));
        }
        let version = req_string(obj, "version")?;
        validate_version(&version)?;

        for (key, why) in UNSUPPORTED_KEYS {
            if obj.contains_key(*key) {
                warnings.push(format!("{key}: {why}"));
            }
        }
        for key in obj.keys() {
            if !KNOWN_KEYS.contains(&key.as_str()) && !UNSUPPORTED_KEYS.iter().any(|(k, _)| k == key) {
                warnings.push(format!("unknown manifest key '{key}' ignored"));
            }
        }

        let icons = icon_map(obj.get("icons"), "icons")?;
        let action = match obj.get("action") {
            None => None,
            Some(Value::Object(a)) => {
                let default_icon = match a.get("default_icon") {
                    Some(Value::String(s)) => {
                        check_path(s, "action.default_icon")?;
                        BTreeMap::from([(16, s.clone())])
                    },
                    other => icon_map(other, "action.default_icon")?,
                };
                let default_popup = opt_string(a, "default_popup")?.filter(|s| !s.is_empty());
                if let Some(p) = &default_popup {
                    check_path(p, "action.default_popup")?;
                }
                Some(Action { default_popup, default_title: opt_string(a, "default_title")?, default_icon })
            },
            Some(_) => return Err(ManifestError("action must be an object".into())),
        };
        if obj.contains_key("browser_action") || obj.contains_key("page_action") {
            warnings.push("browser_action/page_action are Manifest V2 keys; use action".into());
        }

        let background = match obj.get("background") {
            None => None,
            Some(Value::Object(b)) => {
                if let Some(sw) = opt_string(b, "service_worker")? {
                    check_path(&sw, "background.service_worker")?;
                    let module = b.get("type").and_then(Value::as_str) == Some("module");
                    Some(Background::ServiceWorker { script: sw, module })
                } else if let Some(scripts) = b.get("scripts") {
                    let scripts = string_list(Some(scripts), "background.scripts")?;
                    for s in &scripts {
                        check_path(s, "background.scripts")?;
                    }
                    Some(Background::Scripts(scripts))
                } else if b.contains_key("page") {
                    return Err(ManifestError("background.page is not allowed in Manifest V3; use service_worker".into()));
                } else {
                    return Err(ManifestError("background needs service_worker".into()));
                }
            },
            Some(_) => return Err(ManifestError("background must be an object".into())),
        };

        let mut content_scripts = Vec::new();
        if let Some(list) = obj.get("content_scripts") {
            let list = list.as_array().ok_or_else(|| ManifestError("content_scripts must be a list".into()))?;
            for (i, cs) in list.iter().enumerate() {
                let cs = cs.as_object().ok_or_else(|| ManifestError(format!("content_scripts[{i}] must be an object")))?;
                let field = |k: &str| format!("content_scripts[{i}].{k}");
                let matches = string_list(cs.get("matches"), &field("matches"))?;
                if matches.is_empty() {
                    return Err(ManifestError(format!("{} is required", field("matches"))));
                }
                let js = string_list(cs.get("js"), &field("js"))?;
                let css = string_list(cs.get("css"), &field("css"))?;
                for p in js.iter().chain(&css) {
                    check_path(p, &field("js/css"))?;
                }
                if js.is_empty() && css.is_empty() {
                    return Err(ManifestError(format!("content_scripts[{i}] needs js or css")));
                }
                let run_at = match cs.get("run_at").and_then(Value::as_str).unwrap_or("document_idle") {
                    "document_start" => RunAt::DocumentStart,
                    "document_end" => RunAt::DocumentEnd,
                    "document_idle" => RunAt::DocumentIdle,
                    other => return Err(ManifestError(format!("{}: unknown value '{other}'", field("run_at")))),
                };
                if cs.get("world").and_then(Value::as_str) == Some("MAIN") {
                    warnings.push(format!("{}: MAIN world requested; Tern runs every content script in the page's world", field("world")));
                }
                if cs.contains_key("match_origin_as_fallback") {
                    warnings.push(format!("{}: not supported", field("match_origin_as_fallback")));
                }
                content_scripts.push(ContentScript {
                    matches: parse_patterns(&matches, &field("matches"))?,
                    exclude_matches: parse_patterns(&string_list(cs.get("exclude_matches"), &field("exclude_matches"))?, &field("exclude_matches"))?,
                    include_globs: string_list(cs.get("include_globs"), &field("include_globs"))?.iter().map(|g| Glob::with_question(g)).collect(),
                    exclude_globs: string_list(cs.get("exclude_globs"), &field("exclude_globs"))?.iter().map(|g| Glob::with_question(g)).collect(),
                    js,
                    css,
                    run_at,
                    all_frames: cs.get("all_frames").and_then(Value::as_bool).unwrap_or(false),
                    match_about_blank: cs.get("match_about_blank").and_then(Value::as_bool).unwrap_or(false),
                });
            }
        }

        let (permissions, mut host_from_perms) = split_permissions(obj.get("permissions"), "permissions", &mut warnings)?;
        let (optional_permissions, mut optional_hosts_from_perms) =
            split_permissions(obj.get("optional_permissions"), "optional_permissions", &mut warnings)?;
        if !host_from_perms.is_empty() {
            warnings.push("host patterns belong in host_permissions in Manifest V3; treated as host permissions".into());
        }
        let mut host_permissions = string_list(obj.get("host_permissions"), "host_permissions")?;
        host_permissions.append(&mut host_from_perms);
        let mut optional_hosts = string_list(obj.get("optional_host_permissions"), "optional_host_permissions")?;
        optional_hosts.append(&mut optional_hosts_from_perms);

        let csp_extension_pages = match obj.get("content_security_policy") {
            None => DEFAULT_CSP.to_owned(),
            Some(Value::Object(c)) => {
                if let Some(sandbox) = c.get("sandbox") {
                    if sandbox.is_string() {
                        warnings.push("content_security_policy.sandbox: sandboxed pages are not supported".into());
                    }
                }
                match opt_string(c, "extension_pages")? {
                    Some(csp) => {
                        validate_extension_csp(&csp)?;
                        csp
                    },
                    None => DEFAULT_CSP.to_owned(),
                }
            },
            Some(Value::String(_)) => {
                return Err(ManifestError("content_security_policy must be an object in Manifest V3".into()));
            },
            Some(_) => return Err(ManifestError("content_security_policy must be an object".into())),
        };

        let mut web_accessible_resources = Vec::new();
        if let Some(list) = obj.get("web_accessible_resources") {
            let list = list.as_array().ok_or_else(|| ManifestError("web_accessible_resources must be a list".into()))?;
            for (i, war) in list.iter().enumerate() {
                let Some(war) = war.as_object() else {
                    return Err(ManifestError(format!(
                        "web_accessible_resources[{i}] must be an object (the Manifest V2 string form is not allowed)"
                    )));
                };
                let field = |k: &str| format!("web_accessible_resources[{i}].{k}");
                let resources = string_list(war.get("resources"), &field("resources"))?;
                let matches = string_list(war.get("matches"), &field("matches"))?;
                let extension_ids = string_list(war.get("extension_ids"), &field("extension_ids"))?;
                if matches.is_empty() && extension_ids.is_empty() {
                    return Err(ManifestError(format!("{} needs matches or extension_ids", field(""))));
                }
                if war.get("use_dynamic_url").and_then(Value::as_bool) == Some(true) {
                    warnings.push(format!("{}: dynamic URLs are not supported", field("use_dynamic_url")));
                }
                web_accessible_resources.push(WebAccessible {
                    resources: resources.iter().map(|r| Glob::new(r.trim_start_matches('/'))).collect(),
                    matches: parse_patterns(&matches, &field("matches"))?,
                    extension_ids,
                });
            }
        }

        let mut rule_resources = Vec::new();
        if let Some(dnr) = obj.get("declarative_net_request") {
            let list = dnr.get("rule_resources").and_then(Value::as_array).cloned().unwrap_or_default();
            for (i, r) in list.iter().enumerate() {
                let r = r.as_object().ok_or_else(|| ManifestError(format!("rule_resources[{i}] must be an object")))?;
                let id = req_string(r, "id")?;
                if id.starts_with('_') {
                    return Err(ManifestError(format!("rule_resources[{i}].id must not start with '_'")));
                }
                let path = req_string(r, "path")?;
                check_path(&path, "declarative_net_request.rule_resources.path")?;
                rule_resources.push(RuleResource { id, enabled: r.get("enabled").and_then(Value::as_bool).unwrap_or(false), path });
            }
        }

        let mut options_page = opt_string(obj, "options_page")?;
        if let Some(Value::Object(ui)) = obj.get("options_ui") {
            options_page = opt_string(ui, "page")?.or(options_page);
        }
        if let Some(p) = &options_page {
            check_path(p, "options_page")?;
        }

        let key = opt_string(obj, "key")?;
        Ok(Self {
            name,
            short_name: opt_string(obj, "short_name")?,
            version,
            version_name: opt_string(obj, "version_name")?,
            description: opt_string(obj, "description")?.unwrap_or_default(),
            default_locale: opt_string(obj, "default_locale")?,
            icons,
            action,
            background,
            content_scripts,
            permissions,
            optional_permissions,
            host_permissions: parse_patterns(&host_permissions, "host_permissions")?,
            optional_host_permissions: parse_patterns(&optional_hosts, "optional_host_permissions")?,
            csp_extension_pages,
            web_accessible_resources,
            rule_resources,
            options_page,
            key,
            homepage_url: opt_string(obj, "homepage_url")?,
            warnings,
            raw,
        })
    }

    /// Hosts the extension may touch: `host_permissions` plus every content script `matches`
    /// (Chrome treats both as requested host access).
    pub fn requested_hosts(&self) -> PatternSet {
        let mut all = self.host_permissions.0.clone();
        for cs in &self.content_scripts {
            for p in cs.matches.iter() {
                if !all.contains(p) {
                    all.push(p.clone());
                }
            }
        }
        PatternSet(all)
    }

    pub fn has_permission(&self, p: ApiPermission) -> bool {
        self.permissions.contains(&p)
    }

    /// Best icon path for a size (the smallest one at least that big, else the largest).
    pub fn icon_for(&self, size: u32) -> Option<&str> {
        let icons = self.action.as_ref().map(|a| &a.default_icon).filter(|m| !m.is_empty()).unwrap_or(&self.icons);
        icons.range(size..).next().or_else(|| icons.iter().next_back()).map(|(_, p)| p.as_str())
    }
}

fn split_permissions(
    value: Option<&Value>,
    field: &str,
    warnings: &mut Vec<String>,
) -> Result<(Vec<ApiPermission>, Vec<String>), ManifestError> {
    let mut apis = Vec::new();
    let mut hosts = Vec::new();
    for p in string_list(value, field)? {
        if p.contains("://") || p == "<all_urls>" {
            hosts.push(p);
            continue;
        }
        match permissions::parse_api(&p) {
            Some(api) => {
                if !api.is_supported() {
                    warnings.push(format!("permission '{p}': {}", api.unsupported_reason()));
                }
                if !apis.contains(&api) {
                    apis.push(api);
                }
            },
            None => warnings.push(format!("unknown permission '{p}' ignored")),
        }
    }
    Ok((apis, hosts))
}

fn parse_patterns(list: &[String], field: &str) -> Result<PatternSet, ManifestError> {
    PatternSet::parse(list.iter().map(String::as_str)).map_err(|e| ManifestError(format!("{field}: {e}")))
}

fn req_string(obj: &Map<String, Value>, key: &str) -> Result<String, ManifestError> {
    opt_string(obj, key)?.ok_or_else(|| ManifestError(format!("{key} is required")))
}

fn opt_string(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, ManifestError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(ManifestError(format!("{key} must be a string"))),
    }
}

fn string_list(value: Option<&Value>, field: &str) -> Result<Vec<String>, ManifestError> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().map(str::to_owned).ok_or_else(|| ManifestError(format!("{field} must contain strings"))))
            .collect(),
        Some(_) => Err(ManifestError(format!("{field} must be a list"))),
    }
}

fn icon_map(value: Option<&Value>, field: &str) -> Result<BTreeMap<u32, String>, ManifestError> {
    let mut out = BTreeMap::new();
    match value {
        None | Some(Value::Null) => {},
        Some(Value::Object(m)) => {
            for (size, path) in m {
                let size: u32 = size.parse().map_err(|_| ManifestError(format!("{field}: '{size}' is not a size")))?;
                let path = path.as_str().ok_or_else(|| ManifestError(format!("{field} values must be paths")))?;
                check_path(path, field)?;
                out.insert(size, path.to_owned());
            }
        },
        Some(_) => return Err(ManifestError(format!("{field} must be an object"))),
    }
    Ok(out)
}

/// 1–4 dot-separated integers 0–65535 without leading zeros.
pub fn validate_version(v: &str) -> Result<(), ManifestError> {
    let parts: Vec<&str> = v.split('.').collect();
    let ok = (1..=4).contains(&parts.len())
        && parts.iter().all(|p| {
            !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()) && (p.len() == 1 || !p.starts_with('0'))
                && p.parse::<u32>().is_ok_and(|n| n <= 65535)
        });
    if ok { Ok(()) } else { Err(ManifestError(format!("version '{v}' must be 1–4 dot-separated integers (0–65535)"))) }
}

/// Paths in a manifest are relative to the extension root and must stay inside it.
pub fn check_path(p: &str, field: &str) -> Result<(), ManifestError> {
    let p = p.trim_start_matches('/');
    let bad = p.is_empty()
        || p.contains('\\')
        || p.contains("://")
        || Path::new(p).components().any(|c| !matches!(c, Component::Normal(_) | Component::CurDir));
    if bad { Err(ManifestError(format!("{field}: '{p}' is not a path inside the extension"))) } else { Ok(()) }
}

/// MV3 forbids remote code: `script-src`, `object-src` and `worker-src` (and `default-src`
/// when they are absent) may only list 'self', 'none', 'wasm-unsafe-eval' and localhost.
pub fn validate_extension_csp(csp: &str) -> Result<(), ManifestError> {
    let mut seen_script = false;
    for directive in csp.split(';') {
        let mut parts = directive.split_whitespace();
        let Some(name) = parts.next() else { continue };
        let name = name.to_ascii_lowercase();
        if !matches!(name.as_str(), "script-src" | "object-src" | "worker-src" | "default-src" | "script-src-elem") {
            continue;
        }
        seen_script |= name == "script-src" || name == "default-src";
        for source in parts {
            let s = source.to_ascii_lowercase();
            let allowed = matches!(s.as_str(), "'self'" | "'none'" | "'wasm-unsafe-eval'")
                || s.starts_with("http://localhost")
                || s.starts_with("http://127.0.0.1");
            if !allowed {
                return Err(ManifestError(format!(
                    "content_security_policy.extension_pages: '{source}' in {name} is not allowed (Manifest V3 forbids remote and eval'd code)"
                )));
            }
        }
    }
    if !seen_script {
        return Err(ManifestError("content_security_policy.extension_pages must restrict script-src".into()));
    }
    Ok(())
}

/// The policy Tern actually serves with an extension's pages.
///
/// Servo gives `chrome-extension://` documents an opaque origin (non-special scheme), so
/// `'self'` would match nothing and the extension's own scripts would be blocked. Each
/// `'self'` is therefore followed by the extension's explicit source
/// `chrome-extension://<id>`, which grants exactly what Chrome's `'self'` grants there. If
/// the policy restricts `connect-src` (directly or through `default-src`), the reserved
/// `tern-ext:` bridge scheme is added to it so the `chrome.*` API keeps working; that scheme
/// is answered only by the browser and reaches no network.
pub fn served_csp(csp: &str, id: &str) -> String {
    let own = format!("chrome-extension://{id}");
    let mut directives: Vec<String> = Vec::new();
    let mut default_src: Option<Vec<String>> = None;
    let mut has_connect = false;
    for directive in csp.split(';') {
        let mut parts: Vec<String> = Vec::new();
        for (i, token) in directive.split_whitespace().enumerate() {
            parts.push(token.to_owned());
            if i > 0 && token.eq_ignore_ascii_case("'self'") {
                parts.push(own.clone());
            }
        }
        let Some(name) = parts.first().map(|n| n.to_ascii_lowercase()) else { continue };
        if name == "connect-src" {
            has_connect = true;
            if !parts.iter().skip(1).any(|t| t.eq_ignore_ascii_case("'none'")) {
                parts.push("tern-ext:".into());
            } else {
                parts = vec!["connect-src".into(), "tern-ext:".into()];
            }
        }
        if name == "default-src" {
            default_src = Some(parts[1..].to_vec());
        }
        directives.push(parts.join(" "));
    }
    if let (false, Some(def)) = (has_connect, default_src) {
        let mut c: Vec<String> = def.into_iter().filter(|t| !t.eq_ignore_ascii_case("'none'")).collect();
        c.push("tern-ext:".into());
        directives.push(format!("connect-src {}", c.join(" ")));
    }
    directives.join("; ")
}

/// Remove `//` and `/* */` comments outside strings (Chrome tolerates them in manifests).
fn strip_json_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            },
            ('/', Some('/')) => {
                while chars.next().is_some_and(|c| c != '\n') {}
                out.push('\n');
            },
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            },
            _ => out.push(c),
        }
    }
    out
}

// ----- i18n ---------------------------------------------------------------------------------

/// `_locales/<locale>/messages.json` for the chosen locale, with the default locale as fallback.
#[derive(Clone, Debug, Default)]
pub struct Messages {
    pub locale: String,
    map: BTreeMap<String, String>,
}

impl Messages {
    /// Load messages for `ui_locale` (e.g. "en-US") falling back to `default_locale`.
    pub fn load(root: &Path, default_locale: Option<&str>, ui_locale: &str) -> Self {
        let mut candidates = vec![ui_locale.replace('-', "_")];
        if let Some((lang, _)) = ui_locale.split_once(['-', '_']) {
            candidates.push(lang.to_owned());
        }
        if let Some(d) = default_locale {
            candidates.push(d.to_owned());
        }
        candidates.push("en".into());
        let mut messages = Self::default();
        // Fill from the least specific to the most specific so specific entries win.
        for locale in candidates.iter().rev() {
            let path = root.join("_locales").join(locale).join("messages.json");
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
                    for (k, v) in obj {
                        if let Some(m) = v.get("message").and_then(Value::as_str) {
                            messages.map.insert(k.to_ascii_lowercase(), m.to_owned());
                        }
                    }
                    messages.locale = locale.clone();
                }
            }
        }
        messages
    }

    pub fn from_pairs(pairs: &[(&str, &str)]) -> Self {
        Self { locale: "en".into(), map: pairs.iter().map(|(k, v)| (k.to_ascii_lowercase(), v.to_string())).collect() }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.map.get(&key.to_ascii_lowercase()).map(String::as_str)
    }

    pub fn all(&self) -> &BTreeMap<String, String> {
        &self.map
    }

    /// Replace `__MSG_key__` in one string.
    pub fn resolve(&self, s: &str) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(start) = rest.find("__MSG_") {
            let after = &rest[start + 6..];
            let Some(end) = after.find("__") else { break };
            out.push_str(&rest[..start]);
            out.push_str(self.get(&after[..end]).unwrap_or(""));
            rest = &after[end + 2..];
        }
        out.push_str(rest);
        out
    }

    fn resolve_value(&self, v: &mut Value) {
        match v {
            Value::String(s) if s.contains("__MSG_") => *s = self.resolve(s),
            Value::Array(a) => a.iter_mut().for_each(|v| self.resolve_value(v)),
            Value::Object(o) => o.values_mut().for_each(|v| self.resolve_value(v)),
            _ => {},
        }
    }
}

/// Is `path` (relative, from a URL) web-accessible to a page at `page_url`?
pub fn is_web_accessible(m: &Manifest, path: &str, page_url: Option<&url::Url>, from_extension: Option<&str>) -> bool {
    let path = path.trim_start_matches('/');
    m.web_accessible_resources.iter().any(|war| {
        war.resources.iter().any(|g| g.matches(path))
            && (page_url.is_some_and(|u| war.matches.matches(u))
                || from_extension.is_some_and(|id| war.extension_ids.iter().any(|e| e == "*" || e == id)))
    })
}

pub fn first_pattern(set: &PatternSet) -> Option<&MatchPattern> {
    set.0.first()
}
