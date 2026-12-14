#!/usr/bin/env node
// e2e: pairing by confirmation code (a phone that found the Mac over Bonjour has no QR).
//   cargo build && node tools/test-pair-code.mjs
import assert from 'node:assert/strict';
import {startEngine} from './e2e-lib.mjs';

const engine = await startEngine();
try {
  const phone = await engine.connect();
  // 1. Nothing works before pairing.
  const stranger = await engine.connect();
  assert.equal((await stranger.raw('engine.info')).error.code, 'unauthorized');
  console.log('unauthenticated engine.info refused: PASS');

  // 2. The phone asks; the Mac shows who is asking and the code. The code never reaches the phone.
  const asked = await phone.request('pair.request', {deviceName: 'Alex’s iPhone Duo', deviceId: 'duo-e2e'});
  assert.equal(asked.expiresIn, 120);
  assert.equal(JSON.stringify(asked).includes('code'), false, 'the code must not be in the reply');
  const status = await engine.admin({type: 'status'});
  assert.equal(status.pending.length, 1);
  const [pending] = status.pending;
  assert.equal(pending.deviceName, 'Alex’s iPhone Duo');
  assert.match(pending.code, /^\d{6}$/);
  assert.ok(pending.expiresIn > 100 && pending.expiresIn <= 120);
  console.log(`settings window sees "${pending.deviceName}" with a 6-digit code, expires in ${pending.expiresIn}s: PASS`);

  // 3. A wrong code is refused and the request stays; the right code pairs.
  const wrong = pending.code === '000000' ? '111111' : '000000';
  assert.equal((await phone.raw('pair.confirm', {requestId: asked.requestId, code: wrong, deviceId: 'duo-e2e'})).error.code, 'wrong_code');
  assert.equal((await engine.admin({type: 'status'})).pending.length, 1);
  assert.equal((await phone.raw('pair.confirm', {requestId: asked.requestId, code: pending.code, deviceId: 'other-device'})).ok, false);
  const {token, deviceId} = await phone.request('pair.confirm', {requestId: asked.requestId, code: pending.code, deviceId: 'duo-e2e', deviceName: 'Alex’s iPhone Duo'});
  assert.ok(token.length >= 32);
  await phone.request('hello', {app: 'e2e', version: '1', deviceId, deviceName: 'Alex’s iPhone Duo', token});
  assert.equal((await phone.request('device.list')).devices.some(d => d.deviceId === 'duo-e2e'), true);
  assert.equal((await engine.admin({type: 'status'})).pending.length, 0);
  console.log('wrong code refused, right code returns the long-lived token, hello works: PASS');

  // 4. The code is single use.
  const replay = await engine.connect();
  assert.equal((await replay.raw('pair.confirm', {requestId: asked.requestId, code: pending.code, deviceId: 'duo-e2e'})).error.code, 'pairing_expired');
  console.log('replaying a used code refused: PASS');

  // 5. Five wrong codes destroy the request, even if the sixth would have been right.
  const guesser = await engine.connect();
  const second = await guesser.request('pair.request', {deviceName: 'Guesser', deviceId: 'guess'});
  const real = (await engine.admin({type: 'status'})).pending[0].code;
  const bad = real === '123456' ? '654321' : '123456';
  const codes = [];
  for (let i = 0; i < 5; i++) codes.push((await guesser.raw('pair.confirm', {requestId: second.requestId, code: bad, deviceId: 'guess'})).error.code);
  assert.deepEqual(codes, ['wrong_code', 'wrong_code', 'wrong_code', 'wrong_code', 'pairing_expired']);
  assert.equal((await guesser.raw('pair.confirm', {requestId: second.requestId, code: real, deviceId: 'guess'})).ok, false);
  assert.equal((await engine.admin({type: 'status'})).pending.length, 0);
  console.log('5 wrong codes burn the request: PASS');

  // 6. Cancel from the Mac.
  const third = await guesser.request('pair.request', {deviceName: 'Denied', deviceId: 'denied'});
  assert.equal((await engine.admin({type: 'pair.cancel', requestId: third.requestId})).cancelled, true);
  assert.equal((await engine.admin({type: 'status'})).pending.length, 0);
  console.log('Mac can deny a request: PASS');

  // 7. QR pairing still works.
  const qr = await engine.pairedPhone('qr-phone', 'QR Phone');
  assert.equal((await qr.request('device.list')).devices.length, 2);
  console.log('QR claim still works next to the code flow: PASS');

  // 8. Requests per address are rate limited (this client is all one address; the earlier ones count).
  const flood = await engine.connect();
  const seen = [];
  for (let i = 0; i < 8; i++) { const r = await flood.raw('pair.request', {deviceName: `Flood ${i}`}); seen.push(r.ok ? 'ok' : r.error.code); }
  assert.ok(seen.includes('rate_limited'), JSON.stringify(seen));
  assert.ok((await engine.admin({type: 'status'})).pending.length <= 4, 'pending queue is bounded');
  console.log(`request flood limited (${seen.join(',')}); queue bounded: PASS`);
  console.log('PAIR CODE E2E: ALL PASS');
} finally {
  await engine.close();
}
