// DuoDeck first-party plugin: Website check — is the site up, and how fast is it?
// The engine starts this file with the Elgato SDK arguments: -port, -pluginUUID, -registerEvent, -info.
// It speaks the Elgato SDK WebSocket protocol (https://docs.elgato.com/sdk) and DuoDeck's declared live face:
// the manifest declares "Live": "onoff", so the key sends setFeedback { on: true|false } plus a `detail`
// second line (docs/PROTOCOL.md, "Declared settings and faces" and "Richer faces").
//
// On = the final response, after redirects, has a 2xx status. The second line shows how long the whole
// round trip took ("142 ms"), the status when it is not 2xx ("HTTP 503"), or "No answer" when the address
// does not resolve, the connection is refused, the request times out (10 s) or the address is not a valid
// http/https address. A press checks again at once.
//
// One GET per check, redirects followed, the body is never read (it is released as soon as the status is
// known). The only host contacted is the one in the Address setting, and wherever it redirects. The
// address is never logged: the log lines below are fixed text with no address and no error detail, because
// a fetch error message can carry the address inside.
//
// Plain Node 24, no dependencies. The logic lives in createWebsiteCheck() with fetch, the timers and the
// clock injected, so the tests in test/ drive it with fakes; `require.main === module` guards the
// WebSocket bootstrap below.
'use strict';

// The request: one GET, following redirects, given up to this long to answer.
const TIMEOUT_MS = 10000;

// The manifest's `minutes` options, as milliseconds. Anything else (or missing) means the default, 5 min.
const MINUTES_MS = {
  '1': 60 * 1000,
  '5': 5 * 60 * 1000,
  '15': 15 * 60 * 1000,
};
const DEFAULT_MINUTES = '5';

// What the key shows when nothing answered: a bad address, no route, a refused connection or a timeout.
const NO_ANSWER = { on: false, detail: 'No answer', cap: 'accent' };

