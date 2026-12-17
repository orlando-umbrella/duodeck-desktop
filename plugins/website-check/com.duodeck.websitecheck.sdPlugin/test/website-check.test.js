'use strict';

// Unit tests for the Website check plugin: a fake fetch (inline below) answers with chosen statuses, a
// fake clock (fixtures/fake-clock.js) drives the interval and the 10 s timeout, and the sends are recorded,
// so nothing here touches the real network or a real timer. Run with `node --test` in this bundle's folder.
// (The runner also loads the plain fixture modules under test/fixtures/ as test files; they define no
// tests, so they pass trivially.)
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const plugin = require('../bin/plugin.js');
const { createFakeClock } = require('./fixtures/fake-clock.js');

const SITE = 'https://example.com/';
const OTHER = 'https://other.example/';

// --- Fakes ----------------------------------------------------------------------------------------------------------------

// A fake fetch: `plan` maps an absolute URL to what happens. A number resolves with that status and a body
// recorder; 'hang' never settles until the request's abort signal fires; anything else rejects the way a
// refused connection or a DNS failure does. Any URL not in the plan also rejects, so a test that contacts
// a host it did not mean to allow fails loudly.
function createFakeFetch(plan) {
  const calls = [];
  const bodies = [];
  const fetcher = (url, { method, redirect, signal } = {}) => {
    calls.push({ url, method, redirect, signal });
    const what = plan[url];
    if (what === 'hang') {
      return new Promise((resolve, reject) => {
        signal?.addEventListener('abort', () => reject(new TypeError('fetch failed')));
      });
    }
    if (typeof what === 'number') {
      const body = {
        cancelled: 0,
        cancel() {
          this.cancelled += 1;
        },
      };
      bodies.push(body);
      return Promise.resolve({ status: what, body });
    }
    return Promise.reject(new TypeError('fetch failed'));
  };
  return { calls, bodies, fetcher };
}

// Lets the promise chains of an in-flight check settle (the fake fetch never blocks).
const flush = async () => {
  for (let i = 0; i < 20; i++) await Promise.resolve();
};

// One plugin instance wired to fakes, with one key on the deck (context 'k1').
function setup(plan = {}, settings = { url: SITE }) {
  const clock = createFakeClock();
  const net = createFakeFetch(plan);
  const sent = [];
  const logs = [];
  const core = plugin.createWebsiteCheck({
    fetcher: net.fetcher,
    schedule: clock.setTimeout.bind(clock),
    unschedule: clock.clearTimeout.bind(clock),
    now: () => clock.now,
    send: (message) => sent.push(message),
    log: (line) => logs.push(line),
  });
  return {
    clock,
    net,
    sent,
    logs,
    core,
    // The last face (setFeedback) and title (setTitle) the plugin sent for a context.
    face: (context = 'k1') =>
      sent.filter((m) => m.event === 'setFeedback' && m.context === context).at(-1)?.payload,
    title: (context = 'k1') =>
      sent.filter((m) => m.event === 'setTitle' && m.context === context).at(-1)?.payload?.title,
    appear: (context = 'k1', s = settings) => core.appear(context, s),
  };
}

// --- The address: only http/https, and the host the person typed -----------------------------------------------------------

test('normalizeAddress keeps http and https, and reads a scheme-less address as https', () => {
  assert.equal(plugin.normalizeAddress('https://example.com/x')?.href, 'https://example.com/x');
  assert.equal(plugin.normalizeAddress('http://example.com')?.href, 'http://example.com/');
  assert.equal(plugin.normalizeAddress('example.com/docs')?.href, 'https://example.com/docs');
  assert.equal(plugin.normalizeAddress('  https://example.com  ')?.href, 'https://example.com/');
  // Only http and https: anything else is a bad address, never contacted.
  assert.equal(plugin.normalizeAddress('ftp://example.com/'), null);
  assert.equal(plugin.normalizeAddress('file:///etc/passwd'), null);
  assert.equal(plugin.normalizeAddress('javascript:alert(1)'), null);
  // Empty, whitespace or not parseable at all.
  for (const bad of ['', '   ', undefined, 'not a url!', 'https://']) {
    assert.equal(plugin.normalizeAddress(bad), null, JSON.stringify(bad));
  }
});

// --- The face: 2xx on with the time, another status off with the status, nothing answered "No answer" -------------------

test('a 2xx answer shows on with the round-trip time', async () => {
  const { appear, clock, face, title } = setup({ [SITE]: 200 });
  appear();
  assert.strictEqual(title(), 'example.com'); // the title is there before the first reading
  clock.advance(142); // the check is in flight: this is how long the answer took
  await flush();
  assert.deepStrictEqual(face(), { on: true, detail: '142 ms' });
  assert.strictEqual(title(), 'example.com'); // no Name set: the host
});

