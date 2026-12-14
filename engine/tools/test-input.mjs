#!/usr/bin/env node
// e2e: pointer + keyboard messages for the Duo showcase profiles.
//   cargo build && node tools/test-input.mjs          # sink mode: events are logged, nothing moves
//   node tools/test-input.mjs --real                   # also moves the real cursor +40 px and back (needs Accessibility)
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {readFile} from 'node:fs/promises';
import {join} from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';
import {startEngine, until} from './e2e-lib.mjs';

const real = process.argv.includes('--real');
const lines = async sink => (await readFile(sink, 'utf8').catch(() => '')).split('\n').filter(Boolean).map(l => JSON.parse(l));

async function sinkMode() {
  const sinkDir = process.env.TMPDIR || '/tmp';
  const sink = join(sinkDir, `duodeck-input-sink-${process.pid}.jsonl`);
  const engine = await startEngine({env: {DUODECK_INPUT_SINK: sink}});
  try {
    const phone = await engine.pairedPhone();
    // Unauthenticated sockets cannot inject input.
    const stranger = await engine.connect();
    stranger.event('pointer.move', {dx: 500, dy: 500});
    stranger.event('key.text', {text: 'nope'});
    await delay(200);
    assert.equal((await lines(sink)).length, 0, 'unauthenticated input must be ignored');

    // 1. A 250 Hz trackpad drag: 300 samples. Total motion is preserved whether or not they coalesce.
    for (let i = 0; i < 300; i++) { phone.event('pointer.move', {dx: 1, dy: -2}); if (i % 3 === 0) await delay(4); }
    phone.event('pointer.button', {button: 'left', down: true});
    phone.event('pointer.move', {dx: 10, dy: 0});
    phone.event('pointer.button', {button: 'left', down: false});
    phone.event('pointer.button', {button: 'right', down: true});
    phone.event('pointer.button', {button: 'right', down: false});
    phone.event('pointer.scroll', {dx: 0, dy: 3}); phone.event('pointer.scroll', {dx: 2, dy: 4});
    phone.event('key.text', {text: 'Héllo 👋\n'});
    phone.event('key.combo', {keys: ['cmd', 'shift', '4']});
    phone.event('key.combo', {keys: 'ctrl+left'});
    // Garbage does not kill the socket.
    phone.ws.send('{"type":"pointer.move","data":{"dx":"x"}}');
    phone.ws.send('{"type":"key.combo","data":{"keys":["cmd","nope"]}}');
    const events = await until(async () => { const l = await lines(sink); return l.some(e => e.kind === 'combo' && e.key === 123) ? l : undefined; }, 'all events');
    const moves = events.filter(e => e.kind === 'move');
    const before = events.slice(0, events.findIndex(e => e.kind === 'button'));
    const sum = list => list.reduce(([x, y], e) => [x + e.dx, y + e.dy], [0, 0]);
    assert.deepEqual(sum(before.filter(e => e.kind === 'move')), [300, -600], 'moves before the click add up');
    const kinds = events.map(e => e.kind === 'button' ? `${e.button}:${e.down}` : e.kind);
    const tail = kinds.slice(kinds.indexOf('left:true'));
    assert.deepEqual(tail, ['left:true', 'move', 'left:false', 'right:true', 'right:false', 'scroll', 'text', 'combo', 'combo']);
    assert.deepEqual(events.find(e => e.kind === 'scroll'), {kind: 'scroll', dx: 2, dy: 7}, 'scrolls coalesce');
    assert.equal(events.find(e => e.kind === 'text').text, 'Héllo 👋\n');
    assert.deepEqual(events.filter(e => e.kind === 'combo').map(e => [e.flags, e.key]), [[(1 << 20) | (1 << 17), 21], [1 << 18, 123]]);
    console.log(`motion preserved: 300 samples became ${before.filter(e => e.kind === 'move').length} OS event(s); order, scroll, text and combos correct: PASS`);

    // 1b. Held modifiers: real key.modifiers state that mouse buttons and combos carry (control-click, cmd+tab), and system keys.
    const mark = (await lines(sink)).length;
    phone.event('key.modifiers', {keys: ['ctrl']});
    phone.event('pointer.button', {button: 'left', down: true});
    phone.event('pointer.button', {button: 'left', down: false});
    phone.event('key.modifiers', {keys: ['cmd']});
    phone.event('key.combo', {keys: ['tab']});
    phone.event('key.combo', {keys: ['tab']});
    phone.event('key.modifiers', {keys: []});
    phone.event('key.combo', {keys: ['tab']});
    phone.event('key.system', {key: 'volumeup'});
    phone.ws.send('{"type":"key.modifiers","data":{"keys":["tab"]}}');
    phone.ws.send('{"type":"key.system","data":{"key":"eject"}}');
    phone.event('key.system', {key: 'playpause'});
    const held = await until(async () => { const l = (await lines(sink)).slice(mark); return l.some(e => e.key === 'playpause') ? l : undefined; }, 'modifier events');
    const CTRL = 1 << 18, CMD = 1 << 20;
    assert.deepEqual(held.map(e => e.kind === 'button' ? `${e.button}:${e.down}:${e.flags}` : e.kind === 'combo' ? `combo:${e.key}:${e.flags}` : e.kind === 'modifiers' ? `mods:${e.flags}` : `system:${e.key}`), [
      `mods:${CTRL}`, `left:true:${CTRL}`, `left:false:${CTRL}`, `mods:${CMD}`, `combo:48:${CMD}`, `combo:48:${CMD}`, 'mods:0', 'combo:48:0', 'system:volumeup', 'system:playpause',
    ]);
    console.log('held modifiers reach clicks and combos until released; system keys and bad modifiers handled: PASS');

    // 2. Latency (engine side: frame received -> event posted), from the engine's own counters.
    const stats = (await engine.admin({type: 'status'})).input;
    console.log(`engine latency: ${stats.events} events, mean ${stats.meanUs} us, max ${stats.maxUs} us, over the ${stats.targetUs} us target: ${stats.overTarget}, coalesced away: ${stats.coalesced}`);
    assert.ok(stats.meanUs < stats.targetUs, `mean ${stats.meanUs} us over target`);
    assert.ok(stats.maxUs < stats.targetUs * 3, `worst case ${stats.maxUs} us`);
    assert.equal((await phone.request('engine.info')).os, 'macos');
    console.log('socket stayed healthy after bad frames: PASS');
  } finally { await engine.close(); }
}

