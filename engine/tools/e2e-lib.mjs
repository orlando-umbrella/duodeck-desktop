// Shared helpers for the end-to-end scripts: a real engine child process, the desktop control socket
// and a WebSocket client. Node 22+ (built-in WebSocket). Plain ws:// via --insecure-dev; the TLS pin
// path is covered by test-pairing.mjs.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {once} from 'node:events';
import {mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {setTimeout as delay} from 'node:timers/promises';

export const until = async (fn, description, timeout = 20000) => {
  const end = Date.now() + timeout;
  while (Date.now() < end) { const value = await fn(); if (value) return value; await delay(20); }
  throw new Error(`Timeout: ${description}`);
};

export async function startEngine({args = [], env = {}, plugins = true} = {}) {
  const dir = await mkdtemp(join(tmpdir(), 'duodeck-e2e-'));
  // Plugins with Nodejs.Debug="enabled" listen on the inspector port: give each test engine its own.
  const wrapper = join(dir, 'node');
  await writeFile(wrapper, `#!/bin/sh\nexec '${process.execPath}' --inspect-port=0 "$@"\n`, {mode: 0o700});
  const binary = fileURLToPath(new URL('../target/debug/duodeck-engine', import.meta.url));
  const child = spawn(binary, ['--insecure-dev', '--data-dir', dir, '--plugins', join(dir, 'Plugins'),
    '--settings', join(dir, 'settings.json'), '--listen', '127.0.0.1:0', '--no-mdns', ...args],
    {stdio: ['ignore', 'pipe', 'pipe'], env: {...process.env, DUODECK_NODE: wrapper, ...env}});
  let output = '';
  for (const s of [child.stdout, child.stderr]) s.on('data', c => output += c);
  const url = await until(() => {
    if (child.exitCode !== null) throw new Error(output);
    return output.match(/ws:\/\/127\.0\.0\.1:\d+\/v0/)?.[0];
  }, 'engine startup');
  const control = await until(async () => { try { return JSON.parse(await readFile(join(dir, 'control.json'), 'utf8')); } catch {} }, 'control.json');
  const sockets = [];
  const admin = async body => {
    const r = await fetch(control.url, {method: 'POST', headers: {'Content-Type': 'application/json', Authorization: `Bearer ${control.secret}`}, body: JSON.stringify(body)});
    assert.equal(r.status, 200, `control ${body.type}: ${r.status}`);
    return r.json();
  };
  async function connect() {
    const ws = new WebSocket(url);
    sockets.push(ws);
    const messages = [];
    let closed = false;
    let wake = [];
    const notify = () => { const w = wake; wake = []; w.forEach(f => f()); };
    ws.addEventListener('message', ({data}) => { messages.push(JSON.parse(data)); notify(); });
    ws.addEventListener('close', () => { closed = true; notify(); });
    await once(ws, 'open');
    let seq = 0;
    // Event-driven (no polling), so round-trip timings are real.
    const wait = async (predicate, what = 'message', timeout = 10000) => {
      const end = Date.now() + timeout;
      for (;;) {
        const i = messages.findIndex(predicate);
        if (i >= 0) return messages.splice(i, 1)[0];
        const left = end - Date.now();
        if (left <= 0) throw new Error(`Timeout: ${what}`);
        await new Promise(resolve => { const t = setTimeout(resolve, left); wake.push(() => { clearTimeout(t); resolve(); }); });
      }
    };
    const raw = (type, params = {}) => { const id = ++seq; ws.send(JSON.stringify({id, type, params})); return wait(m => m.id === id, `reply to ${type}`, 120000); };
    const request = async (type, params = {}) => { const r = await raw(type, params); assert.equal(r.ok, true, `${type}: ${JSON.stringify(r)}`); return r.result; };
    const event = (type, data) => ws.send(JSON.stringify({type, data}));
    return {ws, messages, wait, raw, request, event, isClosed: () => closed};
  }
  /** A connection that has paired through the QR-code path and said hello. */
  async function pairedPhone(deviceId = 'e2e-phone', deviceName = 'E2E Phone') {
    const phone = await connect();
    const {uri} = await admin({type: 'pair'});
    const {token} = await phone.request('pair.claim', {code: new URL(uri).searchParams.get('code'), deviceId, deviceName});
    await phone.request('hello', {app: 'e2e', version: '1', deviceId, deviceName, token});
    return Object.assign(phone, {token, deviceId});
  }
  const close = async () => {
    for (const ws of sockets) try { ws.close(); } catch {}
    if (child.exitCode === null) {
      const exited = once(child, 'exit'); child.kill('SIGINT');
      const force = setTimeout(() => child.kill('SIGKILL'), 3000);
      await exited; clearTimeout(force);
    }
    await rm(dir, {recursive: true, force: true});
  };
  return {dir, url, admin, connect, pairedPhone, close, output: () => output};
}

export const pngSize = base64 => {
  const b = Buffer.from(base64, 'base64');
  assert.equal(b.subarray(1, 4).toString(), 'PNG', 'not a PNG');
  return [b.readUInt32BE(16), b.readUInt32BE(20)];
};
