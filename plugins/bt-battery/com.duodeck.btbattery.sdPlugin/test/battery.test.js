// Tests for the Bluetooth battery plugin: the parsers run on committed fixture output only (no
// network, no real commands — the command runner is a fake that records the argv), and the
// polling clock is node:test's fake timers. Run with `node --test` in this bundle folder.
'use strict';

const assert = require('node:assert/strict');
const { test, mock } = require('node:test');
const fs = require('node:fs');
const path = require('node:path');

const plugin = require('../bin/plugin.js');
const { IOREG_ARGS, PROFILER_ARGS } = plugin;

const fixture = (name) => fs.readFileSync(path.join(__dirname, 'fixtures', name), 'utf8');
const IOREG = fixture('ioreg.txt');
const PROFILER = fixture('system_profiler.json');
const IOREG_EMPTY = fixture('ioreg-empty.txt');
const PROFILER_EMPTY = fixture('system_profiler-empty.json');

// A fake runner: records the exact argv it was called with and answers with fixture output.
const fakeRunner = (texts) => {
  const calls = [];
  return {
    calls,
    run(argv) {
      calls.push(argv);
      return Promise.resolve(argv[0] === '/usr/sbin/ioreg' ? texts.ioreg : texts.profiler);
    },
  };
};

// Lets the promise chains of an in-flight read settle (the fake runner never blocks).
const flush = async () => {
  for (let i = 0; i < 20; i++) await Promise.resolve();
};

// A core wired to fakes: the sends are recorded, the runner is the fake above.
const wired = (texts) => {
  const runner = fakeRunner(texts);
  const sent = [];
  const core = plugin.makeCore({ runner: runner.run, send: (m) => sent.push(m) });
  return { core, runner, sent };
};

// --- Parsers ------------------------------------------------------------------------------------------------------------------

test('parseIoreg turns the fixture into named devices with percent and charging', () => {
  assert.deepEqual(plugin.parseIoreg(IOREG), [
    { name: 'Magic Keyboard', percent: 62, charging: true },
    { name: 'Magic Mouse', percent: 77, charging: false },
    { name: 'Magic Trackpad', percent: 41, charging: false },
    { name: 'Wireless Controller', percent: 55, charging: false },
  ]);
});

test('parseIoreg gives no devices for empty output', () => {
  assert.deepEqual(plugin.parseIoreg(IOREG_EMPTY), []);
  assert.deepEqual(plugin.parseIoreg(''), []);
});

test('parseSystemProfiler reads AirPods left/right/case and single-battery devices', () => {
  assert.deepEqual(plugin.parseSystemProfiler(PROFILER), [
    { name: 'AirPods Pro', percent: null, left: 91, right: 89, casePercent: 88, charging: false },
    { name: 'Magic Keyboard', percent: 62, left: null, right: null, casePercent: null, charging: false },
    { name: 'Wireless Controller', percent: 55, left: null, right: null, casePercent: null, charging: false },
  ]);
});

test('parseSystemProfiler gives no devices when nothing is connected', () => {
  assert.deepEqual(plugin.parseSystemProfiler(PROFILER_EMPTY), []);
  assert.deepEqual(plugin.parseSystemProfiler(''), []);
  assert.deepEqual(plugin.parseSystemProfiler('not json'), []);
});

test('mergeDevices joins both readings by name and keeps ioreg charging', () => {
  const devices = plugin.mergeDevices(plugin.parseIoreg(IOREG), plugin.parseSystemProfiler(PROFILER));
  assert.deepEqual(devices, [
    { name: 'Magic Keyboard', percent: 62, left: null, right: null, casePercent: null, charging: true },
    { name: 'Magic Mouse', percent: 77, left: null, right: null, casePercent: null, charging: false },
    { name: 'Magic Trackpad', percent: 41, left: null, right: null, casePercent: null, charging: false },
    { name: 'Wireless Controller', percent: 55, left: null, right: null, casePercent: null, charging: false },
    { name: 'AirPods Pro', percent: null, left: 91, right: 89, casePercent: 88, charging: false },
  ]);
  assert.deepEqual(plugin.mergeDevices([], []), []);
});

test('levelOf: a device percent, or the lowest reported AirPods part', () => {
  const devices = plugin.mergeDevices(plugin.parseIoreg(IOREG), plugin.parseSystemProfiler(PROFILER));
  assert.equal(plugin.levelOf(devices[0]), 62);
  assert.equal(plugin.levelOf(devices[4]), 88); // min(91 left, 89 right, 88 case)
  assert.equal(plugin.levelOf(null), null);
});

