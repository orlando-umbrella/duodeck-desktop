#!/usr/bin/env node
// npm install --prefix /tmp/duodeck-test ws
// DUODECK_TEST_MODULES=/tmp/duodeck-test node engine/tools/test-dials.mjs
// The catalogue binary is unmodified. Only the external OBS service is simulated.
import assert from 'node:assert/strict';
import {once} from 'node:events';
import {start, dependency, until} from './engine-test.mjs';
const {WebSocketServer} = dependency('ws');
const obs = new WebSocketServer({host:'127.0.0.1',port:0});
await once(obs,'listening');
let volume=-12, muted=false;
const calls=[];
function reply(req) {
  const {requestType,requestData={}}=req;calls.push(req);
  let responseData={};
  switch(requestType) {
    case 'GetInputVolume': responseData={inputVolumeDb:volume,inputVolumeMul:10**(volume/20)};break;
    case 'GetInputMute': responseData={inputMuted:muted};break;
    case 'SetInputVolume': volume=requestData.inputVolumeDb ?? 20*Math.log10(requestData.inputVolumeMul);break;
    case 'ToggleInputMute': muted=!muted;responseData={inputMuted:muted};break;
    case 'GetSceneList': responseData={scenes:[],currentProgramSceneName:'Test'};break;
    case 'GetInputList': responseData={inputs:[{inputName:'Test Mic',inputKind:'test'}]};break;
    case 'GetCurrentSceneTransition': responseData={transitionName:'Fade',transitionDuration:300};break;
    case 'GetVideoSettings': responseData={fpsNumerator:30,fpsDenominator:1};break;
  }
  return {...req,requestStatus:{result:true,code:100},responseData};
}
obs.on('connection',socket=>{
  socket.send(JSON.stringify({op:0,d:{obsWebSocketVersion:'5.5.0',rpcVersion:1}}));
  socket.on('message',raw=>{
    const {op,d}=JSON.parse(raw);
    if(op===1) socket.send(JSON.stringify({op:2,d:{negotiatedRpcVersion:1}}));
    if(op===6) socket.send(JSON.stringify({op:7,d:reply(d)}));
    if(op===8) socket.send(JSON.stringify({op:9,d:{requestId:d.requestId,results:d.requests.map(reply)}}));
  });
});
let engine;
try {
  engine=await start({globals:{'de.felitendo.obs-tools':{host:'127.0.0.1',port:obs.address().port,password:''}}});
  await engine.installObs();
  const slotId='real-volume';
  await engine.request('slots.show',{geometry:{rows:3,columns:4,dials:4,strip:true},slots:[{slotId,position:0,controller:'Encoder',action:'de.felitendo.obs-tools.inputvolume',settings:{input:'Test Mic',unit:'db',step:2,showMeter:false},state:0}]});
  const initial=await engine.wait(m=>m.type==='dial.render'&&String(m.data.values.value?.value ?? m.data.values.value).includes('-12'));
  assert.equal(initial.data.layout.id,'obstools-dial');
  console.log('Encoder willAppear -> real plugin custom dial layout + feedback -12 dB PASS');
  engine.event('dial.rotate',{slotId,ticks:3,pressed:false});
  await until(()=>calls.find(c=>c.requestType==='SetInputVolume'),'real plugin SetInputVolume');
  assert.equal(volume,-6);
  await engine.wait(m=>m.type==='dial.render'&&String(m.data.values.value?.value ?? m.data.values.value).includes('-6'));
  console.log('dial.rotate ticks=3 -> real plugin SetInputVolume -6 dB -> dial.render PASS');
  engine.event('dial.rotate',{slotId,ticks:-1,pressed:true});
  await until(()=>volume===-8,'pressed negative rotation');
  console.log('dial.rotate ticks=-1 pressed=true -> -8 dB PASS');
  engine.event('dial.down',{slotId});engine.event('dial.up',{slotId});
  await until(()=>muted,'dial press mute');
  await engine.wait(m=>m.type==='dial.render'&&/muted/i.test(m.data.values.value?.value ?? m.data.values.value));
  console.log('dial.down/up -> real plugin ToggleInputMute -> muted feedback PASS');
  engine.event('strip.touch',{slotId,x:100,y:50,long:false});
  await until(()=>!muted,'strip touch unmutes');
  console.log('strip.touch -> real plugin ToggleInputMute -> unmuted PASS');
  await engine.request('slots.show',{slots:[]});
  assert.deepEqual((await engine.settings()).instances,{});
  console.log('PASS: real catalogue OBS Tools encoder end to end (simulated OBS service; no phone UI)');
} catch(e) { console.error(engine?.output());throw e; }
finally { await engine?.close();for(const client of obs.clients)client.terminate();await new Promise(resolve=>obs.close(resolve)); }
