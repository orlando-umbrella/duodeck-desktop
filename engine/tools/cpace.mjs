// The phone's side of confirmation-code pairing (docs/PROTOCOL.md): CPace over ristretto255 / SHA-512 with
// @noble/curves (an independent ristretto255 implementation, so these scripts also cross-check the engine).
// Needs DUODECK_TEST_MODULES with @noble/curves installed (see engine/README.md).
import {createCipheriv, createDecipheriv, createHash, createHmac, randomBytes, timingSafeEqual} from 'node:crypto';
import {dependency} from './engine-test.mjs';

const {ristretto255, ristretto255_hasher} = dependency('@noble/curves/ed25519.js');
const {Point} = ristretto255;
const enc = s => (typeof s === 'string' ? Buffer.from(s, 'utf8') : Buffer.from(s));
const sha512 = (...parts) => { const h = createHash('sha512'); for (const p of parts) h.update(p); return h.digest(); };

function prependLen(data) {
  const out = [];
  let n = data.length;
  do { out.push(n < 128 ? n : (n & 0x7f) | 0x80); n >>= 7; } while (n);
  return Buffer.concat([Buffer.from(out), data]);
}
export const lvCat = (...parts) => Buffer.concat(parts.map(p => prependLen(enc(p))));
const DSI = enc('CPaceRistretto255');

export function generator(prs, ci, sid) {
  const zpad = Math.max(0, 128 - 1 - prependLen(enc(prs)).length - prependLen(DSI).length);
  return ristretto255_hasher.deriveToCurve(sha512(lvCat(DSI, prs, Buffer.alloc(zpad), ci, sid)));
}
const scalarOf = bytes => BigInt('0x' + Buffer.from(bytes).reverse().toString('hex')) % Point.Fn.ORDER;
export function sampleScalar() { const b = randomBytes(32); b[31] &= 0x0f; return b; }
export const pairingCi = (fingerprintHex, deviceId) => lvCat('DuoDeck pair v2', Buffer.from(fingerprintHex, 'hex'), deviceId);

/** Initiator A: start with the code typed on the phone (ADa = its device name), finish with the engine's reply. */
export function initiate(code, ci, sid, ada = '', yaScalar = sampleScalar()) {
  const y = scalarOf(yaScalar);
  const ya = Buffer.from(generator(code, ci, sid).multiply(y).toBytes());
  return {
    ya,
    /** Keys when the engine's tag verifies, else null (wrong code or another certificate). */
    finish(ybBytes, tagB) {
      let k;
      try { k = Point.fromBytes(Uint8Array.from(ybBytes)).multiply(y); } catch { return null; }
      if (k.is0()) return null;
      const yb = Buffer.from(ybBytes);
      const isk = sha512(lvCat('CPaceRistretto255_ISK', sid, k.toBytes()), lvCat(ya, ada), lvCat(yb, ''));
      const keys = sessionKeys(sid, isk, ada);
      const expected = keys.tag(yb, '');
      return tagB.length === expected.length && timingSafeEqual(Buffer.from(tagB), expected) ? keys : null;
    },
  };
}
function sessionKeys(sid, isk, ada) {
  const macKey = sha512(enc('CPaceMac'), enc(sid), isk).subarray(0, 32);
  const tokenKey = sha512(enc('DuoDeckToken'), enc(sid), isk).subarray(0, 32);
  return {
    tag: (y, ad = ada) => createHmac('sha512', macKey).update(lvCat(y, ad)).digest(),
    open(ad, sealed) {
      const d = createDecipheriv('chacha20-poly1305', tokenKey, Buffer.alloc(12), {authTagLength: 16});
      d.setAAD(enc(ad));
      d.setAuthTag(sealed.subarray(sealed.length - 16));
      return Buffer.concat([d.update(sealed.subarray(0, sealed.length - 16)), d.final()]).toString('utf8');
    },
    seal(ad, plaintext) {
      const c = createCipheriv('chacha20-poly1305', tokenKey, Buffer.alloc(12), {authTagLength: 16});
      c.setAAD(enc(ad));
      return Buffer.concat([c.update(enc(plaintext)), c.final(), c.getAuthTag()]);
    },
  };
}

/** Pairs `deviceId` by code over a connected client: pair.confirm then pair.finish. Returns the token, or
 *  {rejected: true} when the engine's tag does not verify (the phone then sends nothing more). */
export async function confirmByCode(client, {requestId, deviceId, deviceName, code, fingerprint}) {
  const a = initiate(code, pairingCi(fingerprint, deviceId), requestId, deviceName ?? '');
  const reply = await client.raw('pair.confirm', {requestId, deviceId, deviceName, cpace: {ya: a.ya.toString('base64')}});
  if (!reply.ok) return {error: reply.error.code};
  const keys = a.finish(Buffer.from(reply.result.cpace.yb, 'base64'), Buffer.from(reply.result.cpace.tag, 'base64'));
  if (!keys) return {rejected: true};
  const done = await client.raw('pair.finish', {requestId, deviceId, cpace: {tag: keys.tag(a.ya).toString('base64')}});
  if (!done.ok) return {error: done.error.code};
  return {token: keys.open(deviceId, Buffer.from(done.result.cpace.token, 'base64')), deviceId: done.result.deviceId};
}

/** Checks this implementation against docs/cpace-test-vectors.json. */
export function checkVector(v) {
  const hex = b => Buffer.from(b).toString('hex');
  const ci = pairingCi(v.fingerprint, v.deviceId);
  if (hex(ci) !== v.ci) throw new Error('ci');
  if (hex(generator(v.code, ci, v.requestId).toBytes()) !== v.generator) throw new Error('generator');
  const a = initiate(v.code, ci, v.requestId, v.deviceName, Buffer.from(v.yaScalar, 'hex'));
  if (hex(a.ya) !== v.ya) throw new Error('ya');
  const keys = a.finish(Buffer.from(v.yb, 'hex'), Buffer.from(v.tagB, 'hex'));
  if (!keys) throw new Error('tagB');
  if (hex(keys.tag(a.ya)) !== v.tagA) throw new Error('tagA');
  if (hex(keys.seal(v.deviceId, v.token)) !== v.sealedToken) throw new Error('sealedToken');
  if (keys.open(v.deviceId, Buffer.from(v.sealedToken, 'hex')) !== v.token) throw new Error('open');
}