async function realMode() {
  const engine = await startEngine();
  try {
    const phone = await engine.pairedPhone();
    const accessibility = (await engine.admin({type: 'status'})).accessibility;
    const where = () => JSON.parse(execFileSync('/usr/bin/osascript', ['-l', 'JavaScript', '-e', "ObjC.import('CoreGraphics'); const p=$.CGEventGetLocation($.CGEventCreate($())); JSON.stringify([p.x,p.y])"]).toString());
    const start = where();
    phone.event('pointer.move', {dx: 40, dy: 0});
    if (!accessibility) {
      const err = await phone.wait(m => m.type === 'input.error', 'input.error event', 5000);
      assert.equal(err.data.code, 'accessibility_required');
      console.log('REAL: Accessibility not granted to this process -> input.error accessibility_required reported (cursor untouched): PASS');
      return;
    }
    await until(() => Math.abs(where()[0] - start[0] - 40) < 2, 'cursor moved +40');
    phone.event('pointer.move', {dx: -40, dy: 0});
    await until(() => Math.abs(where()[0] - start[0]) < 2, 'cursor moved back');
    console.log(`REAL: cursor moved +40 and back with CGEvent (start ${start}): PASS`);
    // F13 is a key nothing listens to: proves the keyboard path posts without typing into a window.
    phone.event('key.combo', {keys: ['f13']});
    const stats = await until(async () => { const s = (await engine.admin({type: 'status'})).input; return s.events >= 3 ? s : undefined; }, 'input stats');
    assert.equal(stats.failed, 0, 'no failed posts');
    console.log(`REAL: key.combo f13 posted; ${stats.events} events, ${stats.failed} failed, max ${stats.maxUs} us: PASS`);
  } finally { await engine.close(); }
}

await (real ? realMode() : sinkMode());
console.log('INPUT E2E: ALL PASS');
