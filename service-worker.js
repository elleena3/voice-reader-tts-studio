// Service worker: opens the side panel and handles the context menu.
// No state lives in globals; everything goes through chrome.storage.

const MENU_ID = 'read-selection';

chrome.runtime.onInstalled.addListener(async () => {
  try {
    await chrome.sidePanel.setPanelBehavior({ openPanelOnActionClick: true });
    await chrome.contextMenus.removeAll();
    chrome.contextMenus.create({
      id: MENU_ID,
      title: 'Read selection aloud',
      contexts: ['selection']
    });
  } catch (err) {
    console.error('Setup failed:', err);
  }
});

chrome.contextMenus.onClicked.addListener((info, tab) => {
  if (info.menuItemId !== MENU_ID) return;
  // Open first, synchronously, so the user gesture is still valid.
  const opened = chrome.sidePanel.open({ windowId: tab.windowId });
  (async () => {
    try {
      await chrome.storage.session.set({ pendingText: info.selectionText || '' });
      await opened;
      await chrome.action.setBadgeText({ text: '1' });
      await chrome.action.setBadgeBackgroundColor({ color: '#1a56db' });
    } catch (err) {
      console.error('Could not open Voice Reader:', err);
    }
  })();
});
