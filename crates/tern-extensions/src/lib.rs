//! Tern's WebExtensions (Manifest V3) core: everything that does not need the engine.
//!
//! * [`manifest`]: parse and validate `manifest.json` (MV3 only), `_locales` messages.
//! * [`pattern`]: match patterns and globs.
//! * [`permissions`]: API/host permissions, consent text, `activeTab`, per-method requirements.
//! * [`package`]: `.zip` reading and CRX3 signature verification.
//! * [`storage`]: `chrome.storage` areas over `tern-store`.
//! * [`dnr`]: `declarativeNetRequest` rules and matching.
//! * [`shim`]: the generated JavaScript (`chrome.*` shim, content-script bootstrap).
//!
//! [`Registry`] holds installed extensions. The browser (`tern-app`) owns one and does the
//! engine side: hidden background WebViews, the `tern-ext://` bridge and the UI.

pub mod dnr;
pub mod id;
pub mod manifest;
pub mod package;
pub mod pattern;
pub mod permissions;
pub mod shim;
pub mod storage;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tern_store::{ExtensionRecord, Profile};
use url::Url;

use crate::manifest::{Manifest, Messages};
use crate::pattern::PatternSet;
use crate::permissions::{ActiveTabGrants, ApiPermission, Granted};

pub const SCHEME: &str = "chrome-extension";
/// The reserved scheme of the JS↔Rust bridge (intercepted in `load_web_resource`).
pub const BRIDGE_SCHEME: &str = "tern-ext";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Unpacked,
    Zip,
    Crx,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Unpacked => "unpacked",
            Source::Zip => "zip",
            Source::Crx => "crx",
        }
    }
    fn parse(s: &str) -> Self {
        match s {
            "zip" => Source::Zip,
            "crx" => Source::Crx,
            _ => Source::Unpacked,
        }
    }
}

pub struct Extension {
    pub id: String,
    pub root: PathBuf,
    pub source: Source,
    pub manifest: Manifest,
    pub messages: Messages,
    pub enabled: bool,
    pub granted: Granted,
    pub rules: dnr::RuleSet,
    /// Problems found while loading (bad rules…), shown in the panel.
    pub errors: Vec<String>,
    pub installed: i64,
}

impl Extension {
    pub fn base_url(&self) -> String {
        format!("{SCHEME}://{}/", self.id)
    }

    pub fn url(&self, path: &str) -> String {
        format!("{SCHEME}://{}/{}", self.id, path.trim_start_matches('/'))
    }

    pub fn name(&self) -> &str {
        &self.manifest.name
    }

    pub fn has_api(&self, p: ApiPermission) -> bool {
        self.granted.has_api(p)
    }

    pub fn granted_hosts(&self) -> PatternSet {
        self.granted.host_patterns()
    }

    /// Absolute path of a file inside the extension, refusing anything that escapes it
    /// (`..`, symlinks pointing outside).
    pub fn resolve(&self, path: &str) -> Option<PathBuf> {
        resolve_inside(&self.root, path)
    }

    pub fn read_text(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.resolve(path)?).ok().map(|s| s.trim_start_matches('\u{feff}').to_owned())
    }

    /// Requested but not (or no longer) granted host patterns.
    pub fn withheld_hosts(&self) -> Vec<String> {
        self.manifest
            .requested_hosts()
            .iter()
            .filter(|p| !self.granted.hosts.iter().any(|h| h == p.as_str()))
            .map(|p| p.as_str().to_owned())
            .collect()
    }

    fn record(&self) -> ExtensionRecord {
        ExtensionRecord {
            id: self.id.clone(),
            path: self.root.to_string_lossy().into_owned(),
            source: self.source.as_str().into(),
            enabled: self.enabled,
            granted: serde_json::to_string(&self.granted).unwrap_or_default(),
            installed: self.installed,
        }
    }
}

