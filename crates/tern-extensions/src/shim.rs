//! Generated JavaScript: the `chrome.*` shim for extension pages, the per-extension content
//! script bootstrap, and code injected by `scripting.executeScript`.
//!
//! Servo has no isolated worlds, so content scripts share the page's JavaScript realm. What
//! we can do (and do):
//! * each extension's content scripts live in their own user script, inside a closure;
//! * the bootstrap runs when `<head>` is inserted, before page scripts, and captures the
//!   built-ins it needs (`natives.js`) so later page code cannot hook the bridge transport;
//! * the per-frame token is obtained with a boot key embedded in the user script, which page
//!   script cannot read; Rust maps each token to one extension and one tab and checks every
//!   call against that extension's permissions.
//!
//! What we cannot prevent: page script (or another extension's content script) can see and
//! modify the DOM and globals the content script uses, and could interfere with or observe
//! later bridge traffic through APIs we did not capture. Extensions should treat messages from
//! content scripts as untrusted, as Chrome's documentation already advises.

use serde_json::{Value, json};

use crate::Extension;
use crate::manifest::RunAt;

pub const SHIM_JS: &str = include_str!("../js/shim.js");
pub const NATIVES_JS: &str = include_str!("../js/natives.js");

/// Escape for embedding as a JS string literal (JSON is valid JS since ES2019, and we also
/// escape U+2028/2029 and `</` for older parsers and HTML contexts).
pub fn js_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default().replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029").replace("</", "<\\/")
}

pub fn js_value(v: &Value) -> String {
    js_string_raw(&v.to_string())
}

fn js_string_raw(json: &str) -> String {
    json.replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029").replace("</", "<\\/")
}

/// Static data an API context gets at startup.
pub fn context_data(ext: &Extension, ui_language: &str) -> Value {
    json!({
        "id": ext.id,
        "manifest": ext.manifest.raw,
        "messages": ext.messages.all(),
        "uiLanguage": ui_language,
    })
}

/// User script that gives an extension's own pages (background, popup, options, pages opened
/// in tabs) the full API. It is added to every WebView but only activates in documents of
/// that extension's origin, so a web page framed inside a popup never gets the API. The token
/// comes from a `register-page` request authenticated with `boot_key`; Rust decides the
/// context kind from the requesting WebView.
pub fn extension_page_script(ext: &Extension, boot_key: &str) -> String {
    format!(
        r#"(function () {{
if (location.protocol !== 'chrome-extension:' || location.host !== {id}) return;
var N = ({natives})();
var ctx;
try {{
  var x = new XMLHttpRequest();
  x.open('GET', 'tern-ext://bridge/register-page', false);
  x.setRequestHeader('x-tern-boot', {boot});
  x.setRequestHeader('x-tern-call', encodeURIComponent(JSON.stringify({{ ext: {id}, url: String(location.href), top: window.top === window }})));
  x.send();
  if (x.status !== 200) return;
  ctx = JSON.parse(x.responseText);
}} catch (e) {{ return; }}
if (!ctx || !ctx.token) return;
var api = ({shim})(ctx, N);
try {{ Object.defineProperty(window, 'chrome', {{ value: api.chrome, writable: true, configurable: true, enumerable: true }}); }} catch (e) {{}}
try {{ Object.defineProperty(window, 'browser', {{ value: api.browser, writable: true, configurable: true, enumerable: true }}); }} catch (e) {{}}
if (ctx.popup) {{
  var size = function () {{
    var d = document.documentElement, b = document.body;
    var w = Math.max(d.scrollWidth, b ? b.scrollWidth : 0), h = Math.max(d.scrollHeight, b ? b.scrollHeight : 0);
    var hd = N.create(null);
    hd['x-tern-token'] = ctx.token;
    hd['x-tern-call'] = N.enc(N.stringify({{ m: 'runtime.popupSize', a: [w, h] }}));
    var init = N.create(null); init.headers = hd; init.cache = 'no-store';
    N.fetch('tern-ext://bridge/call', init);
  }};
  N.onLoad(function () {{ N.setTimeout(size, 0); N.setTimeout(size, 300); }});
}}
}})();"#,
        id = js_string(&ext.id),
        boot = js_string(boot_key),
        natives = NATIVES_JS,
        shim = SHIM_JS,
    )
}

