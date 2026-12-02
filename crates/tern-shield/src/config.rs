use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Protection {
    Off,
    Standard,
    Aggressive,
}

/// A per-site override.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SiteMode {
    /// Follow the global protection level.
    Default,
    /// Shield is down for this site: nothing is blocked.
    Allow,
    /// Aggressive rules for this site regardless of the global level.
    Strict,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ShieldConfig {
    pub protection: Protection,
    pub cosmetic_filtering: bool,
    pub sites: BTreeMap<String, SiteMode>,
    pub custom_filters: Vec<String>,
    pub disabled_lists: BTreeSet<String>,
}

impl Default for ShieldConfig {
    fn default() -> Self {
        Self {
            protection: Protection::Standard,
            cosmetic_filtering: true,
            sites: BTreeMap::new(),
            custom_filters: Vec::new(),
            disabled_lists: BTreeSet::new(),
        }
    }
}

impl ShieldConfig {
    /// The override for `site`, also honouring overrides set on a parent domain
    /// (an override on `example.com` applies to `news.example.com`).
    pub fn mode_for(&self, site: &str) -> SiteMode {
        let mut candidate = site;
        loop {
            if let Some(mode) = self.sites.get(candidate) {
                return *mode;
            }
            match candidate.split_once('.') {
                Some((_, rest)) if rest.contains('.') => candidate = rest,
                _ => return SiteMode::Default,
            }
        }
    }
}
