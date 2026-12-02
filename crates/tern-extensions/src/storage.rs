//! `chrome.storage`: `local` and `sync` persisted in the profile database (`tern-store`),
//! `session` in memory. Tern has no account sync, so `sync` is stored locally with Chrome's
//! `sync` quotas (so extensions that rely on them see the same limits).
//!
//! Values are kept as JSON text. Sizes are measured like Chrome: key length plus the length
//! of the JSON-serialised value.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value, json};
use tern_store::Profile;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Area {
    Local,
    Sync,
    Session,
}

impl Area {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "local" => Some(Area::Local),
            "sync" => Some(Area::Sync),
            "session" => Some(Area::Session),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Area::Local => "local",
            Area::Sync => "sync",
            Area::Session => "session",
        }
    }
}

pub const LOCAL_QUOTA: usize = 10 * 1024 * 1024;
pub const SESSION_QUOTA: usize = 10 * 1024 * 1024;
pub const SYNC_QUOTA: usize = 102_400;
pub const SYNC_QUOTA_PER_ITEM: usize = 8_192;
pub const SYNC_MAX_ITEMS: usize = 512;

/// Per-extension in-memory `session` areas.
#[derive(Default)]
pub struct Storage {
    session: HashMap<String, BTreeMap<String, String>>,
}

pub type Changes = Map<String, Value>;

impl Storage {
    fn load(&self, profile: &Profile, ext: &str, area: Area) -> BTreeMap<String, String> {
        match area {
            Area::Session => self.session.get(ext).cloned().unwrap_or_default(),
            _ => profile.ext_storage_all(ext, area.name()).unwrap_or_default().into_iter().collect(),
        }
    }

    /// `get(keys)`: `null` = everything, a string, a list of strings, or an object of defaults.
    pub fn get(&self, profile: &Profile, ext: &str, area: Area, keys: &Value) -> Result<Value, String> {
        let all = self.load(profile, ext, area);
        let parse = |s: &String| serde_json::from_str::<Value>(s).unwrap_or(Value::Null);
        let mut out = Map::new();
        match keys {
            Value::Null => {
                for (k, v) in &all {
                    out.insert(k.clone(), parse(v));
                }
            },
            Value::String(k) => {
                if let Some(v) = all.get(k) {
                    out.insert(k.clone(), parse(v));
                }
            },
            Value::Array(list) => {
                for k in list {
                    let k = k.as_str().ok_or("storage keys must be strings")?;
                    if let Some(v) = all.get(k) {
                        out.insert(k.to_owned(), parse(v));
                    }
                }
            },
            Value::Object(defaults) => {
                for (k, d) in defaults {
                    out.insert(k.clone(), all.get(k).map(parse).unwrap_or_else(|| d.clone()));
                }
            },
            _ => return Err("invalid storage keys".into()),
        }
        Ok(Value::Object(out))
    }

    pub fn set(&mut self, profile: &Profile, ext: &str, area: Area, items: &Value, unlimited: bool) -> Result<Changes, String> {
        let items = items.as_object().ok_or("storage.set needs an object")?;
        let mut all = self.load(profile, ext, area);
        let mut changes = Map::new();
        let mut writes = Vec::new();
        for (k, v) in items {
            // `undefined` values are dropped by the shim; JSON has no undefined.
            let text = serde_json::to_string(v).map_err(|e| e.to_string())?;
            if area == Area::Sync && k.len() + text.len() > SYNC_QUOTA_PER_ITEM {
                return Err(format!("QUOTA_BYTES_PER_ITEM quota exceeded for '{k}'"));
            }
            let old = all.insert(k.clone(), text.clone());
            if old.as_deref() != Some(text.as_str()) {
                let mut change = Map::new();
                if let Some(old) = old {
                    change.insert("oldValue".into(), serde_json::from_str(&old).unwrap_or(Value::Null));
                }
                change.insert("newValue".into(), v.clone());
                changes.insert(k.clone(), Value::Object(change));
                writes.push((k.clone(), text));
            }
        }
        let used = bytes(&all, None);
        let quota = match area {
            Area::Local if unlimited => usize::MAX,
            Area::Local => LOCAL_QUOTA,
            Area::Sync => SYNC_QUOTA,
            Area::Session => SESSION_QUOTA,
        };
        if used > quota {
            return Err(format!("QUOTA_BYTES quota exceeded ({used} > {quota} bytes)"));
        }
        if area == Area::Sync && all.len() > SYNC_MAX_ITEMS {
            return Err("MAX_ITEMS quota exceeded".into());
        }
        self.commit(profile, ext, area, all, &writes, &[])?;
        Ok(changes)
    }

