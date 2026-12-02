//! `declarativeNetRequest`: rule parsing and matching.
//!
//! Supported actions: `block`, `allow`, `allowAllRequests` (treated as `allow` for the
//! request it matches; Tern does not yet carry it down to the frame's subresources),
//! `upgradeScheme` and `redirect` (`url`, `extensionPath`, `regexSubstitution`).
//! `modifyHeaders` is rejected with a warning: Servo's request interception cannot rewrite
//! headers of a request it lets through.
//!
//! Supported conditions: `urlFilter` (with `||`, `|`, `*`, `^`), `regexFilter`,
//! `isUrlFilterCaseSensitive`, `resourceTypes`/`excludedResourceTypes`,
//! `requestDomains`/`excludedRequestDomains`, `initiatorDomains`/`excludedInitiatorDomains`,
//! `requestMethods`/`excludedRequestMethods`, `domainType`, `tabIds`/`excludedTabIds`.
//! `domainType` compares registrable domains with a last-two-labels approximation (no
//! public-suffix list), so `a.co.uk` and `b.co.uk` count as the same party.

use std::collections::BTreeSet;

use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};
use url::Url;

pub const MAX_STATIC_RULES: usize = 330_000;
pub const MAX_DYNAMIC_RULES: usize = 30_000;
pub const MAX_SESSION_RULES: usize = 5_000;
pub const MAX_REGEX_RULES: usize = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResourceType {
    MainFrame,
    SubFrame,
    Stylesheet,
    Script,
    Image,
    Font,
    Object,
    XmlHttpRequest,
    Ping,
    CspReport,
    Media,
    WebSocket,
    WebTransport,
    WebBundle,
    Other,
}

const TYPES: &[(ResourceType, &str)] = &[
    (ResourceType::MainFrame, "main_frame"),
    (ResourceType::SubFrame, "sub_frame"),
    (ResourceType::Stylesheet, "stylesheet"),
    (ResourceType::Script, "script"),
    (ResourceType::Image, "image"),
    (ResourceType::Font, "font"),
    (ResourceType::Object, "object"),
    (ResourceType::XmlHttpRequest, "xmlhttprequest"),
    (ResourceType::Ping, "ping"),
    (ResourceType::CspReport, "csp_report"),
    (ResourceType::Media, "media"),
    (ResourceType::WebSocket, "websocket"),
    (ResourceType::WebTransport, "webtransport"),
    (ResourceType::WebBundle, "webbundle"),
    (ResourceType::Other, "other"),
];