test('faceOf: a ring with the percent, the AirPods parts, and an accent cap only when low', () => {
  assert.equal(plugin.faceOf(null), null);
  const low = { name: 'Mouse', percent: 20, left: null, right: null, casePercent: null, charging: false };
  assert.deepEqual(plugin.faceOf(low), { value: 20, ring: 20, number: '20', unit: '%', cap: 'accent' });
  assert.equal(plugin.faceOf({ ...low, charging: true }).cap, undefined);
  // The engine refuses a second line over 32 characters (docs/PROTOCOL.md, "Richer faces").
  const full = plugin.faceOf({ ...low, percent: null, left: 100, right: 100, casePercent: 100 });
  assert.equal(full.detail, 'L 100 · R 100 · Case 100');
  assert.ok([...full.detail].length <= 32);
});

// --- The commands: fixed argv, no shell --------------------------------------------------------------------------------------------------------------

test('reads batteries with the two fixed argv and never a shell', async () => {
  const { core, runner, sent } = wired({ ioreg: IOREG, profiler: PROFILER });
  core.handle({ event: 'willAppear', context: 'c1', payload: { settings: {} } });
  await flush();
  assert.deepEqual(runner.calls, [IOREG_ARGS, PROFILER_ARGS]);
  assert.deepEqual(IOREG_ARGS, ['/usr/sbin/ioreg', '-r', '-k', 'BatteryPercent', '-l']);
  assert.deepEqual(PROFILER_ARGS, ['/usr/sbin/system_profiler', 'SPBluetoothDataType', '-json']);
  assert.ok(sent.length > 0); // the reading reached the face
  core.stop();
});

