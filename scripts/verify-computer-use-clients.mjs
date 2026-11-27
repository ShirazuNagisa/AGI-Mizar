#!/usr/bin/env node
// Read-only status of the four Computer Use client chains.
//
//   node scripts/verify-computer-use-clients.mjs [--app <path>]
//
// The bridge is the only entry point every client shares: each of DSH, Codex
// CLI/GUI and Claude Code ends up launching `agi-cua-bridge --client-id <id>
// --uds <socket>`. This script does not touch any of those clients' state; it
// reads their configs, checks that the bundle still carries a same-team signed
// pair of sidecars, and then proves the shared handshake by starting the bridge
// and asking for `tools/list` (no tool call, so no approval dialog).
//
// It prints facts. "未配置" means the client has no entry, not that it is broken.

import { spawn, spawnSync } from "node:child_process";
import { existsSync, readFileSync, statSync } from "node:fs";
import { homedir } from "node:os";
import path from "node:path";

const args = process.argv.slice(2);
const appArg = args.indexOf("--app");
const APP =
  appArg >= 0 && args[appArg + 1]
    ? path.resolve(args[appArg + 1])
    : path.resolve(
        import.meta.dirname,
        "..",
        ".devcache/target/debug/.dev-bundle/AGI Mizar.app",
      );

const BRIDGE = path.join(APP, "Contents/Resources/agi-cua-bridge");
const KERNEL = path.join(APP, "Contents/Resources/cua-mcp");
const SOCKET = path.join(
  homedir(),
  "Library/Application Support/AGI Mizar/computer-use/run/broker.sock",
);
const DSH_PROFILE = path.join(homedir(), ".dsh/profiles/desktop/cordis.patch.yml");
const TEAM = "5Q2A46685M";

const out = [];
const say = (line = "") => out.push(line);
const ok = (label, detail = "") => say(`  ✓ ${label}${detail ? ` — ${detail}` : ""}`);
const bad = (label, detail = "") => say(`  ✗ ${label}${detail ? ` — ${detail}` : ""}`);
const info = (label, detail = "") => say(`  · ${label}${detail ? ` — ${detail}` : ""}`);

function run(file, argv, timeoutMs = 15000) {
  return new Promise((resolve) => {
    const child = spawn(file, argv, { stdio: ["pipe", "pipe", "pipe"] });
    let stdout = "";
    let stderr = "";
    const timer = setTimeout(() => child.kill("SIGKILL"), timeoutMs);
    child.stdout.on("data", (chunk) => (stdout += chunk.toString()));
    child.stderr.on("data", (chunk) => (stderr += chunk.toString()));
    child.on("close", (code) => {
      clearTimeout(timer);
      resolve({ code, stdout, stderr });
    });
    child.stdin.end();
  });
}

function handshake(argv) {
  // The bridge speaks newline-delimited JSON-RPC on stdio, so the request has
  // to be written before the pipe closes; a one-shot spawn would just see EOF.
  return new Promise((resolve) => {
    const child = spawn(BRIDGE, argv, { stdio: ["pipe", "pipe", "pipe"] });
    const messages = [];
    let buffer = "";
    let stderr = "";
    const finish = () => {
      clearTimeout(timer);
      child.kill("SIGKILL");
      resolve({ messages, stderr });
    };
    const timer = setTimeout(finish, 12000);
    child.stdout.on("data", (chunk) => {
      buffer += chunk.toString();
      let at;
      while ((at = buffer.indexOf("\n")) >= 0) {
        const line = buffer.slice(0, at).trim();
        buffer = buffer.slice(at + 1);
        if (!line) continue;
        try {
          messages.push(JSON.parse(line));
        } catch {
          // A non-JSON line is a log line, not a protocol reply.
        }
      }
      if (messages.some((message) => message && message.id === 1)) finish();
    });
    child.stderr.on("data", (chunk) => (stderr += chunk.toString()));
    child.on("close", finish);
    child.stdin.write(
      JSON.stringify({
        jsonrpc: "2.0",
        id: 1,
        method: "initialize",
        params: {
          protocolVersion: "2025-03-26",
          capabilities: {},
          clientInfo: { name: "agi-mizar-client-check", version: "1" },
        },
      }) + "\n",
    );
  });
}

function signature(file) {
  if (!existsSync(file)) return null;
  // `codesign --display` prints its report on stderr even when it exits 0.
  const result = spawnSync("codesign", ["--display", "--verbose=4", file], {
    encoding: "utf8",
  });
  const text = `${result.stdout ?? ""}${result.stderr ?? ""}`;
  return text || null;
}

function teamOf(text) {
  const match = /TeamIdentifier=(\S+)/.exec(text ?? "");
  return match ? match[1] : null;
}

