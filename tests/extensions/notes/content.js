// Runs in every page of http://127.0.0.1/*. Marks the page, talks to the background and
// records what it could (and could not) do so the e2e test can read it from the DOM.
(async () => {
  const root = document.documentElement;
  root.dataset.ternNotes = 'loaded';
  root.dataset.ternNotesId = chrome.runtime.id;
  const report = {};
  try {
    const reply = await chrome.runtime.sendMessage({ type: 'visit', url: location.href });
    report.reply = reply;
  } catch (e) {
    report.replyError = String(e.message || e);
  }
  try {
    const { visits } = await chrome.storage.local.get('visits');
    report.storedVisits = visits;
  } catch (e) {
    report.storageError = String(e.message || e);
  }
  // Content scripts get no tabs API (as in Chrome).
  report.hasTabs = typeof chrome.tabs !== 'undefined';
  root.dataset.ternNotesReport = JSON.stringify(report);
})();
