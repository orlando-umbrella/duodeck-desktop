// The built engine on a real Windows machine: starts, answers its control endpoint, logs to a file, stops on `quit`.
// usage: node tools/windows-smoke.mjs <path-to-duodeck-engine.exe>
import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const exe = process.argv[2];
const data = mkdtempSync(join(tmpdir(), "duodeck-smoke-"));
const control = join(data, "control.json");
const began = Date.now();
const child = spawn(exe, ["--data-dir", data, "--listen", "127.0.0.1:0", "--no-mdns", "--log"], { stdio: "ignore" });
const exited = new Promise((resolve) => child.on("exit", (code) => resolve(code)));

const until = async (test, what, ms = 30000) => {
  while (!test()) {
    if (child.exitCode !== null) throw new Error(`engine exited early (${child.exitCode}) waiting for ${what}`);
    if (Date.now() - began > ms) throw new Error(`timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 50));
  }
};
const ask = async (body) => {
  const c = JSON.parse(readFileSync(control, "utf8"));
  if (c.pid !== child.pid) throw new Error(`control.json names pid ${c.pid}, not ${child.pid}`);
  const r = await fetch(c.url, {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${c.secret}` },
    body: JSON.stringify(body),
  });
  if (!r.ok) throw new Error(`${body.type}: HTTP ${r.status}`);
  return r.json();
};

try {
  await until(() => existsSync(control), "control.json");
  const first = await ask({ type: "status" });
  console.log(`first answer after ${Date.now() - began} ms, starting=${first.starting ?? false}`);
  await ask({ type: "pair" }); // waits until the engine has loaded
  const status = await ask({ type: "status" });
  if (status.starting) throw new Error("still starting after pair");
  if (status.accessibility !== true) throw new Error("input should need no permission on Windows");
  console.log(`ready after ${Date.now() - began} ms, engine ${status.version}`);
  const log = join(data, "Logs", "engine.log");
  await until(() => existsSync(log) && statSync(log).size > 0, "engine.log to receive output", 10000 + (Date.now() - began));
  console.log(`engine.log has ${statSync(log).size} bytes`);
  await ask({ type: "quit" });
  const code = await Promise.race([exited, new Promise((r) => setTimeout(() => r("timeout"), 15000))]);
  if (code !== 0) throw new Error(`engine did not stop cleanly after quit: ${code}`);
  if (existsSync(control)) throw new Error("control.json was left behind");
  console.log(`stopped cleanly ${Date.now() - began} ms after start`);
} catch (e) {
  console.error(e.message);
  child.kill();
  process.exit(1);
}
