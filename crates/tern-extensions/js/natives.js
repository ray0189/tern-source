// Captures the built-ins the shim relies on, before page code can replace them (the content
// bootstrap runs when <head> is inserted, before any page script). Original code, MPL-2.0.
(function () {
  const FP = Function.prototype;
  const call = FP.call.bind(FP.call);           // call(fn, thisArg, ...args)
  const apply = FP.call.bind(FP.apply);         // apply(fn, thisArg, argsArray)
  const A = Array.prototype;
  const P = Promise;
  const fetch = globalThis.fetch;
  const win = globalThis;
  const doc = typeof document !== 'undefined' ? document : null;
  const addEventListener = win.addEventListener;
  const setTimeout = win.setTimeout;
  const stringify = JSON.stringify;
  const parse = JSON.parse;
  const fnToString = FP.toString;
  const consoleError = console.error;
  const MapCtor = Map;
  const mapGet = Map.prototype.get;
  const mapSet = Map.prototype.set;
  const strReplace = String.prototype.replace;
  const strLower = String.prototype.toLowerCase;
  const readyStateGetter = doc ? Object.getOwnPropertyDescriptor(Document.prototype, 'readyState').get : null;
  return Object.freeze({
    call,
    then: P.prototype.then,
    create: Object.create,
    assign: Object.assign,
    isArray: Array.isArray,
    fetch: (u, i) => call(fetch, win, u, i),
    text: Response.prototype.text,
    parse: (t) => call(parse, JSON, t),
    stringify: (v) => call(stringify, JSON, v),
    enc: encodeURIComponent,
    Promise: P,
    Error,
    TypeError,
    resolve: (v) => call(P.resolve, P, v),
    reject: (e) => call(P.reject, P, e),
    raise: (e) => { throw e; },
    slice: (a, s) => apply(A.slice, a, [s || 0]),
    pop: (a) => call(A.pop, a),
    push: (a, v) => call(A.push, a, v),
    unshift: (a, v) => call(A.unshift, a, v),
    indexOf: (a, v) => call(A.indexOf, a, v),
    splice: (a, i, n) => call(A.splice, a, i, n),
    apply: (f, t, args) => apply(f, t, args),
    map: () => new MapCtor(),
    mapGet: (m, k) => call(mapGet, m, k),
    mapSet: (m, k, v) => call(mapSet, m, k, v),
    setTimeout: (f, ms) => call(setTimeout, win, f, ms),
    report: (e) => { try { call(consoleError, console, 'Tern extension error:', e); } catch (x) { } },
    fnSource: (f) => call(fnToString, f),
    stripSlash: (s) => call(strReplace, s, /^\/+/, ''),
    replace: (s, a, b) => call(strReplace, s, a, b),
    lower: (s) => call(strLower, s),
    isExtensionId: (s) => /^[a-p]{32}$/.test(s),
    // Structured-clone stand-in: JSON round trip (drops functions/undefined, as storage does).
    jsonClean: (v) => call(parse, JSON, call(stringify, JSON, v === undefined ? null : v)),
    readyState: () => (readyStateGetter ? call(readyStateGetter, doc) : 'complete'),
    onLoad: (f) => call(addEventListener, win, 'load', f),
    onDomReady: (f) => (doc ? call(addEventListener, doc, 'DOMContentLoaded', f) : f()),
  });
})
