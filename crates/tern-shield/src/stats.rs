use std::collections::{BTreeMap, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{ResourceType, Verdict, site_key};

const RECENT_LIMIT: usize = 250;
const SITE_LIMIT: usize = 500;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteStats {
    pub checked: u64,
    pub blocked: u64,
    /// Blocked requests per destination host.
    pub blocked_hosts: BTreeMap<String, u64>,
    pub last_seen: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BlockEvent {
    pub at: u64,
    pub site: String,
    pub host: String,
    pub kind: ResourceType,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ShieldStats {
    /// Lifetime totals across launches.
    pub total_checked: u64,
    pub total_blocked: u64,
    /// Since this launch (not meaningful after deserialisation until `start_session`).
    pub session_checked: u64,
    pub session_blocked: u64,
    pub by_kind: BTreeMap<String, u64>,
    pub sites: BTreeMap<String, SiteStats>,
    pub top_hosts: BTreeMap<String, u64>,
    #[serde(skip)]
    pub recent: VecDeque<BlockEvent>,
    #[serde(skip)]
    pub dirty: bool,
}

impl ShieldStats {
    pub fn start_session(&mut self) {
        self.session_checked = 0;
        self.session_blocked = 0;
    }

    pub(crate) fn record(&mut self, site: &str, url: &str, kind: ResourceType, verdict: &Verdict) {
        let now = now_secs();
        self.total_checked += 1;
        self.session_checked += 1;
        let entry = self.sites.entry(site.to_owned()).or_default();
        entry.checked += 1;
        entry.last_seen = now;
        if verdict.is_block() {
            let host = site_key(url);
            self.total_blocked += 1;
            self.session_blocked += 1;
            entry.blocked += 1;
            *entry.blocked_hosts.entry(host.clone()).or_default() += 1;
            *self.top_hosts.entry(host.clone()).or_default() += 1;
            *self.by_kind.entry(kind.label().to_owned()).or_default() += 1;
            if self.recent.len() == RECENT_LIMIT {
                self.recent.pop_front();
            }
            self.recent.push_back(BlockEvent { at: now, site: site.to_owned(), host, kind });
        }
        self.dirty = true;
        if self.sites.len() > SITE_LIMIT {
            self.evict_oldest_site();
        }
    }

    fn evict_oldest_site(&mut self) {
        if let Some(oldest) = self
            .sites
            .iter()
            .min_by_key(|(_, s)| s.last_seen)
            .map(|(k, _)| k.clone())
        {
            self.sites.remove(&oldest);
        }
    }

    pub fn site(&self, site: &str) -> Option<&SiteStats> {
        self.sites.get(site)
    }

    /// Hosts sorted by blocked count, most blocked first.
    pub fn top_hosts(&self, n: usize) -> Vec<(&str, u64)> {
        let mut v: Vec<_> = self.top_hosts.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        v.truncate(n);
        v
    }

    pub fn block_ratio(&self) -> f32 {
        if self.total_checked == 0 { 0.0 } else { self.total_blocked as f32 / self.total_checked as f32 }
    }
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
