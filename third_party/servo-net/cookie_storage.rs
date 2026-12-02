/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Implementation of cookie storage as specified in
//! <http://tools.ietf.org/html/rfc6265>

use std::cmp::Ordering;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::net::IpAddr;
use std::time::SystemTime;

use cookie::Cookie;
use itertools::Itertools;
use log::info;
use malloc_size_of_derive::MallocSizeOf;
use net_traits::pub_domains::reg_suffix;
use net_traits::{CookieSource, SiteDescriptor};
use serde::{Deserialize, Serialize};
use servo_url::ServoUrl;

use crate::cookie::ServoCookie;

#[derive(Clone, Debug, Deserialize, Serialize, MallocSizeOf)]
pub struct CookieStorage {
    version: u32,
    cookies_map: HashMap<String, Vec<ServoCookie>>,
    max_per_host: usize,
    /// Tern patch: third-party cookie policy (set by the embedder, not persisted).
    #[serde(skip, default)]
    third_party: ThirdPartyPolicy,
}

/// Tern patch: third-party cookie policy.
///
/// A request is third-party when its URL's site differs from the top-level site of the
/// document (or worker) it belongs to (`Request::client.network_partition_key`); top-level
/// navigations are first-party. With `block` set, third-party requests neither send nor store
/// unpartitioned cookies (unless the top-level site is in `allowed_on`); CHIPS `Partitioned`
/// cookies always work, keyed by the top-level site.
#[derive(Clone, Debug, MallocSizeOf)]
pub struct ThirdPartyPolicy {
    pub block: bool,
    /// Top-level sites (ASCII serialization) where third-party cookies are allowed.
    pub allowed_on: std::collections::HashSet<String>,
}

impl Default for ThirdPartyPolicy {
    fn default() -> Self {
        Self { block: true, allowed_on: Default::default() }
    }
}

/// Tern patch: the cookie context of one access (see [`ThirdPartyPolicy`]).
#[derive(Clone, Debug, PartialEq)]
pub enum CookieContext {
    /// Same site as the top-level document (or a top-level navigation). Holds that site.
    FirstParty(String),
    /// Cross-site to the top-level document. Holds the top-level site.
    ThirdParty(String),
}

impl CookieContext {
    /// `top_site` is the request's network partition key; `None` means first-party.
    pub fn new(url: &ServoUrl, top_site: Option<&net_traits::pub_domains::Site>) -> Self {
        let own = net_traits::pub_domains::Site::from_origin(&url.origin());
        match top_site {
            Some(top) if *top != own => CookieContext::ThirdParty(site_key(top)),
            _ => CookieContext::FirstParty(site_key(&own)),
        }
    }

    /// The partition a `Partitioned` cookie set in this context belongs to.
    fn partition(&self) -> &str {
        match self {
            CookieContext::FirstParty(site) | CookieContext::ThirdParty(site) => site,
        }
    }
}

pub use net_traits::pub_domains::site_key;

#[derive(Debug)]
pub enum RemoveCookieError {
    Overlapping,
    NonHTTP,
}

impl CookieStorage {
    pub fn new(max_cookies: usize) -> CookieStorage {
        CookieStorage {
            version: 1,
            cookies_map: HashMap::new(),
            max_per_host: max_cookies,
            third_party: ThirdPartyPolicy::default(),
        }
    }

    /// Tern patch: replace the third-party cookie policy.
    pub fn set_third_party_policy(&mut self, policy: ThirdPartyPolicy) {
        self.third_party = policy;
    }

    /// Tern patch: whether unpartitioned cookies are usable in `context`.
    fn unpartitioned_allowed(&self, context: &CookieContext) -> bool {
        match context {
            CookieContext::FirstParty(_) => true,
            CookieContext::ThirdParty(top) => !self.third_party.block || self.third_party.allowed_on.contains(top),
        }
    }

    /// Tern patch: whether a stored cookie is visible in `context`.
    fn visible_in(&self, cookie: &ServoCookie, context: &CookieContext) -> bool {
        match &cookie.partition_key {
            None => self.unpartitioned_allowed(context),
            Some(key) => key == context.partition(),
        }
    }

