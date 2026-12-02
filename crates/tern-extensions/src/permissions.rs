//! The permission model. Every `chrome.*` call that reaches Rust is checked here, whatever
//! the JS shim did: the shim only shapes calls, it is never trusted to enforce anything.
//!
//! * API permissions come from `permissions` (granted at install, after consent) and
//!   `optional_permissions` (granted later through `permissions.request`, again with consent).
//! * Host access comes from `host_permissions` + content-script `matches` (granted at install;
//!   the user can revoke them individually) and `optional_host_permissions`.
//! * `activeTab` grants temporary access to one tab's origin after a user gesture on the
//!   extension (toolbar button, context-menu item); it ends when the tab navigates to another
//!   origin or closes.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::pattern::{MatchPattern, PatternSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ApiPermission {
    // Implemented.
    ActiveTab,
    Alarms,
    ContextMenus,
    DeclarativeNetRequest,
    DeclarativeNetRequestWithHostAccess,
    Scripting,
    Storage,
    Tabs,
    UnlimitedStorage,
    // Recognised, not implemented (shown as warnings).
    Bookmarks,
    BrowsingData,
    ClipboardRead,
    ClipboardWrite,
    Cookies,
    DeclarativeNetRequestFeedback,
    Downloads,
    Favicon,
    Geolocation,
    History,
    Identity,
    Idle,
    Management,
    NativeMessaging,
    Notifications,
    Offscreen,
    Privacy,
    Proxy,
    Sessions,
    SidePanel,
    TabGroups,
    TopSites,
    Tts,
    UserScripts,
    WebNavigation,
    WebRequest,
    WebRequestBlocking,
}

const TABLE: &[(ApiPermission, &str)] = &[
    (ApiPermission::ActiveTab, "activeTab"),
    (ApiPermission::Alarms, "alarms"),
    (ApiPermission::ContextMenus, "contextMenus"),
    (ApiPermission::DeclarativeNetRequest, "declarativeNetRequest"),
    (ApiPermission::DeclarativeNetRequestWithHostAccess, "declarativeNetRequestWithHostAccess"),
    (ApiPermission::Scripting, "scripting"),
    (ApiPermission::Storage, "storage"),
    (ApiPermission::Tabs, "tabs"),
    (ApiPermission::UnlimitedStorage, "unlimitedStorage"),
    (ApiPermission::Bookmarks, "bookmarks"),
    (ApiPermission::BrowsingData, "browsingData"),
    (ApiPermission::ClipboardRead, "clipboardRead"),
    (ApiPermission::ClipboardWrite, "clipboardWrite"),
    (ApiPermission::Cookies, "cookies"),
    (ApiPermission::DeclarativeNetRequestFeedback, "declarativeNetRequestFeedback"),
    (ApiPermission::Downloads, "downloads"),
    (ApiPermission::Favicon, "favicon"),
    (ApiPermission::Geolocation, "geolocation"),
    (ApiPermission::History, "history"),
    (ApiPermission::Identity, "identity"),
    (ApiPermission::Idle, "idle"),
    (ApiPermission::Management, "management"),
    (ApiPermission::NativeMessaging, "nativeMessaging"),
    (ApiPermission::Notifications, "notifications"),
    (ApiPermission::Offscreen, "offscreen"),
    (ApiPermission::Privacy, "privacy"),
    (ApiPermission::Proxy, "proxy"),
    (ApiPermission::Sessions, "sessions"),
    (ApiPermission::SidePanel, "sidePanel"),
    (ApiPermission::TabGroups, "tabGroups"),
    (ApiPermission::TopSites, "topSites"),
    (ApiPermission::Tts, "tts"),
    (ApiPermission::UserScripts, "userScripts"),
    (ApiPermission::WebNavigation, "webNavigation"),
    (ApiPermission::WebRequest, "webRequest"),
    (ApiPermission::WebRequestBlocking, "webRequestBlocking"),
];

pub fn parse_api(name: &str) -> Option<ApiPermission> {
    // "menus" is the Firefox alias of contextMenus.
    let name = if name == "menus" { "contextMenus" } else { name };
    TABLE.iter().find(|(_, n)| *n == name).map(|(p, _)| *p)
}

