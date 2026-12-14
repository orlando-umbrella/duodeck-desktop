#!/usr/bin/env node
// e2e: engine.apps (installed apps with icons) and the Open app action by bundle id. macOS only.
//   cargo build && node tools/test-apps.mjs
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {startEngine, pngSize, until} from './e2e-lib.mjs';

const engine = await startEngine();
try {
  const phone = await engine.pairedPhone();
  let t = Date.now();
  const first = await phone.request('engine.apps');
  const firstMs = Date.now() - t;
  const apps = first.apps;
  assert.ok(apps.length >= 10, `only ${apps.length} apps`);
  for (const a of apps) {
    assert.ok(a.name && a.bundleId && a.path.endsWith('.app'), JSON.stringify(a).slice(0, 200));
    assert.equal(typeof a.iconPngBase64, 'string');
  }
  const withIcon = apps.filter(a => a.iconPngBase64);
  const sizes = new Set(withIcon.map(a => pngSize(a.iconPngBase64).join('x')));
  for (const s of sizes) { const [w, h] = s.split('x').map(Number); assert.ok(w >= 64 && w <= 128 && w === h, `icon size ${s}`); }
  const distinct = new Set(withIcon.map(a => a.iconPngBase64)).size;
  assert.ok(distinct > withIcon.length / 2, `icons look generic: ${distinct} distinct of ${withIcon.length}`);
  console.log(`engine.apps: ${apps.length} apps, ${withIcon.length} icons (${[...sizes]} px, ${distinct} distinct), first scan ${firstMs} ms: PASS`);
  const calculator = apps.find(a => a.bundleId === 'com.apple.calculator');
  assert.ok(calculator, 'Calculator missing');
  assert.deepEqual(apps.map(a => a.name.toLowerCase()), apps.map(a => a.name.toLowerCase()).sort(), 'sorted by name');

  // Cached: instant. refresh rescans.
  t = Date.now(); const again = await phone.request('engine.apps'); const cachedMs = Date.now() - t;
  assert.equal(again.apps.length, apps.length); assert.ok(cachedMs < 500, `cached call took ${cachedMs} ms`);
  const refreshed = await phone.request('engine.apps', {refresh: true});
  assert.equal(refreshed.apps.length, apps.length);
  console.log(`cached call ${cachedMs} ms, refresh rescans: PASS`);

  // Open app by bundleId.
  await phone.request('slots.show', {geometry: {rows: 3, columns: 4, dials: 0, strip: false}, slots: [
    {slotId: 'calc', position: 0, controller: 'Keypad', action: 'com.duodeck.computer.open-app', settings: {bundleId: 'com.apple.calculator'}, state: 0},
    {slotId: 'bad', position: 1, controller: 'Keypad', action: 'com.duodeck.computer.open-app', settings: {bundleId: '--help'}, state: 0},
    {slotId: 'none', position: 2, controller: 'Keypad', action: 'com.duodeck.computer.open-app', settings: {bundleId: 'com.example.not-installed'}, state: 0}]});
  const press = async id => { phone.event('slot.down', {slotId: id}); phone.event('slot.up', {slotId: id}); return (await phone.wait(m => m.type === 'alert' && m.data.slotId === id, `alert for ${id}`, 20000)).data; };
  assert.equal((await press('bad')).kind, 'error');
  assert.equal((await press('none')).kind, 'error');
  console.log('invalid and unknown bundle ids report an error alert: PASS');
  assert.equal((await press('calc')).kind, 'ok');
  await until(() => { try { return execFileSync('/usr/bin/pgrep', ['-x', 'Calculator']).length > 0; } catch { return false; } }, 'Calculator running', 10000);
  try { execFileSync('/usr/bin/pkill', ['-x', 'Calculator']); } catch {}
  console.log('open-app {bundleId: com.apple.calculator} launched Calculator: PASS');
  console.log('APPS E2E: ALL PASS');
} finally {
  await engine.close();
}
