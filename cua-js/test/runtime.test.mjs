// node --test 驱动：每个用例 spawn 一个真实的 runtime.mjs 子进程，
// 用假 bridge 通过 stdio 收发协议消息，覆盖契约 §3/§4/§5/§7。

import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";
import { fileURLToPath, pathToFileURL } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const RUNTIME = path.join(HERE, "..", "runtime.mjs");

const METHOD_TABLE = [
  "listApps",
  "getState",
  "click",
  "performSecondaryAction",
  "setValue",
  "selectText",
  "scroll",
  "drag",
  "pressKey",
  "typeText",
  "paste",
  "rewriteDocumentation",
];

function defaultResponder(message) {
  switch (message.method) {
    case "help":
      return { ok: true, value: { methods: METHOD_TABLE } };
    case "getState":
      return {
        ok: true,
        value: {
          content: [{ type: "text", text: "state" }],
          structuredContent: {
            stateEpoch: 7,
            snapshotId: "snap-1",
            appBundleId: message.args.appBundleId,
            windowId: message.args.windowId,
            axText: "hello",
            axMode: "full",
            screenshot: { present: false },
          },
          isError: false,
        },
      };
    case "click":
      return {
        ok: true,
        value: {
          content: [{ type: "text", text: "Clicked element 3." }],
          structuredContent: { text: "Clicked element 3." },
          isError: false,
        },
      };
    default:
      return { ok: true, value: { structuredContent: { method: message.method } } };
  }
}

class FakeBridge {
  constructor(responder = defaultResponder) {
    this.responder = responder;
    this.messages = [];
    this.waiters = [];
    this.stderr = "";
    this.seq = 0;
    this.child = spawn(process.execPath, [RUNTIME], {
      stdio: ["pipe", "pipe", "pipe"],
    });
    this.child.stderr.on("data", (chunk) => {
      this.stderr += chunk.toString();
    });
    const terminal = readline.createInterface({
      input: this.child.stdout,
      crlfDelay: Infinity,
    });
    terminal.on("line", (line) => {
      let message;
      try {
        message = JSON.parse(line);
      } catch {
        this.messages.push({ raw: line });
        return;
      }
      this.messages.push(message);
      for (const waiter of [...this.waiters]) {
        if (waiter.predicate(message)) {
          this.waiters.splice(this.waiters.indexOf(waiter), 1);
          waiter.resolve(message);
        }
      }
      if (message.type === "call") this.replyCall(message);
      if (message.type === "elicit") this.replyElicit(message);
    });
  }

  replyCall(message) {
    let envelope;
    try {
      envelope = this.responder(message) || {};
    } catch (err) {
      envelope = { ok: false, error: { code: "INTERNAL", message: String(err) } };
    }
    if (envelope.hold) return;
    this.child.stdin.write(
      `${JSON.stringify({
        id: message.id,
        type: "callResult",
        ok: envelope.ok !== false,
        value: envelope.value,
        error: envelope.error,
      })}\n`
    );
  }

  replyElicit(message) {
    const envelope = this.responder({ ...message, method: "__elicit" }) || {
      ok: true,
      value: { action: "accept" },
    };
    this.child.stdin.write(
      `${JSON.stringify({
        id: message.id,
        type: "elicitResult",
        ok: envelope.ok !== false,
        value: envelope.value,
        error: envelope.error,
      })}\n`
    );
  }

  waitFor(predicate, timeoutMs = 5000) {
    const existing = this.messages.find(predicate);
    if (existing) return Promise.resolve(existing);
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        reject(
          new Error(
            `timed out waiting; stderr=${this.stderr}; messages=${JSON.stringify(this.messages)}`
          )
        );
      }, timeoutMs);
      this.waiters.push({
        predicate,
        resolve: (message) => {
          clearTimeout(timer);
          resolve(message);
        },
      });
    });
  }

  run(code, extra = {}, budgetMs = 5000) {
    const id = `t${++this.seq}`;
    this.child.stdin.write(
      `${JSON.stringify({ id, op: "run", code, budgetMs, ...extra })}\n`
    );
    return this.waitFor((message) => message.type === "result" && message.id === id);
  }

  send(message) {
    this.child.stdin.write(`${JSON.stringify(message)}\n`);
  }

  calls(method) {
    return this.messages.filter((m) => m.type === "call" && m.method === method);
  }

  emits(kind) {
    return this.messages.filter((m) => m.type === "emit" && (!kind || m.kind === kind));
  }

  close() {
    if (!this.child.killed) this.child.kill();
  }
}

function withBridge(t, responder) {
  const bridge = new FakeBridge(responder);
  t.after(() => bridge.close());
  return bridge;
}

test("run returns the value of the last expression", async (t) => {
  const bridge = withBridge(t);
  const result = await bridge.run("const a = 1;\na + 1");
  assert.equal(result.ok, true);
  assert.equal(result.value, "2");
  assert.equal(bridge.calls("getState").length, 0);
});

