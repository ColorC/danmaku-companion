// 扩展版入口：请求走后台 service worker，设置存 chrome.storage.local。
(function () {
  'use strict';
  globalThis.DMC.startOverlay({
    request(url) {
      return new Promise((resolve) => {
        chrome.runtime.sendMessage({ type: 'dmc-request', url }, (r) => {
          const err = chrome.runtime.lastError;
          resolve(r || { ok: false, error: err ? err.message : 'no response' });
        });
      });
    },
    loadSettings() {
      return new Promise((resolve) => chrome.storage.local.get('dmcSettings', (v) => resolve((v && v.dmcSettings) || {})));
    },
    saveSettings(s) {
      chrome.storage.local.set({ dmcSettings: s });
    },
  });
})();
