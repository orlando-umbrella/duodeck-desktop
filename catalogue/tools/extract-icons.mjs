#!/usr/bin/env node
// Local use: writes each catalogue plugin's own icon as a 96 px PNG file, taken from its bundle.
// Nothing is written to catalogue.json (see resolve-icon-urls.mjs for the URLs the engine uses).
//
//   node catalogue/tools/extract-icons.mjs [--only <plugin id>] [--cache <dir>] [--out <dir>]
//
// For every plugin: download its .streamDeckPlugin (a zip, checked against the catalogue's sha256), read
// <name>.sdPlugin/manifest.json, take the plugin's `Icon` (else `CategoryIcon`, else its first action's `Icon`),
// pick the @2x PNG when there is one (else the SVG) and scale it to 96 px: <out>/<plugin id>.png.
// Needs: node 20+, `unzip`, `curl`, `sips` (macOS) and `rsvg-convert` (for SVG icons).
import { execFileSync } from 'node:child_process';
import { mkdirSync, readFileSync, writeFileSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { bundle, locateIcon } from './lib.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const opt = (name) => { const i = args.indexOf(name); return i < 0 ? null : args[i + 1]; };
const only = opt('--only');
const cache = opt('--cache') ?? mkdtempSync(join(tmpdir(), 'duodeck-icons-'));
const out = opt('--out') ?? join(process.cwd(), 'icons-out');
mkdirSync(cache, { recursive: true }); mkdirSync(out, { recursive: true });
const catalogue = JSON.parse(readFileSync(join(here, '..', 'catalogue.json'), 'utf8'));

/** Scales a PNG (macOS sips) or rasterises an SVG (rsvg-convert, `brew install librsvg`) to a 96 px PNG. */
function toPng(image, svg) {
  const dir = mkdtempSync(join(tmpdir(), 'duodeck-icon-'));
  try {
    writeFileSync(join(dir, svg ? 'in.svg' : 'in.png'), image);
    if (svg) execFileSync('rsvg-convert', ['-w', '96', '-h', '96', '--keep-aspect-ratio', '-o', join(dir, 'out.png'), join(dir, 'in.svg')], { stdio: 'pipe' });
    else execFileSync('sips', ['-z', '96', '96', join(dir, 'in.png'), '--out', join(dir, 'out.png')], { stdio: 'pipe' });
    return readFileSync(join(dir, 'out.png'));
  } finally { rmSync(dir, { recursive: true, force: true }); }
}

for (const plugin of catalogue.plugins) {
  if (only && plugin.id !== only) continue;
  try {
    const { root, hit, bytes } = locateIcon(bundle(cache, plugin));
    writeFileSync(join(out, `${plugin.id}.png`), toPng(bytes, hit.key.toLowerCase().endsWith('.svg')));
    console.log(`ok   ${plugin.id}  ${hit.key.slice(root.length)}`);
  } catch (e) {
    console.log(`skip ${plugin.id}  ${String(e.stderr || e.message).trim().split('\n')[0]}`);
  }
}
console.log(`icons in ${out}`);