impl ApiPermission {
    pub fn name(self) -> &'static str {
        TABLE.iter().find(|(p, _)| *p == self).map(|(_, n)| *n).unwrap_or("?")
    }

    pub fn is_supported(self) -> bool {
        self <= ApiPermission::UnlimitedStorage
    }

    pub fn unsupported_reason(self) -> &'static str {
        match self {
            ApiPermission::WebRequestBlocking => "blocking webRequest is Manifest V2 only; use declarativeNetRequest",
            ApiPermission::WebRequest => "webRequest is not implemented in Tern (declarativeNetRequest is)",
            ApiPermission::DeclarativeNetRequestFeedback => "rule-match feedback is not implemented",
            _ => "this API is not implemented in Tern; calls will fail",
        }
    }

    /// Text for the consent prompt, or None if the permission needs no warning (as in Chrome).
    pub fn warning(self) -> Option<&'static str> {
        Some(match self {
            ApiPermission::Tabs => "Read your browsing history (titles and addresses of open tabs)",
            ApiPermission::DeclarativeNetRequest | ApiPermission::DeclarativeNetRequestWithHostAccess => {
                "Block or redirect content on any page"
            },
            ApiPermission::Bookmarks => "Read and change your bookmarks",
            ApiPermission::History => "Read and change your browsing history",
            ApiPermission::Downloads => "Manage your downloads",
            ApiPermission::Notifications => "Display notifications",
            ApiPermission::ClipboardRead => "Read data you copy and paste",
            ApiPermission::ClipboardWrite => "Change data you copy and paste",
            ApiPermission::Cookies => "Read and change cookies",
            ApiPermission::Management => "Manage your other extensions",
            ApiPermission::NativeMessaging => "Talk to programs installed on this computer",
            ApiPermission::Privacy | ApiPermission::Proxy => "Change your privacy and network settings",
            ApiPermission::WebNavigation | ApiPermission::WebRequest | ApiPermission::WebRequestBlocking => {
                "Watch the pages you visit"
            },
            ApiPermission::Geolocation => "Detect your location",
            ApiPermission::TopSites | ApiPermission::Sessions => "Read your browsing history",
            ApiPermission::UserScripts => "Run scripts you add on pages",
            _ => return None,
        })
    }
}

/// What an API method needs. Checked in Rust before every call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Requirement {
    /// Always available (runtime basics, i18n…).
    None,
    Api(ApiPermission),
    /// Either of two permissions.
    AnyOf(ApiPermission, ApiPermission),
    /// Not available to content scripts at all (only extension pages).
    ExtensionPagesOnly(Option<ApiPermission>),
    /// Not implemented: the call fails with a clear error.
    Unsupported,
}

/// The permission each bridged method needs. Unknown methods are `Unsupported`, so a new
/// method cannot accidentally be callable without a decision here.
pub fn requirement(method: &str) -> Requirement {
    use ApiPermission as P;
    use Requirement as R;
    match method {
        "runtime.sendMessage" | "runtime.reply" | "runtime.getManifest" | "runtime.connect" | "i18n.getMessages"
        | "runtime.poll" | "runtime.ready" | "runtime.listen" | "scripting.result" => R::None,
        "runtime.popupSize" => R::ExtensionPagesOnly(None),
        "runtime.openOptionsPage" | "runtime.getPlatformInfo" | "runtime.reload" | "runtime.setUninstallURL" => {
            R::ExtensionPagesOnly(None)
        },
        "storage.get" | "storage.set" | "storage.remove" | "storage.clear" | "storage.getBytesInUse" => R::Api(P::Storage),
        "tabs.query" | "tabs.get" | "tabs.create" | "tabs.update" | "tabs.remove" | "tabs.reload" | "tabs.sendMessage"
        | "tabs.getCurrent" | "tabs.goBack" | "tabs.goForward" => R::ExtensionPagesOnly(None),
        "scripting.executeScript" | "scripting.insertCSS" | "scripting.removeCSS" => R::ExtensionPagesOnly(Some(P::Scripting)),
        "dnr.updateDynamicRules" | "dnr.getDynamicRules" | "dnr.updateSessionRules" | "dnr.getSessionRules"
        | "dnr.updateEnabledRulesets" | "dnr.getEnabledRulesets" | "dnr.isRegexSupported" | "dnr.getAvailableStaticRuleCount" => {
            R::AnyOf(P::DeclarativeNetRequest, P::DeclarativeNetRequestWithHostAccess)
        },
        "action.setBadgeText" | "action.getBadgeText" | "action.setBadgeBackgroundColor" | "action.getBadgeBackgroundColor"
        | "action.setTitle" | "action.getTitle" | "action.setPopup" | "action.getPopup" | "action.enable" | "action.disable"
        | "action.isEnabled" | "action.setIcon" | "action.openPopup" => R::ExtensionPagesOnly(None),
        "contextMenus.create" | "contextMenus.update" | "contextMenus.remove" | "contextMenus.removeAll" => {
            R::ExtensionPagesOnly(Some(P::ContextMenus))
        },
        "alarms.create" | "alarms.get" | "alarms.getAll" | "alarms.clear" | "alarms.clearAll" => {
            R::ExtensionPagesOnly(Some(P::Alarms))
        },
        "permissions.contains" | "permissions.getAll" | "permissions.request" | "permissions.remove" => {
            R::ExtensionPagesOnly(None)
        },
        _ => R::Unsupported,
    }
}