pub fn resolve_inside(root: &Path, path: &str) -> Option<PathBuf> {
    let path = path.split(['?', '#']).next().unwrap_or("");
    let path = percent_decode(path)?;
    let rel = path.trim_start_matches('/');
    if rel.is_empty() || manifest::check_path(rel, "path").is_err() {
        return None;
    }
    let root = root.canonicalize().ok()?;
    let full = root.join(rel).canonicalize().ok()?;
    (full.starts_with(&root) && full.is_file()).then_some(full)
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// MIME type for files served from an extension.
pub fn mime_for(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("wasm") => "application/wasm",
        Some("txt") => "text/plain; charset=utf-8",
        Some("mp3") => "audio/mpeg",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        _ => "application/octet-stream",
    }
}

/// An extension prepared for installation, waiting for the user's consent.
pub struct Pending {
    pub id: String,
    pub root: PathBuf,
    pub source: Source,
    pub manifest: Manifest,
    pub messages: Messages,
    /// Lines of the consent prompt.
    pub consent: Vec<String>,
    /// Already installed (this is an update/reload).
    pub replaces: bool,
    /// Packed extensions are unpacked into a staging folder that moves into place on commit.
    staging: Option<PathBuf>,
}

pub struct Registry {
    pub extensions: Vec<Extension>,
    /// Where packed extensions are unpacked (`<profile>/Extensions`). None for private windows.
    dir: Option<PathBuf>,
    pub active_tab: HashMap<String, ActiveTabGrants>,
    pub storage: storage::Storage,
    pub ui_locale: String,
    /// Load failures of installed extensions, by id.
    pub broken: Vec<(String, String)>,
}

