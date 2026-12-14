// Shared helpers for the catalogue icon tools: fetch a plugin bundle and find its icon inside it.
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { join, posix } from 'node:path';

export function entries(zip) {
  const out = execFileSync('unzip', ['-Z1', zip], { maxBuffer: 16 << 20 }).toString().split('\n').filter(Boolean);
  return out.map((name) => ({ name, key: name.replaceAll('\\', '/') }));
}
// unzip treats `\` as an escape in names: double it for the (few) bundles zipped on Windows.
export const read = (zip, name) => execFileSync('unzip', ['-p', zip, name.replaceAll('\\', '\\\\')], { maxBuffer: 64 << 20 });

export function parseManifest(buffer) {
  const text = buffer.toString('utf8').replace(/^﻿/, '');
  try { return JSON.parse(text); } catch { return JSON.parse(text.replace(/^\s*\/\/.*$/gm, '')); }
}

/** The image for an icon base path from a manifest ("imgs/plugin" -> imgs/plugin@2x.png, imgs/plugin.png, then imgs/plugin.svg). */
export function findIcon(list, root, base, { png = false } = {}) {
  if (!base) return null;
  const rel = posix.normalize(base.replaceAll('\\', '/')).replace(/\.(png|svg)$/i, '');
  for (const candidate of [`${rel}@2x.png`, `${rel}.png`, ...(png ? [] : [`${rel}.svg`])]) {
    const hit = list.find((e) => e.key.toLowerCase() === `${root}${candidate}`.toLowerCase());
    if (hit) return hit;
  }
  return null;
}

/** Downloads (curl: honours proxies, follows GitHub's release redirects) and sha256-checks a plugin's bundle. */
export function bundle(cache, plugin) {
  const path = join(cache, `${plugin.id}-${plugin.version}.zip`);
  if (!existsSync(path)) execFileSync('curl', ['-fsSL', '--retry', '2', '-o', path, plugin.download.url], { stdio: ['ignore', 'ignore', 'pipe'] });
  const sha = createHash('sha256').update(readFileSync(path)).digest('hex');
  if (sha !== plugin.download.sha256) throw new Error(`sha256 ${sha} does not match the catalogue`);
  return path;
}

/** The plugin's icon file inside its zip: manifest `Icon`, else `CategoryIcon`, else the first action's `Icon`. */
export function locateIcon(zip, opts) {
  const list = entries(zip);
  const manifestEntry = list.find((e) => /(^|\/)[^/]+\.sdPlugin\/manifest\.json$/i.test(e.key));
  if (!manifestEntry) throw new Error('no manifest.json');
  const root = manifestEntry.key.slice(0, manifestEntry.key.length - 'manifest.json'.length);
  const manifest = parseManifest(read(zip, manifestEntry.name));
  const candidates = [manifest.Icon, manifest.CategoryIcon, ...(manifest.Actions ?? []).map((a) => a.Icon)];
  for (const base of candidates) {
    const hit = findIcon(list, root, base, opts);
    if (hit) return { root, hit, bytes: read(zip, hit.name), bundleDir: root.replace(/\/$/, '').split('/').pop() };
  }
  throw new Error(`no icon file for ${JSON.stringify(candidates.filter(Boolean).slice(0, 3))}`);
}