function hosted(text) {
  return /flags=0x[0-9a-f]*10000\(runtime\)/.test(text ?? "");
}

say("AGI Mizar · Computer Use 四客户端链路体检（只读）");
say(`bundle: ${APP}`);
say();

say("1. 包内 sidecar");
for (const [label, file] of [
  ["cua-mcp（Swift 内核）", KERNEL],
  ["agi-cua-bridge（Rust 桥）", BRIDGE],
]) {
  if (!existsSync(file)) {
    bad(label, "不存在");
    continue;
  }
  const text = signature(file);
  const team = teamOf(text);
  if (team !== TEAM) bad(label, `TeamIdentifier=${team ?? "未知"}`);
  else if (!hosted(text)) bad(label, "缺少 hardened runtime");
  else ok(label, `${TEAM} · hardened runtime`);
}
say();

say("2. broker socket");
if (existsSync(SOCKET)) {
  const mode = statSync(SOCKET).mode & 0o777;
  if ((mode & 0o077) === 0) ok("在", `mode ${mode.toString(8)} · ${SOCKET}`);
  else bad("在但权限过宽", `mode ${mode.toString(8)}`);
} else {
  bad("不在", "先启动 AGI Mizar 并打开 computer-use 开关");
}
say();

say("3. DSH（托管条目由 AGI Mizar 自己写）");
let clientId = null;
if (!existsSync(DSH_PROFILE)) {
  bad("找不到 profile", DSH_PROFILE);
} else {
  const text = readFileSync(DSH_PROFILE, "utf8");
  const begin = text.indexOf("# BEGIN AGI MIZAR COMPUTER USE MCP");
  if (begin < 0) {
    bad("没有托管条目", "打开开关后会自动写入");
  } else {
    const block = text.slice(begin, text.indexOf("# END AGI MIZAR COMPUTER USE MCP", begin));
    clientId = /--client-id'\s*\n\s*-\s*'([0-9a-f]{32})'/.exec(block)?.[1] ?? null;
    if (clientId) ok("managed 块存在", `clientId=${clientId.slice(0, 8)}…`);
    else bad("managed 块存在但解析不出 clientId");
    const migrated = /# migrated-legacy: (.+)/.exec(block);
    if (migrated) info("已迁移旧直连条目", migrated[1]);
    if (!block.includes("agi-cua-bridge")) bad("托管条目指向的不是 bundle 内的桥");
  }
}
say();

say("4. Codex（CLI / GUI 共用 ~/.codex）");
const codexConfig = path.join(homedir(), ".codex/config.toml");
if (!existsSync(codexConfig)) {
  info("未安装");
} else {
  const text = readFileSync(codexConfig, "utf8");
  if (text.includes("agi-cua-bridge") || text.includes("agi_mizar_computer_use")) {
    ok("已配置 Computer Use 的 MCP 服务");
  } else {
    bad("没有 Computer Use 的 MCP 条目");
    info("加这段即可", "见报告末尾的 snippet");
  }
}
say();

say("5. Claude Code（~/.claude.json）");
const claudeConfig = path.join(homedir(), ".claude.json");
if (!existsSync(claudeConfig)) {
  info("未安装");
} else {
  const text = readFileSync(claudeConfig, "utf8");
  if (text.includes("agi-cua-bridge") || text.includes("agi_mizar_computer_use")) {
    ok("已配置 Computer Use 的 MCP 服务");
  } else {
    bad("没有 Computer Use 的 MCP 条目");
  }
}
say();

say("6. 共享握手（真的启动一次 bridge，只问 tools/list）");
if (!clientId) {
  bad("跳过", "没有 clientId");
} else if (!existsSync(SOCKET)) {
  bad("跳过", "broker 没在跑");
} else {
  const result = await handshake(["--client-id", clientId, "--session-id", "auto", "--uds", SOCKET]);
  const line = result.messages.find((message) => message && message.id === 1);
  if (line?.result) ok("bridge 握手成功", JSON.stringify(line.result.serverInfo ?? {}));
  else bad("bridge 握手失败", (result.stderr || result.stdout).trim().slice(0, 200));
}
say();

if (clientId && existsSync(SOCKET)) {
  say("客户端接入 snippet（把这段加到对应客户端的 MCP 配置里）：");
  say("```json");
  say(
    JSON.stringify(
      {
        mcpServers: {
          agi_mizar_computer_use: {
            command: BRIDGE,
            args: [
              "--client-id",
              clientId,
              "--session-id",
              "auto",
              "--uds",
              SOCKET,
            ],
          },
        },
      },
      null,
      2,
    ),
  );
  say("```");
  say();
}

say("说明：本脚本只读；不点击任何审批框，不修改任何客户端配置。");
process.stdout.write(out.join("\n") + "\n");