impl Registry {
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self {
            extensions: Vec::new(),
            dir,
            active_tab: HashMap::new(),
            storage: storage::Storage::default(),
            ui_locale: ui_locale(),
            broken: Vec::new(),
        }
    }

    /// Load installed extensions from the profile.
    pub fn load(&mut self, profile: &Profile) {
        for rec in profile.extension_records().unwrap_or_default() {
            let root = PathBuf::from(&rec.path);
            match load_dir(&root, &self.ui_locale) {
                Ok((manifest, messages)) => {
                    let granted: Granted = serde_json::from_str(&rec.granted).unwrap_or_default();
                    let mut ext = Extension {
                        id: rec.id,
                        root,
                        source: Source::parse(&rec.source),
                        manifest,
                        messages,
                        enabled: rec.enabled,
                        granted,
                        rules: dnr::RuleSet::default(),
                        errors: Vec::new(),
                        installed: rec.installed,
                    };
                    load_rules(&mut ext, profile);
                    self.extensions.push(ext);
                },
                Err(e) => self.broken.push((rec.id, format!("{}: {e}", rec.path))),
            }
        }
    }

    pub fn get(&self, id: &str) -> Option<&Extension> {
        self.extensions.iter().find(|e| e.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Extension> {
        self.extensions.iter_mut().find(|e| e.id == id)
    }

    pub fn enabled(&self) -> impl Iterator<Item = &Extension> {
        self.extensions.iter().filter(|e| e.enabled)
    }

    /// Step 1 of installing: read and validate, without touching the installed set.
    pub fn prepare(&self, path: &Path) -> Result<Pending, String> {
        let meta = fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if meta.is_dir() {
            let root = path.canonicalize().map_err(|e| e.to_string())?;
            let (manifest, messages) = load_dir(&root, &self.ui_locale)?;
            let id = match manifest.key.as_deref().and_then(id::base64_decode) {
                Some(key) => id::id_from_bytes(&key),
                None => id::id_from_bytes(root.to_string_lossy().as_bytes()),
            };
            return Ok(self.pending(id, root, Source::Unpacked, manifest, messages, None));
        }
        let data = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let (source, id, archive): (Source, Option<String>, &[u8]) = if data.starts_with(b"Cr24") {
            let (info, archive) = package::verify_crx3(&data).map_err(|e| e.to_string())?;
            (Source::Crx, Some(info.id), archive)
        } else {
            (Source::Zip, None, &data[..])
        };
        let entries = package::read_zip(archive).map_err(|e| e.to_string())?;
        let base = self.dir.clone().unwrap_or_else(std::env::temp_dir);
        let staging = base.join(format!("_staging-{}", id::random_token()));
        package::extract(&entries, &staging).map_err(|e| e.to_string())?;
        let root = match package::single_root(&entries) {
            Some(sub) => staging.join(sub),
            None => staging.clone(),
        };
        let loaded = load_dir(&root, &self.ui_locale);
        let (manifest, messages) = match loaded {
            Ok(m) => m,
            Err(e) => {
                let _ = fs::remove_dir_all(&staging);
                return Err(e);
            },
        };
        let id = id.unwrap_or_else(|| match manifest.key.as_deref().and_then(id::base64_decode) {
            Some(key) => id::id_from_bytes(&key),
            None => id::id_from_bytes(path.canonicalize().unwrap_or(path.to_path_buf()).to_string_lossy().as_bytes()),
        });
        Ok(self.pending(id, root, source, manifest, messages, Some(staging)))
    }

    fn pending(&self, id: String, root: PathBuf, source: Source, manifest: Manifest, messages: Messages, staging: Option<PathBuf>) -> Pending {
        let consent = permissions::consent_lines(&manifest.permissions, &manifest.requested_hosts());
        Pending { replaces: self.get(&id).is_some(), id, root, source, manifest, messages, consent, staging }
    }

    /// Abandon a prepared install (the user said no).
    pub fn discard(&self, pending: Pending) {
        if let Some(s) = pending.staging {
            let _ = fs::remove_dir_all(s);
        }
    }

    /// Step 2: the user consented. Grants the requested permissions and saves the record.
    pub fn commit(&mut self, pending: Pending, profile: &Profile) -> Result<String, String> {
        let Pending { id, mut root, source, manifest, messages, staging, .. } = pending;
        if let Some(staging) = staging {
            let Some(dir) = &self.dir else {
                // Private window: keep the staging copy for the session only.
                return self.finish_commit(id, root, source, manifest, messages, profile);
            };
            let target = dir.join(&id);
            let _ = fs::remove_dir_all(&target);
            let sub = root.strip_prefix(&staging).map(Path::to_path_buf).unwrap_or_default();
            fs::rename(&staging, &target).map_err(|e| format!("could not install: {e}"))?;
            root = target.join(sub);
        }
        self.finish_commit(id, root, source, manifest, messages, profile)
    }

    fn finish_commit(&mut self, id: String, root: PathBuf, source: Source, manifest: Manifest, messages: Messages, profile: &Profile) -> Result<String, String> {
        // An update keeps what the user had decided about hosts, and grants new requests.
        let old = self.extensions.iter().position(|e| e.id == id).map(|i| self.extensions.remove(i));
        let mut granted = Granted::default();
        for p in &manifest.permissions {
            granted.grant_api(*p);
        }
        for h in manifest.requested_hosts().iter() {
            granted.grant_host(h);
        }
        if let Some(old) = &old {
            // Optional permissions granted earlier stay granted if still declared.
            for a in &old.granted.apis {
                if manifest.optional_permissions.iter().any(|p| p.name() == a) {
                    granted.apis.insert(a.clone());
                }
            }
            for h in &old.granted.hosts {
                if manifest.optional_host_permissions.iter().any(|p| p.as_str() == h) {
                    granted.hosts.push(h.clone());
                }
            }
        }
        let mut ext = Extension {
            id: id.clone(),
            root,
            source,
            manifest,
            messages,
            enabled: true,
            granted,
            rules: dnr::RuleSet::default(),
            errors: Vec::new(),
            installed: old.as_ref().map(|o| o.installed).unwrap_or_else(tern_store::now),
        };
        load_rules(&mut ext, profile);
        profile.save_extension(&ext.record()).map_err(|e| e.to_string())?;
        self.broken.retain(|(b, _)| *b != id);
        self.extensions.push(ext);
        Ok(id)
    }

    pub fn save(&self, id: &str, profile: &Profile) {
        if let Some(e) = self.get(id) {
            let _ = profile.save_extension(&e.record());
        }
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool, profile: &Profile) {
        if let Some(e) = self.get_mut(id) {
            e.enabled = enabled;
        }
        if !enabled {
            self.storage.drop_session(id);
            self.active_tab.remove(id);
        }
        self.save(id, profile);
    }

    /// Remove an extension, its data and (for packed extensions) its files.
    pub fn uninstall(&mut self, id: &str, profile: &Profile) {
        if let Some(i) = self.extensions.iter().position(|e| e.id == id) {
            let ext = self.extensions.remove(i);
            if ext.source != Source::Unpacked {
                if let Some(dir) = &self.dir {
                    let target = dir.join(&ext.id);
                    if ext.root.starts_with(&target) {
                        let _ = fs::remove_dir_all(target);
                    }
                }
            }
        }
        self.broken.retain(|(b, _)| b != id);
        self.storage.drop_session(id);
        self.active_tab.remove(id);
        let _ = profile.remove_extension(id);
    }

    /// Host access check used for every host-scoped operation.
    pub fn can_access(&self, id: &str, tab: Option<u64>, url: &Url) -> bool {
        let Some(ext) = self.get(id).filter(|e| e.enabled) else { return false };
        let empty = ActiveTabGrants::default();
        let active = self.active_tab.get(id).unwrap_or(&empty);
        permissions::can_access(&ext.granted_hosts(), active, tab, url)
    }

    pub fn grant_active_tab(&mut self, id: &str, tab: u64, url: &Url) {
        if self.get(id).is_some_and(|e| e.has_api(ApiPermission::ActiveTab)) {
            self.active_tab.entry(id.to_owned()).or_default().grant(tab, url);
        }
    }

    pub fn on_tab_navigated(&mut self, tab: u64, url: &Url) {
        for grants in self.active_tab.values_mut() {
            grants.on_navigate(tab, url);
        }
    }

    pub fn on_tab_closed(&mut self, tab: u64) {
        for grants in self.active_tab.values_mut() {
            grants.on_close(tab);
        }
    }

    /// Content-script entries to run in a frame: `(extension id, entry index)`. Requires a
    /// granted host permission for the URL (as Chrome: `activeTab` does not inject declared
    /// content scripts).
    pub fn content_scripts_for(&self, url: &Url, is_top: bool) -> Vec<(String, usize)> {
        let mut out = Vec::new();
        for ext in self.enabled() {
            let hosts = ext.granted_hosts();
            for (i, cs) in ext.manifest.content_scripts.iter().enumerate() {
                if !is_top && !cs.all_frames {
                    continue;
                }
                if cs.applies_to(url) && hosts.matches(url) {
                    out.push((ext.id.clone(), i));
                }
            }
        }
        out
    }

    /// declarativeNetRequest across all enabled extensions.
    pub fn dnr_decide(&self, req: &dnr::RequestInfo) -> dnr::Decision {
        let mut winners = Vec::new();
        for ext in self.enabled() {
            let plain = ext.has_api(ApiPermission::DeclarativeNetRequest);
            let with_host = ext.has_api(ApiPermission::DeclarativeNetRequestWithHostAccess);
            if !plain && !with_host || ext.rules.rule_count() == 0 {
                continue;
            }
            let Some(rule) = ext.rules.evaluate(req) else { continue };
            let tab = req.tab_id.map(|t| t as u64);
            let host_ok = self.can_access(&ext.id, tab, req.url)
                && req.initiator.is_none_or(|i| i.scheme() == SCHEME || self.can_access(&ext.id, tab, i));
            let needs_host = with_host && !plain || matches!(rule.action, dnr::RuleAction::Redirect(_));
            if needs_host && !host_ok {
                continue;
            }
            let target = rule.redirect_target(req.url, &ext.base_url());
            winners.push((ext.id.clone(), rule, target));
        }
        dnr::combine(winners)
    }

    pub fn dnr_save_dynamic(&self, id: &str, profile: &Profile) {
        if let Some(e) = self.get(id) {
            let rules: Vec<Value> = e.rules.dynamic.iter().map(|r| r.source.clone()).collect();
            storage::Storage::internal_set(profile, id, "dnr_dynamic", &Value::Array(rules));
            let enabled: Vec<Value> =
                e.rules.static_sets.iter().filter(|(_, on, _)| *on).map(|(id, _, _)| Value::String(id.clone())).collect();
            storage::Storage::internal_set(profile, id, "dnr_enabled_rulesets", &Value::Array(enabled));
        }
    }
}

/// Read and validate an unpacked extension directory.
pub fn load_dir(root: &Path, ui_locale: &str) -> Result<(Manifest, Messages), String> {
    let text = fs::read_to_string(root.join("manifest.json")).map_err(|e| format!("manifest.json: {e}"))?;
    // The default locale must be known before messages can be loaded.
    let default_locale = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}'))
        .ok()
        .and_then(|v| v.get("default_locale").and_then(Value::as_str).map(str::to_owned));
    let messages = Messages::load(root, default_locale.as_deref(), ui_locale);
    let manifest = Manifest::parse(&text, &messages).map_err(|e| e.to_string())?;
    if manifest.default_locale.is_some() && !root.join("_locales").is_dir() {
        return Err("default_locale is set but there is no _locales folder".into());
    }
    // Every referenced file must exist inside the package.
    let mut files: Vec<&str> = Vec::new();
    for cs in &manifest.content_scripts {
        files.extend(cs.js.iter().map(String::as_str));
        files.extend(cs.css.iter().map(String::as_str));
    }
    match &manifest.background {
        Some(manifest::Background::ServiceWorker { script, .. }) => files.push(script),
        Some(manifest::Background::Scripts(s)) => files.extend(s.iter().map(String::as_str)),
        None => {},
    }
    if let Some(p) = manifest.action.as_ref().and_then(|a| a.default_popup.as_deref()) {
        files.push(p);
    }
    for r in &manifest.rule_resources {
        files.push(&r.path);
    }
    for f in files {
        if resolve_inside(root, f).is_none() {
            return Err(format!("'{f}' is referenced by the manifest but missing from the extension"));
        }
    }
    Ok((manifest, messages))
}

