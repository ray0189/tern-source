//! Tern Shield — native ad, tracker and annoyance blocking.
//!
//! This crate wraps Brave's open-source [`adblock`] engine (MPL-2.0) and adds the parts a
//! browser needs around it: protection levels, per-site overrides, user-written filters,
//! a list catalogue with on-disk caching, an engine cache for fast startup, and blocking
//! statistics for the privacy dashboard.
//!
//! The crate is deliberately free of any Servo or UI dependency so it can be unit-tested
//! and benchmarked on its own.

mod catalog;
mod config;
mod stats;

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::Instant;

use adblock::Engine;
use adblock::lists::{FilterSet, ParseOptions};
use adblock::request::Request;

pub use catalog::{CATALOG, ListSource};
pub use config::{Protection, ShieldConfig, SiteMode};
pub use stats::{BlockEvent, ShieldStats, SiteStats};

/// The seed list compiled into the binary so blocking works offline on first launch.
pub const BUILTIN_LIST: &str = include_str!("builtin.txt");

/// What kind of resource a request is for. Mirrors the request types adblock filters use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ResourceType {
    Document,
    Subdocument,
    Script,
    Stylesheet,
    Image,
    Font,
    Media,
    Xhr,
    WebSocket,
    Ping,
    Other,
}

impl ResourceType {
    /// The request-type string understood by adblock-rust.
    pub fn as_filter_str(self) -> &'static str {
        match self {
            ResourceType::Document => "document",
            ResourceType::Subdocument => "sub_frame",
            ResourceType::Script => "script",
            ResourceType::Stylesheet => "stylesheet",
            ResourceType::Image => "image",
            ResourceType::Font => "font",
            ResourceType::Media => "media",
            ResourceType::Xhr => "xmlhttprequest",
            ResourceType::WebSocket => "websocket",
            ResourceType::Ping => "ping",
            ResourceType::Other => "other",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ResourceType::Document => "Documents",
            ResourceType::Subdocument => "Frames",
            ResourceType::Script => "Scripts",
            ResourceType::Stylesheet => "Styles",
            ResourceType::Image => "Images",
            ResourceType::Font => "Fonts",
            ResourceType::Media => "Media",
            ResourceType::Xhr => "Requests",
            ResourceType::WebSocket => "Sockets",
            ResourceType::Ping => "Pings",
            ResourceType::Other => "Other",
        }
    }
}

/// The outcome of checking a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Block { rule: Option<String> },
}

impl Verdict {
    pub fn is_block(&self) -> bool {
        matches!(self, Verdict::Block { .. })
    }
}

/// Where Shield keeps its files.
#[derive(Clone, Debug)]
pub struct ShieldPaths {
    pub root: PathBuf,
}

impl ShieldPaths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
    fn config(&self) -> PathBuf {
        self.root.join("shield.json")
    }
    fn stats(&self) -> PathBuf {
        self.root.join("shield-stats.json")
    }
    fn lists_dir(&self) -> PathBuf {
        self.root.join("lists")
    }
    pub fn list_file(&self, id: &str) -> PathBuf {
        self.lists_dir().join(format!("{id}.txt"))
    }
    fn engine_cache(&self) -> PathBuf {
        self.root.join("engine.dat")
    }
    fn engine_key(&self) -> PathBuf {
        self.root.join("engine.key")
    }
}

/// How the current engine was obtained; surfaced in the dashboard and useful for profiling.
#[derive(Clone, Debug, Default)]
pub struct EngineInfo {
    pub from_cache: bool,
    pub build_ms: u128,
    pub rule_lines: usize,
    pub lists: Vec<String>,
}

pub struct Shield {
    paths: Option<ShieldPaths>,
    engine: Engine,
    config: ShieldConfig,
    stats: ShieldStats,
    info: EngineInfo,
    auto_rebuild: bool,
    rebuild_pending: bool,
}

impl Shield {
    /// When disabled, settings changes only mark the engine stale; the owner polls
    /// [`Shield::take_rebuild_request`] and compiles on a worker thread.
    pub fn set_auto_rebuild(&mut self, on: bool) {
        self.auto_rebuild = on;
    }

    pub fn take_rebuild_request(&mut self) -> bool {
        std::mem::take(&mut self.rebuild_pending)
    }

    fn request_rebuild(&mut self) {
        if self.auto_rebuild {
            self.rebuild_engine();
        } else {
            self.rebuild_pending = true;
        }
    }

    /// A Shield with only the built-in list and nothing persisted. Used in tests and as a
    /// fallback when the profile directory is unusable.
    pub fn in_memory(config: ShieldConfig) -> Self {
        let mut shield = Shield {
            paths: None,
            engine: Engine::default(),
            config,
            stats: ShieldStats::default(),
            info: EngineInfo::default(),
            auto_rebuild: true,
            rebuild_pending: false,
        };
        shield.rebuild_engine();
        shield
    }

