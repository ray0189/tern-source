//! Site permissions: which features Tern can grant, the remembered per-origin decisions, and
//! desktop notifications.
//!
//! A page asks through Servo (`request_permission`); Tern answers immediately from a stored
//! decision, denies features it has no backend for, and otherwise shows the permission sheet.
//! Stored decisions are the Permissions API's permission store: Servo asks
//! `query_permission` before reporting "prompt" to `navigator.permissions.query`,
//! `Notification.permission` and the request algorithms (Tern's servo patch).

use std::collections::{HashMap, HashSet};

use servo::{PermissionFeature, WebViewId};
use tern_store::Profile;
use url::Url;

/// The stable name of a feature (the Permissions API `PermissionName`), used as the storage key.
pub fn key(feature: PermissionFeature) -> &'static str {
    match feature {
        PermissionFeature::Geolocation => "geolocation",
        PermissionFeature::Notifications => "notifications",
        PermissionFeature::Push => "push",
        PermissionFeature::Midi => "midi",
        PermissionFeature::Camera => "camera",
        PermissionFeature::Microphone => "microphone",
        PermissionFeature::Speaker => "speaker",
        PermissionFeature::DeviceInfo => "device-info",
        PermissionFeature::BackgroundSync => "background-sync",
        PermissionFeature::Bluetooth => "bluetooth",
        PermissionFeature::PersistentStorage => "persistent-storage",
        PermissionFeature::ScreenWakeLock(_) => "screen-wake-lock",
        PermissionFeature::Gamepad => "gamepad",
    }
}

/// What the sheet and Settings say the site wants to do.
pub fn describe(key: &str) -> &'static str {
    match key {
        "persistent-storage" => "Keep its data on this device (not cleared automatically when space runs low)",
        "notifications" => "Show desktop notifications",
        "geolocation" => "Know your location",
        "camera" => "Use your camera",
        "microphone" => "Use your microphone",
        "midi" => "Use MIDI devices",
        "screen-wake-lock" => "Keep the screen on",
        _ => "Use a device feature",
    }
}

/// Short name for the Settings list.
pub fn title(key: &str) -> &'static str {
    match key {
        "persistent-storage" => "Persistent storage",
        "notifications" => "Notifications",
        "geolocation" => "Location",
        "camera" => "Camera",
        "microphone" => "Microphone",
        _ => "Other",
    }
}

/// Features Tern can really provide, and so may prompt for. Everything else is denied without
/// a prompt (and reported as "denied" by the Permissions API): no camera/microphone capture,
/// no location provider, no MIDI/Bluetooth/wake-lock backend.
pub fn supported(feature: PermissionFeature) -> bool {
    match feature {
        PermissionFeature::PersistentStorage => true,
        PermissionFeature::Notifications => servo::prefs::get().dom_notification_enabled,
        _ => false,
    }
}

/// `https://example.com:8443` -> `example.com:8443` for display. Ports stay, so a prompt never
/// hides which server is asking.
pub fn display_origin(origin: &str) -> String {
    match Url::parse(origin) {
        Ok(u) if u.host_str().is_some() => match u.port() {
            Some(p) => format!("{}:{p}", u.host_str().unwrap_or("")),
            None => u.host_str().unwrap_or("").to_owned(),
        },
        _ => origin.to_owned(),
    }
}

/// The ASCII-serialized origin of a URL (`null` for opaque origins).
pub fn origin_of(url: &str) -> String {
    Url::parse(url).map(|u| u.origin().ascii_serialization()).unwrap_or_else(|_| "null".into())
}

/// Remembered decisions, shared by the browser (writes) and the Servo delegate (synchronous
/// answers to the engine's permission-store queries).
#[derive(Default)]
pub struct Decisions {
    stored: HashMap<(String, String), bool>,
    /// WebViews in which notifications were granted (by a prompt or a stored decision the
    /// engine looked up). The embedder refuses `show_notification` from any other WebView, so a
    /// misbehaving content process cannot post notifications on its own.
    notifications_granted: HashSet<WebViewId>,
}

