// DuoDeck first-party plugin: Keep Mac awake (caffeine for the Mac, as one key).
// The engine starts this file with the Elgato SDK arguments: -port, -pluginUUID, -registerEvent, -info.
// It speaks the Elgato SDK WebSocket protocol (https://docs.elgato.com/sdk) and DuoDeck's declared live face:
// the manifest declares "Live": "onoff", so the key sends setFeedback { on: true|false } to draw its state.
//
// On = hold one `caffeinate -di` child process (fixed argv, no shell): the display and the system never idle-sleep
// while the key is on. Off = end that child. The `duration` setting (indefinite | 30min | 1h | 2h) turns the key off
// by itself when the time is up.
//
// There is one hold for the Mac, shared by every Keep awake key. The engine sends willDisappear both for a key that
// is only hidden (page change, phone disconnect) and for one that was removed, and only the phone knows which, so a
// disappearing key keeps the hold. Any Keep awake key shows it and can turn it off, and a hold that no key has shown
// for HIDDEN_LIMIT_MS ends by itself. `caffeinate -w` ends it even if the plugin is killed outright.
//
// Plain Node 24, no dependencies. The logic lives in createKeepAwake() with the spawner and the clock injected,
// so the tests in test/ drive it with fakes; `require.main === module` guards the WebSocket bootstrap below.
'use strict';

const { spawn: spawnChild } = require('node:child_process');

// `caffeinate -d` keeps the display awake, `-i` keeps the system awake on idle, `-w` exits with this process (the
// engine stops a plugin with SIGKILL, which runs no exit hook). Fixed argv.
const CAFFEINATE = '/usr/bin/caffeinate';
const CAFFEINATE_ARGV = ['-di', '-w', String(process.pid)];

// The manifest's `duration` options, as milliseconds. Anything else (or missing) means indefinite.
const DURATIONS_MS = {
  '30min': 30 * 60 * 1000,
  '1h': 60 * 60 * 1000,
  '2h': 2 * 60 * 60 * 1000,
};

// How long a hold lasts with no Keep awake key on screen: this is what ends the hold of a removed key.
const HIDDEN_LIMIT_MS = 12 * 60 * 60 * 1000;

// `spawn`, `schedule`/`unschedule` and `send` are injected so tests can fake them.
function createKeepAwake({
  spawn = spawnChild,
  schedule = setTimeout,
  unschedule = clearTimeout,
  send,
  log = console.error,
} = {}) {
  const keys = new Map(); // context -> settings, only while the key is visible
  let hold = null; // { owner, duration, child, timer }; owner is the key that turned it on
  let hiddenTimer = null; // runs only while there is a hold and no visible key

  function show(context) {
    send({ event: 'setFeedback', context, payload: { on: hold !== null } });
  }

  function cancelHiddenTimer() {
    if (hiddenTimer !== null) unschedule(hiddenTimer);
    hiddenTimer = null;
  }

  // Ends the caffeinate child and its timers. Safe to call twice; never sends anything.
  function release() {
    cancelHiddenTimer();
    if (hold === null) return;
    const { child, timer } = hold;
    hold = null; // before the kill: a deliberate off is not reported as a lost hold
    if (timer !== null) unschedule(timer);
    child.kill('SIGTERM');
  }

  function turnOff() {
    release();
    for (const context of keys.keys()) show(context);
  }

  // (Re)arms the auto-off timer. Only a timed duration arms one.
  function arm(duration) {
    if (hold.timer !== null) unschedule(hold.timer);
    hold.duration = duration;
    const ms = DURATIONS_MS[duration];
    hold.timer = ms ? schedule(turnOff, ms) : null;
  }

  // A key is on screen or its settings changed. Only an edited duration on the owning key restarts the clock.
  function update(context, settings) {
    keys.set(context, settings);
    cancelHiddenTimer();
    if (hold !== null && hold.owner === context && hold.duration !== settings.duration) arm(settings.duration);
    show(context);
  }

  function turnOn(context, settings) {
    const child = spawn(CAFFEINATE, CAFFEINATE_ARGV);
    hold = { owner: context, duration: undefined, child, timer: null };
    if (typeof child.on === 'function') {
      // The hold is gone if caffeinate fails to start or dies: show off, never a false "on".
      const lost = (why) => {
        if (hold?.child !== child) return;
        log(`keep-awake: ${CAFFEINATE}: ${why}`);
        turnOff();
      };
      child.on('error', (error) => lost(error.message));
      child.on('exit', (code, signal) => lost(`exited (${signal || code})`));
    }
    arm(settings.duration);
    for (const visible of keys.keys()) show(visible);
  }

  return {
    // willAppear: the key shows whether the Mac is being held.
    appear(context, settings = {}) {
      update(context, settings);
    },

    // didReceiveSettings: `duration` may have changed.
    settings(context, settings = {}) {
      if (keys.has(context)) update(context, settings);
    },

    // keyDown: toggle. On spawns exactly `caffeinate` with the fixed argv and no shell; off ends it.
    press(context, settings = {}) {
      keys.set(context, settings);
      cancelHiddenTimer();
      if (hold !== null) turnOff();
      else turnOn(context, settings);
    },

    // willDisappear: hidden or removed (the engine cannot tell), so the hold stays, for a limited time.
    disappear(context) {
      if (keys.delete(context) && keys.size === 0 && hold !== null) {
        hiddenTimer = schedule(turnOff, HIDDEN_LIMIT_MS);
      }
    },

    // The plugin stops (exit, SIGTERM, SIGINT). Sends nothing: the socket may already be closing.
    stop() {
      release();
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

  // Always release the caffeinate child: on any exit path (the exit hook) and on the stop signals
  // (whose default disposition would skip it, so we catch them and exit through the hook ourselves).
  process.on('exit', () => awake.stop());
  for (const signal of ['SIGTERM', 'SIGINT']) {
    process.on(signal, () => {
      awake.stop();
      process.exit(0);
    });
  }

  socket.addEventListener('open', () => send({ event: registerEvent, uuid: pluginUUID }));
  socket.addEventListener('close', () => process.exit(0)); // the exit hook releases the hold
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

module.exports = { createKeepAwake, CAFFEINATE, CAFFEINATE_ARGV, DURATIONS_MS, HIDDEN_LIMIT_MS };
