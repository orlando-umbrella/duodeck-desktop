'use strict';

// Unit tests for the Keep Mac awake plugin: a fake spawner (fixtures/fake-spawner.js) and a fake clock
// (fixtures/fake-clock.js) are injected into createKeepAwake, so nothing here touches a real caffeinate,
// a real timer or the network (except the one kill test, which starts a real caffeinate and ends it). Run with `node --test` in this bundle's folder. (The runner also loads the plain
// fixture modules under test/fixtures/ as test files; they define no tests, so they pass trivially.)
const test = require('node:test');
const assert = require('node:assert');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const { setTimeout: delay } = require('node:timers/promises');
const { createKeepAwake, CAFFEINATE_ARGV, DURATIONS_MS, HIDDEN_LIMIT_MS } = require('../bin/plugin.js');
const { createFakeSpawner } = require('./fixtures/fake-spawner.js');
const { createFakeClock } = require('./fixtures/fake-clock.js');

// One plugin instance wired to fakes, with one key already on the deck (context 'key').
function setup(settings = {}) {
  const spawner = createFakeSpawner();
  const clock = createFakeClock();
  const sent = [];
  const awake = createKeepAwake({
    spawn: spawner.spawn.bind(spawner),
    schedule: clock.setTimeout.bind(clock),
    unschedule: clock.clearTimeout.bind(clock),
    send: (message) => sent.push(message),
  });
  awake.appear('key', settings);
  return {
    spawner,
    clock,
    sent,
    awake,
    // The last on/off face the plugin sent for 'key'.
    face: () => {
      const faces = sent.filter((m) => m.event === 'setFeedback' && m.context === 'key');
      return faces.at(-1)?.payload.on;
    },
    press: () => awake.press('key', settings),
  };
}

test('on spawns exactly caffeinate -di, no shell; the face shows on', () => {
  const { spawner, press, face } = setup();
  assert.strictEqual(face(), false); // starts off
  press();
  assert.strictEqual(spawner.calls.length, 1);
  const call = spawner.calls[0];
  assert.strictEqual(call.program, '/usr/bin/caffeinate');
  assert.deepStrictEqual(call.argv, CAFFEINATE_ARGV); // ['-di', '-w', <plugin pid>]
  assert.strictEqual(call.argv[0], '-di');
  assert.ok(!call.options?.shell); // never a shell
  assert.strictEqual(face(), true);
});

test('off kills the spawned child and shows off; no respawn', () => {
  const { spawner, press, face } = setup();
  press();
  const child = spawner.children[0];
  press();
  assert.strictEqual(spawner.calls.length, 1); // off does not spawn
  assert.strictEqual(child.killed, true);
  assert.deepStrictEqual(child.killSignals, ['SIGTERM']);
  assert.strictEqual(face(), false);
});

test('a timed duration turns the key off when the time is up', () => {
  for (const [duration, ms] of Object.entries(DURATIONS_MS)) {
    const { spawner, clock, press, face } = setup({ duration });
    press();
    const child = spawner.children[0];
    clock.advance(ms - 1);
    assert.strictEqual(child.killed, false, `${duration}: still on just before the end`);
    assert.strictEqual(face(), true);
    clock.advance(1);
    assert.strictEqual(child.killed, true, `${duration}: released at the deadline`);
    assert.strictEqual(face(), false);
  }
});

test('indefinite never turns the key off by itself', () => {
  const { spawner, clock, press, face } = setup({ duration: 'indefinite' });
  press();
  const child = spawner.children[0];
  clock.advance(3 * 60 * 60 * 1000); // far past every timed duration
  assert.strictEqual(child.killed, false);
  assert.strictEqual(face(), true);
  assert.strictEqual(clock.pending, 0); // no timer was ever armed
});

test('changing the duration while on re-arms the auto-off', () => {
  const { spawner, clock, awake, face } = setup({ duration: 'indefinite' });
  awake.press('key', { duration: 'indefinite' });
  awake.settings('key', { duration: '30min' });
  clock.advance(DURATIONS_MS['30min']);
  assert.strictEqual(spawner.children[0].killed, true);
  assert.strictEqual(face(), false);
});

test('switching to indefinite while on cancels the pending auto-off', () => {
  const { spawner, clock, awake, face } = setup({ duration: '30min' });
  awake.press('key', { duration: '30min' });
  awake.settings('key', { duration: 'indefinite' });
  clock.advance(2 * 60 * 60 * 1000);
  assert.strictEqual(spawner.children[0].killed, false);
  assert.strictEqual(face(), true);
  assert.strictEqual(clock.pending, 0);
});