/// The content-script bootstrap for one extension (a Servo `UserScript` added to every tab).
/// `boot_key` authenticates its `register` request; Rust answers with the entries to run in
/// this frame (after the match and host-permission checks) and a fresh token.
pub fn content_bootstrap(ext: &Extension, boot_key: &str) -> Option<String> {
    if ext.manifest.content_scripts.is_empty() {
        return None;
    }
    let mut entries = Vec::new();
    for cs in &ext.manifest.content_scripts {
        let mut code = String::new();
        for f in &cs.js {
            let text = ext.read_text(f).unwrap_or_else(|| format!("console.error('Tern: missing content script {f}');"));
            code.push_str(&text);
            code.push_str("\n;\n");
        }
        let mut css = String::new();
        for f in &cs.css {
            css.push_str(&ext.read_text(f).unwrap_or_default());
            css.push('\n');
        }
        let run_at = match cs.run_at {
            RunAt::DocumentStart => "document_start",
            RunAt::DocumentEnd => "document_end",
            RunAt::DocumentIdle => "document_idle",
        };
        // The entry body is a plain (sloppy-mode) function so `this` is the window and
        // top-level `var`/function declarations behave like script code, scoped to the entry.
        entries.push(format!(
            "{{ runAt: {run_at}, css: {css}, js: {js} }}",
            run_at = js_string(run_at),
            css = js_string(&css),
            js = if code.is_empty() { "null".to_owned() } else { format!("function (chrome, browser) {{\n{code}\n}}") },
        ));
    }
    let guard = format!("__tern_cs_{}", &crate::id::id_from_bytes(format!("{}{boot_key}", ext.id).as_bytes())[..12]);
    Some(format!(
        r#"(function () {{
var ID = {id};
var BOOT = {boot};
var GUARD = {guard};
try {{
  if (Object.getOwnPropertyDescriptor(window, GUARD)) return;
  Object.defineProperty(window, GUARD, {{ value: true }});
}} catch (e) {{ return; }}
var N = ({natives})();
var plan;
try {{
  var x = new XMLHttpRequest();
  x.open('GET', 'tern-ext://bridge/register', false);
  x.setRequestHeader('x-tern-boot', BOOT);
  x.setRequestHeader('x-tern-call', encodeURIComponent(JSON.stringify({{ ext: ID, url: String(location.href), top: window.top === window }})));
  x.send();
  if (x.status !== 200) return;
  plan = JSON.parse(x.responseText);
}} catch (e) {{ return; }}
if (!plan || !plan.token || !plan.entries || !plan.entries.length) return;
plan.ctx.token = plan.token;
plan.ctx.kind = 'content';
var api = ({shim})(plan.ctx, N);
var ENTRIES = [
{entries}
];
function addCss(text) {{
  if (!text) return;
  var s = document.createElement('style');
  s.setAttribute('data-tern-extension', ID);
  s.textContent = text;
  (document.head || document.documentElement).appendChild(s);
}}
function run(entry) {{
  try {{ if (entry.js) N.call(entry.js, window, api.chrome, api.browser); }} catch (e) {{ N.report(e); }}
}}
var idle = [];
var idleDone = false;
function flushIdle() {{ if (idleDone) return; idleDone = true; for (var i = 0; i < idle.length; i++) run(idle[i]); }}
for (var i = 0; i < plan.entries.length; i++) {{
  var entry = ENTRIES[plan.entries[i]];
  if (!entry) continue;
  addCss(entry.css);
  var state = N.readyState();
  if (entry.runAt === 'document_start') run(entry);
  else if (entry.runAt === 'document_end') {{
    if (state === 'loading') N.onDomReady((function (e) {{ return function () {{ run(e); }}; }})(entry)); else run(entry);
  }} else idle.push(entry);
}}
if (idle.length) {{
  var st = N.readyState();
  if (st === 'complete') N.setTimeout(flushIdle, 0);
  else {{
    N.onLoad(flushIdle);
    var arm = function () {{ N.setTimeout(flushIdle, 200); }};
    if (st === 'loading') N.onDomReady(arm); else arm();
  }}
}}
}})();"#,
        id = js_string(&ext.id),
        boot = js_string(boot_key),
        guard = js_string(&guard),
        natives = NATIVES_JS,
        shim = SHIM_JS,
        entries = entries.join(",\n"),
    ))
}

