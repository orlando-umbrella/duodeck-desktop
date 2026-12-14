#!/usr/bin/env node
// npm install --prefix /tmp/duodeck-test playwright
// PLAYWRIGHT_BROWSERS_PATH=/tmp/duodeck-browsers npx --prefix /tmp/duodeck-test playwright install chromium --only-shell
// DUODECK_TEST_MODULES=/tmp/duodeck-test PLAYWRIGHT_BROWSERS_PATH=/tmp/duodeck-browsers node engine/tools/test-inspectors.mjs
import assert from 'node:assert/strict';
import {start,dependency} from './engine-test.mjs';
const {chromium} = dependency('playwright');
let engine,browser;
try {
  engine=await start();
  await engine.installObs();
  browser=await chromium.launch({headless:true,args:['--renderer-process-limit=1','--disable-gpu']});
  const page=await browser.newPage();
  const errors=[];
  page.on('pageerror',e=>errors.push(e.message));
  // Capture SDK frames without changing the page or plugin's WebSocket behavior.
  await page.addInitScript(()=>{
    window.sdkFrames=[];
    const send=WebSocket.prototype.send;
    WebSocket.prototype.send=function(data){window.sdkFrames.push(JSON.parse(data));return send.call(this,data);};
    window.sdkReceived=[];window.sdkClosed=0;
    const Native=window.WebSocket;
    window.WebSocket=class extends Native{constructor(...args){super(...args);this.addEventListener('message',e=>window.sdkReceived.push(JSON.parse(e.data)));this.addEventListener('close',()=>window.sdkClosed++);}};
  });
  const counter={slotId:'counter-pi',position:0,controller:'Keypad',action:'com.duodeck.counter.increment',settings:{count:5,incrementBy:1},state:0};
  const obs={slotId:'obs-pi',position:1,controller:'Keypad',action:'de.felitendo.obs-tools.sourcevolume',settings:{input:'Test Mic',step:2},state:0};
  await engine.request('slots.show',{geometry:{rows:3,columns:4,dials:0,strip:false},slots:[counter,obs]});
  const counterUrl=(await engine.request('inspector.open',{slotId:counter.slotId})).url;
  assert.equal((await fetch(counterUrl)).status,200);
  await page.goto(counterUrl);
  await page.waitForFunction(()=>window.sdkFrames.some(m=>m.event==='registerPropertyInspector'));
  await page.waitForFunction(()=>window.SDPIComponents?.streamDeckClient);
  const range=page.locator('sdpi-range input[type=range]');
  await range.waitFor();
  await range.fill('3');
  await range.dispatchEvent('input');await range.dispatchEvent('change');
  const changed=await engine.wait(m=>m.type==='slot.settings'&&m.data.slotId===counter.slotId&&m.data.settings.incrementBy===3);
  engine.event('slot.down',{slotId:counter.slotId});engine.event('slot.up',{slotId:counter.slotId});
  await engine.wait(m=>m.type==='slot.settings'&&m.data.slotId===counter.slotId&&m.data.settings.count===8);
  await page.waitForFunction(()=>window.sdkReceived.some(m=>m.event==='didReceiveSettings'&&m.payload.settings.count===8));
  console.log('Counter increment-counter.html: actual sdpi slider -> setSettings incrementBy=3 -> slot.settings -> real counter count=8 -> inspector didReceiveSettings PASS');
  const obsUrl=(await engine.request('inspector.open',{slotId:obs.slotId})).url;
  await page.goto(obsUrl);
  await page.waitForFunction(()=>window.sdkFrames.some(m=>m.event==='sendToPlugin'&&m.payload.type==='hello'));
  await page.waitForFunction(()=>window.sdkReceived.some(m=>m.event==='sendToPropertyInspector'&&m.payload.type==='state'));
  await page.waitForSelector('#app input');
  console.log('OBS Tools pi/index.html + relative module/CSS assets: actual page hello -> sendToPlugin -> real plugin state -> sendToPropertyInspector PASS');
  // Use the page's own SDK socket for a settings request, preserving its PI UUID.
  await page.evaluate(()=>{
    // OBS settings controls call the existing save() function in pi.js.
    const input=document.querySelector('input[data-focus-key="step"]');
    if(!input) throw new Error('OBS step control missing');
    input.value='4';input.dispatchEvent(new Event('input',{bubbles:true}));input.dispatchEvent(new Event('change',{bubbles:true}));
  });
  await engine.wait(m=>m.type==='slot.settings'&&m.data.slotId===obs.slotId&&Number(m.data.settings.step)===4);
  console.log('OBS Tools actual settings control -> slot.settings step=4 PASS');
  await engine.request('slots.show',{slots:[{...counter,settings:changed.data.settings},{...obs,settings:{input:'Test Mic',step:6}}]});
  await page.waitForFunction(()=>window.sdkReceived.some(m=>m.event==='didReceiveSettings'&&m.payload.settings.step===6));
  console.log('Phone slots.show settings edit -> inspector didReceiveSettings step=6 PASS');
  const origin=new URL(obsUrl).origin;
  assert.equal((await fetch(`${origin}/inspector/bad-token/pi/index.html`)).status,401);
  const prefix=obsUrl.slice(0,obsUrl.indexOf('/pi/index.html'));
  assert.equal((await fetch(`${prefix}/%2e%2e%2fsettings.json`)).status,404);
  await engine.request('slots.show',{slots:[]});
  assert.equal((await fetch(obsUrl)).status,401);
  assert.equal((await fetch(counterUrl)).status,401);
  await page.waitForFunction(()=>window.sdkClosed>0);
  assert.deepEqual((await engine.settings()).instances,{});
  assert.deepEqual(errors,[]);
  console.log('Invalid token + path traversal rejected; hiding slots revokes HTTP/socket access; per-slot disk settings empty PASS');
  console.log('PASS: actual counter and catalogue OBS Tools property inspectors in one headless browser');
} catch(e) { console.error(engine?.output());throw e; }
finally {await browser?.close();await engine?.close();}
