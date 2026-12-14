#!/usr/bin/env node
// Sets each catalogue plugin's `iconUrl`: a raw.githubusercontent.com URL of the plugin's own icon PNG,
// pinned to the commit of the release tag the catalogue downloads. The engine fetches and caches it at
// runtime, so no third-party image is stored in this repository.
//
//   node catalogue/tools/resolve-icon-urls.mjs [--only <plugin id>] [--cache <dir>]
//
// For every plugin: download its bundle (checked against the catalogue's sha256), find the icon PNG named
// by its manifest, then find the same file in the repository at the release tag (GitHub tree API, so it
// needs an authenticated `gh`). Prefers a file byte-identical to the bundle's icon. A plugin whose repository
// does not contain a PNG icon of at most 256 KiB keeps no `iconUrl`: the app then shows a letter tile.
// Needs: node 20+, `unzip`, `curl`, `gh`. Re-run after adding a plugin or bumping a version.
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { bundle, locateIcon } from './lib.mjs';

const file = join(dirname(fileURLToPath(import.meta.url)), '..', 'catalogue.json');
const args = process.argv.slice(2);
const opt = (name) => { const i = args.indexOf(name); return i < 0 ? null : args[i + 1]; };
const only = opt('--only');
const cache = opt('--cache') ?? mkdtempSync(join(tmpdir(), 'duodeck-icons-'));
mkdirSync(cache, { recursive: true });
const catalogue = JSON.parse(readFileSync(file, 'utf8'));
const gh = (path, jq) => execFileSync('gh', ['api', path, ...(jq ? ['--jq', jq] : [])], { maxBuffer: 64 << 20 }).toString().trim();
const blobSha = (buf) => createHash('sha1').update(`blob ${buf.length}\0`).update(buf).digest('hex');

let resolved = 0;
for (const plugin of catalogue.plugins) {
  if (only && plugin.id !== only) continue;
  try {
    const m = plugin.download.url.match(/^https:\/\/github\.com\/([^/]+)\/([^/]+)\/releases\/download\/([^/]+)\//);
    if (!m) throw new Error('download is not a GitHub release asset');
    const [, owner, repo, tag] = m;
    const { root, hit, bytes, bundleDir } = locateIcon(bundle(cache, plugin), { png: true });
    const rel = hit.key.slice(root.length);
    if (bytes.length > 256 * 1024) throw new Error(`${rel} is ${(bytes.length / 1024).toFixed(0)} KiB, over the engine's 256 KiB icon limit`);
    const commit = gh(`repos/${owner}/${repo}/commits/${encodeURIComponent(tag)}`, '.sha');
    const tree = JSON.parse(gh(`repos/${owner}/${repo}/git/trees/${commit}?recursive=1`)).tree.filter((t) => t.type === 'blob');
    const same = tree.filter((t) => t.sha === blobSha(bytes) && t.path.toLowerCase().endsWith(rel.toLowerCase()));
    const suffix = tree.filter((t) => t.path.toLowerCase() === `${bundleDir}/${rel}`.toLowerCase() || t.path.toLowerCase().endsWith(`/${bundleDir}/${rel}`.toLowerCase()) || t.path.toLowerCase() === rel.toLowerCase());
    const pick = (same.length ? same : suffix).sort((a, b) => a.path.length - b.path.length)[0];
    if (!pick) throw new Error(`${rel} is not in ${owner}/${repo}@${tag} (built at release time?)`);
    plugin.iconUrl = `https://raw.githubusercontent.com/${owner}/${repo}/${commit}/${pick.path.split('/').map(encodeURIComponent).join('/')}`;
    resolved++;
    console.log(`ok   ${plugin.id}  ${pick.path}  ${same.length ? 'identical to bundle' : 'path match'}`);
  } catch (e) {
    delete plugin.iconUrl;
    console.log(`skip ${plugin.id}  ${String(e.stderr || e.message).trim().split('\n')[0]}`);
  }
}

// Stable key order: `iconUrl` sits right before `download`; no embedded `icon`.
catalogue.plugins = catalogue.plugins.map((p) => {
  const { icon, iconUrl, ...rest } = p; const out = {};
  for (const [k, v] of Object.entries(rest)) { if (k === 'download' && iconUrl) out.iconUrl = iconUrl; out[k] = v; }
  return out;
});
writeFileSync(file, JSON.stringify(catalogue, null, 2) + '\n');
console.log(`${resolved} iconUrl(s) written to catalogue.json`);