    /// Load (or create) Shield state from `paths`, reusing the serialized engine if the
    /// inputs have not changed since it was written.
    pub fn open(paths: ShieldPaths) -> Self {
        let _ = fs::create_dir_all(paths.lists_dir());
        let config = read_json(&paths.config()).unwrap_or_default();
        let stats: ShieldStats = read_json(&paths.stats()).unwrap_or_default();
        let mut shield = Shield {
            paths: Some(paths),
            engine: Engine::default(),
            config,
            stats,
            info: EngineInfo::default(),
            auto_rebuild: true,
            rebuild_pending: false,
        };
        shield.stats.start_session();
        if !shield.try_load_cached_engine() {
            shield.rebuild_engine();
        }
        shield
    }

    pub fn config(&self) -> &ShieldConfig {
        &self.config
    }
    pub fn stats(&self) -> &ShieldStats {
        &self.stats
    }
    pub fn engine_info(&self) -> &EngineInfo {
        &self.info
    }
    pub fn paths(&self) -> Option<&ShieldPaths> {
        self.paths.as_ref()
    }

    // ----- Decisions -----------------------------------------------------------------------

    /// Decide whether a request should load. `page_url` is the top-level document the
    /// request belongs to; it determines first/third party and which site settings apply.
    pub fn check(&mut self, url: &str, page_url: &str, kind: ResourceType) -> Verdict {
        let site = site_key(page_url);
        let mode = self.config.mode_for(&site);
        let verdict = self.evaluate(url, page_url, kind, mode);
        self.stats.record(&site, url, kind, &verdict);
        verdict
    }

    /// Record a block decided outside Shield's filter lists (an extension's
    /// declarativeNetRequest rule), so it counts in the same statistics and per-site totals.
    pub fn record_external_block(&mut self, url: &str, page_url: &str, kind: ResourceType, rule: String) {
        let site = site_key(page_url);
        self.stats.record(&site, url, kind, &Verdict::Block { rule: Some(rule) });
    }

    /// Like [`Shield::check`] but without touching statistics.
    pub fn evaluate(&self, url: &str, page_url: &str, kind: ResourceType, mode: SiteMode) -> Verdict {
        if self.config.protection == Protection::Off || mode == SiteMode::Allow {
            return Verdict::Allow;
        }
        // Never block the top-level navigation itself: the user asked for that page.
        if kind == ResourceType::Document {
            return Verdict::Allow;
        }
        if !(url.starts_with("http://") || url.starts_with("https://") || url.starts_with("ws")) {
            return Verdict::Allow;
        }
        let source = if page_url.is_empty() { url } else { page_url };
        let Ok(request) = Request::new(url, source, kind.as_filter_str(), "GET") else {
            return Verdict::Allow;
        };
        let result = self.engine.check_network_request(&request);
        if result.should_block() {
            let rule = result.filter.as_ref().map(|f| format!("{f:?}"));
            return Verdict::Block { rule };
        }
        // Aggressive mode: refuse any third-party request to a host that a filter
        // considers a tracker when loaded as a script, even if loaded as something else.
        if mode == SiteMode::Strict || self.config.protection == Protection::Aggressive {
            if kind != ResourceType::Script && is_third_party(url, source) {
                if let Ok(probe) = Request::new(url, source, "script", "GET") {
                    if self.engine.check_network_request(&probe).should_block() {
                        return Verdict::Block { rule: Some("aggressive: tracker host".into()) };
                    }
                }
            }
        }
        Verdict::Allow
    }

    /// CSS that hides ad slots on `page_url`, or `None` when cosmetic filtering is not
    /// active for that site.
    pub fn cosmetic_css(&self, page_url: &str) -> Option<String> {
        let mode = self.config.mode_for(&site_key(page_url));
        if self.config.protection == Protection::Off || mode == SiteMode::Allow {
            return None;
        }
        if !self.config.cosmetic_filtering {
            return None;
        }
        let resources = self.engine.url_cosmetic_resources(page_url);
        let mut selectors: Vec<&str> = resources
            .hide_selectors
            .iter()
            .filter(|s| !resources.exceptions.contains(*s))
            .map(String::as_str)
            .collect();
        if selectors.is_empty() {
            return None;
        }
        selectors.sort_unstable();
        // Chunk so one invalid selector can't void the whole sheet.
        let mut css = String::new();
        for chunk in selectors.chunks(40) {
            css.push_str(&chunk.join(",\n"));
            css.push_str(" { display: none !important; }\n");
        }
        Some(css)
    }