/// What the user has granted an extension. Persisted with the extension record.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Granted {
    pub apis: BTreeSet<String>,
    pub hosts: Vec<String>,
}

impl Granted {
    pub fn has_api(&self, p: ApiPermission) -> bool {
        self.apis.contains(p.name())
    }

    pub fn host_patterns(&self) -> PatternSet {
        PatternSet(self.hosts.iter().filter_map(|h| MatchPattern::parse(h).ok()).collect())
    }

    pub fn grant_api(&mut self, p: ApiPermission) {
        self.apis.insert(p.name().to_owned());
    }

    pub fn grant_host(&mut self, pattern: &MatchPattern) {
        if !self.hosts.iter().any(|h| h == pattern.as_str()) {
            self.hosts.push(pattern.as_str().to_owned());
        }
    }

    pub fn revoke_host(&mut self, pattern: &str) {
        self.hosts.retain(|h| h != pattern);
    }

    pub fn revoke_api(&mut self, p: ApiPermission) {
        self.apis.remove(p.name());
    }
}

/// Temporary `activeTab` grants: tab id → origin pattern.
#[derive(Clone, Debug, Default)]
pub struct ActiveTabGrants(BTreeMap<u64, MatchPattern>);

impl ActiveTabGrants {
    pub fn grant(&mut self, tab: u64, url: &Url) {
        if let Some(p) = MatchPattern::for_origin(url) {
            self.0.insert(tab, p);
        }
    }

    /// Called on every top-level navigation: the grant survives same-origin navigations only.
    pub fn on_navigate(&mut self, tab: u64, url: &Url) {
        if self.0.get(&tab).is_some_and(|p| !p.matches(url)) {
            self.0.remove(&tab);
        }
    }

    pub fn on_close(&mut self, tab: u64) {
        self.0.remove(&tab);
    }

    pub fn allows(&self, tab: u64, url: &Url) -> bool {
        self.0.get(&tab).is_some_and(|p| p.matches(url))
    }

    pub fn tabs(&self) -> impl Iterator<Item = u64> + '_ {
        self.0.keys().copied()
    }
}

/// Host access decision: granted host patterns, or an `activeTab` grant for this tab.
pub fn can_access(granted_hosts: &PatternSet, active: &ActiveTabGrants, tab: Option<u64>, url: &Url) -> bool {
    granted_hosts.matches(url) || tab.is_some_and(|t| active.allows(t, url))
}

/// Lines for the install / permission-request consent prompt.
pub fn consent_lines(apis: &[ApiPermission], hosts: &PatternSet) -> Vec<String> {
    let mut lines = Vec::new();
    if hosts.iter().any(MatchPattern::matches_all_hosts) {
        lines.push("Read and change all your data on all websites".to_owned());
    } else {
        let names: Vec<String> = hosts.iter().map(host_label).collect::<BTreeSet<_>>().into_iter().collect();
        match names.len() {
            0 => {},
            1..=4 => lines.push(format!("Read and change your data on {}", names.join(", "))),
            n => lines.push(format!("Read and change your data on {} and {} other sites", names[..3].join(", "), n - 3)),
        }
    }
    for a in apis {
        if let Some(w) = a.warning() {
            if !lines.iter().any(|l| l == w) {
                lines.push(w.to_owned());
            }
        }
    }
    lines
}

fn host_label(p: &MatchPattern) -> String {
    let s = p.as_str();
    let rest = s.split_once("://").map(|(_, r)| r).unwrap_or(s);
    let host = rest.split('/').next().unwrap_or(rest);
    if host.is_empty() { "local files".into() } else { host.replace("*.", "all subdomains of ").to_owned() }
}
