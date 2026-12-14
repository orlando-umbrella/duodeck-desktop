#!/usr/bin/env node
// Node 22+ built-in WebSocket: no test-client dependencies.
import assert from 'node:assert/strict';
import {readFile, writeFile} from 'node:fs/promises';
import {pairDev} from './pair-dev.mjs';

const url = process.env.DUODECK_URL || 'ws://127.0.0.1:7878/v0';
const deviceId = process.env.DUODECK_DEVICE_ID || 'duodeck-test-phone';
const ws = new WebSocket(url);
const messages = [];
let wake;
ws.addEventListener('message', ({data}) => {
  messages.push(JSON.parse(data));
  wake?.();
});
const opened = new Promise((resolve, reject) => {
  ws.addEventListener('open', resolve, {once: true});
  ws.addEventListener('error', () => reject(new Error(`Cannot connect to ${url}`)), {once: true});
});
const timer = setTimeout(() => { console.error('FAIL: timed out waiting for counter plugin'); ws.close(); process.exitCode = 1; }, 15000);
const waitFor = async (predicate) => {
  for (;;) {
    const index = messages.findIndex(predicate);
    if (index >= 0) return messages.splice(index, 1)[0];
    await new Promise((resolve, reject) => {
      wake = resolve;
      if (ws.readyState > 1) reject(new Error('Connection closed before expected message'));
      ws.addEventListener('close', () => reject(new Error('Connection closed')), {once:true});
    });
  }
};
const request = async (id, type, params) => {
  ws.send(JSON.stringify({id, type, params}));
  const response = await waitFor(m => m.id === id);
  assert.equal(response.ok, true, JSON.stringify(response));
  return response.result;
};
try {
  await opened;
  let token = process.env.DUODECK_TOKEN;
  const tokenFile = `${process.env.DUODECK_DATA_DIR}/fake-phone-token`;
  if (!token) {
    try { token = await readFile(tokenFile, 'utf8'); } catch {
      token = await pairDev(process.env.DUODECK_DATA_DIR, (type,params)=>request(0,type,params), deviceId, 'Fake iPhone');
      await writeFile(tokenFile, token, {mode:0o600});
    }
  }
  const hello = await request(1, 'hello', {token,app:'duodeck-test', version:'0.1.0', deviceId, deviceName:'Fake iPhone'});
  console.log(`hello: engine ${hello.engine}`);
  const deck = await request(2, 'deck.register', {geometry:{rows:3, columns:5, dials:0, strip:false}, posture:'flat'});
  assert.equal(deck.deviceId, deviceId);
  assert.equal(deck.profile, 'Default');
  const snapshot = await waitFor(m => m.type === 'deck.snapshot');
  assert.equal(snapshot.data.keys.length, 15);
  assert.deepEqual(snapshot.data.dials, []);
  const image = snapshot.data.keys[0].image;
  assert.match(image, /^data:image\//, 'official counter manifest image must reach phone');
  console.log('deck.snapshot: 15 keys, key 0 has plugin image');
  // willAppear sets the initial title, asynchronously after deck.snapshot.
  const initial = await waitFor(m => m.type === 'key.render' && m.data.position === 0 && /^\d+$/.test(m.data.title));
  const before = Number(initial.data.title);
  if (process.env.DUODECK_EXPECT_BEFORE !== undefined) assert.equal(before, Number(process.env.DUODECK_EXPECT_BEFORE), "counter did not restore settings");
  console.log(`key.render: position=0 title=${before}`);
  ws.send(JSON.stringify({type:'key.down', data:{position:0}}));
  ws.send(JSON.stringify({type:'key.up', data:{position:0}}));
  const updated = await waitFor(m => m.type === 'key.render' && m.data.position === 0 && m.data.title === String(before + 1));
  assert.equal(updated.data.title, String(before + 1));
  console.log(`key.down + key.up: position=0`);
  console.log(`key.render: position=0 title=${updated.data.title}`);
  console.log(`PASS: official counter incremented ${before} -> ${before + 1}`);
} catch (error) {
  console.error(error);
  process.exitCode = 1;
} finally {
  clearTimeout(timer);
  ws.close();
}
