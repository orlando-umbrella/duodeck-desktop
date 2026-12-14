// Explicit plaintext development harnesses still use real pairing/authentication.
import {setTimeout as delay} from 'node:timers/promises';
import {readFile} from 'node:fs/promises';
export async function pairDev(dataDir, request, deviceId, deviceName) {
  let control;
  for (let n=0; n<100; n++) {
    try { control=JSON.parse(await readFile(`${dataDir}/control.json`, 'utf8')); break; } catch { await delay(25); }
  }
  if (!control) throw new Error('Desktop control did not start');
  const response = await fetch(control.url, {method:'POST', headers:{'Content-Type':'application/json',Authorization:`Bearer ${control.secret}`}, body:JSON.stringify({type:'pair'})});
  if (!response.ok) throw new Error(`Desktop pairing failed: ${response.status}`);
  const {uri} = await response.json();
  return (await request('pair.claim',{code:new URL(uri).searchParams.get('code'),deviceId,deviceName})).token;
}
