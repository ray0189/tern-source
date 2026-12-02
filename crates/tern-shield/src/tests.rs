use super::*;

const PAGE: &str = "https://news.example.org/article";

fn shield() -> Shield {
    Shield::in_memory(ShieldConfig::default())
}

#[test]
fn blocks_known_ad_network_from_builtin_list() {
    let mut s = shield();
    let v = s.check("https://securepubads.g.doubleclick.net/tag/js/gpt.js", PAGE, ResourceType::Script);
    assert!(v.is_block(), "{v:?}");
    assert_eq!(s.stats().session_blocked, 1);
    assert_eq!(s.stats().site("news.example.org").unwrap().blocked, 1);
}

#[test]
fn allows_ordinary_first_party_content() {
    let mut s = shield();
    assert_eq!(s.check("https://news.example.org/style.css", PAGE, ResourceType::Stylesheet), Verdict::Allow);
    assert_eq!(s.check("https://cdn.example.org/app.js", PAGE, ResourceType::Script), Verdict::Allow);
}

#[test]
fn never_blocks_top_level_document() {
    let mut s = shield();
    let v = s.check("https://doubleclick.net/", "https://doubleclick.net/", ResourceType::Document);
    assert_eq!(v, Verdict::Allow);
}

#[test]
fn site_allow_override_disables_blocking_including_subdomains() {
    let mut s = shield();
    s.set_site_mode("https://example.org/", SiteMode::Allow);
    let v = s.check("https://www.google-analytics.com/analytics.js", PAGE, ResourceType::Script);
    assert_eq!(v, Verdict::Allow);
    assert_eq!(s.site_mode(PAGE), SiteMode::Allow);
    s.set_site_mode("example.org", SiteMode::Default);
    assert!(s.check("https://www.google-analytics.com/analytics.js", PAGE, ResourceType::Script).is_block());
}

#[test]
fn protection_off_allows_everything() {
    let mut s = shield();
    s.set_protection(Protection::Off);
    assert_eq!(s.check("https://doubleclick.net/ad.js", PAGE, ResourceType::Script), Verdict::Allow);
}

#[test]
fn custom_filters_block_and_except() {
    let mut s = shield();
    assert_eq!(s.check("https://cdn.example.org/promo/banner.png", PAGE, ResourceType::Image), Verdict::Allow);
    let n = s.set_custom_filters("! my rules\n/promo/banner\n@@||doubleclick.net/allowed^\n");
    assert_eq!(n, 2);
    assert!(s.check("https://cdn.example.org/promo/banner.png", PAGE, ResourceType::Image).is_block());
    assert_eq!(s.check("https://doubleclick.net/allowed/x.js", PAGE, ResourceType::Script), Verdict::Allow);
}

#[test]
fn third_party_option_respected() {
    let mut s = shield();
    // googletagmanager is listed $third-party: allowed on its own site, blocked elsewhere.
    assert_eq!(
        s.check("https://www.googletagmanager.com/gtm.js", "https://www.googletagmanager.com/", ResourceType::Script),
        Verdict::Allow
    );
    assert!(s.check("https://www.googletagmanager.com/gtm.js", PAGE, ResourceType::Script).is_block());
}

#[test]
fn aggressive_blocks_tracker_hosts_for_other_types() {
    let mut s = shield();
    // A tracker host that only has a script-typed rule.
    s.set_custom_filters("||tracker.test^$script");
    assert_eq!(s.check("https://tracker.test/pixel.gif", PAGE, ResourceType::Image), Verdict::Allow);
    s.set_protection(Protection::Aggressive);
    assert!(s.check("https://tracker.test/pixel.gif", PAGE, ResourceType::Image).is_block());
}

#[test]
fn cosmetic_css_contains_generic_selectors() {
    let s = shield();
    let css = s.cosmetic_css(PAGE).expect("css");
    assert!(css.contains("div-gpt-ad"), "{css}");
    let generic = s.generic_selectors(PAGE, &["adsbygoogle".into(), "story".into()], &[]);
    assert!(generic.iter().any(|g| g.contains("adsbygoogle")), "{generic:?}");
}

#[test]
fn engine_cache_round_trip_and_invalidation() {
    let dir = tempfile::tempdir().unwrap();
    let paths = ShieldPaths::new(dir.path());
    {
        let mut s = Shield::open(paths.clone());
        assert!(!s.engine_info().from_cache);
        s.set_custom_filters("||cached-rule.test^");
        s.check("https://doubleclick.net/x.js", PAGE, ResourceType::Script);
        s.save_stats();
    }
    let mut s = Shield::open(paths.clone());
    assert!(s.engine_info().from_cache, "second launch should use cached engine");
    assert!(s.check("https://cached-rule.test/a.js", PAGE, ResourceType::Script).is_block());
    assert_eq!(s.stats().total_blocked, 2);
    assert_eq!(s.stats().session_blocked, 1);

    // Installing a list changes the inputs and must invalidate the cache.
    s.install_list("easylist", "||from-list.test^\n").unwrap();
    drop(s);
    let mut s = Shield::open(paths);
    assert!(!s.engine_info().from_cache);
    assert!(s.check("https://from-list.test/a.js", PAGE, ResourceType::Script).is_block());
}

#[test]
fn site_key_normalises() {
    assert_eq!(site_key("https://WWW.Example.com/path?q"), "example.com");
    assert_eq!(site_key("example.com"), "example.com");
}

#[test]
fn list_level_selection() {
    let mut s = shield();
    let standard: Vec<_> = s.active_lists().iter().map(|l| l.id).collect();
    assert!(standard.contains(&"easylist") && !standard.contains(&"fanboy-annoyance"));
    s.set_protection(Protection::Aggressive);
    assert!(s.active_lists().iter().any(|l| l.id == "fanboy-annoyance"));
    s.set_list_enabled("easylist", false);
    assert!(!s.active_lists().iter().any(|l| l.id == "easylist"));
}

#[test]
fn rebuild_job_runs_on_another_thread() {
    let mut s = shield();
    s.config.custom_filters = vec!["||threaded.test^".into()];
    let job = s.rebuild_job();
    let built = std::thread::spawn(move || job.run()).join().unwrap();
    s.apply_rebuild(built);
    assert!(s.check("https://threaded.test/x.js", PAGE, ResourceType::Script).is_block());
}