test('the plugin source runs no shell, no eval, no network', () => {
  const source = fs.readFileSync(path.join(__dirname, '..', 'bin', 'plugin.js'), 'utf8');
  assert.ok(!/shell\s*:\s*true/.test(source));
  assert.ok(!/\b(exec|execSync|spawnSync|spawnShell|system)\s*\(/.test(source));
  assert.ok(!/\beval\s*\(|new\s+Function/.test(source));
  assert.ok(!/require\s*\(\s*['"](?!node:)/.test(source));
});

// --- The face: setFeedback level and setTitle charging -----------------------------------------------------------------------------------------------

test('the face sends the level with setFeedback and the charging state with setTitle', async () => {
  const { core, sent } = wired({ ioreg: IOREG, profiler: PROFILER });
  core.handle({ event: 'willAppear', context: 'c1', payload: { settings: {} } });
  await flush();
  assert.deepEqual(sent, [
    { event: 'setFeedback', context: 'c1', payload: { value: 62, ring: 62, number: '62', unit: '%' } },
    { event: 'setTitle', context: 'c1', payload: { title: 'Magic Keyboard ⚡' } }, // charging: Yes in the fixture
  ]);
  core.stop();
});

test('the device setting picks the device; empty = the first device found', async () => {
  const { core, runner, sent } = wired({ ioreg: IOREG, profiler: PROFILER });
  core.handle({ event: 'willAppear', context: 'c1', payload: { settings: { device: 'AirPods Pro' } } });
  await flush();
  assert.deepEqual(sent, [
    { event: 'setFeedback', context: 'c1', payload: { value: 88, ring: 88, number: '88', unit: '%', detail: 'L 91 · R 89 · Case 88' } },
    { event: 'setTitle', context: 'c1', payload: { title: 'AirPods Pro' } },
  ]);

  // A settings edit re-draws from the last reading without running the commands again.
  const calls = runner.calls.length;
  core.handle({ event: 'didReceiveSettings', context: 'c1', payload: { settings: { device: 'Magic Mouse' } } });
  await flush();
  assert.equal(runner.calls.length, calls);
  assert.deepEqual(sent.slice(-2), [
    { event: 'setFeedback', context: 'c1', payload: { value: 77, ring: 77, number: '77', unit: '%' } },
    { event: 'setTitle', context: 'c1', payload: { title: 'Magic Mouse' } },
  ]);

  core.handle({ event: 'didReceiveSettings', context: 'c1', payload: { settings: { device: 'magic trackpad' } } });
  await flush();
  assert.deepEqual(sent.slice(-2), [
    { event: 'setFeedback', context: 'c1', payload: { value: 41, ring: 41, number: '41', unit: '%' } },
    { event: 'setTitle', context: 'c1', payload: { title: 'Magic Trackpad' } },
  ]);
  core.stop();
});

test('a name that matches nothing shows Not found and clears the level', async () => {
  const { core, sent } = wired({ ioreg: IOREG, profiler: PROFILER });
  core.handle({ event: 'willAppear', context: 'c1', payload: { settings: { device: 'Bogus' } } });
  await flush();
  assert.deepEqual(sent, [
    { event: 'setFeedback', context: 'c1', payload: {} },
    { event: 'setTitle', context: 'c1', payload: { title: 'Not found' } },
  ]);
  core.stop();
});

test('no devices found shows No device and no level', async () => {
  const { core, sent } = wired({ ioreg: IOREG_EMPTY, profiler: PROFILER_EMPTY });
  core.handle({ event: 'willAppear', context: 'c1', payload: { settings: {} } });
  await flush();
  assert.deepEqual(sent, [
    { event: 'setFeedback', context: 'c1', payload: {} },
    { event: 'setTitle', context: 'c1', payload: { title: 'No device' } },
  ]);
  core.stop();
});

test('one shared read feeds every visible key', async () => {
  const { core, runner, sent } = wired({ ioreg: IOREG, profiler: PROFILER });
  core.handle({ event: 'willAppear', context: 'c1', payload: { settings: { device: 'Magic Mouse' } } });
  core.handle({ event: 'willAppear', context: 'c2', payload: { settings: { device: 'Magic Trackpad' } } });
  await flush();
  assert.equal(runner.calls.length, 2); // one ioreg and one system_profiler call, for both keys
  assert.deepEqual(sent, [
    { event: 'setFeedback', context: 'c1', payload: { value: 77, ring: 77, number: '77', unit: '%' } },
    { event: 'setTitle', context: 'c1', payload: { title: 'Magic Mouse' } },
    { event: 'setFeedback', context: 'c2', payload: { value: 41, ring: 41, number: '41', unit: '%' } },
    { event: 'setTitle', context: 'c2', payload: { title: 'Magic Trackpad' } },
  ]);
  core.stop();
});

test('a device that disconnects takes its old level off the key', async () => {
  const texts = { ioreg: IOREG_EMPTY, profiler: PROFILER };
  const { core, sent } = wired(texts);
  core.handle({ event: 'willAppear', context: 'c1', payload: { settings: { device: 'AirPods Pro' } } });
  await flush();
  assert.equal(sent[0].payload.value, 88);

  sent.length = 0;
  texts.profiler = PROFILER_EMPTY;
  core.handle({ event: 'willDisappear', context: 'c1' });
  core.handle({ event: 'willAppear', context: 'c1', payload: { settings: { device: 'AirPods Pro' } } });
  await flush();
  assert.deepEqual(sent, [
    { event: 'setFeedback', context: 'c1', payload: {} },
    { event: 'setTitle', context: 'c1', payload: { title: 'No device' } },
  ]);
  core.stop();
});

// --- Polling: every 60 s, only while visible --------------------------------------------------------------------------------------------------------

test('polls every 60 s only while a key is visible, and stops on disappear and stop', async () => {
  mock.timers.enable({ apis: ['setInterval'] }); // clearInterval is mocked with it
  try {
    const { core, runner } = wired({ ioreg: IOREG, profiler: PROFILER });
    const ioregCalls = () => runner.calls.filter((argv) => argv[0] === '/usr/sbin/ioreg').length;

    core.handle({ event: 'willAppear', context: 'c1', payload: { settings: {} } });
    await flush();
    assert.equal(ioregCalls(), 1); // an immediate read on appear

    mock.timers.tick(60000);
    await flush();
    assert.equal(ioregCalls(), 2);

    mock.timers.tick(60000);
    await flush();
    assert.equal(ioregCalls(), 3);

    core.handle({ event: 'willDisappear', context: 'c1' });
    mock.timers.tick(120000); // the last key is gone: nothing more is read
    await flush();
    assert.equal(ioregCalls(), 3);

    core.handle({ event: 'willAppear', context: 'c2', payload: { settings: {} } }); // visible again
    await flush();
    assert.equal(ioregCalls(), 4);
    mock.timers.tick(60000);
    await flush();
    assert.equal(ioregCalls(), 5);

    core.stop(); // the plugin is going away: polling stops
    mock.timers.tick(120000);
    await flush();
    assert.equal(ioregCalls(), 5);
  } finally {
    mock.timers.reset();
  }
});