test("cua.getState emits one call and resolves the callResult", async (t) => {
  const bridge = withBridge(t);
  const result = await bridge.run(
    'const st = await cua.getState({ appBundleId: "com.example.app", windowId: 1 });\nst.stateEpoch'
  );
  assert.equal(result.ok, true);
  assert.equal(result.value, "7");
  const calls = bridge.calls("getState");
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0].args, { appBundleId: "com.example.app", windowId: 1 });
  assert.equal(result.id, calls[0].id);
});

test("action results get the fixed get_app_state hint appended", async (t) => {
  const bridge = withBridge(t);
  const result = await bridge.run(
    'await cua.click({ appBundleId: "com.example.app", windowId: 1, elementIndex: 3, stateEpoch: 7, snapshotId: "snap-1" })'
  );
  assert.equal(result.ok, true);
  const payload = JSON.parse(result.value);
  assert.match(
    payload.text,
    /Clicked element 3\.\n\nAction completed\. Call get_app_state to fetch the updated UI state\.$/
  );
  assert.equal(bridge.calls("click").length, 1);
});

test("emitImage normalizes dataURL / Uint8Array / {bytes,mimeType} / file://", async (t) => {
  const bridge = withBridge(t);
  const dir = mkdtempSync(path.join(os.tmpdir(), "cua-js-test-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const pngPath = path.join(dir, "pixel.png");
  writeFileSync(pngPath, Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]));

  const result = await bridge.run(
    [
      "nodeRepl.emitImage(new Uint8Array([1, 2, 3]));",
      'nodeRepl.emitImage({ bytes: new Uint8Array([4, 5]), mimeType: "image/jpeg" });',
      'nodeRepl.emitImage("data:image/png;base64,AAAA");',
      `nodeRepl.emitImage(${JSON.stringify(pathToFileURL(pngPath).href)});`,
      '"ok"',
    ].join("\n")
  );

  assert.equal(result.ok, true);
  assert.equal(result.value, "ok");
  const images = bridge.emits("image");
  assert.equal(images.length, 4);
  assert.equal(images[0].dataUrl, "data:image/png;base64,AQID");
  assert.equal(images[1].dataUrl, "data:image/jpeg;base64,BAU=");
  assert.equal(images[2].dataUrl, "data:image/png;base64,AAAA");
  assert.equal(images[3].dataUrl, "data:image/png;base64,iVBORw0KGgo=");
});

test("process is not reachable and reports SANDBOX_VIOLATION", async (t) => {
  const bridge = withBridge(t);
  const result = await bridge.run("process.pid");
  assert.equal(result.ok, false);
  assert.equal(result.error.code, "SANDBOX_VIOLATION");
  assert.equal(result.error.numericCode, -10004);
});

test("host constructors cannot be used to escape the sandbox", async (t) => {
  const bridge = withBridge(t);
  const result = await bridge.run(
    'cua.getState.constructor.constructor("return typeof process")()'
  );
  assert.equal(result.ok, true);
  // 宿主 realm 会拿到 "object"（真 process）；沙箱 realm 内 process 不存在。
  assert.equal(result.value, "undefined");
});

test("syntax errors report JS_SYNTAX_ERROR with line info", async (t) => {
  const bridge = withBridge(t);
  const result = await bridge.run("const broken = ;");
  assert.equal(result.ok, false);
  assert.equal(result.error.code, "JS_SYNTAX_ERROR");
  assert.equal(result.error.numericCode, -10003);
  assert.match(result.error.message, /line 1/);
});

test("budget overrun reports BUDGET_EXCEEDED", async (t) => {
  const bridge = withBridge(t);
  const result = await bridge.run(
    "await new Promise((resolve) => setTimeout(resolve, 2000))",
    {},
    150
  );
  assert.equal(result.ok, false);
  assert.equal(result.error.code, "BUDGET_EXCEEDED");
  assert.equal(result.error.numericCode, -10005);
});

test("bridge errors become JS exceptions with code and numericCode", async (t) => {
  const bridge = withBridge(t, (message) => {
    if (message.method === "click") {
      return {
        ok: false,
        error: { code: "STALE_ELEMENT", numericCode: -10008, message: "element 3 is stale" },
      };
    }
    return defaultResponder(message);
  });
  const result = await bridge.run(
    [
      "try {",
      '  await cua.click({ appBundleId: "com.example.app", windowId: 1, elementIndex: 3, stateEpoch: 7, snapshotId: "snap-1" });',
      '  return "no error";',
      "} catch (err) {",
      '  return err.code + ":" + err.numericCode;',
      "}",
    ].join("\n")
  );
  assert.equal(result.ok, true);
  assert.equal(result.value, "STALE_ELEMENT:-10008");
});

