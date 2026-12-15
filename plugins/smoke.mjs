// Startup smoke test for a first-party plugin bundle: starts bin/plugin.js the way the engine does
// (-port, -pluginUUID, -registerEvent, -info) against a minimal local WebSocket server and requires the
// plugin's register message within 10 s. Catches plugins that crash before registering, which unit tests
// that inject fakes cannot see. No network beyond 127.0.0.1, no dependencies. Usage: node plugins/smoke.mjs <bundle>
import { createServer } from "node:http";
import { createHash } from "node:crypto";
import { spawn } from "node:child_process";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";

const bundle = process.argv[2];
if (!bundle) { console.error("usage: node plugins/smoke.mjs <plugins/<name>/<uuid>.sdPlugin>"); process.exit(2); }
const manifest = JSON.parse(readFileSync(join(bundle, "manifest.json"), "utf8"));
const codePath = resolve(bundle, manifest.CodePath || "bin/plugin.js");
const pluginUUID = manifest.UUID;
const REGISTER = "registerPlugin";

const fail = (why) => { console.error(`smoke ${pluginUUID}: FAIL: ${why}`); finish(1); };
let child = null, done = false;
function finish(code) {
  if (done) return; done = true;
  if (child && child.exitCode === null) child.kill("SIGTERM");
  server.close();
  process.exit(code);
}

// One text frame from a masked client frame (what a WebSocket client sends); enough for the register message.
function readFrame(buf) {
  if (buf.length < 2) return null;
  const opcode = buf[0] & 0x0f, masked = (buf[1] & 0x80) !== 0;
  let len = buf[1] & 0x7f, off = 2;
  if (len === 126) { if (buf.length < 4) return null; len = buf.readUInt16BE(2); off = 4; }
  else if (len === 127) { if (buf.length < 10) return null; len = Number(buf.readBigUInt64BE(2)); off = 10; }
  const maskLen = masked ? 4 : 0;
  if (buf.length < off + maskLen + len) return null;
  const mask = masked ? buf.subarray(off, off + 4) : null;
  const data = Buffer.from(buf.subarray(off + maskLen, off + maskLen + len));
  if (mask) for (let i = 0; i < data.length; i++) data[i] ^= mask[i % 4];
  return { opcode, text: data.toString("utf8") };
}

const server = createServer((_req, res) => { res.writeHead(426); res.end(); });
server.on("upgrade", (req, socket) => {
  const key = req.headers["sec-websocket-key"];
  const accept = createHash("sha1").update(key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64");
  socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
  let buf = Buffer.alloc(0);
  socket.on("data", (chunk) => {
    buf = Buffer.concat([buf, chunk]);
    const frame = readFrame(buf);
    if (!frame) return;
    if (frame.opcode !== 1) return fail(`first frame was opcode ${frame.opcode}, not text`);
    let msg;
    try { msg = JSON.parse(frame.text); } catch { return fail(`first message is not JSON: ${frame.text.slice(0, 80)}`); }
    if (msg.event !== REGISTER || msg.uuid !== pluginUUID) return fail(`expected {event:"${REGISTER}", uuid:"${pluginUUID}"}, got ${frame.text.slice(0, 120)}`);
    console.log(`smoke ${pluginUUID}: ok (registered)`);
    finish(0);
  });
  socket.on("error", () => {});
});

server.listen(0, "127.0.0.1", () => {
  const { port } = server.address();
  const info = JSON.stringify({ application: { platform: "mac", version: "6.4" }, plugin: { uuid: pluginUUID, version: manifest.Version } });
  child = spawn(process.execPath, [codePath, "-port", String(port), "-pluginUUID", pluginUUID, "-registerEvent", REGISTER, "-info", info],
    { cwd: bundle, stdio: ["ignore", "ignore", "pipe"] });
  let stderr = "";
  child.stderr.on("data", (d) => { stderr += d; });
  child.on("exit", (code, signal) => { if (!done) fail(`plugin exited (${signal || code}) before registering${stderr ? ": " + stderr.trim().split("\n").slice(-3).join(" | ") : ""}`); });
  setTimeout(() => fail("no register message within 10 s"), 10_000).unref();
});
