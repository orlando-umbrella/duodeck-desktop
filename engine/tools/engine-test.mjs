// Shared isolated real-plugin harness. Requires Node 22+; builds are deliberately explicit.
import assert from 'node:assert/strict';
import {pairDev} from './pair-dev.mjs';
import {spawn} from 'node:child_process';
import {once} from 'node:events';
import {cp, mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir, homedir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {setTimeout as delay} from 'node:timers/promises';
import {createRequire} from 'node:module';
export const dependency = name => createRequire(process.env.DUODECK_TEST_MODULES ? join(process.env.DUODECK_TEST_MODULES,'package.json') : import.meta.url)(name);
export async function until(fn, description, timeout=20000) {
  const end = Date.now()+timeout;
  while (Date.now()<end) { const value = await fn(); if (value) return value; await delay(25); }
  throw new Error(`Timeout: ${description}`);
}
export async function start({globals={}}={}) {
  const temp = await mkdtemp(join(tmpdir(),'duodeck-encoder-pi-'));
  const plugins = join(temp,'Plugins');
  const settings = join(temp,'settings.json');
  const source = process.env.DUODECK_COUNTER_BUNDLE || join(homedir(),'Library/Application Support/DuoDeck/Plugins/com.duodeck.counter.sdPlugin');
  let child, ws, output='';
  const close = async () => {
    ws?.close();
    if (child && child.exitCode === null) {
      const exited = once(child,'exit'); child.kill('SIGINT');
      const force = setTimeout(()=>child.kill('SIGKILL'),3000);
      try { const [code] = await exited; assert.equal(code,0,output); } finally { clearTimeout(force); }
    }
    await rm(temp,{recursive:true,force:true});
  };
  try {
    await cp(source,join(plugins,'com.duodeck.counter.sdPlugin'),{recursive:true,filter:p=>!p.includes('/logs/')});
    await writeFile(settings,JSON.stringify({engine_id:crypto.randomUUID(),instances:{},globals}));
    const wrapper = join(temp,'node');
    await writeFile(wrapper,'#!/bin/sh\nexec "$DUODECK_TEST_NODE" --inspect-port=0 "$@"\n',{mode:0o700});
    const binary = fileURLToPath(new URL('../target/debug/duodeck-engine',import.meta.url));
    child = spawn(binary,['--insecure-dev','--data-dir',temp,'--plugins',plugins,'--settings',settings,'--listen','127.0.0.1:0','--no-mdns'],{stdio:['ignore','pipe','pipe'],env:{...process.env,DUODECK_NODE:wrapper,DUODECK_TEST_NODE:process.execPath}});
    for(const stream of [child.stdout,child.stderr]) stream.on('data',chunk=>output+=chunk);
    const url = await until(()=>{ if(child.exitCode!==null) throw new Error(output); return output.match(/ws:\/\/127\.0\.0\.1:\d+\/v0/)?.[0]; },'engine startup');
    ws = new WebSocket(url);
    const messages=[];
    ws.addEventListener('message',({data})=>messages.push(JSON.parse(data)));
    await once(ws,'open');
    const wait = predicate => until(()=>{const n=messages.findIndex(predicate);return n>=0 ? messages.splice(n,1)[0] : undefined;},'engine message');
    let seq=0;
    const request = async (type,params={}) => {
      const id=++seq; ws.send(JSON.stringify({id,type,params}));
      const response=await wait(m=>m.id===id);assert.equal(response.ok,true,JSON.stringify(response));return response.result;
    };
    const event = (type,data) => ws.send(JSON.stringify({type,data}));
    const token = await pairDev(temp, request, 'engine-e2e', 'Test Phone');
    await request('hello',{token,app:'engine-e2e',version:'0.1',deviceId:'engine-e2e',deviceName:'Test Phone'});
    return {request,event,wait,close,output:()=>output,settings:async()=>JSON.parse(await readFile(settings,'utf8')),
      installObs:async()=>{
        const result=await request('plugin.install',{id:'de.felitendo.obs-tools'});
        await until(async()=>(await request('engine.info')).plugins.some(p=>p.id==='de.felitendo.obs-tools'&&p.connected),'real OBS Tools registration');
        console.log(`OBS Tools ${result.version}: catalogue SHA-256 install + real native plugin registration PASS`);
      }};
  } catch(e) { console.error(output); await close(); throw e; }
}