impl Decisions {
    pub fn load(profile: &Profile) -> Self {
        let stored = profile
            .site_permissions()
            .unwrap_or_default()
            .into_iter()
            .map(|e| ((e.origin, e.permission), e.allow))
            .collect();
        Self { stored, notifications_granted: HashSet::new() }
    }

    /// The engine's permission-store lookup. Unsupported features are always denied.
    ///
    /// `origin` comes from the content process, so it is only trusted when it equals the tab's
    /// top-level origin (`top_origin`, which the browser tracks itself): a request claiming any
    /// other origin (a cross-origin iframe, or a compromised renderer naming a site the user
    /// granted) is denied and never reads another site's decision.
    pub fn query(&mut self, webview: WebViewId, feature: PermissionFeature, origin: &str, top_origin: &str) -> Option<bool> {
        if !supported(feature) || origin != top_origin {
            return Some(false);
        }
        let decision = self.get(origin, key(feature));
        if decision == Some(true) && matches!(feature, PermissionFeature::Notifications) {
            self.notifications_granted.insert(webview);
        }
        decision
    }

    pub fn get(&self, origin: &str, key: &str) -> Option<bool> {
        self.stored.get(&(origin.to_owned(), key.to_owned())).copied()
    }

    pub fn set(&mut self, origin: &str, key: &str, allow: bool) {
        self.stored.insert((origin.to_owned(), key.to_owned()), allow);
    }

    pub fn remove(&mut self, origin: &str, key: &str) {
        self.stored.remove(&(origin.to_owned(), key.to_owned()));
        if key == "notifications" {
            // Pages may still hold a granted answer for this document; stop showing theirs.
            self.notifications_granted.clear();
        }
    }

    pub fn note_granted(&mut self, webview: WebViewId, key: &str) {
        if key == "notifications" {
            self.notifications_granted.insert(webview);
        }
    }

    pub fn may_notify(&self, webview: WebViewId) -> bool {
        self.notifications_granted.contains(&webview)
    }
}

/// Show a desktop notification (D-Bus `org.freedesktop.Notifications` on Linux, Notification
/// Center on macOS). Runs on a worker thread: the D-Bus round trip must not stall the UI.
pub fn show_desktop_notification(site: String, title: String, body: String) {
    std::thread::Builder::new()
        .name("tern-notify".into())
        .spawn(move || {
            let mut n = notify_rust::Notification::new();
            // The site is always named, so a page cannot pose as another app or site.
            n.summary(&title).body(&body).appname("Tern");
            #[cfg(target_os = "macos")]
            n.subtitle(&site);
            #[cfg(not(target_os = "macos"))]
            n.body(&if body.is_empty() { site.clone() } else { format!("{site}\n{body}") });
            if let Err(e) = n.show() {
                eprintln!("tern: desktop notification from {site} failed: {e}");
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_display_with_ports() {
        assert_eq!(display_origin("https://example.com"), "example.com");
        assert_eq!(display_origin("http://127.0.0.1:8790"), "127.0.0.1:8790");
        assert_eq!(display_origin("null"), "null");
        assert_eq!(origin_of("http://127.0.0.1:8790/a?b"), "http://127.0.0.1:8790");
        assert_eq!(origin_of("data:text/html,x"), "null");
    }

    #[test]
    fn keys_match_permission_names() {
        assert_eq!(key(PermissionFeature::PersistentStorage), "persistent-storage");
        assert_eq!(key(PermissionFeature::Notifications), "notifications");
        assert!(supported(PermissionFeature::PersistentStorage));
        assert!(!supported(PermissionFeature::Camera));
        assert!(!supported(PermissionFeature::Geolocation));
    }

    #[test]
    fn decisions_store_and_revoke() {
        let mut d = Decisions::default();
        assert_eq!(d.get("https://a.test", "persistent-storage"), None);
        d.set("https://a.test", "persistent-storage", true);
        assert_eq!(d.get("https://a.test", "persistent-storage"), Some(true));
        assert_eq!(d.get("https://b.test", "persistent-storage"), None, "decisions are per origin");
        d.remove("https://a.test", "persistent-storage");
        assert_eq!(d.get("https://a.test", "persistent-storage"), None);
    }
}
