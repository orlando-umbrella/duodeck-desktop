// DuoDeck first-party plugin: Keep Mac awake (caffeine for the Mac, as one key).
// The engine starts this file with the Elgato SDK arguments: -port, -pluginUUID, -registerEvent, -info.
// It speaks the Elgato SDK WebSocket protocol (https://docs.elgato.com/sdk) and DuoDeck's declared live face:
// the manifest declares "Live": "onoff", so the key sends setFeedback { on: true|false } to draw its state.
//
// On = hold one `caffeinate -di` child process (fixed argv, no shell): the display and the system never idle-sleep
// while the key is on. Off = end that child. The `duration` setting (indefinite | 30min | 1h | 2h) turns the key off
// by itself when the time is up. The child is always released when the key disappears, when the plugin stops
// (exit, SIGTERM, SIGINT), so the hold can never outlive the plugin.
//
// Plain Node 24, no dependencies. The logic lives in createKeepAwake() with the spawner and the clock injected,
// so the tests in test/ drive it with fakes; `require.main === module` guards the WebSocket bootstrap below.
'use strict';

const { spawn: spawnChild } = require('node:child_process');

// `caffeinate -d` keeps the display awake, `-i` keeps the system awake on idle; one argument, one fixed argv.
const CAFFEINATE = '/usr/bin/caffeinate';
const CAFFEINATE_ARGV = ['-di'];

// The manifest's `duration` options, as milliseconds. Anything else (or missing) means indefinite.
const DURATIONS_MS = {
  '30min': 30 * 60 * 1000,
  '1h': 60 * 60 * 1000,
  '2h': 2 * 60 * 60 * 1000,
};

// One state per key (context). `spawn`, `schedule`/`unschedule` and `send` are injected so tests can fake them.
function createKeepAwake({
  spawn = spawnChild,
  schedule = setTimeout,
  unschedule = clearTimeout,
  send,
  log = console.error,
} = {}) {
  const keys = new Map(); // context -> { on, settings, child, timer }

  function show(context) {
    const key = keys.get(context);
    if (key) send({ event: 'setFeedback', context, payload: { on: key.on } });
  }

  // Ends the caffeinate child and its timer for one key. Safe to call twice; never sends anything.
  function release(context) {
    const key = keys.get(context);
    if (!key) return;
    if (key.timer !== null) {
      unschedule(key.timer);
      key.timer = null;
    }
    if (key.child !== null) {
      key.child.kill('SIGTERM');
      key.child = null;
    }
  }

  // (Re)arms the auto-off timer for the key's `duration` setting. Only a timed duration on an on key arms one.
  function arm(context) {
    const key = keys.get(context);
    if (!key) return;
    if (key.timer !== null) {
      unschedule(key.timer);
      key.timer = null;
    }
    const ms = DURATIONS_MS[key.settings.duration];
    if (key.on && ms) key.timer = schedule(() => turnOff(context), ms);
  }

  function turnOff(context) {
    release(context);
    const key = keys.get(context);
    if (key) key.on = false;
    show(context);
  }

  return {
    // willAppear: a fresh key starts off; a repeated appear for a live context keeps its state.
    appear(context, settings = {}) {
      const existing = keys.get(context);
      if (existing) {
        existing.settings = settings;
        arm(context);
      } else {
        keys.set(context, { on: false, settings, child: null, timer: null });
      }
      show(context);
    },

    // didReceiveSettings: `duration` may have changed; re-arm while on.
    settings(context, settings = {}) {
      const key = keys.get(context);
      if (!key) return;
      key.settings = settings;
      arm(context);
      show(context);
    },

    // keyDown: toggle. On spawns exactly `caffeinate` with the fixed argv and no shell; off ends it.
    press(context, settings = {}) {
      let key = keys.get(context);
      if (!key) {
        key = { on: false, settings, child: null, timer: null };
        keys.set(context, key);
      } else {
        key.settings = settings;
      }
      if (key.on) {
        turnOff(context);
      } else {
        key.on = true;
        const child = spawn(CAFFEINATE, CAFFEINATE_ARGV);
        key.child = child;
        if (typeof child.on === 'function') {
          // The hold is gone if caffeinate fails to start or dies: show off, never a false "on".
          // release() clears key.child before killing, so a deliberate off is not reported here.
          const lost = (why) => {
            if (key.child !== child) return;
            log(`keep-awake: ${CAFFEINATE}: ${why}`);
            key.child = null;
            turnOff(context);
          };
          child.on('error', (error) => lost(error.message));
          child.on('exit', (code, signal) => lost(`exited (${signal || code})`));
        }
        arm(context);
      }
      show(context);
    },

    // willDisappear: the key is gone, so the hold is gone with it.
    disappear(context) {
      release(context);
      keys.delete(context);
    },

    // The plugin stops (exit, SIGTERM, SIGINT): every held child ends, and no key stays marked on
    // without its hold. Sends nothing: the socket may already be closing.
    stop() {
      for (const context of keys.keys()) {
        release(context);
        const key = keys.get(context);
        if (key) key.on = false;
      }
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
  const awake = createKeepAwake({ send });

  // Always release every caffeinate child: on any exit path (the exit hook) and on the stop signals
  // (whose default disposition would skip it, so we catch them and exit through the hook ourselves).
  process.on('exit', () => awake.stop());
  for (const signal of ['SIGTERM', 'SIGINT']) {
    process.on(signal, () => {
      awake.stop();
      process.exit(0);
    });
  }

  socket.addEventListener('open', () => send({ event: registerEvent, uuid: pluginUUID }));
  socket.addEventListener('close', () => process.exit(0)); // the exit hook releases the children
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
        awake.appear(context, settings);
        break;
      case 'didReceiveSettings':
        awake.settings(context, settings);
        break;
      case 'keyDown':
        awake.press(context, settings);
        break;
      case 'willDisappear':
        awake.disappear(context);
        break;
      default:
        break;
    }
  });
}

if (require.main === module) main();

module.exports = { createKeepAwake, CAFFEINATE, CAFFEINATE_ARGV, DURATIONS_MS };
