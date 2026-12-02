// Tern WPT runner reporter (local, not upstream): exposes results for the automation driver.
(function () {
  var map = ["PASS", "FAIL", "TIMEOUT", "NOTRUN", "PRECONDITION_FAILED"];
  var hmap = ["OK", "ERROR", "TIMEOUT", "PRECONDITION_FAILED"];
  setup({ output: false, explicit_timeout: false });
  add_completion_callback(function (tests, status) {
    window.__wpt = JSON.stringify({
      harness: hmap[status.status] || String(status.status),
      message: status.message || null,
      tests: tests.map(function (t) { return [t.name, map[t.status] || String(t.status), t.message ? String(t.message).slice(0, 200) : null]; })
    });
  });
})();
