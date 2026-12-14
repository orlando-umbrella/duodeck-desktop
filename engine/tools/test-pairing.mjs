#!/usr/bin/env node
// Node 22+, npm install --prefix /tmp/duodeck-test ws
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {once} from 'node:events';
import {cp,mkdtemp,readFile,rm,writeFile} from 'node:fs/promises';
import {tmpdir,homedir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {createHash} from 'node:crypto';
import https from 'node:https';
import tls from 'node:tls';
import {dependency,until} from './engine-test.mjs';
const WebSocket = dependency('ws');
const temp = await mkdtemp(join(tmpdir(),'duodeck-pairing-'));
let child, output='';
const sockets=[];
// Do not hand a TLS socket to HTTP/WS until its certificate matches the QR pin.
function pinnedAgent(fingerprint) {
  const agent = new https.Agent();
  agent.createConnection = (options, callback) => {
    const socket = tls.connect({...options,rejectUnauthorized:false});
    socket.once('error',error=>callback(error));
    socket.once('secureConnect',()=>{
      const actual=createHash('sha256').update(socket.getPeerCertificate().raw).digest('hex');
      if(actual!==fingerprint) { socket.destroy(); callback(new Error('Certificate pin mismatch')); }
      else callback(null,socket);
    });
    // No synchronous return: prevent application bytes before pin validation.
  };
  return agent;
}
try {
  const plugins=join(temp,'Plugins');
  const source=process.env.DUODECK_COUNTER_BUNDLE || join(homedir(),'Library/Application Support/DuoDeck/Plugins/com.duodeck.counter.sdPlugin');
  await cp(source,join(plugins,'com.duodeck.counter.sdPlugin'),{recursive:true,filter:p=>!p.includes('/logs/')});
  const wrapper=join(temp,'node');
  await writeFile(wrapper,'#!/bin/sh\nexec "$DUODECK_TEST_NODE" --inspect-port=0 "$@"\n',{mode:0o700});
  child=spawn(fileURLToPath(new URL('../target/debug/duodeck-engine',import.meta.url)),['--data-dir',temp,'--plugins',plugins,'--settings',join(temp,'settings.json'),'--listen','127.0.0.1:0','--pair-host','127.0.0.1','--no-mdns'],{stdio:['ignore','pipe','pipe'],env:{...process.env,DUODECK_NODE:wrapper,DUODECK_TEST_NODE:process.execPath}});
  for(const s of [child.stdout,child.stderr])s.on('data',c=>output+=c);
  const control=await until(async()=>{if(child.exitCode!==null)throw new Error(output);try{return JSON.parse(await readFile(join(temp,'control.json'),'utf8'));}catch{}},'control startup');
  const admin=async body=>{
    const r=await fetch(control.url,{method:'POST',headers:{'Content-Type':'application/json',Authorization:`Bearer ${control.secret}`},body:JSON.stringify(body)});
    assert.equal(r.status,200);return r.json();
  };
  const qr=new URL((await admin({type:'pair'})).uri);
  const pin=qr.searchParams.get('fp');
  assert.match(pin,/^[a-f0-9]{64}$/);
  const url=`wss://${qr.searchParams.get('host')}:${qr.searchParams.get('port')}/v0`;
  async function connect(fingerprint=pin) {
    const agent=pinnedAgent(fingerprint);
    const ws=new WebSocket(url,{agent});
    sockets.push(ws);const messages=[];
    ws.on('message',data=>messages.push(JSON.parse(data)));
    await once(ws,'open');
    let seq=0;
    const wait=predicate=>until(()=>{const i=messages.findIndex(predicate);return i<0?undefined:messages.splice(i,1)[0];},'socket message');
    const raw=async(type,params={})=>{const id=++seq;ws.send(JSON.stringify({id,type,params}));return wait(m=>m.id===id);};
    const request=async(type,params={})=>{const r=await raw(type,params);assert.equal(r.ok,true,JSON.stringify(r));return r.result;};
    return {ws,wait,raw,request};
  }
  await assert.rejects(connect('0'.repeat(64)),/pin mismatch/);
  console.log('Wrong certificate pin refused before HTTP/WS bytes: PASS');
  const stranger=await connect();
  assert.equal((await stranger.raw('plugin.install',{id:'anything'})).error.code,'unauthorized');
  const unpaired=await connect();
  assert.equal((await unpaired.raw('hello',{app:'test',version:'1',deviceId:'fake',deviceName:'Fake',token:'wrong'})).ok,false);
  console.log('Unpaired hello and install refused: PASS');
  const phone=await connect();
  assert.equal((await phone.raw('pair.claim',{code:'wrong',deviceId:'fake',deviceName:'Fake'})).ok,false);
  const {token}=await phone.request('pair.claim',{code:qr.searchParams.get('code'),deviceId:'fake',deviceName:'Fake iPhone'});
  assert.equal((await phone.raw('pair.claim',{code:qr.searchParams.get('code'),deviceId:'second',deviceName:'Other'})).ok,false);
  await phone.request('hello',{app:'pair-test',version:'1',deviceId:'fake',deviceName:'Fake iPhone',token});
  assert.equal((await phone.request('device.list')).devices.length,1);
  await until(async()=>(await phone.request('engine.info')).plugins.some(p=>p.id==='com.duodeck.counter'&&p.connected),'counter ready');
  await phone.request('slots.show',{geometry:{rows:3,columns:4,dials:0,strip:false},slots:[{slotId:'counter',position:0,controller:'Keypad',action:'com.duodeck.counter.increment',settings:{count:5},state:0}]});
  await phone.wait(m=>m.type==='slot.render'&&m.data.title==='5');
  phone.ws.send(JSON.stringify({type:'slot.down',data:{slotId:'counter'}}));
  phone.ws.send(JSON.stringify({type:'slot.up',data:{slotId:'counter'}}));
  await phone.wait(m=>m.type==='slot.settings'&&m.data.settings.count===6);
  const inspector=await phone.request('inspector.open',{slotId:'counter'});
  assert.match(inspector.url,/^https:/);
  const get=path=>new Promise((resolve,reject)=>{https.get(path,{agent:pinnedAgent(pin)},r=>{r.resume();resolve(r.statusCode);}).on('error',reject);});
  assert.equal(await get(inspector.url.replace(/\/inspector\/[^/]+\//,'/inspector/invalid/')),401);
  assert.equal(await get(inspector.url.replace(/\/inspector\/[^/]+\//,'/inspector/')),401);
  assert.equal(await get(inspector.url),200);
  console.log('Pinned wss claim → hello → real counter 5→6; authenticated HTTPS inspector: PASS');
  const peerQR=new URL((await admin({type:'pair'})).uri);
  const peer=await connect();
  const peerToken=(await peer.request('pair.claim',{code:peerQR.searchParams.get('code'),deviceId:'peer',deviceName:'Second Phone'})).token;
  await peer.request('hello',{app:'test',version:'1',deviceId:'peer',deviceName:'Second Phone',token:peerToken});
  const closed=once(phone.ws,'close');
  await peer.request('device.revoke',{deviceId:'fake'}); await Promise.race([closed,new Promise((_,r)=>setTimeout(()=>r(new Error('live revoke timeout')),3000).unref())]);
  assert.equal(await get(inspector.url),401);
  const revoked=await connect();assert.equal((await revoked.raw('hello',{app:'test',version:'1',deviceId:'fake',deviceName:'Fake',token})).ok,false);
  await admin({type:'revoke',deviceId:'peer'});
  assert(!await readFile(join(temp,'devices.json'),'utf8').then(s=>s.includes(token)));
  assert.match(await readFile(join(temp,'security.log'),'utf8'),/device.revoked/);
  console.log('Revocation closes live socket, invalidates inspector and rejects old token: PASS');
} catch(error) { console.error(output); throw error; }
finally {
  for(const ws of sockets) if(ws.readyState===WebSocket.OPEN)ws.close();
  if(child&&child.exitCode===null){const exited=once(child,'exit');child.kill('SIGINT');await exited;}
  await rm(temp,{recursive:true,force:true});
}