test('the request is one GET that follows redirects; the body is released, never read', async () => {
  const { appear, net } = setup({ [SITE]: 200 });
  appear();
  await flush();
  assert.strictEqual(net.calls.length, 1); // one request per check
  const call = net.calls[0];
  assert.strictEqual(call.method, 'GET'); // one GET, no body, no headers
  assert.strictEqual(call.redirect, 'follow'); // the final response, after redirects, is the reading
  assert.ok(call.signal); // the 10 s timeout rides on this abort signal
  assert.strictEqual(net.bodies.length, 1);
  assert.strictEqual(net.bodies[0].cancelled, 1); // released at once: the body is never read
});

test('another status shows off with that status', async () => {
  for (const status of [301, 404, 500, 503]) {
    const { appear, face } = setup({ [SITE]: status });
    appear();
    await flush();
    assert.deepStrictEqual(face(), { on: false, detail: `HTTP ${status}`, cap: 'accent' }, `status ${status}`);
  }
});

test('a refused connection, a DNS failure or a timeout shows off with "No answer"', async () => {
  const rejected = setup({ [SITE]: { reject: true } });
  rejected.appear();
  await flush();
  assert.deepStrictEqual(rejected.face(), { on: false, detail: 'No answer', cap: 'accent' });

  // A request that never answers is given up on after exactly 10 s.
  const hung = setup({ [SITE]: 'hang' });
  hung.appear();
  hung.clock.advance(9999);
  await flush();
  assert.strictEqual(hung.face(), undefined); // nothing yet: the face never guesses
  hung.clock.advance(1);
  await flush();
  assert.deepStrictEqual(hung.face(), { on: false, detail: 'No answer', cap: 'accent' });
  assert.strictEqual(hung.net.calls.length, 1); // one request, not a storm
});

test('a bad or missing address shows "No answer" and is never contacted', async () => {
  for (const url of ['', '   ', 'ftp://example.com/', 'not a url!']) {
    const { appear, face, net, clock } = setup({}, { url });
    appear();
    await flush();
    assert.deepStrictEqual(face(), { on: false, detail: 'No answer', cap: 'accent' }, `address "${url}"`);
    assert.strictEqual(net.calls.length, 0, `address "${url}" was never contacted`);
    assert.strictEqual(clock.pending, 0); // nothing to check: no timer either
  }
});

// --- Settings: honoured, and a change takes effect without a restart ----------------------------------------------------

test('the Name setting is the title; empty falls back to the host, then "Website"', async () => {
  const named = setup({ [SITE]: 200 }, { url: SITE, name: 'Docs' });
  named.appear();
  await flush();
  assert.strictEqual(named.title(), 'Docs');

  const unnamed = setup({ [SITE]: 200 });
  unnamed.appear();
  await flush();
  assert.strictEqual(unnamed.title(), 'example.com');

  const broken = setup({}, { url: 'ftp://x/' });
  broken.appear();
  await flush();
  assert.strictEqual(broken.title(), 'Website');
});

test('changing the address checks the new one at once; the old reading never stands in for it', async () => {
  const { appear, face, core, net, title, sent } = setup({ [SITE]: 200, [OTHER]: 503 }, { url: SITE });
  appear();
  await flush();
  assert.deepStrictEqual(face(), { on: true, detail: '0 ms' });

  const faces = () => sent.filter((m) => m.event === 'setFeedback' && m.context === 'k1').length;
  const before = faces();
  core.settings('k1', { url: OTHER });
  assert.strictEqual(faces(), before); // the old face is dropped, not resent for the new address
  await flush();
  assert.deepStrictEqual(face(), { on: false, detail: 'HTTP 503', cap: 'accent' });
  assert.deepStrictEqual(net.calls.map((c) => c.url), [SITE, OTHER]);
  assert.strictEqual(title(), 'other.example');

  // A name-only edit redraws the title without running a check.
  const calls = net.calls.length;
  core.settings('k1', { url: OTHER, name: 'Other' });
  await flush();
  assert.strictEqual(net.calls.length, calls);
  assert.strictEqual(title(), 'Other');
  assert.deepStrictEqual(face(), { on: false, detail: 'HTTP 503', cap: 'accent' });
});

test('a changed address while a check is in flight discards the old result', async () => {
  const { appear, face, core, net, clock } = setup(
    { 'https://slow.example/': 'hang', [SITE]: 200 },
    { url: 'https://slow.example/' },
  );
  appear();
  core.settings('k1', { url: SITE }); // the slow check is still in flight
  await flush();
  assert.deepStrictEqual(face(), { on: true, detail: '0 ms' }); // the new address's reading
  clock.advance(10000); // the slow request gives up; its late result must not land
  await flush();
  assert.deepStrictEqual(face(), { on: true, detail: '0 ms' });
  assert.deepStrictEqual(net.calls.map((c) => c.url), ['https://slow.example/', SITE]);
});