    /// Hiding selectors for generic class/id rules (`##.ad`, `###banner`) that match the
    /// classes and ids present on a page.
    pub fn generic_selectors(&self, page_url: &str, classes: &[String], ids: &[String]) -> Vec<String> {
        let mode = self.config.mode_for(&site_key(page_url));
        if self.config.protection == Protection::Off || mode == SiteMode::Allow || !self.config.cosmetic_filtering {
            return Vec::new();
        }
        let resources = self.engine.url_cosmetic_resources(page_url);
        if resources.generichide {
            return Vec::new();
        }
        self.engine.hidden_class_id_selectors(classes, ids, &resources.exceptions)
    }

    // ----- Settings -----------------------------------------------------------------------

    pub fn set_protection(&mut self, protection: Protection) {
        if self.config.protection != protection {
            self.config.protection = protection;
            self.save_config();
            self.request_rebuild();
        }
    }

    pub fn set_cosmetic_filtering(&mut self, on: bool) {
        self.config.cosmetic_filtering = on;
        self.save_config();
    }

    pub fn set_site_mode(&mut self, page_url_or_host: &str, mode: SiteMode) {
        let key = site_key(page_url_or_host);
        if key.is_empty() {
            return;
        }
        if mode == SiteMode::Default {
            self.config.sites.remove(&key);
        } else {
            self.config.sites.insert(key, mode);
        }
        self.save_config();
    }

    pub fn site_mode(&self, page_url: &str) -> SiteMode {
        self.config.mode_for(&site_key(page_url))
    }

    /// Replace the user's custom filters. Returns the number of non-comment rules.
    pub fn set_custom_filters(&mut self, text: &str) -> usize {
        self.config.custom_filters = text
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect();
        self.save_config();
        self.request_rebuild();
        self.config.custom_filters.iter().filter(|l| !l.starts_with('!')).count()
    }

    pub fn set_list_enabled(&mut self, id: &str, enabled: bool) {
        if enabled {
            self.config.disabled_lists.remove(id);
        } else {
            self.config.disabled_lists.insert(id.to_owned());
        }
        self.save_config();
        self.request_rebuild();
    }

    /// Lists that should be active at the current protection level.
    pub fn active_lists(&self) -> Vec<&'static ListSource> {
        CATALOG
            .iter()
            .filter(|l| self.config.protection >= l.level && self.config.protection != Protection::Off)
            .filter(|l| !self.config.disabled_lists.contains(l.id))
            .collect()
    }

    /// Store freshly downloaded list text. The caller should then call
    /// [`Shield::rebuild_engine`] (once, after installing a batch).
    pub fn install_list(&mut self, id: &str, text: &str) -> std::io::Result<()> {
        if let Some(paths) = &self.paths {
            fs::create_dir_all(paths.lists_dir())?;
            fs::write(paths.list_file(id), text)?;
        }
        Ok(())
    }

    /// Lists in the active set that have never been downloaded (or are older than
    /// `max_age`).
    pub fn lists_needing_update(&self, max_age: std::time::Duration) -> Vec<&'static ListSource> {
        let Some(paths) = &self.paths else { return Vec::new() };
        self.active_lists()
            .into_iter()
            .filter(|l| {
                let Ok(meta) = fs::metadata(paths.list_file(l.id)) else { return true };
                meta.modified()
                    .ok()
                    .and_then(|m| m.elapsed().ok())
                    .is_none_or(|age| age > max_age)
            })
            .collect()
    }

    pub fn list_downloaded(&self, id: &str) -> bool {
        self.paths.as_ref().is_some_and(|p| p.list_file(id).exists())
    }

    /// Rebuild the matching engine synchronously on this thread.
    pub fn rebuild_engine(&mut self) {
        let built = self.rebuild_job().run();
        self.apply_rebuild(built);
    }

    /// Capture everything needed to compile a new engine. The returned job is `Send`, so
    /// the expensive parse can happen on a worker thread; hand its result to
    /// [`Shield::apply_rebuild`] on the owning thread.
    pub fn rebuild_job(&self) -> RebuildJob {
        let inputs = self.collect_inputs();
        RebuildJob { lists: inputs.lists, custom: self.config.custom_filters.clone(), key: inputs.key }
    }

    pub fn apply_rebuild(&mut self, built: BuiltEngine) {
        let start = Instant::now();
        let mut engine = Engine::default();
        if engine.deserialize(&built.bytes).is_err() {
            return;
        }
        self.engine = engine;
        self.info = built.info;
        self.info.build_ms += start.elapsed().as_millis();
        if let Some(paths) = &self.paths {
            let _ = fs::write(paths.engine_cache(), &built.bytes);
            let _ = fs::write(paths.engine_key(), built.key.to_string());
        }
    }

    /// True when the inputs (lists, custom rules, level) differ from the loaded engine.
    pub fn engine_is_stale(&self, job: &RebuildJob) -> bool {
        self.paths
            .as_ref()
            .and_then(|p| fs::read_to_string(p.engine_key()).ok())
            .is_none_or(|k| k.trim() != job.key.to_string())
    }

    fn try_load_cached_engine(&mut self) -> bool {
        let Some(paths) = self.paths.clone() else { return false };
        let start = Instant::now();
        let inputs = self.collect_inputs();
        let Ok(stored_key) = fs::read_to_string(paths.engine_key()) else { return false };
        if stored_key.trim() != inputs.key.to_string() {
            return false;
        }
        let Ok(bytes) = fs::read(paths.engine_cache()) else { return false };
        let mut engine = Engine::default();
        if engine.deserialize(&bytes).is_err() {
            return false;
        }
        self.engine = engine;
        self.info = EngineInfo {
            from_cache: true,
            build_ms: start.elapsed().as_millis(),
            rule_lines: inputs.lists.iter().map(|(_, t)| t.lines().count()).sum::<usize>()
                + self.config.custom_filters.len(),
            lists: inputs.lists.iter().map(|(id, _)| id.clone()).collect(),
        };
        true
    }

    fn collect_inputs(&self) -> EngineInputs {
        let mut lists = Vec::new();
        if self.config.protection != Protection::Off {
            lists.push(("builtin".to_owned(), BUILTIN_LIST.to_owned()));
            if let Some(paths) = &self.paths {
                for list in self.active_lists() {
                    if let Ok(text) = fs::read_to_string(paths.list_file(list.id)) {
                        lists.push((list.id.to_owned(), text));
                    }
                }
            }
        }
        let mut hasher = DefaultHasher::new();
        env!("CARGO_PKG_VERSION").hash(&mut hasher);
        for (id, text) in &lists {
            id.hash(&mut hasher);
            text.hash(&mut hasher);
        }
        self.config.custom_filters.hash(&mut hasher);
        EngineInputs { lists, key: hasher.finish() }
    }

    // ----- Persistence ----------------------------------------------------------------------

    fn save_config(&self) {
        if let Some(paths) = &self.paths {
            write_json(&paths.config(), &self.config);
        }
    }

    /// Persist statistics. Cheap enough to call every few seconds.
    pub fn save_stats(&self) {
        if let Some(paths) = &self.paths {
            write_json(&paths.stats(), &self.stats);
        }
    }

    pub fn reset_stats(&mut self) {
        self.stats = ShieldStats::default();
        self.stats.start_session();
        self.save_stats();
    }
}

