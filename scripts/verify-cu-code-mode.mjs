#!/usr/bin/env node
// End-to-end smoke check for the code-mode Computer Use surface.
//
//   node scripts/verify-cu-code-mode.mjs [--app "/Applications/AGI Mizar.app"]
//                                        [--target com.apple.calculator]
//
// It spawns the installed bridge exactly like the DSH adapter does, then proves
// the four things that actually matter and that unit tests cannot:
//
//   1. the bridge advertises js / js_reset / turn_ended (3 tools, not 11)
//   2. a JS snippet can call cua.listApps()
//   3. cua.getState() returns stateEpoch + snapshotId + screenshot + AX text
//   4. an action (pressKey Escape) passes approval, snapshot binding and the
//      keyboard-foreground gate
//
// Read-only apart from that single Escape key. It never prints the endpoint
// token or the call proof.

import { spawn } from "node:child_process";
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

const fail = (message) => {
  console.error(`✗ ${message}`);
  process.exitCode = 1;
};
const pass = (message) => console.log(`✓ ${message}`);
const info = (message) => console.log(`· ${message}`);

if (!existsSync(BRIDGE)) {
  console.error(`bridge not found at ${BRIDGE}; pass --app <path>`);
  process.exit(2);
}
if (!existsSync(SOCKET)) {
  console.error(
    `broker socket missing at ${SOCKET}\n` +
      "Open AGI Mizar and enable Computer Use once so the broker starts.",
  );
  process.exit(2);
}

const profile = readFileSync(PROFILE, "utf8");
const clientId = profile.match(/clientId:\s*'([0-9a-f]+)'/)?.[1];
if (!clientId) {
  console.error(`no enrolled clientId in ${PROFILE}`);
  process.exit(2);
}

const child = spawn(
  BRIDGE,
  ["--client-id", clientId, "--session-id", `smoke-${process.pid}`, "--uds", SOCKET],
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
      reject(new Error(`${method} timed out after ${timeoutMs}ms`));
    }, timeoutMs);
    pending.set(id, (message) => {
      clearTimeout(timer);
      resolve(message);
    });
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
  });

const callJs = async (code, title) => {
  const response = await request("tools/call", {
    name: "js",
    arguments: { code, title },
  });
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
    clientInfo: { name: "verify-cu-code-mode", version: "1" },
  });
  child.stdin.write(
    JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" }) + "\n",
  );

  const listed = await request("tools/list", {});
  const names = (listed.result?.tools ?? []).map((tool) => tool.name).sort();
  if (names.join(",") === "js,js_reset,turn_ended") {
    pass(`tools/list exposes the code-mode surface: ${names.join(", ")}`);
  } else {
    fail(`unexpected tool surface: ${names.join(", ") || "<empty>"}`);
  }

  const apps = await callJs(
    "const r = await cua.listApps(); JSON.stringify({ apps: (r.apps ?? r).length })",
    "list apps",
  );
  if (!apps.isError) pass(`cua.listApps → ${apps.text.slice(0, 80)}`);
  else fail(`cua.listApps failed → ${apps.text}`);

  // The requested target may have no window right now (closed app, desktop-only
  // root window id 1). Fall back to the first running app that has a real window
  // so the check keeps meaning something.
  const picked = await callJs(
    `const r = await cua.listApps(); const list = r.apps ?? r;
     const usable = (a) => Array.isArray(a.windows) && a.windows.length > 0 &&
       a.windows[0].id !== 1 && a.windows[0].id !== 0;
     const want = ${JSON.stringify(TARGET)};
     const match = list.find((a) => a.bundleId === want && usable(a)) || list.find(usable);
     match ? match.bundleId : ""`,
    "pick target",
  );
  const target = (picked.text || "").trim();
  if (!target) {
    fail("no running application with a usable window; open any app window and retry");
    return;
  }
  if (target !== TARGET) info(`requested ${TARGET} has no window; using ${target}`);

  const state = await callJs(
    `const s = await cua.getState({ appBundleId: ${JSON.stringify(target)} });
     JSON.stringify({
       epoch: s.stateEpoch,
       snapshot: typeof s.snapshotId === "string" && s.snapshotId.length > 0,
       screenshot: s.screenshot?.present === true,
       axText: typeof s.axText === "string" ? s.axText.length : 0,
     })`,
    "read state",
  );
  if (state.isError) {
    fail(`cua.getState failed → ${state.text}`);
  } else {
    // The first successful observation also carries the operating contract as a
    // text item; the JSON summary is the last line of the joined result.
    const lines = state.text.trim().split("\n");
    const value = JSON.parse(lines[lines.length - 1]);
    if (value.snapshot && value.screenshot && value.axText > 0) {
      pass(
        `cua.getState → epoch=${value.epoch} snapshot=yes screenshot=present axText=${value.axText} chars`,
      );
    } else {
      fail(`cua.getState returned an incomplete state: ${state.text}`);
    }
    if (state.text.includes("Computer Use Code Mode") && state.text.includes("The nine rules")) {
      pass(`first cua.getState delivered the operating contract (${state.text.length} chars)`);
    } else {
      fail("first cua.getState did not deliver the operating contract");
    }
  }

  const action = await callJs(
    `const s = await cua.getState({ appBundleId: ${JSON.stringify(target)} });
     await cua.pressKey({ appBundleId: ${JSON.stringify(target)}, key: "Escape",
       stateEpoch: s.stateEpoch, snapshotId: s.snapshotId });
     "ok"`,
    "keyboard action",
  );
  if (!action.isError) {
    pass("cua.pressKey → approval + snapshot binding + foreground gate all passed");
    if (!action.text.includes("The nine rules")) {
      pass("later observations do not repeat the operating contract");
    } else {
      fail("later observations repeated the operating contract");
    }
  } else {
    fail(`cua.pressKey failed → ${action.text}`);
  }

  info(`target=${target}; runtime never prompts (the switch is the consent, policy lives in the prompt)`);
};

run()
  .catch((error) => fail(error.message))
  .finally(() => {
    // The bridge can leave a long-lived Node child behind; waiting for its
    // stdout to close would hang this check forever. Kill it, then make sure
    // this process really exits with the verdict already recorded.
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
