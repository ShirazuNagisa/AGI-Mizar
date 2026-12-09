#!/usr/bin/env node
// Proves Computer Use never steals the foreground.
//
//   node scripts/verify-cu-keeps-frontmost.mjs [--target com.apple.calculator]
//
// Codex 从不把被操作的应用切到前台：键盘/鼠标事件用 `CGEventPostToPid` 直接投递给
// 目标进程，用户手上那个应用一直是前台。这个脚本就验这一条——真机测，不看代码。
//
// 做法：把你当前的前台应用记下来 → 对一个**不在前台**的应用发一组键盘动作 →
// 再读一次前台应用。前后必须完全一致。

import { spawn, execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import path from "node:path";

const args = process.argv.slice(2);
const opt = (name, fallback) => {
  const i = args.indexOf(name);
  return i >= 0 && args[i + 1] ? args[i + 1] : fallback;
};
const APP = opt("--app", "/Applications/AGI Mizar.app");
const TARGET = opt("--target", "com.apple.calculator");
const BRIDGE = path.join(APP, "Contents/Resources/agi-cua-bridge");
const SOCKET = path.join(
  homedir(),
  "Library/Application Support/AGI Mizar/computer-use/run/broker.sock",
);
const PROFILE = path.join(homedir(), ".dsh/profiles/desktop/cordis.patch.yml");

const frontmost = () =>
  execFileSync(
    "osascript",
    ["-e", 'tell application "System Events" to get bundle identifier of first process whose frontmost is true'],
    { encoding: "utf8" },
  ).trim();

for (const [label, value] of [["bridge", BRIDGE], ["broker socket", SOCKET], ["profile", PROFILE]]) {
  if (!existsSync(value)) {
    console.error(`✗ ${label} missing: ${value}`);
    process.exit(2);
  }
}

const clientId = readFileSync(PROFILE, "utf8").match(/clientId:\s*'([0-9a-f]+)'/)?.[1];
if (!clientId) {
  console.error(`no enrolled clientId in ${PROFILE}`);
  process.exit(2);
}

const child = spawn(
  BRIDGE,
  ["--client-id", clientId, "--session-id", `frontmost-${process.pid}`, "--uds", SOCKET],
  { stdio: ["pipe", "pipe", "pipe"] },
);
child.stderr.resume();

let nextId = 1;
const pending = new Map();
let buffer = "";
child.stdout.setEncoding("utf8");
child.stdout.on("data", (chunk) => {
  buffer += chunk;
  let index = buffer.indexOf("\n");
  while (index >= 0) {
    const line = buffer.slice(0, index).trim();
    buffer = buffer.slice(index + 1);
    index = buffer.indexOf("\n");
    if (!line.startsWith("{")) continue;
    const message = JSON.parse(line);
    const resolve = pending.get(message.id);
    if (resolve) {
      pending.delete(message.id);
      resolve(message);
    }
  }
});

const request = (method, params, timeoutMs = 180_000) =>
  new Promise((resolve, reject) => {
    const id = nextId++;
    const timer = setTimeout(() => {
      pending.delete(id);
      reject(new Error(`${method} timed out`));
    }, timeoutMs);
    pending.set(id, (message) => {
      clearTimeout(timer);
      resolve(message);
    });
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
  });

const callJs = async (code, title) => {
  const response = await request("tools/call", { name: "js", arguments: { code, title } });
  const result = response.result ?? {};
  const text = (result.content ?? [])
    .filter((item) => item.type === "text")
    .map((item) => item.text)
    .join("\n");
  return { isError: Boolean(result.isError), text };
};

const run = async () => {
  await request("initialize", {
    protocolVersion: "2024-11-05",
    capabilities: {},
    clientInfo: { name: "verify-cu-keeps-frontmost", version: "1" },
  });
  child.stdin.write(
    JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" }) + "\n",
  );

  const before = frontmost();
  console.log(`· 当前前台应用：${before}`);

  const result = await callJs(
    `const st = await cua.getState({ appBundleId: ${JSON.stringify(TARGET)} });
     await cua.pressKey({ appBundleId: ${JSON.stringify(TARGET)}, key: "Escape",
       stateEpoch: st.stateEpoch, snapshotId: st.snapshotId });
     "ok"`,
    "keyboard on a background app",
  );
  if (result.isError) {
    console.error(`✗ 动作失败：${result.text}`);
    process.exitCode = 1;
    return;
  }

  // 给前台切换留出余量：如果内核真的 activate 了，1.5 秒内一定生效。
  await new Promise((r) => setTimeout(r, 1500));
  const after = frontmost();
  console.log(`· 动作之后前台：${after}`);

  if (before === after) {
    console.log("✓ 前台没有变化：键盘动作按 pid 投递，没有把目标应用切到前台");
  } else {
    console.error(`✗ 前台被抢走了：${before} → ${after}`);
    process.exitCode = 1;
  }
};

run()
  .catch((error) => {
    console.error(`✗ ${error.message}`);
    process.exitCode = 1;
  })
  .finally(() => {
    child.kill();
    const force = setTimeout(() => {
      child.kill("SIGKILL");
      process.exit(process.exitCode ?? 0);
    }, 2000);
    force.unref();
    child.once("exit", () => {
      clearTimeout(force);
      process.exit(process.exitCode ?? 0);
    });
  });
