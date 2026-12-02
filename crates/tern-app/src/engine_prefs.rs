//! Servo preferences Tern runs with.
//!
//! Servo ships many web-platform features behind preferences that default to off. Tern turns a
//! feature on only after measuring it (WPT pass rate before/after plus real-site runs, see
//! docs/TEST-RESULTS.md); each entry below records why. `TERN_PREFS="name=value,..."` overrides
//! any preference for testing (values: true/false/integer/float/string).

use servo::Preferences;

/// Features enabled on top of Servo's defaults.
///
/// Evidence: WPT baseline2 vs fixed (2026-11-24, docs/TEST-RESULTS.md), same 3,735 files, 0
/// crashes in both runs. All five are in upstream servoshell's EXPERIMENTAL_PREFS list.
/// Not enabled (no measurement yet): dom_webgl2_enabled, dom_offscreen_canvas_enabled,
/// (none pending).
pub const ENABLED: &[(&str, &str)] = &[
    ("dom_indexeddb_enabled", "WPT IndexedDB 32 -> 2,263 passing subtests; e2e persistence across restart"),
    ("dom_intersection_observer_enabled", "WPT intersection-observer 5 -> 291 passing; YouTube player init requires it"),
    ("dom_fontface_enabled", "WPT css-font-loading 14 -> 54 passing"),
    ("dom_permissions_enabled", "WPT permissions 42 -> 104 passing (navigator.permissions); decisions from the permission sheet / site store (2026-11-27)"),
    ("dom_notification_enabled", "Backed by desktop notifications (permissions.rs) behind the permission sheet; tests/e2e/core.py perm.* (2026-11-27, Linux; WPT notifications not yet measured)"),
    ("dom_storage_manager_api_enabled", "WPT storage 52 -> 91 passing (navigator.storage)"),
    ("dom_serviceworker_enabled", "Tern's service worker implementation (registration, fetch interception, clients, persistence; PATCHES.md); e2e sw.*, core + extended site matrix (2026-11-30)"),
    ("layout_css_container_queries_enabled", "CSS container queries with Tern's container sizing (style -> layout -> restyle; PATCHES.md); Google results layout, WPT css/css-conditional/container-queries (2026-12-01)"),
    ("dom_adoptedstylesheet_enabled", "WPT css/cssom 3,751 -> 3,795 passing, 0 regressions (with Tern's styleSheets/baseURL fixes); GitHub's web components need it (2026-11-25)"),
];

/// Style-system (Stylo) features that Servo does not expose as preferences. Must run in every
/// process that computes style (browser and content processes), before style is used.
///
/// - `layout.css.masking.enabled`: `mask-image` and the other `mask-*` properties (CSS
///   Masking). Painted by Tern's servo-layout patch as WebRender image-mask clips.
/// - `layout.css.container-queries.enabled`: `container-type` / `@container` (Tern sizes
///   containers in servo-script; see PATCHES.md).
pub fn enable_style_features() {
    stylo_static_prefs::set_pref!("layout.css.masking.enabled", true);
    // Container queries: Servo copies its preference into stylo only in the browser process;
    // content processes compute style too (see `layout_css_container_queries_enabled`).
    stylo_static_prefs::set_pref!("layout.css.container-queries.enabled", true);
}

pub fn tern_preferences() -> Preferences {
    let mut overrides: Vec<(String, String)> =
        ENABLED.iter().map(|(k, why)| { let _ = why; (k.to_string(), "true".to_string()) }).collect();
    if let Ok(env) = std::env::var("TERN_PREFS") {
        for item in env.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if let Some((k, v)) = item.split_once('=') {
                overrides.push((k.trim().to_owned(), v.trim().to_owned()));
            }
        }
    }
    apply(Preferences::default(), &overrides)
}

/// Apply `name=value` overrides through serde (Preferences is a flat serialisable struct).
/// Unknown names are reported, never silently ignored.
pub fn apply(prefs: Preferences, overrides: &[(String, String)]) -> Preferences {
    let Ok(serde_json::Value::Object(mut map)) = serde_json::to_value(&prefs) else { return prefs };
    for (k, v) in overrides {
        let Some(slot) = map.get_mut(k) else {
            eprintln!("tern: unknown engine preference {k}");
            continue;
        };
        let value = match slot {
            serde_json::Value::Bool(_) => v.parse::<bool>().ok().map(serde_json::Value::Bool),
            serde_json::Value::Number(_) => serde_json::from_str::<serde_json::Value>(v).ok().filter(|x| x.is_number()),
            serde_json::Value::String(_) => Some(serde_json::Value::String(v.clone())),
            _ => None,
        };
        match value {
            Some(value) => *slot = value,
            None => eprintln!("tern: bad value {v:?} for engine preference {k}"),
        }
    }
    serde_json::from_value(serde_json::Value::Object(map)).unwrap_or(prefs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_apply_by_name_and_unknown_names_are_ignored() {
        let p = apply(
            Preferences::default(),
            &[("dom_indexeddb_enabled".into(), "true".into()), ("no_such_pref".into(), "true".into())],
        );
        assert!(p.dom_indexeddb_enabled);
        assert!(!Preferences::default().dom_indexeddb_enabled);
    }

    #[test]
    fn enabled_list_names_real_preferences() {
        let map = serde_json::to_value(Preferences::default()).unwrap();
        for (name, _) in ENABLED {
            assert!(map.get(name).is_some_and(|v| v.is_boolean()), "{name} is not a boolean preference");
        }
    }
}
