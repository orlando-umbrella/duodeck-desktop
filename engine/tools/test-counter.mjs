#!/usr/bin/env node
// Build/install the official sample first (see ../README.md).
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {once} from 'node:events';
import {mkdtemp, readFile, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';

const engine = fileURLToPath(new URL('..', import.meta.url));
const temp = await mkdtemp(join(tmpdir(), 'duodeck-counter-'));
const settings = join(temp, 'settings.json');
let child;
async function stop() {
  if (!child || child.exitCode !== null) return;
  const exited = once(child, 'exit');
  child.kill('SIGINT');
  const force = setTimeout(() => child.kill('SIGKILL'), 3000);
  try {
    const [code, signal] = await exited;
    assert.equal(code, 0, `engine shutdown failed (${signal})`);
  } finally { clearTimeout(force); child = undefined; }
}
try {
  let engineId;
  for (const count of [0, 1]) {
    child = spawn(join(engine, 'target/debug/duodeck-engine'), [
      '--insecure-dev', '--data-dir', temp, '--profile', join(engine, 'examples/profile.json'),
      '--settings', settings, '--listen', '127.0.0.1:0', '--no-mdns',
    ], {stdio:['ignore','ignore','pipe']});
    const url = await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('engine startup timeout')), 10000);
      let output = '';
      child.stderr.on('data', chunk => {
        output += chunk;
        const match = output.match(/ws:\/\/127\.0\.0\.1:\d+\/v0/);
        if (match) { clearTimeout(timer); resolve(match[0]); }
      });
      child.once('error', error => { clearTimeout(timer); reject(error); });
      child.once('exit', code => { clearTimeout(timer); reject(new Error(`engine exited ${code}: ${output}`)); });
    });
    const phone = spawn(process.execPath, [join(engine, 'tools/fake-phone.mjs')], {
      stdio:'inherit', env:{...process.env, DUODECK_URL:url, DUODECK_DATA_DIR:temp, DUODECK_EXPECT_BEFORE:String(count)},
    });
    const [code] = await once(phone, 'exit');
    assert.equal(code, 0, 'fake phone failed');
    await stop();
    const saved = JSON.parse(await readFile(settings, 'utf8'));
    assert.equal(Object.values(saved.instances)[0].count, count + 1);
    if (engineId) assert.equal(saved.engine_id, engineId);
    engineId = saved.engine_id;
    console.log(`disk settings: count=${count + 1}, stable engine ID`);
  }
  console.log('PASS: real plugin survives engine restart with persisted settings');
} finally {
  await stop();
  await rm(temp, {recursive:true, force:true});
}
