//! Tern profile storage.
//!
//! * History and bookmarks live in one SQLite database (`places.sqlite`) so the omnibox can
//!   search them quickly.
//! * The open-tab session and user settings are small JSON files written atomically.
//! * A private profile ([`Profile::ephemeral`]) keeps everything in memory and never
//!   touches disk.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

pub type Result<T> = rusqlite::Result<T>;

/// A remembered answer to a site's permission request.
#[derive(Clone, Debug, PartialEq)]
pub struct SitePermission {
    pub origin: String,
    pub permission: String,
    pub allow: bool,
    pub updated: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub visits: i64,
    pub last_visit: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Bookmark {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub folder: String,
    pub added: i64,
}

/// One row of the downloads list. `state` is one of `in_progress`, `completed`, `failed`,
/// `cancelled` (the strings `tern-downloads` uses).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DownloadRecord {
    pub id: i64,
    pub url: String,
    pub filename: String,
    pub path: Option<String>,
    pub mime: Option<String>,
    pub total_bytes: Option<i64>,
    pub received_bytes: i64,
    pub state: String,
    pub error: Option<String>,
    pub started: i64,
    pub finished: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SuggestionKind {
    Bookmark,
    History,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub url: String,
    pub title: String,
    pub kind: SuggestionKind,
}

/// One restored tab.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SessionTab {
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SessionWorkspace {
    pub name: String,
    pub accent: u8,
    pub tabs: Vec<SessionTab>,
    pub active_tab: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Session {
    pub workspaces: Vec<SessionWorkspace>,
    pub active_workspace: usize,
    /// Window inner size in logical points.
    #[serde(default)]
    pub window_size: Option<(f64, f64)>,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemePreference,
    pub home_url: String,
    pub search_url: String,
    pub restore_session: bool,
    /// Background tabs are unloaded after this many minutes (0 = never).
    pub discard_after_minutes: u32,
    pub show_bookmarks_bar: bool,
    /// Where downloads are saved; `None` means the system Downloads folder.
    pub download_dir: Option<String>,
    /// Run web content in separate processes (Servo `multiprocess`). Takes effect on restart.
    pub multiprocess: bool,
    /// Block cookies of cross-site requests (CHIPS `Partitioned` cookies still work).
    pub block_third_party_cookies: bool,
    /// Top-level sites (`https://example.com`) where third-party cookies are allowed.
    pub third_party_cookie_sites: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemePreference::System,
            home_url: "tern://start".into(),
            search_url: "https://www.google.com/search?q=%s".into(),
            restore_session: true,
            discard_after_minutes: 30,
            show_bookmarks_bar: false,
            download_dir: None,
            multiprocess: true,
            block_third_party_cookies: true,
            third_party_cookie_sites: Vec::new(),
        }
    }
}

/// An installed extension. `granted` is JSON owned by `tern-extensions`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionRecord {
    pub id: String,
    /// Directory holding the unpacked extension.
    pub path: String,
    /// "unpacked", "zip" or "crx".
    pub source: String,
    pub enabled: bool,
    pub granted: String,
    pub installed: i64,
}

pub struct Profile {
    dir: Option<PathBuf>,
    db: Connection,
}

