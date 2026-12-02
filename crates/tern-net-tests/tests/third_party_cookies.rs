//! Tern's third-party cookie policy and CHIPS partitioning in the vendored servo-net
//! (`third_party/servo-net/cookie_storage.rs`). Vendored crates are not workspace members,
//! so their tests live here.
use net_traits::CookieSource;
use net_traits::pub_domains::Site;
use servo_url::ServoUrl;

// Links the crate that registers Servo's resource reader (public suffix list).
use servo_default_resources as _;

use net::cookie_storage::{CookieContext, CookieStorage, ThirdPartyPolicy};
use net::cookie::ServoCookie;

fn url(s: &str) -> ServoUrl {
    ServoUrl::parse(s).unwrap()
}

fn site(s: &str) -> Site {
    Site::from_origin(&url(s).origin())
}

fn set(jar: &mut CookieStorage, at: &str, cookie: &str, top: Option<&str>) {
    let u = url(at);
    let ctx = CookieContext::new(&u, top.map(site).as_ref());
    let c = ServoCookie::from_cookie_string(cookie, &u, CookieSource::HTTP).unwrap();
    jar.push_in(c, &u, CookieSource::HTTP, &ctx);
}

fn get(jar: &mut CookieStorage, at: &str, top: Option<&str>) -> String {
    let u = url(at);
    let ctx = CookieContext::new(&u, top.map(site).as_ref());
    jar.cookies_for_url_in(&u, CookieSource::HTTP, &ctx).unwrap_or_default()
}

#[test]
fn third_party_unpartitioned_cookies_are_blocked() {
    let mut jar = CookieStorage::new(150);
    set(&mut jar, "https://tracker.example/", "id=1", None);
    assert_eq!(get(&mut jar, "https://tracker.example/", None), "id=1");
    // Embedded in news.test: neither sent nor stored.
    assert_eq!(get(&mut jar, "https://tracker.example/p", Some("https://news.test/")), "");
    set(&mut jar, "https://tracker.example/", "other=2", Some("https://news.test/"));
    assert_eq!(get(&mut jar, "https://tracker.example/", None), "id=1");
    // Same site (subdomain) is first-party.
    assert_eq!(get(&mut jar, "https://cdn.tracker.example/", Some("https://www.tracker.example/")), "");
    set(&mut jar, "https://www.tracker.example/", "d=1; Domain=tracker.example", None);
    assert_eq!(get(&mut jar, "https://cdn.tracker.example/", Some("https://www.tracker.example/")), "d=1");
}

#[test]
fn partitioned_cookies_are_keyed_by_top_level_site() {
    let mut jar = CookieStorage::new(150);
    set(&mut jar, "https://widget.example/", "chips=a; Secure; Partitioned; SameSite=None", Some("https://a.test/"));
    set(&mut jar, "https://widget.example/", "chips=b; Secure; Partitioned; SameSite=None", Some("https://b.test/"));
    assert_eq!(get(&mut jar, "https://widget.example/", Some("https://a.test/")), "chips=a");
    assert_eq!(get(&mut jar, "https://widget.example/", Some("https://b.test/")), "chips=b");
    // Not visible first-party, and Partitioned without Secure is rejected.
    assert_eq!(get(&mut jar, "https://widget.example/", None), "");
    set(&mut jar, "https://widget.example/", "bad=1; Partitioned", Some("https://a.test/"));
    assert_eq!(get(&mut jar, "https://widget.example/", Some("https://a.test/")), "chips=a");
}

#[test]
fn site_exceptions_and_policy_off() {
    let mut jar = CookieStorage::new(150);
    set(&mut jar, "https://sso.example/", "s=1", None);
    jar.set_third_party_policy(ThirdPartyPolicy {
        block: true,
        allowed_on: ["https://app.test".to_owned()].into_iter().collect(),
    });
    assert_eq!(get(&mut jar, "https://sso.example/", Some("https://app.test/")), "s=1");
    assert_eq!(get(&mut jar, "https://sso.example/", Some("https://other.test/")), "");
    jar.set_third_party_policy(ThirdPartyPolicy { block: false, allowed_on: Default::default() });
    assert_eq!(get(&mut jar, "https://sso.example/", Some("https://other.test/")), "s=1");
}