test('a repeat appear for a live key is a settings update, not a fresh check', async () => {
  const { appear, face, net, clock } = setup({ [SITE]: 200 });
  appear();
  await flush();
  appear();
  await flush();
  assert.strictEqual(net.calls.length, 1); // the address did not change: no second check
  assert.deepStrictEqual(face(), { on: true, detail: '0 ms' });
  assert.strictEqual(clock.pending, 1); // the cadence carries on
});

// --- The interval: repeats at the chosen minutes, only while visible; a press checks at once ---------------------------

test('checks repeat every chosen interval while the key is visible', async () => {
  const minutes = { '1': 60000, '5': 300000, '15': 900000 };
  for (const [key, ms] of Object.entries(minutes)) {
    const { appear, clock, net } = setup({ [SITE]: 200 }, { url: SITE, minutes: key });
    appear();
    await flush();
    assert.strictEqual(net.calls.length, 1, `${key} min: the first check on appear`);
    clock.advance(ms - 1);
    await flush();
    assert.strictEqual(net.calls.length, 1, `${key} min: not yet`);
    clock.advance(1);
    await flush();
    assert.strictEqual(net.calls.length, 2, `${key} min: the repeat`);
    clock.advance(ms);
    await flush();
    assert.strictEqual(net.calls.length, 3, `${key} min: every interval`);
    clock.advance(ms);
    await flush();
    assert.strictEqual(net.calls.length, 4, `${key} min: and again`);
  }
});

test('an unknown interval value falls back to 5 min', async () => {
  const { appear, clock, net } = setup({ [SITE]: 200 }, { url: SITE, minutes: 'bogus' });
  appear();
  await flush();
  clock.advance(299999);
  await flush();
  assert.strictEqual(net.calls.length, 1);
  clock.advance(1);
  await flush();
  assert.strictEqual(net.calls.length, 2);
});

test('checks stop when the key disappears and when the plugin stops', async () => {
  const { appear, clock, net, core } = setup({ [SITE]: 200 });
  appear();
  await flush();
  assert.strictEqual(clock.pending, 1); // exactly the interval timer: the abort timer was released
  core.disappear('k1');
  assert.strictEqual(clock.pending, 0);
  clock.advance(600000);
  await flush();
  assert.strictEqual(net.calls.length, 1); // nothing more while invisible

  appear('k2');
  await flush();
  assert.strictEqual(net.calls.length, 2); // visible again: checks again
  core.stop();
  assert.strictEqual(clock.pending, 0);
  clock.advance(600000);
  await flush();
  assert.strictEqual(net.calls.length, 2); // the plugin is gone: no more checks
});

test('a press checks at once and restarts the cadence from the press', async () => {
  const { appear, core, clock, net, face } = setup({ [SITE]: 200 });
  appear();
  await flush();
  clock.advance(120000); // 2 min into a 5 min interval
  core.press('k1', { url: SITE });
  await flush();
  assert.strictEqual(net.calls.length, 2); // checked at once
  assert.deepStrictEqual(face(), { on: true, detail: '0 ms' });
  clock.advance(299999);
  await flush();
  assert.strictEqual(net.calls.length, 2); // the next repeat is 5 min after the press
  clock.advance(1);
  await flush();
  assert.strictEqual(net.calls.length, 3);
});

test('a press while a check is in flight does not start a second one', async () => {
  const { appear, core, clock, net, face } = setup({ [SITE]: 'hang' });
  appear();
  core.press('k1', { url: SITE }); // still in flight from the appear
  await flush();
  assert.strictEqual(net.calls.length, 1);
  clock.advance(10000); // the in-flight request gives up
  await flush();
  assert.deepStrictEqual(face(), { on: false, detail: 'No answer', cap: 'accent' });
  clock.advance(300000); // and the cadence carries on from there
  await flush();
  assert.strictEqual(net.calls.length, 2);
});

test('a press on a key that never appeared still works', async () => {
  const { core, face, net } = setup({ [SITE]: 200 });
  core.press('k1', { url: SITE });
  await flush();
  assert.deepStrictEqual(face(), { on: true, detail: '0 ms' });
  assert.strictEqual(net.calls.length, 1);
});

test('settings for a key that never appeared are ignored', async () => {
  const { core, sent, net } = setup({ [SITE]: 200 });
  core.settings('nobody', { url: SITE });
  await flush();
  assert.strictEqual(sent.length, 0);
  assert.strictEqual(net.calls.length, 0);
});

