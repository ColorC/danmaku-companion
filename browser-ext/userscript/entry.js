// 油猴版入口：请求走 GM_xmlhttpRequest（不受页面跨域限制），设置存 GM_setValue。
(function () {
  'use strict';
  globalThis.DMC.startOverlay({
    request(url) {
      return new Promise((resolve) => {
        GM_xmlhttpRequest({
          method: 'GET',
          url,
          timeout: 10000,
          onload(r) {
            let body = null;
            try {
              body = JSON.parse(r.responseText);
            } catch (_) {
              body = null;
            }
            resolve({ ok: true, status: r.status, body });
          },
          onerror() {
            resolve({ ok: false, error: 'network' });
          },
          ontimeout() {
            resolve({ ok: false, error: 'timeout' });
          },
        });
      });
    },
    loadSettings() {
      try {
        return Promise.resolve(JSON.parse(GM_getValue('dmcSettings', '{}')));
      } catch (_) {
        return Promise.resolve({});
      }
    },
    saveSettings(s) {
      GM_setValue('dmcSettings', JSON.stringify(s));
    },
  });
})();