    /// Tern patch: store a cookie set in `context` (from a response or `document.cookie`).
    /// `Partitioned` cookies (which must be `Secure`) are keyed by the context's partition;
    /// unpartitioned ones are dropped where third-party cookies are blocked.
    pub fn push_in(&mut self, mut cookie: ServoCookie, url: &ServoUrl, source: CookieSource, context: &CookieContext) {
        if cookie.cookie.partitioned().unwrap_or(false) {
            if !cookie.cookie.secure().unwrap_or(false) {
                return;
            }
            cookie.partition_key = Some(context.partition().to_owned());
        } else if !self.unpartitioned_allowed(context) {
            info!("tern: blocked third-party cookie {} for {}", cookie.cookie.name(), url);
            return;
        }
        self.push(cookie, url, source);
    }

    /// Tern patch: `cookies_for_url` in `context`.
    pub fn cookies_for_url_in(&mut self, url: &ServoUrl, source: CookieSource, context: &CookieContext) -> Option<String> {
        let list: Vec<String> = self
            .cookies_data_for_url_in(url, source, context.clone())
            .map(|c| format!("{}={}", c.name(), c.value()))
            .collect();
        if list.is_empty() { None } else { Some(list.join("; ")) }
    }

    /// Tern patch: `cookies_data_for_url` in `context`.
    pub fn cookies_data_for_url_in<'a>(
        &'a mut self,
        url: &'a ServoUrl,
        source: CookieSource,
        context: CookieContext,
    ) -> impl Iterator<Item = cookie::Cookie<'static>> + 'a {
        let domain = reg_host(url.host_str().unwrap_or(""));
        let visible: Vec<bool> = self
            .cookies_map
            .get(&domain)
            .map(|cookies| cookies.iter().map(|c| self.visible_in(c, &context)).collect())
            .unwrap_or_default();
        let cookies = self.cookies_map.entry(domain).or_default();
        cookies
            .iter_mut()
            .zip(visible)
            .filter(move |(c, visible)| *visible && c.appropriate_for_url(url, source))
            .map(|(c, _)| c)
            .sorted_by(|a: &&mut ServoCookie, b: &&mut ServoCookie| CookieStorage::cookie_comparator(a, b))
            .map(|c| {
                c.touch();
                c.cookie.clone()
            })
    }

    // http://tools.ietf.org/html/rfc6265#section-5.3
    pub fn remove(
        &mut self,
        cookie: &ServoCookie,
        url: &ServoUrl,
        source: CookieSource,
    ) -> Result<Option<ServoCookie>, RemoveCookieError> {
        let domain = reg_host(cookie.cookie.domain().as_ref().unwrap_or(&""));
        let cookies = self.cookies_map.entry(domain).or_default();

        // https://www.ietf.org/id/draft-ietf-httpbis-cookie-alone-01.txt Step 2
        if !cookie.cookie.secure().unwrap_or(false) && !url.is_secure_scheme() {
            let new_domain = cookie.cookie.domain().as_ref().unwrap().to_owned();
            let new_path = cookie.cookie.path().as_ref().unwrap().to_owned();

            let any_overlapping = cookies.iter().any(|c| {
                let existing_domain = c.cookie.domain().as_ref().unwrap().to_owned();
                let existing_path = c.cookie.path().as_ref().unwrap().to_owned();

                c.cookie.name() == cookie.cookie.name() &&
                    c.cookie.secure().unwrap_or(false) &&
                    (ServoCookie::domain_match(new_domain, existing_domain) ||
                        ServoCookie::domain_match(existing_domain, new_domain)) &&
                    ServoCookie::path_match(new_path, existing_path)
            });

            if any_overlapping {
                return Err(RemoveCookieError::Overlapping);
            }
        }

        // Step 11.1
        let position = cookies.iter().position(|c| {
            c.cookie.domain() == cookie.cookie.domain() &&
                c.cookie.path() == cookie.cookie.path() &&
                c.cookie.name() == cookie.cookie.name() &&
                // Tern patch: a partitioned cookie only replaces one in the same partition.
                c.partition_key == cookie.partition_key
        });

        if let Some(ind) = position {
            // Step 11.4
            let c = cookies.remove(ind);

            // http://tools.ietf.org/html/rfc6265#section-5.3 step 11.2
            if c.cookie.http_only().unwrap_or(false) && source == CookieSource::NonHTTP {
                // Undo the removal.
                cookies.push(c);
                Err(RemoveCookieError::NonHTTP)
            } else {
                Ok(Some(c))
            }
        } else {
            Ok(None)
        }
    }

    pub fn delete_cookies_for_sites(&mut self, sites: &Vec<String>) {
        // Note: We assume the number of sites is smaller than the number of
        // entries in the cookies map. If this assumption stops holding in
        // practice, this implementation can be revised to use `retain`
        // together with a temporary `HashSet` of sites.
        for site in sites {
            // TODO: We currently mark cookies as expired instead of removing
            // them immediately (same behavior as in the functions below).
            // This is safe because higher-level cookie accessors always call
            // `remove_expired_cookies_for_url` / `remove_all_expired_cookies`.
            // Consider whether we should instead delete the entries directly.
            if let Some(cookies) = self.cookies_map.get_mut(site) {
                for cookie in cookies.iter_mut() {
                    cookie.set_expiry_time_in_past();
                }
            }
        }
    }

    pub fn clear_session_cookies(&mut self) {
        self.cookies_map
            .values_mut()
            .flat_map(|cookies| cookies.iter_mut())
            .filter(|cookie| !cookie.persistent)
            .for_each(|cookie| cookie.set_expiry_time_in_past());
    }

    pub fn clear_storage(&mut self, url: Option<&ServoUrl>) {
        if let Some(url) = url {
            let domain = reg_host(url.host_str().unwrap_or(""));
            if let Some(cookies) = self.cookies_map.get_mut(&domain) {
                for cookie in cookies.iter_mut() {
                    cookie.set_expiry_time_in_past();
                }
            }
        } else {
            self.cookies_map.clear();
        }
    }

    pub fn delete_cookie_with_name(&mut self, url: &ServoUrl, name: String) {
        let domain = reg_host(url.host_str().unwrap_or(""));
        if let Some(cookies) = self.cookies_map.get_mut(&domain) {
            for cookie in cookies.iter_mut() {
                if cookie.cookie.name() == name {
                    cookie.set_expiry_time_in_past();
                }
            }
        }
    }

    // http://tools.ietf.org/html/rfc6265#section-5.3
    pub fn push(&mut self, mut cookie: ServoCookie, url: &ServoUrl, source: CookieSource) {
        // https://www.ietf.org/id/draft-ietf-httpbis-cookie-alone-01.txt Step 1
        if cookie.cookie.secure().unwrap_or(false) && !url.is_secure_scheme() {
            return;
        }

        let old_cookie = self.remove(&cookie, url, source);
        if old_cookie.is_err() {
            // This new cookie is not allowed to overwrite an existing one.
            return;
        }

        // Step 11
        if let Some(old_cookie) = old_cookie.unwrap() {
            // Step 11.3
            cookie.creation_time = old_cookie.creation_time;
        }

        // Backport of servo/servo#49843 (22b793144b): an already-expired cookie is never
        // stored. Setting one is how sites delete cookies, and the existing cookie (if any) has
        // already been removed above.
        if is_cookie_expired(&cookie) {
            return;
        }

        // Step 12
        let domain = reg_host(cookie.cookie.domain().as_ref().unwrap_or(&""));
        let cookies = self.cookies_map.entry(domain).or_default();

        if cookies.len() == self.max_per_host {
            let old_len = cookies.len();
            cookies.retain(|c| !is_cookie_expired(c));
            let new_len = cookies.len();

            // https://www.ietf.org/id/draft-ietf-httpbis-cookie-alone-01.txt
            if new_len == old_len &&
                !evict_one_cookie(cookie.cookie.secure().unwrap_or(false), cookies)
            {
                return;
            }
        }
        cookies.push(cookie);
    }

    pub fn cookie_comparator(a: &ServoCookie, b: &ServoCookie) -> Ordering {
        let a_path_len = a.cookie.path().as_ref().map_or(0, |p| p.len());
        let b_path_len = b.cookie.path().as_ref().map_or(0, |p| p.len());
        match a_path_len.cmp(&b_path_len) {
            Ordering::Equal => a.creation_time.cmp(&b.creation_time),
            // Ensure that longer paths are sorted earlier than shorter paths
            Ordering::Greater => Ordering::Less,
            Ordering::Less => Ordering::Greater,
        }
    }

    pub fn remove_expired_cookies_for_url(&mut self, url: &ServoUrl) {
        let domain = reg_host(url.host_str().unwrap_or(""));
        if let Entry::Occupied(mut entry) = self.cookies_map.entry(domain) {
            let cookies = entry.get_mut();
            cookies.retain(|c| !is_cookie_expired(c));
            if cookies.is_empty() {
                entry.remove_entry();
            }
        }
    }

    pub fn remove_all_expired_cookies(&mut self) {
        self.cookies_map.retain(|_, cookies| {
            cookies.retain(|c| !is_cookie_expired(c));
            !cookies.is_empty()
        });
    }

    // http://tools.ietf.org/html/rfc6265#section-5.4
    pub fn cookies_for_url(&mut self, url: &ServoUrl, source: CookieSource) -> Option<String> {
        // Let cookie-list be the set of cookies from the cookie store
        let cookie_list = self.cookies_data_for_url(url, source);

        let reducer = |acc: String, cookie: Cookie<'static>| -> String {
            // Serialize the cookie-list into a cookie-string by processing each cookie in the cookie-list in order:
            // If the cookies' name is not empty, output the cookie's name followed by the %x3D ("=") character.
            // If the cookies' value is not empty, output the cookie's value.
            // If there is an unprocessed cookie in the cookie-list, output the characters %x3B and %x20 ("; ").
            // Security: the above steps allow for "nameless" cookies which have proved to be a security footgun
            // especially with the new cookie name prefix proposals
            (match acc.len() {
                0 => acc,
                _ => acc + "; ",
            }) + cookie.name() +
                "=" +
                cookie.value()
        };

        // Serialize the cookie-list into a cookie-string by processing each cookie in the cookie-list in order
        let result = cookie_list.fold(String::new(), reducer);

        info!(" === COOKIES SENT: {}", result);
        match result.len() {
            0 => None,
            _ => Some(result),
        }
    }

    /// <https://cookiestore.spec.whatwg.org/#query-cookies>
    pub fn query_cookies(&mut self, url: &ServoUrl, name: Option<String>) -> Vec<Cookie<'static>> {
        // 1. Retrieve cookie-list given request-uri and "non-HTTP" source
        let cookie_list = self.cookies_data_for_url(url, CookieSource::NonHTTP);

        // 3. For each cookie in cookie-list, run these steps:
        // 3.2. If name is given, then run these steps:
        if let Some(name) = name {
            // Let cookieName be the result of running UTF-8 decode without BOM on cookie’s name.
            // If cookieName does not equal name, then continue.
            cookie_list.filter(|cookie| cookie.name() == name).collect()
        } else {
            cookie_list.collect()
        }

        // Note: we do not convert the list into CookieListItem's here, we do that in script to not not have to define
        // the binding types in net.

        // Return list
    }

    pub fn cookies_data_for_url<'a>(
        &'a mut self,
        url: &'a ServoUrl,
        source: CookieSource,
    ) -> impl Iterator<Item = cookie::Cookie<'static>> + 'a {
        // Tern patch: first-party view (unpartitioned cookies and the URL's own partition).
        let context = CookieContext::new(url, None);
        self.cookies_data_for_url_in(url, source, context)
    }

    pub fn cookie_site_descriptors(&self) -> Vec<SiteDescriptor> {
        self.cookies_map
            .keys()
            .cloned()
            .map(SiteDescriptor::new)
            .collect()
    }
}

