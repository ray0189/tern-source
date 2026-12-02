// Adds a dynamic rule on install and counts toolbar clicks on the badge.
chrome.runtime.onInstalled.addListener(async () => {
  await chrome.declarativeNetRequest.updateDynamicRules({
    removeRuleIds: [100],
    addRules: [{ id: 100, priority: 1, action: { type: 'block' },
                 condition: { urlFilter: 'ext-block-dynamic', resourceTypes: ['xmlhttprequest', 'image'] } }],
  });
});

chrome.action.onClicked.addListener(async () => {
  const text = await chrome.action.getBadgeText({});
  await chrome.action.setBadgeText({ text: String((parseInt(text, 10) || 0) + 1) });
});