impl ResourceType {
    pub fn parse(s: &str) -> Option<Self> {
        TYPES.iter().find(|(_, n)| *n == s).map(|(t, _)| *t)
    }
    pub fn name(self) -> &'static str {
        TYPES.iter().find(|(t, _)| *t == self).map(|(_, n)| *n).unwrap_or("other")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Redirect {
    Url(String),
    ExtensionPath(String),
    RegexSubstitution(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuleAction {
    Block,
    Allow,
    AllowAllRequests,
    UpgradeScheme,
    Redirect(Redirect),
}

impl RuleAction {
    /// Chrome's tie-break order within one priority: allow > block > upgrade > redirect.
    fn rank(&self) -> u8 {
        match self {
            RuleAction::Allow | RuleAction::AllowAllRequests => 4,
            RuleAction::Block => 3,
            RuleAction::UpgradeScheme => 2,
            RuleAction::Redirect(_) => 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DomainType {
    FirstParty,
    ThirdParty,
}

#[derive(Clone, Debug)]
enum UrlMatcher {
    Any,
    Filter(Regex),
    Regex(Regex),
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub id: i64,
    pub priority: i64,
    pub action: RuleAction,
    matcher: UrlMatcher,
    resource_types: Option<BTreeSet<ResourceType>>,
    excluded_resource_types: BTreeSet<ResourceType>,
    request_domains: Vec<String>,
    excluded_request_domains: Vec<String>,
    initiator_domains: Vec<String>,
    excluded_initiator_domains: Vec<String>,
    request_methods: Vec<String>,
    excluded_request_methods: Vec<String>,
    domain_type: Option<DomainType>,
    tab_ids: Option<Vec<i64>>,
    excluded_tab_ids: Vec<i64>,
    /// The rule as given, for `getDynamicRules` / `getSessionRules`.
    pub source: Value,
}

/// One request as the matcher sees it.
pub struct RequestInfo<'a> {
    pub url: &'a Url,
    pub initiator: Option<&'a Url>,
    pub resource_type: ResourceType,
    pub method: &'a str,
    pub tab_id: Option<i64>,
}

impl Rule {
    pub fn parse(v: &Value) -> Result<Self, String> {
        let id = v.get("id").and_then(Value::as_i64).filter(|i| *i >= 1).ok_or("rule id must be an integer >= 1")?;
        let err = |m: &str| format!("rule {id}: {m}");
        let priority = match v.get("priority") {
            None => 1,
            Some(p) => p.as_i64().filter(|p| *p >= 1).ok_or_else(|| err("priority must be >= 1"))?,
        };
        let action = v.get("action").ok_or_else(|| err("missing action"))?;
        let action = match action.get("type").and_then(Value::as_str) {
            Some("block") => RuleAction::Block,
            Some("allow") => RuleAction::Allow,
            Some("allowAllRequests") => RuleAction::AllowAllRequests,
            Some("upgradeScheme") => RuleAction::UpgradeScheme,
            Some("redirect") => {
                let r = action.get("redirect").ok_or_else(|| err("redirect action needs 'redirect'"))?;
                if let Some(u) = r.get("url").and_then(Value::as_str) {
                    let parsed = Url::parse(u).map_err(|_| err("redirect.url is not a URL"))?;
                    if parsed.scheme() == "javascript" {
                        return Err(err("javascript: redirects are not allowed"));
                    }
                    RuleAction::Redirect(Redirect::Url(u.into()))
                } else if let Some(p) = r.get("extensionPath").and_then(Value::as_str) {
                    if !p.starts_with('/') {
                        return Err(err("extensionPath must start with '/'"));
                    }
                    RuleAction::Redirect(Redirect::ExtensionPath(p.into()))
                } else if let Some(s) = r.get("regexSubstitution").and_then(Value::as_str) {
                    RuleAction::Redirect(Redirect::RegexSubstitution(s.into()))
                } else {
                    return Err(err("unsupported redirect (transform is not implemented)"));
                }
            },
            Some("modifyHeaders") => return Err(err("modifyHeaders is not supported by Tern")),
            Some(other) => return Err(err(&format!("unknown action type '{other}'"))),
            None => return Err(err("action.type is required")),
        };
        let c = v.get("condition").cloned().unwrap_or_else(|| json!({}));
        let case_sensitive = c.get("isUrlFilterCaseSensitive").and_then(Value::as_bool).unwrap_or(false);
        let matcher = match (c.get("urlFilter").and_then(Value::as_str), c.get("regexFilter").and_then(Value::as_str)) {
            (Some(_), Some(_)) => return Err(err("urlFilter and regexFilter are mutually exclusive")),
            (Some(f), None) => {
                if f.is_empty() {
                    return Err(err("urlFilter must not be empty"));
                }
                UrlMatcher::Filter(url_filter_regex(f, case_sensitive).map_err(|e| err(&e))?)
            },
            (None, Some(r)) => UrlMatcher::Regex(
                RegexBuilder::new(r)
                    .case_insensitive(!case_sensitive)
                    .size_limit(2 << 20)
                    .build()
                    .map_err(|e| err(&format!("bad regexFilter: {e}")))?,
            ),
            (None, None) => UrlMatcher::Any,
        };
        if matches!(action, RuleAction::Redirect(Redirect::RegexSubstitution(_))) && !matches!(matcher, UrlMatcher::Regex(_)) {
            return Err(err("regexSubstitution needs regexFilter"));
        }
        let types = |k: &str| -> Result<Option<BTreeSet<ResourceType>>, String> {
            match c.get(k) {
                None => Ok(None),
                Some(Value::Array(a)) => a
                    .iter()
                    .map(|t| t.as_str().and_then(ResourceType::parse).ok_or_else(|| err(&format!("{k}: unknown type {t}"))))
                    .collect::<Result<BTreeSet<_>, _>>()
                    .map(Some),
                Some(_) => Err(err(&format!("{k} must be a list"))),
            }
        };
        let strings = |k: &str| -> Vec<String> {
            c.get(k)
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(|s| s.to_ascii_lowercase()).collect())
                .unwrap_or_default()
        };
        let resource_types = types("resourceTypes")?;
        if resource_types.as_ref().is_some_and(BTreeSet::is_empty) {
            return Err(err("resourceTypes must not be empty"));
        }
        if action == RuleAction::AllowAllRequests
            && !resource_types.as_ref().is_some_and(|t| t.iter().all(|t| matches!(t, ResourceType::MainFrame | ResourceType::SubFrame)))
        {
            return Err(err("allowAllRequests needs resourceTypes main_frame and/or sub_frame"));
        }
        // Chrome also accepts the deprecated `domains` / `excludedDomains` as initiator domains.
        let mut initiator_domains = strings("initiatorDomains");
        initiator_domains.extend(strings("domains"));
        let mut excluded_initiator_domains = strings("excludedInitiatorDomains");
        excluded_initiator_domains.extend(strings("excludedDomains"));
        Ok(Self {
            id,
            priority,
            action,
            matcher,
            resource_types,
            excluded_resource_types: types("excludedResourceTypes")?.unwrap_or_default(),
            request_domains: strings("requestDomains"),
            excluded_request_domains: strings("excludedRequestDomains"),
            initiator_domains,
            excluded_initiator_domains,
            request_methods: strings("requestMethods"),
            excluded_request_methods: strings("excludedRequestMethods"),
            domain_type: match c.get("domainType").and_then(Value::as_str) {
                Some("firstParty") => Some(DomainType::FirstParty),
                Some("thirdParty") => Some(DomainType::ThirdParty),
                _ => None,
            },
            tab_ids: c.get("tabIds").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_i64).collect()),
            excluded_tab_ids: c.get("excludedTabIds").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default(),
            source: v.clone(),
        })
    }

    pub fn is_regex(&self) -> bool {
        matches!(self.matcher, UrlMatcher::Regex(_))
    }

    pub fn matches(&self, r: &RequestInfo) -> bool {
        // Types: by default every type except main_frame.
        match &self.resource_types {
            Some(t) if !t.contains(&r.resource_type) => return false,
            None if r.resource_type == ResourceType::MainFrame => return false,
            _ => {},
        }
        if self.excluded_resource_types.contains(&r.resource_type) {
            return false;
        }
        let method = r.method.to_ascii_lowercase();
        if !self.request_methods.is_empty() && !self.request_methods.contains(&method) {
            return false;
        }
        if self.excluded_request_methods.contains(&method) {
            return false;
        }
        if let Some(tabs) = &self.tab_ids {
            if !r.tab_id.is_some_and(|t| tabs.contains(&t)) {
                return false;
            }
        }
        if r.tab_id.is_some_and(|t| self.excluded_tab_ids.contains(&t)) {
            return false;
        }
        let host = r.url.host_str().unwrap_or("").to_ascii_lowercase();
        if !self.request_domains.is_empty() && !domain_in(&host, &self.request_domains) {
            return false;
        }
        if domain_in(&host, &self.excluded_request_domains) {
            return false;
        }
        let initiator_host = r.initiator.and_then(Url::host_str).unwrap_or("").to_ascii_lowercase();
        if !self.initiator_domains.is_empty() && !domain_in(&initiator_host, &self.initiator_domains) {
            return false;
        }
        if !initiator_host.is_empty() && domain_in(&initiator_host, &self.excluded_initiator_domains) {
            return false;
        }
        if let Some(dt) = &self.domain_type {
            let first = !initiator_host.is_empty() && site(&host) == site(&initiator_host);
            if (*dt == DomainType::FirstParty) != first {
                return false;
            }
        }
        match &self.matcher {
            UrlMatcher::Any => true,
            UrlMatcher::Filter(re) | UrlMatcher::Regex(re) => re.is_match(r.url.as_str()),
        }
    }

    /// The redirect target for a matched request, if this is a redirect/upgrade rule.
    pub fn redirect_target(&self, url: &Url, extension_base: &str) -> Option<Url> {
        match &self.action {
            RuleAction::UpgradeScheme => {
                let mut u = url.clone();
                let scheme = match url.scheme() {
                    "http" => "https",
                    "ws" => "wss",
                    _ => return None,
                };
                u.set_scheme(scheme).ok()?;
                Some(u)
            },
            RuleAction::Redirect(Redirect::Url(u)) => Url::parse(u).ok(),
            RuleAction::Redirect(Redirect::ExtensionPath(p)) => Url::parse(&format!("{extension_base}{}", p.trim_start_matches('/'))).ok(),
            RuleAction::Redirect(Redirect::RegexSubstitution(sub)) => {
                let UrlMatcher::Regex(re) = &self.matcher else { return None };
                let caps = re.captures(url.as_str())?;
                // Chrome uses \1..\9; translate to the regex crate's ${1}.
                let mut template = String::new();
                let mut chars = sub.chars().peekable();
                while let Some(c) = chars.next() {
                    if c == '\\' && chars.peek().is_some_and(|d| d.is_ascii_digit()) {
                        template.push_str(&format!("${{{}}}", chars.next().unwrap()));
                    } else if c == '$' {
                        template.push_str("$$");
                    } else {
                        template.push(c);
                    }
                }
                let mut out = String::new();
                caps.expand(&template, &mut out);
                Url::parse(&out).ok().filter(|u| u.scheme() != "javascript")
            },
            _ => None,
        }
    }
}

fn domain_in(host: &str, list: &[String]) -> bool {
    list.iter().any(|d| host == d || host.ends_with(&format!(".{d}")))
}

/// Registrable-domain approximation: the last two labels (IP addresses as they are).
fn site(host: &str) -> String {
    if host.parse::<std::net::IpAddr>().is_ok() {
        return host.to_owned();
    }
    let labels: Vec<&str> = host.split('.').collect();
    labels[labels.len().saturating_sub(2)..].join(".")
}

/// Translate a DNR `urlFilter` into a regex.
pub fn url_filter_regex(filter: &str, case_sensitive: bool) -> Result<Regex, String> {
    if !filter.is_ascii() {
        return Err("urlFilter must be ASCII (punycode-encode domains)".into());
    }
    let mut f = filter;
    let mut re = String::new();
    if let Some(rest) = f.strip_prefix("||") {
        // Domain anchor: scheme, then optional subdomains.
        re.push_str(r"^[a-z][a-z0-9+.-]*:(?://)?(?:[^/?#]*\.)?");
        f = rest;
    } else if let Some(rest) = f.strip_prefix('|') {
        re.push('^');
        f = rest;
    }
    let end_anchor = f.ends_with('|') && !f.ends_with("\\|");
    if end_anchor {
        f = &f[..f.len() - 1];
    }
    for c in f.chars() {
        match c {
            '*' => re.push_str(".*"),
            '^' => re.push_str(r"(?:[^A-Za-z0-9_.%-]|$)"),
            c => re.push_str(&regex::escape(&c.to_string())),
        }
    }
    if end_anchor {
        re.push('$');
    }
    RegexBuilder::new(&re).case_insensitive(!case_sensitive).build().map_err(|e| e.to_string())
}

/// Parse a ruleset file (a JSON list). Rules that fail are skipped and reported.
pub fn parse_ruleset(text: &str) -> (Vec<Rule>, Vec<String>) {
    let mut errors = Vec::new();
    let list: Value = match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(v) => v,
        Err(e) => return (Vec::new(), vec![format!("ruleset is not valid JSON: {e}")]),
    };
    let Some(list) = list.as_array() else { return (Vec::new(), vec!["ruleset must be a list".into()]) };
    let mut rules = Vec::new();
    let mut ids = BTreeSet::new();
    for v in list {
        match Rule::parse(v) {
            Ok(r) if !ids.insert(r.id) => errors.push(format!("duplicate rule id {}", r.id)),
            Ok(r) => rules.push(r),
            Err(e) => errors.push(e),
        }
    }
    (rules, errors)
}

/// Rules of one extension: enabled static rulesets, dynamic and session rules.
#[derive(Clone, Debug, Default)]
pub struct RuleSet {
    pub static_sets: Vec<(String, bool, Vec<Rule>)>,
    pub dynamic: Vec<Rule>,
    pub session: Vec<Rule>,
}

impl RuleSet {
    pub fn rule_count(&self) -> usize {
        self.static_sets.iter().filter(|(_, on, _)| *on).map(|(_, _, r)| r.len()).sum::<usize>()
            + self.dynamic.len()
            + self.session.len()
    }