// The Address setting as a URL object, or null when it cannot be checked: empty, not parseable, or a
// scheme other than http/https (ftp:, file:, …). An address without a scheme is read as https://, so
// "example.com" checks https://example.com; only the host the person typed is ever contacted.
function normalizeAddress(raw) {
  const text = String(raw ?? '').trim();
  if (!text) return null;
  const withScheme = /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(text) ? text : `https://${text}`;
  let url;
  try {
    url = new URL(withScheme);
  } catch {
    return null;
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') return null;
  return url;
}

// The face for one finished check: 2xx is on with the round-trip time, anything else is off with the
// status. `detail` is the key's second line (at most 32 characters), `cap` colours the keycap.
function faceFromStatus(status, ms) {
  const code = Number(status);
  if (!Number.isInteger(code) || code < 100 || code > 599) return { ...NO_ANSWER };
  if (code >= 200 && code <= 299) return { on: true, detail: `${Math.max(0, Math.round(ms))} ms` };
  return { on: false, detail: `HTTP ${code}`, cap: 'accent' };
}

// All message handling, with fetch, the timers and the clock injected so tests can fake them
// (no network, no real timers, a controlled clock). One state per key (context).
function createWebsiteCheck({
  fetcher = fetch,
  schedule = setTimeout,
  unschedule = clearTimeout,
  now = () => Date.now(),
  send,
  log = console.error,
} = {}) {
  const keys = new Map(); // context -> { settings, face, timer, inFlight, gen }

  // The key's title: the Name setting, or the address's host when no name is set.
  function titleOf(key) {
    const name = String(key.settings.name ?? '').trim();
    if (name) return name;
    const url = normalizeAddress(key.settings.url);
    return url ? url.hostname : 'Website';
  }

  // Redraws one key: the face from the last finished check (nothing before the first one: the key never
  // shows a state it does not know), and the title.
  function show(context) {
    const key = keys.get(context);
    if (!key) return;
    if (key.face) send({ event: 'setFeedback', context, payload: key.face });
    send({ event: 'setTitle', context, payload: { title: titleOf(key) } });
  }

  // (Re)arms the key's interval timer from now: one pending timer per key at most.
  function arm(context) {
    const key = keys.get(context);
    if (!key) return;
    disarm(context);
    const ms = MINUTES_MS[key.settings.minutes] ?? MINUTES_MS[DEFAULT_MINUTES];
    key.timer = schedule(() => {
      key.timer = null;
      checkNow(context);
    }, ms);
  }

  function disarm(context) {
    const key = keys.get(context);
    if (!key || key.timer === null) return;
    unschedule(key.timer);
    key.timer = null;
  }

  // One check. `force` (a changed address) starts even if one is in flight; the older result is then
  // discarded. A non-forced start while one is in flight just re-arms: the running check reschedules.
  async function checkNow(context, { force = false } = {}) {
    const key = keys.get(context);
    if (!key) return;
    if (key.inFlight > 0 && !force) {
      arm(context);
      return;
    }
    const gen = ++key.gen; // results from an older check (or an older address) are discarded
    const url = normalizeAddress(key.settings.url);
    if (!url) {
      key.face = { ...NO_ANSWER };
      show(context); // a bad or missing address: nothing to check, so no timer either
      return;
    }
    key.inFlight += 1;
    const started = now();
    const controller = new AbortController();
    const abortTimer = schedule(() => controller.abort(), TIMEOUT_MS);
    let face;
    try {
      const response = await fetcher(url.href, { method: 'GET', redirect: 'follow', signal: controller.signal });
      // The body is never read: the status is the whole reading, so release it at once.
      try {
        await response.body?.cancel?.();
      } catch {
        // A body that will not release changes nothing: the reading stands on the status.
      }
      face = faceFromStatus(response.status, now() - started);
    } catch {
      // Fixed text only: a fetch error's message can carry the address inside, and it is never logged.
      log('website-check: no answer');
      face = { ...NO_ANSWER };
    } finally {
      unschedule(abortTimer);
      key.inFlight -= 1;
    }
    if (keys.get(context) !== key || key.gen !== gen) return; // the key went away, or a newer check owns it
    key.face = face;
    show(context);
    arm(context); // the next check, while the key is still visible
  }

  return {
    // willAppear: a fresh key shows its title and checks right away; a repeat appear for a live
    // context is treated as a settings update.
    appear(context, settings = {}) {
      if (keys.has(context)) {
        this.settings(context, settings);
        return;
      }
      keys.set(context, { settings, face: null, timer: null, inFlight: 0, gen: 0 });
      show(context);
      checkNow(context);
    },

    // didReceiveSettings: a new address is checked at once (the old reading would lie about it); any
    // other edit redraws the title and re-arms the interval, so a new `minutes` takes effect at once.
    settings(context, settings = {}) {
      const key = keys.get(context);
      if (!key) return;
      const addressChanged = normalizeAddress(key.settings.url)?.href !== normalizeAddress(settings.url)?.href;
      key.settings = settings;
      if (addressChanged) key.face = null; // the old reading was for the old address; never show it as the new one
      show(context);
      if (addressChanged) {
        disarm(context);
        checkNow(context, { force: true });
      } else if (normalizeAddress(settings.url)) {
        arm(context);
      } else {
        disarm(context); // nothing to check: no timer
      }
    },

    // keyDown: check now. The cadence restarts from the press.
    press(context, settings = {}) {
      let key = keys.get(context);
      if (!key) {
        keys.set(context, { settings, face: null, timer: null, inFlight: 0, gen: 0 });
        key = keys.get(context);
        show(context);
      } else {
        key.settings = settings;
      }
      disarm(context);
      checkNow(context);
    },

    // willDisappear: the key is gone, so its timer goes with it. An in-flight check that finishes
    // afterwards sees the key is gone and sends nothing.
    disappear(context) {
      disarm(context);
      keys.delete(context);
    },

    // The plugin stops: every timer goes, and a late check sends nothing.
    stop() {
      for (const key of keys.values()) {
        if (key.timer !== null) {
          unschedule(key.timer);
          key.timer = null;
        }
      }
      keys.clear();
    },
  };
}

// The Elgato SDK bootstrap. Skipped when the tests require this file as a module.
function main() {
  const arg = (name) => {
    const i = process.argv.indexOf(`-${name}`);
    return i >= 0 ? process.argv[i + 1] : undefined;
  };
  const port = arg('port');
  const pluginUUID = arg('pluginUUID');
  const registerEvent = arg('registerEvent');
  if (!port || !pluginUUID || !registerEvent) {
    console.error('plugin.js: started without -port, -pluginUUID and -registerEvent');
    process.exit(1);
  }

  const socket = new WebSocket(`ws://127.0.0.1:${port}`);
  const send = (message) => socket.send(JSON.stringify(message));
  const check = createWebsiteCheck({ send });

  // No timer outlives the plugin: on any exit path (the exit hook) and on the stop signals.
  process.on('exit', () => check.stop());
  for (const signal of ['SIGTERM', 'SIGINT']) {
    process.on(signal, () => {
      check.stop();
      process.exit(0);
    });
  }

  socket.addEventListener('open', () => send({ event: registerEvent, uuid: pluginUUID }));
  socket.addEventListener('close', () => process.exit(0)); // the exit hook stops the timers
  socket.addEventListener('message', (frame) => {
    let message;
    try {
      message = JSON.parse(frame.data);
    } catch {
      return;
    }
    const { event, context, payload = {} } = message;
    const settings = payload.settings || {};
    switch (event) {
      case 'willAppear':
        check.appear(context, settings);
        break;
      case 'didReceiveSettings':
        check.settings(context, settings);
        break;
      case 'keyDown':
        check.press(context, settings);
        break;
      case 'willDisappear':
        check.disappear(context);
        break;
      default:
        break;
    }
  });
}

if (require.main === module) main();

module.exports = {
  createWebsiteCheck,
  normalizeAddress,
  faceFromStatus,
  MINUTES_MS,
  DEFAULT_MINUTES,
  TIMEOUT_MS,
};
