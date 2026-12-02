// Counts content-script visits in chrome.storage.local and answers their messages.
chrome.runtime.onInstalled.addListener(() => {
  chrome.storage.local.set({ visits: 0, installedAt: Date.now() });
});

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (msg && msg.type === 'visit') {
    chrome.storage.local.get({ visits: 0 }).then(({ visits }) => {
      visits += 1;
      chrome.storage.local.set({ visits, lastUrl: msg.url }).then(() => {
        chrome.action.setBadgeText({ text: String(visits) });
        sendResponse({ visits, tabId: sender.tab ? sender.tab.id : null, fromBackground: true });
      });
    });
    return true; // answer asynchronously
  }
  if (msg && msg.type === 'ping') {
    sendResponse('pong');
  }
});