    fn all(&self) -> impl Iterator<Item = &Rule> {
        self.static_sets.iter().filter(|(_, on, _)| *on).flat_map(|(_, _, r)| r.iter()).chain(&self.dynamic).chain(&self.session)
    }

    /// The winning rule for a request: highest priority, then allow > block > upgrade > redirect.
    pub fn evaluate(&self, r: &RequestInfo) -> Option<&Rule> {
        self.all()
            .filter(|rule| rule.matches(r))
            .max_by(|a, b| a.priority.cmp(&b.priority).then(a.action.rank().cmp(&b.action.rank())))
    }

    /// `updateDynamicRules` / `updateSessionRules`: remove ids, then add rules (atomic).
    pub fn update(list: &mut Vec<Rule>, remove: &[i64], add: &[Value], limit: usize) -> Result<(), String> {
        let mut next: Vec<Rule> = list.iter().filter(|r| !remove.contains(&r.id)).cloned().collect();
        for v in add {
            let rule = Rule::parse(v)?;
            if next.iter().any(|r| r.id == rule.id) {
                return Err(format!("rule with id {} already exists", rule.id));
            }
            next.push(rule);
        }
        if next.len() > limit {
            return Err(format!("rule count exceeds the limit of {limit}"));
        }
        if next.iter().filter(|r| r.is_regex()).count() > MAX_REGEX_RULES {
            return Err(format!("regex rule count exceeds the limit of {MAX_REGEX_RULES}"));
        }
        *list = next;
        Ok(())
    }
}

/// The combined decision across extensions for one request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    None,
    Block { extension: String, rule: i64 },
    Redirect { extension: String, rule: i64, to: Url },
}

/// Combine per-extension winners: any block wins, then the first redirect.
pub fn combine(winners: Vec<(String, &Rule, Option<Url>)>) -> Decision {
    if let Some((ext, rule, _)) = winners.iter().find(|(_, r, _)| r.action == RuleAction::Block) {
        return Decision::Block { extension: ext.clone(), rule: rule.id };
    }
    for (ext, rule, to) in winners {
        if let Some(to) = to {
            return Decision::Redirect { extension: ext, rule: rule.id, to };
        }
    }
    Decision::None
}
