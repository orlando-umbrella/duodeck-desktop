// Plugin HTML expects a local Stream Deck socket. Redirect that socket only;
// leave unrelated plugin WebSockets (e.g. OBS) untouched.
(() => {
  const NativeWebSocket = window.WebSocket;
  window.WebSocket = class extends NativeWebSocket {
    constructor(url, protocols) {
      const target = new URL(url);
      if (['127.0.0.1', 'localhost', '[::1]'].includes(target.hostname) && target.port === location.port) {
        url = `${location.protocol === 'https:' ? 'wss:' : 'ws:'}//${location.host}/inspector-socket/${duodeck.uuid}`;
      }
      super(url, protocols);
    }
  };
  window.addEventListener('load', () => {
    let attempts = 0;
    const connect = () => {
      if (typeof window.connectElgatoStreamDeckSocket === 'function') {
        window.connectElgatoStreamDeckSocket(location.port, duodeck.uuid, 'registerPropertyInspector', duodeck.info, duodeck.actionInfo);
      } else if (++attempts < 100) setTimeout(connect, 100);
    };
    connect();
  }, {once: true});
})();
