#!/usr/bin/env node
// Real, unmodified Elgato counter bundle; isolated plugins/settings and ephemeral ports.
import assert from 'node:assert/strict';
import {pairDev} from './pair-dev.mjs';
import {spawn} from 'node:child_process';
import {once} from 'node:events';
import {cp, mkdtemp, readFile, readdir, rm, writeFile} from 'node:fs/promises';
import {tmpdir, homedir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {setTimeout as delay} from 'node:timers/promises';

const engine = fileURLToPath(new URL('..', import.meta.url));
const temp = await mkdtemp(join(tmpdir(), 'duodeck-slots-'));
const plugins = join(temp, 'Plugins');
const settings = join(temp, 'settings.json');
const bundleName = 'com.duodeck.counter.sdPlugin';
const source = process.env.DUODECK_COUNTER_BUNDLE || join(homedir(), 'Library/Application Support/DuoDeck/Plugins', bundleName);
const slotId = 'counter-slots-stable';
let child, ws;
let output = '';
const deadline = AbortSignal.timeout(20000);
try {
  await cp(source, join(plugins, bundleName), {recursive:true, filter:p => !p.includes('/logs/')});
  // The SDK trace records incoming lifecycle events in the isolated bundle.
  await rm(join(plugins,bundleName,'logs'), {recursive:true,force:true});
  const nodeWrapper = join(temp,'node-trace');
  await writeFile(nodeWrapper,'#!/bin/sh\nexec "$DUODECK_TEST_NODE" --inspect-port=0 "$@"\n',{mode:0o700});
  child = spawn(join(engine,'target/debug/duodeck-engine'), ['--insecure-dev','--data-dir',temp,'--plugins',plugins,'--settings',settings,'--listen','127.0.0.1:0','--no-mdns'], {stdio:['ignore','pipe','pipe'],env:{...process.env,DUODECK_NODE:nodeWrapper,DUODECK_TEST_NODE:process.execPath}});
  for (const stream of [child.stdout,child.stderr]) stream.on('data',chunk => { output += chunk; });
  const url = await new Promise((resolve,reject) => {
    const check = chunk => { const match = output.match(/ws:\/\/127\.0\.0\.1:\d+\/v0/); if (match) resolve(match[0]); };
    child.stderr.on('data',check);
    child.once('error',reject);
    child.once('exit',code => reject(new Error(`engine exited ${code}: ${output}`)));
    deadline.addEventListener('abort',() => reject(new Error(`startup timeout: ${output}`)),{once:true});
  });
  ws = new WebSocket(url);
  const messages = [];
  let wake;
  ws.addEventListener('message',({data}) => { messages.push(JSON.parse(data)); wake?.(); });
  await new Promise((resolve,reject) => {
    ws.addEventListener('open',resolve,{once:true});
    ws.addEventListener('error',reject,{once:true});
    deadline.addEventListener('abort',reject,{once:true});
  });
  const waitFor = async predicate => {
    for (;;) {
      const index = messages.findIndex(predicate);
      if (index >= 0) return messages.splice(index,1)[0];
      deadline.throwIfAborted();
      await new Promise((resolve,reject) => {
        const abort = () => reject(new Error('slot-relay counter timed out'));
        wake = () => { deadline.removeEventListener('abort',abort); resolve(); };
        deadline.addEventListener('abort',abort,{once:true});
      });
    }
  };
  let id = 0;
  const request = async (type,params = {}) => {
    const next = ++id;
    ws.send(JSON.stringify({id:next,type,params}));
    const response = await waitFor(m => m.id === next);
    assert.equal(response.ok,true,JSON.stringify(response));
    return response.result;
  };
  const token = await pairDev(temp, request, 'slots-phone', 'Slots Phone');
  await request('hello',{token,app:'slots-test',version:'0.1',deviceId:'slots-phone',deviceName:'Slots Phone'});
  const info = await request('engine.info');
  assert(info.plugins.some(p => p.id === 'com.duodeck.counter' && p.actions.some(a => a.uuid === 'com.duodeck.counter.increment')));
  assert(info.plugins.some(p => p.id === 'com.duodeck.computer' && p.builtin));
  console.log(`engine.info: os=${info.os}, counter installed, ${info.builtins.length} built-ins, accessibility=${info.permissions.accessibility}`);
  const slot = {slotId,position:0,controller:'Keypad',action:'com.duodeck.counter.increment',settings:{count:5},state:0};
  const geometry = {rows:3,columns:5,dials:0,strip:false};
  await request('slots.show',{geometry,slots:[slot]});
  await waitFor(m => m.type === 'slot.render' && m.data.slotId === slotId && m.data.title === '5');
  console.log('slots.show: count=5 -> slot.render title=5');
  ws.send(JSON.stringify({type:'slot.down',data:{slotId}}));
  ws.send(JSON.stringify({type:'slot.up',data:{slotId}}));
  const saved = await waitFor(m => m.type === 'slot.settings' && m.data.slotId === slotId);
  assert.equal(saved.data.settings.count,6);
  await waitFor(m => m.type === 'slot.render' && m.data.slotId === slotId && m.data.title === '6');
  console.log('slot.down/up -> slot.settings count=6 -> slot.render title=6');
  const activity = await waitFor(m => m.type === 'engine.activity');
  assert(Number.isSafeInteger(activity.data.lastInputAt));
  assert(activity.data.lastInputAt <= Date.now());
  console.log('engine.activity: lastInputAt is a Unix timestamp in milliseconds');
  await request('slots.show',{slots:[]});
  // Verify the real SDK received willDisappear, rather than just checking the request ACK.
  async function logsAt(dir) {
    let result = '';
    for (const entry of await readdir(dir,{withFileTypes:true})) {
      const path = join(dir,entry.name);
      if (entry.isDirectory()) result += await logsAt(path);
      else if (entry.name.endsWith('.log')) result += await readFile(path,'utf8');
    }
    return result;
  }
  for (;;) {
    const trace = output + await logsAt(join(plugins,bundleName));
    if (trace.split('\n').some(line => line.includes('willDisappear') && line.includes(slotId))) break;
    deadline.throwIfAborted();
    await delay(50,undefined,{signal:deadline});
  }
  console.log('slots.show [] -> real plugin trace confirms willDisappear for counter-slots-stable');
  // Reappearance restores settings from the phone; the engine has no per-button disk state.
  await request('slots.show',{slots:[{...slot,settings:saved.data.settings}]});
  await waitFor(m => m.type === 'slot.render' && m.data.slotId === slotId && m.data.title === '6');
  assert.deepEqual(JSON.parse(await readFile(settings,'utf8')).instances,{});
  console.log('phone restores count=6 on reappearance; engine instances on disk remain empty');
  console.log('PASS: real counter uses the slot relay and settings round-trip');
} catch (error) {
  console.error(output);
  throw error;
} finally {
  ws?.close();
  if (child && child.exitCode === null) {
    const exited = once(child,'exit');
    child.kill('SIGINT');
    const force = setTimeout(() => child.kill('SIGKILL'),3000);
    try { const [code] = await exited; assert.equal(code,0,'engine shutdown failed'); }
    finally { clearTimeout(force); }
  }
  await rm(temp,{recursive:true,force:true});
}