impl Profile {
    /// Open (creating if necessary) a persistent profile in `dir`.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        let _ = fs::create_dir_all(&dir);
        let db = Connection::open(dir.join("places.sqlite"))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        let profile = Self { dir: Some(dir), db };
        profile.migrate()?;
        Ok(profile)
    }

    /// An in-memory profile for private windows: nothing is ever written to disk.
    pub fn ephemeral() -> Result<Self> {
        let profile = Self { dir: None, db: Connection::open_in_memory()? };
        profile.migrate()?;
        Ok(profile)
    }

    pub fn is_ephemeral(&self) -> bool {
        self.dir.is_none()
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    fn migrate(&self) -> Result<()> {
        self.db.execute_batch(
            "CREATE TABLE IF NOT EXISTS history (
                url TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                visits INTEGER NOT NULL DEFAULT 0,
                last_visit INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS history_last ON history(last_visit DESC);
             CREATE TABLE IF NOT EXISTS bookmarks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT NOT NULL UNIQUE,
                title TEXT NOT NULL DEFAULT '',
                folder TEXT NOT NULL DEFAULT '',
                added INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS downloads (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT NOT NULL,
                filename TEXT NOT NULL DEFAULT '',
                path TEXT,
                mime TEXT,
                total_bytes INTEGER,
                received_bytes INTEGER NOT NULL DEFAULT 0,
                state TEXT NOT NULL DEFAULT 'in_progress',
                error TEXT,
                started INTEGER NOT NULL,
                finished INTEGER
             );
             CREATE INDEX IF NOT EXISTS downloads_started ON downloads(started DESC);
             CREATE TABLE IF NOT EXISTS extensions (
                id TEXT PRIMARY KEY,
                path TEXT NOT NULL,
                source TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 1,
                granted TEXT NOT NULL DEFAULT '{}',
                installed INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS extension_storage (
                ext_id TEXT NOT NULL,
                area TEXT NOT NULL,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
                PRIMARY KEY (ext_id, area, key)
             );
             CREATE TABLE IF NOT EXISTS site_permissions (
                origin TEXT NOT NULL,
                permission TEXT NOT NULL,
                allow INTEGER NOT NULL,
                updated INTEGER NOT NULL,
                PRIMARY KEY (origin, permission)
             );",
        )
    }

    // ----- History ---------------------------------------------------------------------

    pub fn record_visit(&self, url: &str, title: &str) -> Result<()> {
        if !is_recordable(url) {
            return Ok(());
        }
        self.db.execute(
            "INSERT INTO history (url, title, visits, last_visit) VALUES (?1, ?2, 1, ?3)
             ON CONFLICT(url) DO UPDATE SET visits = visits + 1, last_visit = ?3,
                title = CASE WHEN ?2 = '' THEN title ELSE ?2 END",
            params![url, title, now()],
        )?;
        Ok(())
    }

    pub fn update_title(&self, url: &str, title: &str) -> Result<()> {
        self.db.execute("UPDATE history SET title = ?2 WHERE url = ?1", params![url, title])?;
        self.db.execute("UPDATE bookmarks SET title = ?2 WHERE url = ?1 AND title = ''", params![url, title])?;
        Ok(())
    }

    pub fn recent_history(&self, limit: usize) -> Result<Vec<HistoryEntry>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT url, title, visits, last_visit FROM history ORDER BY last_visit DESC LIMIT ?1",
        )?;
        stmt.query_map([limit as i64], row_to_history)?.collect()
    }

    pub fn search_history(&self, query: &str, limit: usize) -> Result<Vec<HistoryEntry>> {
        let pattern = like_pattern(query);
        let mut stmt = self.db.prepare_cached(
            "SELECT url, title, visits, last_visit FROM history
             WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\'
             ORDER BY visits DESC, last_visit DESC LIMIT ?2",
        )?;
        stmt.query_map(params![pattern, limit as i64], row_to_history)?.collect()
    }

    pub fn delete_history_entry(&self, url: &str) -> Result<()> {
        self.db.execute("DELETE FROM history WHERE url = ?1", [url])?;
        Ok(())
    }

    /// Delete history newer than `since` (unix seconds); `0` clears everything.
    pub fn clear_history(&self, since: i64) -> Result<usize> {
        self.db.execute("DELETE FROM history WHERE last_visit >= ?1", [since])
    }

    // ----- Bookmarks -------------------------------------------------------------------

    pub fn add_bookmark(&self, url: &str, title: &str, folder: &str) -> Result<i64> {
        self.db.execute(
            "INSERT INTO bookmarks (url, title, folder, added) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(url) DO UPDATE SET title = ?2, folder = ?3",
            params![url, title, folder, now()],
        )?;
        self.db.query_row("SELECT id FROM bookmarks WHERE url = ?1", [url], |r| r.get(0))
    }

    pub fn remove_bookmark(&self, url: &str) -> Result<bool> {
        Ok(self.db.execute("DELETE FROM bookmarks WHERE url = ?1", [url])? > 0)
    }

    pub fn is_bookmarked(&self, url: &str) -> Result<bool> {
        Ok(self
            .db
            .query_row("SELECT 1 FROM bookmarks WHERE url = ?1", [url], |_| Ok(()))
            .optional()?
            .is_some())
    }

    pub fn bookmarks(&self) -> Result<Vec<Bookmark>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT id, url, title, folder, added FROM bookmarks ORDER BY folder, added",
        )?;
        stmt.query_map([], |r| {
            Ok(Bookmark { id: r.get(0)?, url: r.get(1)?, title: r.get(2)?, folder: r.get(3)?, added: r.get(4)? })
        })?
        .collect()
    }

    // ----- Site permissions ------------------------------------------------------------

    /// Remember the user's answer for `permission` (e.g. `notifications`) requested by `origin`
    /// (ASCII serialization, `https://example.com`). In a private profile this lives in memory.
    pub fn set_site_permission(&self, origin: &str, permission: &str, allow: bool) -> Result<()> {
        self.db.execute(
            "INSERT INTO site_permissions (origin, permission, allow, updated) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(origin, permission) DO UPDATE SET allow = ?3, updated = ?4",
            params![origin, permission, allow, now()],
        )?;
        Ok(())
    }

    pub fn site_permission(&self, origin: &str, permission: &str) -> Result<Option<bool>> {
        self.db
            .query_row(
                "SELECT allow FROM site_permissions WHERE origin = ?1 AND permission = ?2",
                [origin, permission],
                |r| r.get(0),
            )
            .optional()
    }

    /// Every stored decision, ordered by origin then permission.
    pub fn site_permissions(&self) -> Result<Vec<SitePermission>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT origin, permission, allow, updated FROM site_permissions ORDER BY origin, permission",
        )?;
        stmt.query_map([], |r| {
            Ok(SitePermission { origin: r.get(0)?, permission: r.get(1)?, allow: r.get(2)?, updated: r.get(3)? })
        })?
        .collect()
    }

    /// Forget one decision (the site will be asked again). Returns whether one existed.
    pub fn remove_site_permission(&self, origin: &str, permission: &str) -> Result<bool> {
        Ok(self.db.execute("DELETE FROM site_permissions WHERE origin = ?1 AND permission = ?2", [origin, permission])? > 0)
    }

    pub fn clear_site_permissions(&self) -> Result<usize> {
        self.db.execute("DELETE FROM site_permissions", [])
    }

    // ----- Downloads -------------------------------------------------------------------

    /// Insert a new in-progress download and return its id.
    pub fn add_download(&self, url: &str, filename: &str) -> Result<i64> {
        self.db.execute(
            "INSERT INTO downloads (url, filename, state, started) VALUES (?1, ?2, 'in_progress', ?3)",
            params![url, filename, now()],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    /// Overwrite everything except `id`, `url` and `started`.
    pub fn update_download(&self, d: &DownloadRecord) -> Result<()> {
        self.db.execute(
            "UPDATE downloads SET filename = ?2, path = ?3, mime = ?4, total_bytes = ?5, received_bytes = ?6,
                state = ?7, error = ?8, finished = ?9 WHERE id = ?1",
            params![d.id, d.filename, d.path, d.mime, d.total_bytes, d.received_bytes, d.state, d.error, d.finished],
        )?;
        Ok(())
    }

    /// Newest first.
    pub fn downloads(&self, limit: usize) -> Result<Vec<DownloadRecord>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT id, url, filename, path, mime, total_bytes, received_bytes, state, error, started, finished
             FROM downloads ORDER BY started DESC, id DESC LIMIT ?1",
        )?;
        stmt.query_map([limit as i64], |r| {
            Ok(DownloadRecord {
                id: r.get(0)?,
                url: r.get(1)?,
                filename: r.get(2)?,
                path: r.get(3)?,
                mime: r.get(4)?,
                total_bytes: r.get(5)?,
                received_bytes: r.get(6)?,
                state: r.get(7)?,
                error: r.get(8)?,
                started: r.get(9)?,
                finished: r.get(10)?,
            })
        })?
        .collect()
    }

    pub fn remove_download(&self, id: i64) -> Result<bool> {
        Ok(self.db.execute("DELETE FROM downloads WHERE id = ?1", [id])? > 0)
    }

    /// Delete every finished entry (in-progress ones stay).
    pub fn clear_downloads(&self) -> Result<usize> {
        self.db.execute("DELETE FROM downloads WHERE state != 'in_progress'", [])
    }

    /// Rows left `in_progress` by a previous run (crash or quit) become `failed`/"Interrupted".
    /// Returns how many were changed.
    pub fn mark_interrupted_downloads(&self) -> Result<usize> {
        self.db.execute(
            "UPDATE downloads SET state = 'failed', error = 'Interrupted' WHERE state = 'in_progress'",
            [],
        )
    }

    // ----- Omnibox ---------------------------------------------------------------------

    /// Bookmarks first, then history, de-duplicated by URL.
    pub fn suggest(&self, query: &str, limit: usize) -> Result<Vec<Suggestion>> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let pattern = like_pattern(query);
        let mut out: Vec<Suggestion> = Vec::new();
        {
            let mut stmt = self.db.prepare_cached(
                "SELECT url, title FROM bookmarks WHERE url LIKE ?1 ESCAPE '\\' OR title LIKE ?1 ESCAPE '\\' LIMIT ?2",
            )?;
            for row in stmt.query_map(params![pattern, limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))? {
                let (url, title): (String, String) = row?;
                out.push(Suggestion { url, title, kind: SuggestionKind::Bookmark });
            }
        }
        for h in self.search_history(query, limit)? {
            if out.len() >= limit {
                break;
            }
            if !out.iter().any(|s| s.url == h.url) {
                out.push(Suggestion { url: h.url, title: h.title, kind: SuggestionKind::History });
            }
        }
        out.truncate(limit);
        Ok(out)
    }

    // ----- Extensions --------------------------------------------------------------------

    pub fn extension_records(&self) -> Result<Vec<ExtensionRecord>> {
        let mut st = self.db.prepare("SELECT id, path, source, enabled, granted, installed FROM extensions ORDER BY installed")?;
        let rows = st.query_map([], |r| {
            Ok(ExtensionRecord {
                id: r.get(0)?,
                path: r.get(1)?,
                source: r.get(2)?,
                enabled: r.get::<_, i64>(3)? != 0,
                granted: r.get(4)?,
                installed: r.get(5)?,
            })
        })?;
        rows.collect()
    }

    pub fn save_extension(&self, e: &ExtensionRecord) -> Result<()> {
        self.db.execute(
            "INSERT INTO extensions (id, path, source, enabled, granted, installed) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET path = ?2, source = ?3, enabled = ?4, granted = ?5",
            params![e.id, e.path, e.source, e.enabled as i64, e.granted, e.installed],
        )?;
        Ok(())
    }

    /// Remove an extension and all of its stored data.
    pub fn remove_extension(&self, id: &str) -> Result<()> {
        self.db.execute("DELETE FROM extensions WHERE id = ?1", params![id])?;
        self.db.execute("DELETE FROM extension_storage WHERE ext_id = ?1", params![id])?;
        Ok(())
    }

    /// All `(key, JSON value)` pairs of one extension storage area.
    pub fn ext_storage_all(&self, ext: &str, area: &str) -> Result<Vec<(String, String)>> {
        let mut st = self.db.prepare("SELECT key, value FROM extension_storage WHERE ext_id = ?1 AND area = ?2 ORDER BY key")?;
        let rows = st.query_map(params![ext, area], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect()
    }

    /// Apply sets and removals to one area in a single transaction.
    pub fn ext_storage_write(&self, ext: &str, area: &str, set: &[(String, String)], remove: &[String]) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        for key in remove {
            tx.execute("DELETE FROM extension_storage WHERE ext_id = ?1 AND area = ?2 AND key = ?3", params![ext, area, key])?;
        }
        for (key, value) in set {
            tx.execute(
                "INSERT INTO extension_storage (ext_id, area, key, value) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(ext_id, area, key) DO UPDATE SET value = ?4",
                params![ext, area, key, value],
            )?;
        }
        tx.commit()
    }

    pub fn ext_storage_clear(&self, ext: &str, area: &str) -> Result<()> {
        self.db.execute("DELETE FROM extension_storage WHERE ext_id = ?1 AND area = ?2", params![ext, area])?;
        Ok(())
    }

    // ----- Session & settings ------------------------------------------------------------

    pub fn load_session(&self) -> Option<Session> {
        read_json(&self.dir.as_ref()?.join("session.json"))
    }

    pub fn save_session(&self, session: &Session) {
        if let Some(dir) = &self.dir {
            write_json(&dir.join("session.json"), session);
        }
    }

    pub fn load_settings(&self) -> Settings {
        self.dir
            .as_ref()
            .and_then(|d| read_json(&d.join("settings.json")))
            .unwrap_or_default()
    }

    pub fn save_settings(&self, settings: &Settings) {
        if let Some(dir) = &self.dir {
            write_json(&dir.join("settings.json"), settings);
        }
    }
}