    pub fn remove(&mut self, profile: &Profile, ext: &str, area: Area, keys: &Value) -> Result<Changes, String> {
        let keys: Vec<String> = match keys {
            Value::String(k) => vec![k.clone()],
            Value::Array(a) => a.iter().map(|k| k.as_str().map(str::to_owned).ok_or("storage keys must be strings")).collect::<Result<_, _>>()?,
            _ => return Err("storage.remove needs a key or a list of keys".into()),
        };
        let mut all = self.load(profile, ext, area);
        let mut changes = Map::new();
        let mut removed = Vec::new();
        for k in keys {
            if let Some(old) = all.remove(&k) {
                changes.insert(k.clone(), json!({ "oldValue": serde_json::from_str::<Value>(&old).unwrap_or(Value::Null) }));
                removed.push(k);
            }
        }
        self.commit(profile, ext, area, all, &[], &removed)?;
        Ok(changes)
    }

    pub fn clear(&mut self, profile: &Profile, ext: &str, area: Area) -> Result<Changes, String> {
        let all = self.load(profile, ext, area);
        let changes = all
            .iter()
            .map(|(k, v)| (k.clone(), json!({ "oldValue": serde_json::from_str::<Value>(v).unwrap_or(Value::Null) })))
            .collect();
        match area {
            Area::Session => {
                self.session.remove(ext);
            },
            _ => profile.ext_storage_clear(ext, area.name()).map_err(|e| e.to_string())?,
        }
        Ok(changes)
    }

    pub fn bytes_in_use(&self, profile: &Profile, ext: &str, area: Area, keys: &Value) -> usize {
        let all = self.load(profile, ext, area);
        let filter: Option<Vec<String>> = match keys {
            Value::String(k) => Some(vec![k.clone()]),
            Value::Array(a) => Some(a.iter().filter_map(|k| k.as_str().map(str::to_owned)).collect()),
            _ => None,
        };
        bytes(&all, filter.as_deref())
    }

    fn commit(
        &mut self,
        profile: &Profile,
        ext: &str,
        area: Area,
        all: BTreeMap<String, String>,
        writes: &[(String, String)],
        removed: &[String],
    ) -> Result<(), String> {
        match area {
            Area::Session => {
                self.session.insert(ext.to_owned(), all);
                Ok(())
            },
            _ => profile.ext_storage_write(ext, area.name(), writes, removed).map_err(|e| e.to_string()),
        }
    }

    /// Forget an extension's session storage (disable / uninstall / reload).
    pub fn drop_session(&mut self, ext: &str) {
        self.session.remove(ext);
    }

    /// Internal key-value data of Tern itself for an extension (dynamic DNR rules, alarms…),
    /// kept apart from the extension's own areas.
    pub fn internal_get(profile: &Profile, ext: &str, key: &str) -> Option<Value> {
        profile
            .ext_storage_all(ext, "_tern")
            .ok()?
            .into_iter()
            .find(|(k, _)| k == key)
            .and_then(|(_, v)| serde_json::from_str(&v).ok())
    }

    pub fn internal_set(profile: &Profile, ext: &str, key: &str, value: &Value) {
        let _ = profile.ext_storage_write(ext, "_tern", &[(key.to_owned(), value.to_string())], &[]);
    }
}

fn bytes(all: &BTreeMap<String, String>, only: Option<&[String]>) -> usize {
    all.iter().filter(|(k, _)| only.is_none_or(|o| o.contains(k))).map(|(k, v)| k.len() + v.len()).sum()
}
