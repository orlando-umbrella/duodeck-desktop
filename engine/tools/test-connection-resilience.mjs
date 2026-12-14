#!/usr/bin/env node
// Investigation of "No connection" while adding plugin actions.
// Reproduces the app's flow against a real engine: connected session, slots.show, plugin.install from a
// (slow) local catalogue, then slots.show with the new plugin's action. Reports what the ENGINE does:
// does the socket stay up, how long do requests take, what does a rejected slots.show look like.
//   cargo build && node tools/test-connection-resilience.mjs
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {execFileSync} from 'node:child_process';
import {cp, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import http from 'node:http';
import {homedir, tmpdir} from 'node:os';
import {join} from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';
import {startEngine, until} from './e2e-lib.mjs';

const work = await mkdtemp(join(tmpdir(), 'duodeck-resilience-'));
const counter = process.env.DUODECK_COUNTER_BUNDLE || join(homedir(), 'Library/Application Support/DuoDeck/Plugins/com.duodeck.counter.sdPlugin');
// Fixture plugin "com.duodeck.extra": the counter bundle under another plugin id (its code registers
// the counter's action uuid, so that stays), zipped and served slowly.
const bundle = join(work, 'zip', 'com.duodeck.extra.sdPlugin');
await cp(counter, bundle, {recursive: true, filter: p => !p.includes('/logs/')});
const manifest = JSON.parse(await readFile(join(bundle, 'manifest.json'), 'utf8'));
manifest.UUID = 'com.duodeck.extra';
await writeFile(join(bundle, 'manifest.json'), JSON.stringify(manifest));
execFileSync('/usr/bin/zip', ['-qr', join(work, 'extra.zip'), 'com.duodeck.extra.sdPlugin'], {cwd: join(work, 'zip')});
const zip = await readFile(join(work, 'extra.zip'));
const server = http.createServer(async (req, res) => {
  // ~2.4 s download in 12 slices: long enough to overlap the other requests.
  res.writeHead(200, {'Content-Length': zip.length});
  const step = Math.ceil(zip.length / 12);
  for (let i = 0; i < zip.length; i += step) { res.write(zip.subarray(i, i + step)); await delay(200); }
  res.end();
}).listen(0, '127.0.0.1');
await new Promise(r => server.once('listening', r));
await writeFile(join(work, 'catalogue.json'), JSON.stringify({schemaVersion: 1, updatedAt: '2026-12-13', plugins: [{
  id: 'com.duodeck.extra', name: 'Extra', author: 'test', description: 'fixture', category: 'test', license: 'MIT', repository: 'https://example.invalid',
  version: manifest.Version, runtime: 'nodejs', os: ['macos'],
  download: {url: `http://127.0.0.1:${server.address().port}/extra.zip`, sha256: createHash('sha256').update(zip).digest('hex'), sizeBytes: zip.length},
  actionsCount: 1, tested: {status: 'verified', os: ['macos'], testedAt: '2026-12-13', engineVersion: '0.1.0', notes: 'fixture'}}]}));

const engine = await startEngine({args: ['--catalogue', join(work, 'catalogue.json')]});
try {
  const phone = await engine.pairedPhone();
  const geometry = {rows: 3, columns: 4, dials: 0, strip: false};
  const slot = (slotId, position, action) => ({slotId, position, controller: 'Keypad', action, settings: {}, state: 0});
  const timed = async (type, params) => { const t = performance.now(); const r = await phone.raw(type, params); return [r, performance.now() - t]; };

  // A. Baseline: install the first plugin straight away so a real plugin is registered.
  const info0 = await phone.request('engine.info');
  console.log(`engine.info plugins at start: ${info0.plugins.map(p => p.id)}`);

  // B. A REJECTED slots.show (unknown action: what the app sends if it adds an action the engine
  //    does not have) is an error RESPONSE; it must not drop the socket or the live deck.
  await phone.request('slots.show', {geometry, slots: [slot('ok', 0, 'com.duodeck.computer.open-link')]});
  const [rejected] = await timed('slots.show', {geometry, slots: [slot('ok', 0, 'com.duodeck.computer.open-link'), slot('new', 1, 'com.duodeck.counter.increment')]});
  assert.equal(rejected.ok, false);
  assert.equal(rejected.error.code, 'invalid_request');
  assert.match(rejected.error.message, /action not installed: com\.duodeck\.counter\.increment/);
  assert.equal(phone.isClosed(), false, 'engine kept the socket open after a rejected slots.show');
  assert.equal((await phone.request('engine.info')).os, 'macos', 'the same session still answers');
  console.log(`B. rejected slots.show -> ${rejected.error.code} "${rejected.error.message}"; socket still open, session still answers: PASS`);
  console.log('   (The ENGINE keeps the connection. The app turns this error into "No connection": see docs/PROTOCOL.md, "Rejected slots.show".)');

  // C. Install while the session keeps working. Measure every round trip during the slow download.
  const install = phone.raw('plugin.install', {id: 'com.duodeck.extra'});
  const samples = [];
  const stop = Date.now() + 4000;
  let installed = false;
  install.then(() => installed = true);
  while (!installed && Date.now() < stop) {
    const [info, ms] = await timed('engine.info'); assert.equal(info.ok, true); samples.push(ms);
    const [show, ms2] = await timed('slots.show', {geometry, slots: [slot('ok', 0, 'com.duodeck.computer.open-link')]}); assert.equal(show.ok, true); samples.push(ms2);
    await delay(50);
  }
  const done = await install;
  assert.equal(done.ok, true, JSON.stringify(done));
  const worst = Math.max(...samples), mean = samples.reduce((a, b) => a + b, 0) / samples.length;
  console.log(`C. plugin.install took ~2.4 s; ${samples.length} engine.info/slots.show round trips during it: mean ${mean.toFixed(1)} ms, worst ${worst.toFixed(1)} ms (the app times slots.show out at 5000 ms)`);
  assert.ok(worst < 1000, `worst round trip ${worst} ms`);
  assert.equal(phone.isClosed(), false);

  // D. The flow the app runs next: refresh info, wait for the plugin, add its action.
  const info = await until(async () => { const i = await phone.request('engine.info'); return i.plugins.find(p => p.id === 'com.duodeck.extra' && p.connected) && i; }, 'plugin connected');
  const extra = info.plugins.find(p => p.id === 'com.duodeck.extra');
  assert.equal(extra.actions[0].uuid, 'com.duodeck.counter.increment');
  assert.match(extra.actions[0].icon, /^data:image\/png;base64,/);
  assert.match(extra.icon, /^data:image\/png;base64,/);
  const shown = await phone.request('slots.show', {geometry, slots: [slot('ok', 0, 'com.duodeck.computer.open-link'), slot('new', 1, 'com.duodeck.counter.increment')]});
  assert.equal(shown.slots, 2);
  await phone.wait(m => m.type === 'slot.render' && m.data.slotId === 'new', 'render for the new action');
  console.log('D. after install: engine.info lists the plugin (connected, icons present), slots.show with its action accepted, slot.render arrives: PASS');

  // E. The opt-in fix: partial mode shows everything it can and names the rest.
  const partial = await phone.request('slots.show', {partial: true, geometry, slots: [slot('new', 1, 'com.duodeck.counter.increment'), slot('ghost', 2, 'com.nobody.action')]});
  assert.equal(partial.slots, 1);
  assert.deepEqual(partial.rejected.map(r => r.slotId), ['ghost']);
  assert.equal(phone.isClosed(), false);
  console.log(`E. slots.show {partial:true} -> shown ${partial.slots}, rejected ${JSON.stringify(partial.rejected)}: PASS`);
  console.log('RESILIENCE E2E: ALL PASS');
} catch (error) {
  console.error('--- engine output ---\n' + engine.output().split('\n').slice(-25).join('\n'));
  throw error;
} finally {
  await engine.close();
  server.close();
  await rm(work, {recursive: true, force: true});
}