fn reg_host(url: &str) -> String {
    let host_for_ip_parse = url
        .strip_prefix('[')
        .and_then(|url| url.strip_suffix(']'))
        .unwrap_or(url);
    if let Ok(address) = host_for_ip_parse.parse::<IpAddr>() {
        debug_assert!(address.to_string() == address.to_string().to_lowercase());
        return address.to_string();
    }

    reg_suffix(url).to_lowercase()
}

fn is_cookie_expired(cookie: &ServoCookie) -> bool {
    matches!(cookie.expiry_time, Some(date_time) if date_time <= SystemTime::now())
}

fn evict_one_cookie(is_secure_cookie: bool, cookies: &mut Vec<ServoCookie>) -> bool {
    // Remove non-secure cookie with oldest access time
    let oldest_accessed = get_oldest_accessed(false, cookies);

    if let Some((index, _)) = oldest_accessed {
        cookies.remove(index);
    } else {
        // All secure cookies were found
        if !is_secure_cookie {
            return false;
        }
        let oldest_accessed = get_oldest_accessed(true, cookies);
        if let Some((index, _)) = oldest_accessed {
            cookies.remove(index);
        }
    }
    true
}

fn get_oldest_accessed(
    is_secure_cookie: bool,
    cookies: &mut [ServoCookie],
) -> Option<(usize, SystemTime)> {
    let mut oldest_accessed = None;
    for (i, c) in cookies.iter().enumerate() {
        if (c.cookie.secure().unwrap_or(false) == is_secure_cookie) &&
            oldest_accessed
                .as_ref()
                .is_none_or(|(_, current_oldest_time)| c.last_access < *current_oldest_time)
        {
            oldest_accessed = Some((i, c.last_access));
        }
    }
    oldest_accessed
}

