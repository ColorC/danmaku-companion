// 后台代取：内容脚本把请求交给这里，由扩展自己的来源去访问本机服务（不受 B 站页面的跨域/本地网络限制）。
const ALLOWED = /^http:\/\/(127\.0\.0\.1|localhost)(:\d+)?\/v1\//;

chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  if (!msg || msg.type !== 'dmc-request') return false;
  if (typeof msg.url !== 'string' || !ALLOWED.test(msg.url)) {
    sendResponse({ ok: false, error: '只允许访问本机 127.0.0.1 的 /v1/ 接口' });
    return false;
  }
  fetch(msg.url, { cache: 'no-store' })
    .then(async (r) => {
      let body = null;
      try {
        body = await r.json();
      } catch (_) {
        body = null;
      }
      sendResponse({ ok: true, status: r.status, body });
    })
    .catch((e) => sendResponse({ ok: false, error: String(e) }));
  return true;
});
