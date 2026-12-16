// DuoDeck "Bluetooth battery": the battery % of a Bluetooth device connected to the Mac (AirPods
// including left/right/case where reported, Magic Keyboard/Mouse/Trackpad, controllers). Plain
// Node 24, no dependencies. The engine starts this file with the Elgato SDK arguments and it
// speaks the SDK WebSocket protocol; the manifest's DuoDeck block declares a text setting, a
// battery glyph and a `level` live face, so the phone draws the form and face with no phone
// release (docs/PROTOCOL.md, "Declared settings and faces").
//
// Batteries are read with fixed argv and never a shell string:
//   ioreg -r -k BatteryPercent -l               HID devices: keyboard, mouse, trackpad, controllers
//   system_profiler SPBluetoothDataType -json    AirPods left/right/case over Bluetooth
// The face is a ring with the percent in it, the AirPods parts on the second line and an accent cap
// when the battery is low (setFeedback's optional face fields). `value` alone is what an older engine
// or phone draws, and the charging mark rides the title, which every version shows. Polling runs every 60 s only while a key is visible (starts on willAppear, stops
// on willDisappear and on plugin exit).
'use strict';

const { execFile } = require('node:child_process');

// --- Parsers ------------------------------------------------------------------------------------------------------------------

// An ioreg value: "quoted string", number, Yes/No, an (array) or <data>. We only need strings,
// numbers and booleans; everything else stays as raw text and is never looked at again.
function parseIoregValue(raw) {
  const text = raw.trim();
  if (text === 'Yes' || text === 'true') return true;
  if (text === 'No' || text === 'false') return false;
  if (/^-?\d+$/.test(text)) return parseInt(text, 10);
  const quoted = text.match(/^"(.*)"$/s);
  return quoted ? quoted[1] : text;
}

// `ioreg -r -k BatteryPercent -l` prints one `+-o Entry <class …>` header per matching registry
// entry, followed by its indented `{ … }` properties, children after the parent's block. So a flat
// scan works: the latest `+-o` owns the property lines that follow it.
function parseIoreg(text) {
  const devices = [];
  let props = null;
  const flush = () => {
    if (!props) return;
    const name = props.Product;
    const percent = props.BatteryPercent;
    if (
      typeof name === 'string' &&
      name &&
      typeof percent === 'number' &&
      percent >= 0 &&
      percent <= 100 &&
      (props.Transport === undefined || props.Transport === 'Bluetooth')
    ) {
      devices.push({ name, percent, charging: props.Charging === true });
    }
    props = null;
  };
  for (const line of String(text).split('\n')) {
    if (/^\s*\+-o\s/.test(line)) {
      flush();
      props = {};
      continue;
    }
    const match = line.match(/^\s*"([^"]+)"\s*=\s*(.+?)\s*$/);
    if (props && match) props[match[1]] = parseIoregValue(match[2]);
  }
  flush();
  return devices;
}

// A battery reading that is either a plain number (batteryPercentLeft: 91) or a "91%" string
// (device_batteryStringLeft: "91%"). Anything else is no reading at all.
function batteryNumber(value) {
  if (typeof value === 'number' && Number.isFinite(value)) return value;
  if (typeof value === 'string') {
    const match = value.match(/(\d+)\s*%/);
    if (match) return parseInt(match[1], 10);
  }
  return null;
}

// `system_profiler SPBluetoothDataType -json` holds the connected devices under
// SPBluetoothDataType[].device_connected, with the AirPods parts as batteryPercentLeft/Right/Case
// (or "device_batteryStringLeft": "91%" on some versions) and single-battery devices as a plain
// percent. Only devices with a reading are listed; the not-connected ones are ignored.
function parseSystemProfiler(text) {
  let root;
  try {
    root = JSON.parse(text);
  } catch {
    return [];
  }
  const devices = [];
  for (const item of root?.SPBluetoothDataType ?? []) {
    for (const device of item?.device_connected ?? []) {
      const name = typeof device.device_name === 'string' ? device.device_name : '';
      if (!name || device.device_isConnected === false) continue;
      const left = batteryNumber(device.batteryPercentLeft ?? device.device_batteryStringLeft);
      const right = batteryNumber(device.batteryPercentRight ?? device.device_batteryStringRight);
      const casePercent = batteryNumber(device.batteryPercentCase ?? device.device_batteryStringCase);
      const percent = batteryNumber(device.batteryPercent ?? device.device_batteryString);
      if (percent === null && left === null && right === null && casePercent === null) continue;
      devices.push({ name, percent, left, right, casePercent, charging: false });
    }
  }
  return devices;
}

// Joins the two readings by device name: ioreg carries the single percent plus the charging state
// (it is the only source that reports charging), system_profiler fills in the AirPods parts.
function mergeDevices(ioreg, profiler) {
  const merged = new Map();
  for (const device of ioreg) {
    merged.set(device.name, {
      name: device.name,
      percent: device.percent,
      left: null,
      right: null,
      casePercent: null,
      charging: device.charging,
    });
  }
  for (const device of profiler) {
    const hit = merged.get(device.name);
    if (hit) {
      hit.left = device.left;
      hit.right = device.right;
      hit.casePercent = device.casePercent;
      if (hit.percent === null) hit.percent = device.percent;
    } else {
      merged.set(device.name, {
        name: device.name,
        percent: device.percent,
        left: device.left,
        right: device.right,
        casePercent: device.casePercent,
        charging: device.charging,
      });
    }
  }
  return [...merged.values()];
}