fn load_rules(ext: &mut Extension, profile: &Profile) {
    let stored_enabled: Option<Vec<String>> = storage::Storage::internal_get(profile, &ext.id, "dnr_enabled_rulesets")
        .and_then(|v| serde_json::from_value(v).ok());
    let mut total = 0;
    for rr in &ext.manifest.rule_resources {
        let text = ext.read_text(&rr.path).unwrap_or_default();
        let (rules, errors) = dnr::parse_ruleset(&text);
        for e in errors.into_iter().take(20) {
            ext.errors.push(format!("{}: {e}", rr.path));
        }
        total += rules.len();
        let on = stored_enabled.as_ref().map_or(rr.enabled, |s| s.contains(&rr.id));
        ext.rules.static_sets.push((rr.id.clone(), on, rules));
    }
    if total > dnr::MAX_STATIC_RULES {
        ext.errors.push(format!("{total} static rules exceed the limit of {}; rules disabled", dnr::MAX_STATIC_RULES));
        ext.rules.static_sets.clear();
    }
    if let Some(Value::Array(dynamic)) = storage::Storage::internal_get(profile, &ext.id, "dnr_dynamic") {
        let mut list = Vec::new();
        if let Err(e) = dnr::RuleSet::update(&mut list, &[], &dynamic, dnr::MAX_DYNAMIC_RULES) {
            ext.errors.push(format!("stored dynamic rules: {e}"));
        }
        ext.rules.dynamic = list;
    }
}

fn ui_locale() -> String {
    std::env::var("LANG")
        .ok()
        .and_then(|l| l.split('.').next().map(str::to_owned))
        .filter(|l| !l.is_empty() && l != "C" && l != "POSIX")
        .map(|l| l.replace('_', "-"))
        .unwrap_or_else(|| "en-US".into())
}