fn row_to_history(r: &rusqlite::Row) -> Result<HistoryEntry> {
    Ok(HistoryEntry { url: r.get(0)?, title: r.get(1)?, visits: r.get(2)?, last_visit: r.get(3)? })
}

fn like_pattern(q: &str) -> String {
    let escaped = q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
    format!("%{escaped}%")
}

fn is_recordable(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

fn write_json<T: Serialize>(path: &Path, value: &T) {
    if let Ok(text) = serde_json::to_string_pretty(value) {
        let tmp = path.with_extension("tmp");
        if fs::write(&tmp, text).is_ok() {
            let _ = fs::rename(tmp, path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_records_and_searches() {
        let p = Profile::ephemeral().unwrap();
        p.record_visit("https://servo.org/", "Servo").unwrap();
        p.record_visit("https://servo.org/", "").unwrap();
        p.record_visit("https://example.com/a_b", "Example").unwrap();
        p.record_visit("tern://start", "Start").unwrap();
        let recent = p.recent_history(10).unwrap();
        assert_eq!(recent.len(), 2, "internal pages are not recorded");
        let servo = p.search_history("servo", 10).unwrap();
        assert_eq!(servo[0].visits, 2);
        assert_eq!(servo[0].title, "Servo", "empty title must not overwrite");
        // `_` is escaped, so it does not act as a wildcard.
        assert_eq!(p.search_history("a_b", 10).unwrap().len(), 1);
        assert_eq!(p.search_history("x_x", 10).unwrap().len(), 0);
        assert_eq!(p.clear_history(0).unwrap(), 2);
    }

    #[test]
    fn bookmarks_round_trip_and_suggest_order() {
        let p = Profile::ephemeral().unwrap();
        p.record_visit("https://docs.rs/servo", "servo - Rust").unwrap();
        p.add_bookmark("https://servo.org/", "Servo", "").unwrap();
        assert!(p.is_bookmarked("https://servo.org/").unwrap());
        let s = p.suggest("servo", 5).unwrap();
        assert_eq!(s[0].kind, SuggestionKind::Bookmark);
        assert_eq!(s[1].url, "https://docs.rs/servo");
        assert!(p.remove_bookmark("https://servo.org/").unwrap());
        assert!(p.bookmarks().unwrap().is_empty());
    }

    #[test]
    fn site_permissions_round_trip_and_persist() {
        let dir = tempfile::tempdir().unwrap();
        {
            let p = Profile::open(dir.path()).unwrap();
            assert_eq!(p.site_permission("https://a.test", "notifications").unwrap(), None);
            p.set_site_permission("https://a.test", "notifications", true).unwrap();
            p.set_site_permission("https://a.test", "persistent-storage", false).unwrap();
            p.set_site_permission("https://a.test", "notifications", false).unwrap();
            assert_eq!(p.site_permission("https://a.test", "notifications").unwrap(), Some(false));
        }
        let p = Profile::open(dir.path()).unwrap();
        let all = p.site_permissions().unwrap();
        assert_eq!(
            all.iter().map(|e| (e.origin.as_str(), e.permission.as_str(), e.allow)).collect::<Vec<_>>(),
            [("https://a.test", "notifications", false), ("https://a.test", "persistent-storage", false)]
        );
        assert!(p.remove_site_permission("https://a.test", "notifications").unwrap());
        assert!(!p.remove_site_permission("https://a.test", "notifications").unwrap());
        assert_eq!(p.clear_site_permissions().unwrap(), 1);
    }

    #[test]
    fn private_profile_keeps_site_permissions_in_memory_only() {
        let p = Profile::ephemeral().unwrap();
        p.set_site_permission("https://a.test", "notifications", true).unwrap();
        assert_eq!(p.site_permission("https://a.test", "notifications").unwrap(), Some(true));
        assert!(p.is_ephemeral() && p.dir().is_none());
        assert_eq!(Profile::ephemeral().unwrap().site_permissions().unwrap(), []);
    }

    #[test]
    fn session_and_settings_persist() {
        let dir = tempfile::tempdir().unwrap();
        let session = Session {
            workspaces: vec![SessionWorkspace {
                name: "Research".into(),
                accent: 2,
                tabs: vec![SessionTab { url: "https://servo.org/".into(), title: "Servo".into(), pinned: true }],
                active_tab: 0,
            }],
            active_workspace: 0,
            window_size: Some((1200.0, 800.0)),
        };
        {
            let p = Profile::open(dir.path()).unwrap();
            p.save_session(&session);
            let mut s = p.load_settings();
            s.theme = ThemePreference::Dark;
            p.save_settings(&s);
            p.record_visit("https://servo.org/", "Servo").unwrap();
        }
        let p = Profile::open(dir.path()).unwrap();
        assert_eq!(p.load_session().unwrap(), session);
        assert_eq!(p.load_settings().theme, ThemePreference::Dark);
        assert_eq!(p.recent_history(5).unwrap().len(), 1);
    }

    #[test]
    fn downloads_table_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        {
            let p = Profile::open(dir.path()).unwrap();
            let a = p.add_download("https://example.com/a.zip", "a.zip").unwrap();
            let b = p.add_download("https://example.com/b.iso", "b.iso").unwrap();
            assert_ne!(a, b);
            let mut rec = p.downloads(10).unwrap().into_iter().find(|d| d.id == a).unwrap();
            assert_eq!(rec.state, "in_progress");
            rec.state = "completed".into();
            rec.path = Some("/tmp/a.zip".into());
            rec.total_bytes = Some(10);
            rec.received_bytes = 10;
            rec.finished = Some(now());
            p.update_download(&rec).unwrap();
        }
        // Reopen: `b` was still running when the browser quit.
        let p = Profile::open(dir.path()).unwrap();
        assert_eq!(p.mark_interrupted_downloads().unwrap(), 1);
        let all = p.downloads(10).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].filename, "b.iso", "newest first");
        assert_eq!(all[0].state, "failed");
        assert_eq!(all[0].error.as_deref(), Some("Interrupted"));
        assert_eq!(all[1].path.as_deref(), Some("/tmp/a.zip"));
        assert_eq!(all[1].received_bytes, 10);
        assert!(p.remove_download(all[1].id).unwrap());
        let c = p.add_download("https://example.com/c", "c").unwrap();
        assert_eq!(p.clear_downloads().unwrap(), 1, "in-progress rows survive clearing");
        assert_eq!(p.downloads(10).unwrap()[0].id, c);
    }

    #[test]
    fn private_downloads_stay_in_memory() {
        let p = Profile::ephemeral().unwrap();
        p.add_download("https://example.com/x", "x").unwrap();
        assert_eq!(p.downloads(5).unwrap().len(), 1);
        assert!(p.dir().is_none());
    }

    #[test]
    fn old_settings_files_get_a_default_download_dir() {
        let s: Settings = serde_json::from_str(r#"{"theme":"Dark"}"#).unwrap();
        assert_eq!(s.download_dir, None);
        assert!(s.multiprocess, "process isolation is on by default");
        assert_eq!(s.theme, ThemePreference::Dark);
    }

    #[test]
    fn ephemeral_profile_never_writes() {
        let p = Profile::ephemeral().unwrap();
        p.save_session(&Session::default());
        assert!(p.load_session().is_none());
        assert!(p.is_ephemeral());
    }
}