// The face's single level: a device's own percent, or the lowest of the reported AirPods parts
// (the part that runs out first).
function levelOf(device) {
  if (!device) return null;
  if (typeof device.percent === 'number') return device.percent;
  const parts = [device.left, device.right, device.casePercent].filter((p) => typeof p === 'number');
  return parts.length ? Math.min(...parts) : null;
}

// What the key shows. `value` is the declared `level`; the rest are the optional face fields.
function faceOf(device) {
  const level = levelOf(device);
  if (level === null) return null;
  const face = { value: level, ring: level, number: String(level), unit: '%' };
  const parts = [['L', device.left], ['R', device.right], ['Case', device.casePercent]]
    .filter(([, percent]) => typeof percent === 'number')
    .map(([part, percent]) => `${part} ${percent}`);
  if (parts.length) face.detail = parts.join(' · ');
  if (level <= LOW && !device.charging) face.cap = 'accent';
  return face;
}

// The `device` text setting holds the device name; empty = the first device found. An exact match
// first, then a case-insensitive one, so a saved name still matches after macOS renames a device.
function pickDevice(devices, wanted) {
  if (!devices.length) return null;
  const name = String(wanted ?? '').trim();
  if (!name) return devices[0];
  return (
    devices.find((d) => d.name === name) ??
    devices.find((d) => d.name.toLowerCase() === name.toLowerCase()) ??
    null
  );
}

// --- Commands, polling and the SDK --------------------------------------------------------------------------------------------

const IOREG_ARGS = ['/usr/sbin/ioreg', '-r', '-k', 'BatteryPercent', '-l'];
const PROFILER_ARGS = ['/usr/sbin/system_profiler', 'SPBluetoothDataType', '-json'];
const POLL_MS = 60000;
const CHARGING_MARK = ' ⚡';
const LOW = 20;

// Runs one command with a fixed argv and no shell (execFile never spawns one). A failed or timed
// out command reads as empty output, never a crash: the next poll simply tries again.
const realRunner = (argv) =>
  new Promise((resolve) => {
    execFile(
      argv[0],
      argv.slice(1),
      { timeout: 20000, maxBuffer: 8 * 1024 * 1024, windowsHide: true },
      (error, stdout) => resolve(error ? '' : String(stdout)),
    );
  });

// All message handling, with the command runner, timers and sender injected so tests can fake
// them (no network, no real commands, fake clocks).
function makeCore({ runner = realRunner, timers = { setInterval, clearInterval }, send, pollMs = POLL_MS }) {
  const keys = new Map(); // context -> settings, only while the key is visible
  let timer = null; // the 60 s poll, alive only while at least one key is visible
  let devices = []; // the last reading

  async function read() {
    // system_profiler can take a couple of seconds; one shared read feeds every visible key.
    const [ioregText, profilerText] = await Promise.all([runner(IOREG_ARGS), runner(PROFILER_ARGS)]);
    devices = mergeDevices(parseIoreg(ioregText), parseSystemProfiler(profilerText));
    for (const context of keys.keys()) show(context);
  }

  function show(context) {
    const settings = keys.get(context) ?? {};
    const device = pickDevice(devices, settings.device);
    if (!device) {
      send({
        event: 'setTitle',
        context,
        payload: { title: devices.length ? 'Not found' : 'No device' },
      });
      return;
    }
    const face = faceOf(device);
    if (face) send({ event: 'setFeedback', context, payload: face });
    send({
      event: 'setTitle',
      context,
      payload: { title: device.name + (device.charging ? CHARGING_MARK : '') },
    });
  }

  function startPolling() {
    if (timer !== null) return;
    read(); // show something right away, then every 60 s
    timer = timers.setInterval(read, pollMs);
  }

  function stopPolling() {
    if (timer === null) return;
    timers.clearInterval(timer);
    timer = null;
  }

  return {
    handle(message) {
      const { event, context, payload = {} } = message ?? {};
      if (!context) return;
      const settings = payload.settings ?? {};
      switch (event) {
        case 'willAppear':
          keys.set(context, settings);
          startPolling();
          break;
        case 'didReceiveSettings':
          // Re-draw from the last reading; no command run for a settings edit.
          if (keys.has(context)) {
            keys.set(context, settings);
            show(context);
          }
          break;
        case 'willDisappear':
          keys.delete(context);
          if (keys.size === 0) stopPolling();
          break;
        default:
          break;
      }
    },
    stop() {
      stopPolling();
      keys.clear();
    },
  };
}

// --- The SDK process -----------------------------------------------------------------------------------------------------------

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
  const core = makeCore({ send });
  socket.addEventListener('open', () => send({ event: registerEvent, uuid: pluginUUID }));
  socket.addEventListener('close', () => {
    core.stop(); // the plugin is going away: stop polling too
    process.exit(0);
  });
  socket.addEventListener('message', (frame) => {
    let message;
    try {
      message = JSON.parse(frame.data);
    } catch {
      return;
    }
    core.handle(message);
  });
}

if (require.main === module) main();

module.exports = {
  IOREG_ARGS,
  PROFILER_ARGS,
  POLL_MS,
  parseIoreg,
  parseSystemProfiler,
  mergeDevices,
  levelOf,
  faceOf,
  pickDevice,
  makeCore,
};