// --- Several keys at once: state per key, no cross-talk ---------------------------------------------------------------

test('two keys with different addresses do not affect each other', async () => {
  const { appear, face, core, net, clock } = setup(
    { [SITE]: 200, [OTHER]: 503 },
    { url: SITE, minutes: '1' },
  );
  appear('k1', { url: SITE, minutes: '1' });
  appear('k2', { url: OTHER, minutes: '15' });
  await flush();
  assert.deepStrictEqual(face('k1'), { on: true, detail: '0 ms' });
  assert.deepStrictEqual(face('k2'), { on: false, detail: 'HTTP 503', cap: 'accent' });

  // k1 repeats every minute, k2 every 15: one minute in, only k1 was re-checked.
  clock.advance(60000);
  await flush();
  assert.deepStrictEqual(net.calls.map((c) => c.url), [SITE, OTHER, SITE]);
  assert.deepStrictEqual(face('k2'), { on: false, detail: 'HTTP 503', cap: 'accent' });

  // Changing k1's address re-checks k1 only.
  core.settings('k1', { url: OTHER, minutes: '1', name: 'Second' });
  await flush();
  assert.deepStrictEqual(net.calls.map((c) => c.url), [SITE, OTHER, SITE, OTHER]);
  assert.deepStrictEqual(face('k1'), { on: false, detail: 'HTTP 503', cap: 'accent' });
  assert.deepStrictEqual(face('k2'), { on: false, detail: 'HTTP 503', cap: 'accent' });

  // k1 going away leaves k2 checking on its own cadence.
  core.disappear('k1');
  clock.advance(14 * 60000);
  await flush();
  assert.deepStrictEqual(net.calls.map((c) => c.url).at(-1), OTHER);
});

// --- Privacy: the address is never logged --------------------------------------------------------------------------------

test('the address never reaches a log line', async () => {
  for (const [plan, settings] of [
    [{ [SITE]: { reject: true } }, { url: SITE }],
    [{ [SITE]: 'hang' }, { url: SITE }],
    [{}, { url: 'not a url!' }],
  ]) {
    const { appear, clock, logs } = setup(plan, settings);
    appear();
    clock.advance(10000); // far enough for a hung request to give up
    await flush();
    for (const line of logs) {
      assert.strictEqual(typeof line, 'string');
      assert.ok(!line.includes('example.com'), `logged "${line}"`);
      assert.ok(!line.includes(settings.url), `logged "${line}"`);
    }
    if (settings.url !== 'not a url!') assert.ok(logs.length > 0); // a failure did happen, and was logged
  }
});

// --- The plugin source and manifest --------------------------------------------------------------------------------------

test('the plugin source runs no shell, no eval, no downloaded code', () => {
  const source = fs.readFileSync(path.join(__dirname, '..', 'bin', 'plugin.js'), 'utf8');
  assert.ok(!/shell\s*:\s*true/.test(source));
  assert.ok(!/\beval\s*\(|new\s+Function/.test(source));
  assert.ok(!/require\s*\(\s*['"](?!node:)/.test(source));
});

test('the manifest declares the plugin, the action, the settings and the live face', () => {
  const manifest = JSON.parse(fs.readFileSync(path.join(__dirname, '..', 'manifest.json'), 'utf8'));
  assert.strictEqual(manifest.UUID, 'com.duodeck.websitecheck');
  assert.strictEqual(manifest.CodePath, 'bin/plugin.js');
  assert.ok(fs.existsSync(path.join(__dirname, '..', manifest.CodePath)));
  const action = manifest.Actions[0];
  assert.strictEqual(action.UUID, 'com.duodeck.websitecheck.check');
  assert.strictEqual(action.DuoDeck.Icon, 'globe');
  assert.strictEqual(action.DuoDeck.Live, 'onoff'); // the code sends { on: … } on the key
  const byKey = Object.fromEntries(action.DuoDeck.Settings.map((s) => [s.key, s]));
  assert.deepStrictEqual(byKey.url, { key: 'url', type: 'text', label: 'Address', required: true });
  assert.deepStrictEqual(byKey.name, { key: 'name', type: 'text', label: 'Name', default: '' });
  assert.deepStrictEqual(byKey.minutes, {
    key: 'minutes',
    type: 'enum',
    label: 'Check every',
    default: '5',
    options: [
      { value: '1', label: '1 min' },
      { value: '5', label: '5 min' },
      { value: '15', label: '15 min' },
    ],
  });
  assert.deepStrictEqual(plugin.MINUTES_MS, { '1': 60000, '5': 300000, '15': 900000 });
  assert.strictEqual(plugin.TIMEOUT_MS, 10000);
});
