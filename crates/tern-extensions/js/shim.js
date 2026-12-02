// Tern WebExtensions API shim (original code, MPL-2.0).
//
// One function expression: (ctx, N) -> { chrome, browser }.
//   ctx: { token, id, kind: 'page' | 'content', manifest, messages, uiLanguage, platform }
//   N:   native primitives captured before page code could replace them (see shim.rs).
// Every call goes to Rust over the tern-ext:// bridge, which authenticates `token` and checks
// permissions. Nothing here enforces security; it only shapes calls and events.
(function (ctx, N) {
  'use strict';
  const BRIDGE = 'tern-ext://bridge/';
  const isPage = ctx.kind === 'page';
  const call = N.call;            // call(fn, thisArg, ...args) without Function.prototype.call
  const then = (p, f, r) => call(N.then, p, f, r);
  const obj = () => N.create(null);
  let lastError = undefined;

  function request(op, payload) {
    const headers = obj();
    headers['x-tern-token'] = ctx.token;
    headers['x-tern-call'] = N.enc(N.stringify(payload === undefined ? null : payload));
    const init = obj();
    init.method = 'GET';
    init.headers = headers;
    init.cache = 'no-store';
    init.credentials = 'omit';
    init.mode = 'cors';
    init.redirect = 'error';
    return then(then(N.fetch(BRIDGE + op, init), (r) => call(N.text, r)), (t) => N.parse(t));
  }

  function invoke(method, args) {
    return new N.Promise((resolve, reject) => {
      then(request('call', { m: method, a: args }), (res) => {
        if (res && res.ok) resolve(res.value);
        else reject(new N.Error((res && res.error) || 'Tern: bridge error'));
      }, (e) => reject(new N.Error('Tern: bridge unavailable (' + e + ')')));
    });
  }

  // Promise style, or callback style when the last argument is a function (sets lastError).
  function method(name, fixedArity) {
    return function () {
      const args = N.slice(arguments);
      let cb = null;
      if (args.length && typeof args[args.length - 1] === 'function') cb = N.pop(args);
      if (fixedArity !== undefined) while (args.length > fixedArity) N.pop(args);
      for (let i = 0; i < args.length; i++) if (typeof args[i] === 'function') args[i] = { __fn: N.fnSource(args[i]) };
      const p = invoke(name, args);
      if (!cb) return p;
      then(p, (v) => { try { cb(v); } catch (e) { N.report(e); } },
        (e) => { lastError = { message: e.message }; try { cb(); } catch (x) { N.report(x); } finally { lastError = undefined; } });
    };
  }

  // ----- events ---------------------------------------------------------------------------
  const events = N.map();
  let polling = false;

  function makeEvent(name) {
    const listeners = [];
    const ev = {
      addListener(fn) {
        if (typeof fn !== 'function') throw new N.TypeError('listener must be a function');
        if (N.indexOf(listeners, fn) < 0) N.push(listeners, fn);
        then(request('call', { m: 'runtime.listen', a: [name] }), () => {}, () => {});
        startPolling();
      },
      removeListener(fn) { const i = N.indexOf(listeners, fn); if (i >= 0) N.splice(listeners, i, 1); },
      hasListener(fn) { return N.indexOf(listeners, fn) >= 0; },
      hasListeners() { return listeners.length > 0; },
    };
    N.mapSet(events, name, listeners);
    return ev;
  }

  function startPolling() {
    if (polling) return;
    polling = true;
    pollLoop();
  }

  function pollLoop() {
    then(request('poll', null), (batch) => {
      if (batch && batch.stop) { polling = false; return; }
      if (batch && batch.events) for (let i = 0; i < batch.events.length; i++) dispatch(batch.events[i]);
      N.setTimeout(pollLoop, 0);
    }, () => { N.setTimeout(pollLoop, 1000); });
  }

  function dispatch(ev) {
    const listeners = N.mapGet(events, ev.e) || [];
    const copy = N.slice(listeners);
    if (ev.e === 'runtime.onMessage' || ev.e === 'runtime.onMessageExternal') {
      let answered = false;
      let async = false;
      const reply = (hasResponse, value) => {
        if (answered) return;
        answered = true;
        then(request('call', { m: 'runtime.reply', a: [ev.reply, hasResponse, value] }), () => {}, () => {});
      };
      const sendResponse = (value) => reply(true, value);
      for (let i = 0; i < copy.length; i++) {
        let r;
        try { r = copy[i](ev.args[0], ev.args[1], sendResponse); } catch (e) { N.report(e); }
        if (r === true) async = true;
        else if (r && typeof r.then === 'function') {
          async = true;
          then(N.resolve(r), (v) => reply(true, v), (e) => reply(true, { __ternError: String(e && e.message || e) }));
        }
      }
      if (!async) reply(false, null);
      return;
    }
    for (let i = 0; i < copy.length; i++) {
      try { N.apply(copy[i], null, ev.args || []); } catch (e) { N.report(e); }
    }
  }

  // ----- chrome.* -------------------------------------------------------------------------
  const manifest = ctx.manifest || {};
  const getURL = (path) => 'chrome-extension://' + ctx.id + '/' + N.stripSlash(String(path === undefined ? '' : path));

  const runtime = {
    id: ctx.id,
    getURL,
    getManifest: () => N.parse(N.stringify(manifest)),
    get lastError() { return lastError; },
    sendMessage: function () {
      const args = N.slice(arguments);
      let cb = null;
      if (args.length && typeof args[args.length - 1] === 'function') cb = N.pop(args);
      // sendMessage([extensionId], message, [options]).
      const hasId = args.length >= 2 && typeof args[0] === 'string' && N.isExtensionId(args[0]);
      if (hasId && args[0] !== ctx.id) {
        const p = N.reject(new N.Error('Tern: messaging other extensions is not supported'));
        if (!cb) return p;
        then(p, null, (e) => { lastError = { message: e.message }; try { cb(); } finally { lastError = undefined; } });
        return;
      }
      const message = hasId ? args[1] : args[0];
      const p = then(invoke('runtime.sendMessage', [message === undefined ? null : message]), (v) => {
        if (v && v.__ternError) throw new N.Error(v.__ternError);
        return v === null ? undefined : v;
      });
      if (!cb) return p;
      then(p, (v) => { try { cb(v); } catch (e) { N.report(e); } },
        (e) => { lastError = { message: e.message }; try { cb(); } catch (x) { N.report(x); } finally { lastError = undefined; } });
    },
    onMessage: makeEvent('runtime.onMessage'),
    onMessageExternal: makeEvent('runtime.onMessageExternal'),
    onConnect: makeEvent('runtime.onConnect'),
    onInstalled: makeEvent('runtime.onInstalled'),
    onStartup: makeEvent('runtime.onStartup'),
    onSuspend: makeEvent('runtime.onSuspend'),
    connect() { throw new N.Error('Tern: runtime.connect (ports) is not supported yet; use sendMessage'); },
    getPlatformInfo: method('runtime.getPlatformInfo'),
    openOptionsPage: method('runtime.openOptionsPage'),
    reload: method('runtime.reload'),
    setUninstallURL: method('runtime.setUninstallURL'),
    getContexts: undefined,
  };

  function area(name) {
    return {
      get: function (keys, cb) {
        if (typeof keys === 'function') { cb = keys; keys = null; }
        return method('storage.get')(name, keys === undefined ? null : keys, ...(cb ? [cb] : []));
      },
      set: function (items, cb) { return method('storage.set')(name, N.jsonClean(items), ...(cb ? [cb] : [])); },
      remove: function (keys, cb) { return method('storage.remove')(name, keys, ...(cb ? [cb] : [])); },
      clear: function (cb) { return method('storage.clear')(name, ...(cb ? [cb] : [])); },
      getBytesInUse: function (keys, cb) {
        if (typeof keys === 'function') { cb = keys; keys = null; }
        return method('storage.getBytesInUse')(name, keys === undefined ? null : keys, ...(cb ? [cb] : []));
      },
      setAccessLevel: function () { return N.reject(new N.Error('Tern: storage.setAccessLevel is not supported')); },
      onChanged: makeEvent('storage.' + name + '.onChanged'),
    };
  }
  const storage = { local: area('local'), sync: area('sync'), session: area('session'), onChanged: makeEvent('storage.onChanged') };
  storage.local.QUOTA_BYTES = 10485760;
  storage.sync.QUOTA_BYTES = 102400;
  storage.sync.QUOTA_BYTES_PER_ITEM = 8192;
  storage.sync.MAX_ITEMS = 512;
  storage.session.QUOTA_BYTES = 10485760;

  function substitute(text, subs) {
    if (subs === undefined || subs === null) subs = [];
    if (!N.isArray(subs)) subs = [subs];
    return N.replace(text, /\$(\d)/g, (_, d) => (subs[+d - 1] !== undefined ? String(subs[+d - 1]) : ''));
  }
  const i18n = {
    getMessage(name, subs) {
      const key = N.lower(String(name));
      if (key === '@@extension_id') return ctx.id;
      if (key === '@@ui_locale') return N.replace(ctx.uiLanguage, '-', '_');
      if (key === '@@bidi_dir') return 'ltr';
      const m = ctx.messages[key];
      return m === undefined ? '' : substitute(m, subs);
    },
    getUILanguage: () => ctx.uiLanguage,
    getAcceptLanguages: (cb) => { const v = [ctx.uiLanguage]; if (cb) cb(v); return N.resolve(v); },
  };

  const chrome = { runtime, storage, i18n, extension: { getURL, inIncognitoContext: false } };

  if (isPage) {
    chrome.tabs = {
      TAB_ID_NONE: -1,
      query: method('tabs.query', 1),
      get: method('tabs.get', 1),
      getCurrent: method('tabs.getCurrent', 0),
      create: method('tabs.create', 1),
      update: function () {
        const a = N.slice(arguments);
        const cb = typeof a[a.length - 1] === 'function' ? N.pop(a) : null;
        if (a.length === 1) N.unshift(a, null);
        return method('tabs.update')(...a, ...(cb ? [cb] : []));
      },
      remove: method('tabs.remove', 1),
      reload: function () {
        const a = N.slice(arguments);
        const cb = typeof a[a.length - 1] === 'function' ? N.pop(a) : null;
        if (a.length === 0 || typeof a[0] !== 'number') N.unshift(a, null);
        return method('tabs.reload')(...a, ...(cb ? [cb] : []));
      },
      goBack: method('tabs.goBack', 1),
      goForward: method('tabs.goForward', 1),
      sendMessage: function (tabId, message, options, cb) {
        if (typeof options === 'function') { cb = options; options = null; }
        const p = then(invoke('tabs.sendMessage', [tabId, message === undefined ? null : message, options || null]), (v) => {
          if (v && v.__ternError) throw new N.Error(v.__ternError);
          return v === null ? undefined : v;
        });
        if (!cb) return p;
        then(p, (v) => { try { cb(v); } catch (e) { N.report(e); } },
          (e) => { lastError = { message: e.message }; try { cb(); } catch (x) { N.report(x); } finally { lastError = undefined; } });
      },
      onCreated: makeEvent('tabs.onCreated'),
      onUpdated: makeEvent('tabs.onUpdated'),
      onActivated: makeEvent('tabs.onActivated'),
      onRemoved: makeEvent('tabs.onRemoved'),
    };
    chrome.windows = { WINDOW_ID_CURRENT: -2, WINDOW_ID_NONE: -1 };
    chrome.scripting = {
      executeScript: function (injection, cb) {
        const inj = N.assign({}, injection || {});
        if (typeof inj.func === 'function') inj.func = N.fnSource(inj.func);
        if (typeof inj.function === 'function') { inj.func = N.fnSource(inj.function); delete inj.function; }
        return method('scripting.executeScript')(inj, ...(cb ? [cb] : []));
      },
      insertCSS: method('scripting.insertCSS', 1),
      removeCSS: method('scripting.removeCSS', 1),
      registerContentScripts: () => N.reject(new N.Error('Tern: scripting.registerContentScripts is not supported yet')),
    };
    chrome.declarativeNetRequest = {
      MAX_NUMBER_OF_DYNAMIC_RULES: 30000,
      MAX_NUMBER_OF_SESSION_RULES: 5000,
      MAX_NUMBER_OF_REGEX_RULES: 1000,
      GUARANTEED_MINIMUM_STATIC_RULES: 30000,
      MAX_NUMBER_OF_ENABLED_STATIC_RULESETS: 50,
      DYNAMIC_RULESET_ID: '_dynamic',
      SESSION_RULESET_ID: '_session',
      updateDynamicRules: method('dnr.updateDynamicRules', 1),
      getDynamicRules: method('dnr.getDynamicRules', 1),
      updateSessionRules: method('dnr.updateSessionRules', 1),
      getSessionRules: method('dnr.getSessionRules', 1),
      updateEnabledRulesets: method('dnr.updateEnabledRulesets', 1),
      getEnabledRulesets: method('dnr.getEnabledRulesets', 0),
      isRegexSupported: method('dnr.isRegexSupported', 1),
      getAvailableStaticRuleCount: method('dnr.getAvailableStaticRuleCount', 0),
      onRuleMatchedDebug: makeEvent('dnr.onRuleMatchedDebug'),
    };
    chrome.action = {
      setBadgeText: method('action.setBadgeText', 1),
      getBadgeText: method('action.getBadgeText', 1),
      setBadgeBackgroundColor: method('action.setBadgeBackgroundColor', 1),
      getBadgeBackgroundColor: method('action.getBadgeBackgroundColor', 1),
      setBadgeTextColor: () => N.resolve(),
      setTitle: method('action.setTitle', 1),
      getTitle: method('action.getTitle', 1),
      setPopup: method('action.setPopup', 1),
      getPopup: method('action.getPopup', 1),
      setIcon: function (details, cb) {
        const d = N.assign({}, details || {});
        if (d.imageData) return N.reject(new N.Error('Tern: action.setIcon supports path only'));
        return method('action.setIcon')(d, ...(cb ? [cb] : []));
      },
      enable: method('action.enable', 1),
      disable: method('action.disable', 1),
      isEnabled: method('action.isEnabled', 1),
      openPopup: method('action.openPopup', 1),
      onClicked: makeEvent('action.onClicked'),
    };
    const menus = {
      ContextType: { ALL: 'all', PAGE: 'page', FRAME: 'frame', SELECTION: 'selection', LINK: 'link', EDITABLE: 'editable', IMAGE: 'image', VIDEO: 'video', AUDIO: 'audio', ACTION: 'action' },
      ItemType: { NORMAL: 'normal', CHECKBOX: 'checkbox', RADIO: 'radio', SEPARATOR: 'separator' },
      ACTION_MENU_TOP_LEVEL_LIMIT: 6,
      create(props, cb) {
        const p = N.assign({}, props || {});
        if (typeof p.onclick === 'function') return N.raise(new N.Error('Tern: contextMenus onclick is not supported; use contextMenus.onClicked'));
        if (p.id === undefined) p.id = '__tern_' + (++menuCounter);
        then(invoke('contextMenus.create', [p]), () => { if (cb) cb(); },
          (e) => { lastError = { message: e.message }; try { if (cb) cb(); else N.report(e); } finally { lastError = undefined; } });
        return p.id;
      },
      update: method('contextMenus.update', 2),
      remove: method('contextMenus.remove', 1),
      removeAll: method('contextMenus.removeAll', 0),
      onClicked: makeEvent('contextMenus.onClicked'),
    };
    let menuCounter = 0;
    chrome.contextMenus = menus;
    chrome.menus = menus;
    chrome.alarms = {
      create: function () {
        const a = N.slice(arguments);
        const cb = typeof a[a.length - 1] === 'function' ? N.pop(a) : null;
        if (a.length < 2) N.unshift(a, '');
        return method('alarms.create')(a[0], a[1] || {}, ...(cb ? [cb] : []));
      },
      get: function (name, cb) { if (typeof name === 'function') { cb = name; name = ''; } return method('alarms.get')(name || '', ...(cb ? [cb] : [])); },
      getAll: method('alarms.getAll', 0),
      clear: function (name, cb) { if (typeof name === 'function') { cb = name; name = ''; } return method('alarms.clear')(name || '', ...(cb ? [cb] : [])); },
      clearAll: method('alarms.clearAll', 0),
      onAlarm: makeEvent('alarms.onAlarm'),
    };
    chrome.permissions = {
      contains: method('permissions.contains', 1),
      getAll: method('permissions.getAll', 0),
      request: method('permissions.request', 1),
      remove: method('permissions.remove', 1),
      onAdded: makeEvent('permissions.onAdded'),
      onRemoved: makeEvent('permissions.onRemoved'),
    };
  }

  // Tell Rust when the top-level code has run, so queued events (the one that woke a
  // background page, runtime.onInstalled…) are delivered after listeners exist.
  if (isPage && ctx.background) {
    const ready = () => { startPolling(); then(request('call', { m: 'runtime.ready', a: [] }), () => {}, () => {}); };
    if (N.readyState() === 'complete') N.setTimeout(ready, 0); else N.onLoad(ready);
  }

  return { chrome, browser: chrome };
})