test('a hold survives a page change or disconnect, and the key returns showing on', () => {
  const { spawner, clock, awake, press, face, sent } = setup({ duration: 'indefinite' });
  press();
  const before = sent.length;
  awake.disappear('key');
  clock.advance(HIDDEN_LIMIT_MS - 1);
  assert.strictEqual(spawner.children[0].killed, false);
  assert.strictEqual(sent.length, before); // nothing is sent to a key that is not on screen
  awake.appear('key', { duration: 'indefinite' });
  assert.strictEqual(face(), true);
  clock.advance(HIDDEN_LIMIT_MS); // visible again: the hidden limit no longer counts
  assert.strictEqual(spawner.children[0].killed, false);
});

test('returning does not restart a timed hold, and the time ends it while hidden', () => {
  const { spawner, clock, awake, press, face } = setup({ duration: '1h' });
  press();
  clock.advance(DURATIONS_MS['30min']);
  awake.disappear('key');
  awake.appear('key', { duration: '1h' });
  awake.disappear('key');
  clock.advance(DURATIONS_MS['30min']);
  assert.strictEqual(spawner.children[0].killed, true);
  awake.appear('key', { duration: '1h' });
  assert.strictEqual(face(), false);
});

test('a removed key: the hold ends once no key has been seen for the limit', () => {
  const { spawner, clock, awake, press } = setup();
  press();
  awake.disappear('key');
  clock.advance(HIDDEN_LIMIT_MS);
  assert.strictEqual(spawner.children[0].killed, true);
  assert.strictEqual(clock.pending, 0);
});

test('any Keep awake key shows the one hold and can turn it off', () => {
  const { spawner, awake, press, sent } = setup();
  press();
  awake.disappear('key');
  awake.appear('other'); // the first key was removed, or this one is on another page
  assert.deepStrictEqual(sent.at(-1), { event: 'setFeedback', context: 'other', payload: { on: true } });
  awake.press('other');
  assert.strictEqual(spawner.calls.length, 1); // off, not a second caffeinate
  assert.strictEqual(spawner.children[0].killed, true);
  assert.strictEqual(sent.at(-1).payload.on, false);
});

test('stopping the plugin releases the hold, hidden or not', () => {
  const { spawner, clock, awake, press } = setup();
  press();
  awake.disappear('key');
  awake.stop();
  assert.strictEqual(spawner.children[0].killed, true);
  assert.strictEqual(clock.pending, 0);
});

test('a plugin that is killed outright takes its caffeinate with it', { skip: process.platform !== 'darwin' }, async (t) => {
  // The engine stops a plugin with SIGKILL, so no exit hook runs: the real caffeinate has to notice by itself.
  const script = `
    const { createKeepAwake } = require(${JSON.stringify(require.resolve('../bin/plugin.js'))});
    const { spawn } = require('node:child_process');
    createKeepAwake({
      send() {},
      spawn: (program, argv) => { const child = spawn(program, argv); console.log(child.pid); return child; },
    }).press('key');
  `;
  const plugin = spawn(process.execPath, ['-e', script], { stdio: ['ignore', 'pipe', 'inherit'] });
  const pid = Number(String((await once(plugin.stdout, 'data'))[0]).trim());
  const alive = () => {
    try {
      return process.kill(pid, 0);
    } catch {
      return false;
    }
  };
  t.after(() => alive() && process.kill(pid));
  assert.ok(alive());
  await delay(500); // let caffeinate start watching
  plugin.kill('SIGKILL');
  for (let i = 0; i < 50 && alive(); i++) await delay(100);
  assert.ok(!alive(), 'caffeinate outlived its plugin');
});

test('stop and release are safe to repeat', () => {
  const { spawner, press, awake } = setup();
  press();
  awake.stop();
  awake.stop();
  press(); // a fresh press after stop spawns a new child and shows on again
  assert.strictEqual(spawner.calls.length, 2);
  assert.strictEqual(spawner.children[1].killed, false);
  awake.stop();
  assert.strictEqual(spawner.children[1].killed, true);
});

test('caffeinate dying or failing to start shows off, never a false on', () => {
  for (const [event, args] of [['exit', [1, null]], ['error', [new Error('spawn ENOENT')]]]) {
    const { spawner, press, face } = setup();
    press();
    assert.strictEqual(face(), true);
    spawner.children[0].emit(event, ...args);
    assert.strictEqual(face(), false);
    press(); // a fresh press turns it on again with a new child
    assert.strictEqual(spawner.calls.length, 2);
    assert.strictEqual(face(), true);
  }
});

test('a deliberate off is not reported as a lost hold', () => {
  const { spawner, press, face, sent } = setup();
  press();
  press(); // off: release() clears the child before killing it
  const before = sent.length;
  spawner.children[0].emit('exit', null, 'SIGTERM');
  assert.strictEqual(sent.length, before); // nothing more sent
  assert.strictEqual(face(), false);
});