/// A self-contained engine compilation, safe to run on another thread.
pub struct RebuildJob {
    lists: Vec<(String, String)>,
    custom: Vec<String>,
    key: u64,
}

pub struct BuiltEngine {
    bytes: Vec<u8>,
    key: u64,
    info: EngineInfo,
}

impl RebuildJob {
    pub fn run(self) -> BuiltEngine {
        let start = Instant::now();
        let mut set = FilterSet::new(false);
        let mut lines = 0;
        for (_, text) in &self.lists {
            lines += text.lines().count();
            set.add_filter_list(text.clone(), ParseOptions::default());
        }
        lines += self.custom.len();
        if !self.custom.is_empty() {
            set.add_filter_list(self.custom.join("\n"), ParseOptions::default());
        }
        let engine = Engine::new_with_filter_set(set);
        let bytes = engine.serialize();
        BuiltEngine {
            bytes,
            key: self.key,
            info: EngineInfo {
                from_cache: false,
                build_ms: start.elapsed().as_millis(),
                rule_lines: lines,
                lists: self.lists.iter().map(|(id, _)| id.clone()).collect(),
            },
        }
    }
}

struct EngineInputs {
    lists: Vec<(String, String)>,
    key: u64,
}

/// The key used for per-site settings and statistics: the host without a leading `www.`.
pub fn site_key(url_or_host: &str) -> String {
    let host = match url::Url::parse(url_or_host) {
        Ok(u) => u.host_str().unwrap_or_default().to_owned(),
        Err(_) => url_or_host.trim().to_owned(),
    };
    host.trim_start_matches("www.").to_ascii_lowercase()
}

fn is_third_party(url: &str, source: &str) -> bool {
    let a = site_key(url);
    let b = site_key(source);
    !(a == b || a.ends_with(&format!(".{b}")) || b.ends_with(&format!(".{a}")))
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_json<T: serde::Serialize>(path: &Path, value: &T) {
    if let Ok(text) = serde_json::to_string_pretty(value) {
        let tmp = path.with_extension("tmp");
        if fs::write(&tmp, text).is_ok() {
            let _ = fs::rename(tmp, path);
        }
    }
}

#[cfg(test)]
mod tests;