/// Code for `scripting.executeScript`: runs `body` (an expression producing the result, which
/// may be a promise) with a content-script API bound to `token`, then reports the result
/// through the bridge as `scripting.result`.
pub fn injected_script(ctx: &Value, result_id: u64, body: &str) -> String {
    format!(
        r#"(function () {{
var N = ({natives})();
var api = ({shim})({ctx}, N);
var report = function (ok, value) {{
  var h = N.create(null);
  h['x-tern-token'] = {token};
  h['x-tern-call'] = N.enc(N.stringify({{ m: 'scripting.result', a: [{rid}, ok, value === undefined ? null : value] }}));
  var init = N.create(null); init.headers = h; init.cache = 'no-store';
  N.fetch('tern-ext://bridge/call', init);
}};
try {{
  var result = (function (chrome, browser) {{ return ({body}); }}).call(window, api.chrome, api.browser);
  N.then(N.resolve(result), function (v) {{
    try {{ report(true, N.jsonClean(v)); }} catch (e) {{ report(true, null); }}
  }}, function (e) {{ report(false, String(e && e.message || e)); }});
}} catch (e) {{ report(false, String(e && e.message || e)); }}
}})();"#,
        natives = NATIVES_JS,
        shim = SHIM_JS,
        ctx = js_value(ctx),
        token = js_string(ctx["token"].as_str().unwrap_or("")),
        rid = result_id,
        body = body,
    )
}

/// The generated page that hosts an MV3 background script (Tern runs it in a hidden WebView,
/// not in a real ServiceWorker). Static `importScripts('a.js', …)` calls are hoisted into
/// `<script>` tags so the common pattern works; `importScripts` itself becomes a no-op for
/// those files and throws for anything else.
pub fn background_page(scripts: &[String], module: bool, sw_source: Option<&str>) -> String {
    let mut imports = Vec::new();
    if let Some(src) = sw_source {
        imports = static_imports(src);
    }
    let mut html = String::from("<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>background</title></head><body>\n");
    let known: Vec<String> = imports.iter().map(|s| s.trim_start_matches("./").trim_start_matches('/').to_owned()).collect();
    html.push_str(&format!(
        "<script src=\"/_tern/importscripts.js?known={}\"></script>\n",
        url_escape(&known.join(","))
    ));
    for i in &known {
        html.push_str(&format!("<script src=\"/{}\"></script>\n", html_escape(i)));
    }
    for s in scripts {
        let t = if module { " type=\"module\"" } else { "" };
        html.push_str(&format!("<script{t} src=\"/{}\"></script>\n", html_escape(s.trim_start_matches('/'))));
    }
    html.push_str("</body></html>\n");
    html
}

/// Served at `/_tern/importscripts.js`: defines `importScripts` and minimal worker globals.
pub fn import_scripts_helper(known: &str) -> String {
    format!(
        "(function(){{var known={list};\n\
         self.importScripts=function(){{for(var i=0;i<arguments.length;i++){{var p=String(arguments[i]).replace(/^\\.?\\//,'');\
         if(known.indexOf(p)<0)throw new Error('Tern: importScripts(\"'+p+'\") must be a static call at the top of the service worker');}}}};\n\
         if(!self.clients)self.clients={{matchAll:function(){{return Promise.resolve([]);}},claim:function(){{return Promise.resolve();}}}};\n\
         if(!self.skipWaiting)self.skipWaiting=function(){{return Promise.resolve();}};\n\
         }})();",
        list = serde_json::to_string(&known.split(',').filter(|s| !s.is_empty()).collect::<Vec<_>>()).unwrap_or_default()
    )
}

/// String literals passed to top-level `importScripts(...)` calls.
pub fn static_imports(src: &str) -> Vec<String> {
    let re = regex::Regex::new(r#"importScripts\s*\(([^)]*)\)"#).unwrap();
    let lit = regex::Regex::new(r#"['"]([^'"]+)['"]"#).unwrap();
    let mut out = Vec::new();
    for c in re.captures_iter(src) {
        for l in lit.captures_iter(&c[1]) {
            let p = l[1].to_owned();
            if crate::manifest::check_path(&p, "importScripts").is_ok() && !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;")
}

fn url_escape(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'/' | b',' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}