test("top-level await with a trailing expression returns that expression", async (t) => {
  const bridge = withBridge(t);
  const result = await bridge.run("const x = await Promise.resolve(40);\nx + 2");
  assert.equal(result.ok, true);
  assert.equal(result.value, "42");
});

test("meta is exposed as nodeRepl.requestMeta", async (t) => {
  const bridge = withBridge(t);
  const result = await bridge.run("JSON.stringify(nodeRepl.requestMeta)", {
    meta: { sessionId: "s1", turnId: "turn-1", callId: "call-1", rootCallId: "root-1" },
  });
  assert.equal(result.ok, true);
  assert.deepEqual(JSON.parse(result.value), {
    sessionId: "s1",
    turnId: "turn-1",
    callId: "call-1",
    rootCallId: "root-1",
  });
});

test("reset clears globals without restarting the process", async (t) => {
  const bridge = withBridge(t);
  const first = await bridge.run("globalThis.__probe = 41; __probe");
  assert.equal(first.value, "41");
  bridge.send({ id: "reset-1", op: "reset" });
  await bridge.waitFor((m) => m.type === "result" && m.id === "reset-1");
  const second = await bridge.run("typeof globalThis.__probe");
  assert.equal(second.value, "undefined");
});

test("rewriteDocumentation is served locally without a bridge call", async (t) => {
  const bridge = withBridge(t);
  const result = await bridge.run("(await cua.rewriteDocumentation()).length > 100");
  assert.equal(result.ok, true);
  assert.equal(result.value, "true");
  assert.equal(bridge.calls("rewriteDocumentation").length, 0);
});

test("first getState delivers the full operating contract once", async (t) => {
  const bridge = withBridge(t);
  await bridge.run(
    'await cua.getState({ appBundleId: "com.example.app", windowId: 1 });\n"first"'
  );
  const docs = bridge
    .emits("text")
    .filter((m) => typeof m.text === "string" && m.text.includes("The nine rules"));
  assert.equal(docs.length, 1);
  assert.ok(docs[0].text.length > 4000, `contract is unexpectedly short: ${docs[0].text.length}`);

  await bridge.run(
    'await cua.getState({ appBundleId: "com.example.app", windowId: 1 });\n"second"'
  );
  const after = bridge
    .emits("text")
    .filter((m) => typeof m.text === "string" && m.text.includes("The nine rules"));
  assert.equal(after.length, 1, "later observations must not repeat the contract");
});

test("rewriteDocumentation returns the same contract that was injected", async (t) => {
  const bridge = withBridge(t);
  await bridge.run('await cua.getState({ appBundleId: "com.example.app", windowId: 1 })');
  const injected = bridge
    .emits("text")
    .find((m) => typeof m.text === "string" && m.text.includes("The nine rules"));
  const result = await bridge.run("await cua.rewriteDocumentation()");
  assert.equal(result.ok, true);
  assert.equal(result.value, injected.text);
});

test("app guidance is injected once per bundle id", async (t) => {
  const bridge = withBridge(t);
  const notes = () =>
    bridge
      .emits("text")
      .filter((m) => typeof m.text === "string" && m.text.includes('<app_notes bundle="com.apple.Safari">'));
  await bridge.run('await cua.getState({ appBundleId: "com.apple.Safari", windowId: 1 })');
  assert.equal(notes().length, 1);
  await bridge.run('await cua.getState({ appBundleId: "com.apple.Safari", windowId: 1 })');
  assert.equal(notes().length, 1, "later observations must not repeat the guide");
  await bridge.run('await cua.getState({ appBundleId: "com.apple.Notes", windowId: 2 })');
  const all = bridge
    .emits("text")
    .filter((m) => typeof m.text === "string" && m.text.includes("<app_notes bundle="));
  assert.equal(all.length, 2);
});

test("js_reset re-arms the one-time contract delivery", async (t) => {
  const bridge = withBridge(t);
  await bridge.run('await cua.getState({ appBundleId: "com.example.app", windowId: 1 })');
  bridge.send({ id: "reset-contract", op: "reset" });
  await bridge.waitFor((m) => m.type === "result" && m.id === "reset-contract");
  await bridge.run('await cua.getState({ appBundleId: "com.example.app", windowId: 1 })');
  const docs = bridge
    .emits("text")
    .filter((m) => typeof m.text === "string" && m.text.includes("The nine rules"));
  assert.equal(docs.length, 2);
});

test("nodeRepl.write and console output are emitted as text", async (t) => {
  const bridge = withBridge(t);
  const result = await bridge.run('nodeRepl.write("n1"); console.log("c1"); "done"');
  assert.equal(result.ok, true);
  assert.deepEqual(
    bridge.emits("text").map((m) => m.text),
    ["n1", "c1"]
  );
});

