#!/usr/bin/env node
// AGI Mizar C 模式（代码模式 CU）Node sidecar 主程序。
//
// 契约：docs/desktop/cu-parity-2026-12-01/c-mode-contract.md §5。
// stdio、换行分隔 JSON；bridge → Node 的 op 只有 run / reset / turnEnded；
// Node → bridge 的 type 是 call / emit / meta / elicit / result；
// bridge 的应答 callResult / elicitResult 用同一个 id 回来。
//
// 设计要点：
//   * 同一时刻只处理一条 run（bridge 也只会发一条）；应答走独立通道，
//     不进入消息队列，因此 run 等待 callResult 时不会被自己堵住。
//   * bridge 的 call 应答只有 run id、没有 callId，所以对 cua 方法的并发调用
//     在 FIFO 队列里串行化，保证每个应答都能对上唯一的在途请求。
//   * 超预算：Promise.race 标记本次 run 失效 + vm.Script 自带 timeout（同步部分）。

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";
import { fileURLToPath } from "node:url";

import { createSandbox, errorResult, BudgetError } from "./sandbox.mjs";
import { CONTRACT_DOC, numericCodeFor } from "./cua-proxy.mjs";

const DEFAULT_BUDGET_MS = 120000;
const MAX_BUDGET_MS = 600000;

function write(message) {
  process.stdout.write(`${JSON.stringify(message)}\n`);
}

function logErr(...args) {
  process.stderr.write(`[cua-js] ${args.map((a) => (typeof a === "string" ? a : JSON.stringify(a))).join(" ")}\n`);
}

function errorEnvelope(error) {
  return { ok: false, error };
}

function makeError(code, message) {
  return { code, numericCode: numericCodeFor(code), message };
}

function normalizeBridgeError(error) {
  if (!error) return makeError("INTERNAL", "bridge returned an unknown error");
  if (typeof error === "string") return makeError("INTERNAL", error);
  const code = typeof error.code === "string" && error.code ? error.code : "INTERNAL";
  const normalized = {
    code,
    numericCode:
      typeof error.numericCode === "number" ? error.numericCode : numericCodeFor(code),
    message: typeof error.message === "string" && error.message ? error.message : code,
  };
  if (typeof error.hint === "string" && error.hint) normalized.hint = error.hint;
  if (typeof error.errorCode === "string") normalized.errorCode = error.errorCode;
  return normalized;
}

/**
 * bridge 的 callResult.value 是 broker 的完整对象 {content, structuredContent, isError}。
 * 契约 §5 的 cua 调用语义更接近结构化结果，所以 structuredContent 优先。
 */
function unwrapBrokerValue(value) {
  if (value && typeof value === "object" && !Array.isArray(value)) {
    if (value.structuredContent !== undefined && value.structuredContent !== null) {
      return value.structuredContent;
    }
    if (value.content !== undefined) return value.content;
  }
  return value === undefined ? null : value;
}

function formatResultValue(value) {
  if (typeof value === "string") return value;
  if (value === undefined) return "";
  if (value === null) return "null";
  if (typeof value === "bigint") return value.toString();
  try {
    const json = JSON.stringify(value);
    return json === undefined ? String(value) : json;
  } catch (_err) {
    return String(value);
  }
}

function normalizeBudget(budgetMs) {
  const n = Number(budgetMs);
  if (!Number.isFinite(n) || n <= 0) return DEFAULT_BUDGET_MS;
  return Math.min(Math.max(1, Math.floor(n)), MAX_BUDGET_MS);
}

function normalizeMeta(message, id) {
  const raw = message && typeof message.meta === "object" && message.meta ? message.meta : {};
  const meta = {
    sessionId: typeof raw.sessionId === "string" ? raw.sessionId : null,
    turnId: typeof raw.turnId === "string" ? raw.turnId : null,
    callId: typeof raw.callId === "string" ? raw.callId : id,
  };
  if (typeof raw.rootCallId === "string") meta.rootCallId = raw.rootCallId;
  return meta;
}

function mimeForPath(filePath) {
  switch (path.extname(filePath).toLowerCase()) {
    case ".png":
      return "image/png";
    case ".jpg":
    case ".jpeg":
      return "image/jpeg";
    case ".gif":
      return "image/gif";
    case ".webp":
      return "image/webp";
    case ".bmp":
      return "image/bmp";
    case ".svg":
      return "image/svg+xml";
    default:
      return "application/octet-stream";
  }
}

/** nodeRepl.emitImage(file://…) 的宿主读取。契约 §4 明确允许 file://，因此这是有意的读取面。 */
function readFileDataUrl(input) {
  try {
    const url = new URL(String(input));
    if (url.protocol !== "file:") {
      return errorEnvelope(makeError("INVALID_ARGUMENT", "emitImage only supports file:// URLs"));
    }
    const filePath = fileURLToPath(url);
    const bytes = fs.readFileSync(filePath);
    return {
      ok: true,
      dataUrl: `data:${mimeForPath(filePath)};base64,${bytes.toString("base64")}`,
    };
  } catch (err) {
    return errorEnvelope(
      makeError("INVALID_ARGUMENT", `emitImage could not read ${input}: ${err.message}`)
    );
  }
}

/**
 * 单次 run 到 bridge 的调用通道。
 * cua 调用串行化（FIFO），因此 callResult 只要对上 run id 就一定能对上唯一的在途请求。
 */
class BridgeChannel {
  constructor(id) {
    this.id = id;
    this.callQueue = [];
    this.inflightCall = null;
    this.elicitQueue = [];
    this.inflightElicit = null;
    this.closed = null;
  }

  close(error) {
    if (this.closed) return;
    this.closed = error || makeError("INTERNAL", "run finished");
    const pending = [];
    if (this.inflightCall) pending.push([this.inflightCall, "call"]);
    if (this.inflightElicit) pending.push([this.inflightElicit, "elicit"]);
    for (const job of this.callQueue) pending.push([job, "call"]);
    for (const job of this.elicitQueue) pending.push([job, "elicit"]);
    this.callQueue = [];
    this.elicitQueue = [];
    this.inflightCall = null;
    this.inflightElicit = null;
    for (const [job] of pending) job.resolve(errorEnvelope(this.closed));
  }

  call(method, args) {
    if (this.closed) return Promise.resolve(errorEnvelope(this.closed));
    return new Promise((resolve) => {
      this.callQueue.push({ method, args, resolve });
      this.pumpCalls();
    });
  }

  pumpCalls() {
    if (this.closed || this.inflightCall || this.callQueue.length === 0) return;
    const job = this.callQueue.shift();
    this.inflightCall = job;
    write({
      id: this.id,
      type: "call",
      method: job.method,
      args: job.args === undefined ? {} : job.args,
    });
  }

  onCallResult(message) {
    const job = this.inflightCall;
    if (!job) {
      logErr(`unexpected callResult for id=${this.id}`);
      return;
    }
    this.inflightCall = null;
    if (message && message.ok === false) {
      job.resolve(errorEnvelope(normalizeBridgeError(message.error)));
    } else {
      job.resolve({ ok: true, value: unwrapBrokerValue(message ? message.value : undefined) });
    }
    this.pumpCalls();
  }

  elicit(request) {
    if (this.closed) return Promise.resolve(errorEnvelope(this.closed));
    return new Promise((resolve) => {
      this.elicitQueue.push({ request, resolve });
      this.pumpElicits();
    });
  }

  pumpElicits() {
    if (this.closed || this.inflightElicit || this.elicitQueue.length === 0) return;
    const job = this.elicitQueue.shift();
    this.inflightElicit = job;
    write({ id: this.id, type: "elicit", request: job.request });
  }

  onElicitResult(message) {
    const job = this.inflightElicit;
    if (!job) {
      logErr(`unexpected elicitResult for id=${this.id}`);
      return;
    }
    this.inflightElicit = null;
    if (message && message.ok === false) {
      job.resolve(errorEnvelope(normalizeBridgeError(message.error)));
    } else {
      job.resolve({ ok: true, value: message ? message.value : undefined });
    }
    this.pumpElicits();
  }
}

// ---------------------------------------------------------------------------

let activeRun = null;
let processing = false;
let stdinClosed = false;
const inbox = [];

/**
 * 最近一次 `getState` 的截图（`screenshot.url`）。
 *
 * 挂在宿主调用这一层而不是 `cua` 代理上：`cua` 是 VM 里由 bootstrap 自己建的，
 * 不走代理的 makeMethod，挂在上面永远不会触发（这里踩过一次）。
 */
let lastShot = null;

/** 首用契约只发一次；`js_reset` 后重新视为新会话。 */
let documentationEmitted = false;

/** 每个 bundleId 的指引只发一次；`js_reset` 后重新视为新会话。 */
const guidedApps = new Set();

const APP_GUIDES = JSON.parse(
  fs.readFileSync(new URL("./app-guides.json", import.meta.url), "utf8")
);

function noteScreenshot(envelope) {
  try {
    const parsed = typeof envelope === "string" ? JSON.parse(envelope) : envelope;
    const value = parsed && parsed.ok === true ? parsed.value : null;
    const shot = value && typeof value === "object" ? value.screenshot : null;
    if (shot && shot.present === true && typeof shot.url === "string" && shot.url) {
      lastShot = shot;
    }
  } catch (_err) {
    // 解析失败不影响调用本身
  }
}

/**
 * Codex 的做法是把操作全文随首次观察写进工具结果（`cua.core` 通道），
 * 而不是常驻 system prompt。这里在第一次成功的 `getState` 时发一次，
 * 失败不消耗这次机会。
 */
function noteDocumentation(envelope) {
  if (documentationEmitted) return;
  try {
    const parsed = typeof envelope === "string" ? JSON.parse(envelope) : envelope;
    if (!(parsed && parsed.ok === true)) return;
  } catch (_err) {
    return;
  }
  const run = activeRun;
  if (!run || run.finished) return;
  documentationEmitted = true;
  write({ id: run.id, type: "emit", kind: "text", text: CONTRACT_DOC });
}

/**
 * 首次观察某个应用时补一段该应用的操作要点（自有文本）。
 *
 * 机制对齐 Codex 的 per-app 指引：只在该 bundleId 第一次成功观察时注入一次，
 * 不常驻 prompt，也不随每次快照重复。
 */
function noteAppGuide(envelope) {
  let value;
  try {
    const parsed = typeof envelope === "string" ? JSON.parse(envelope) : envelope;
    value = parsed && parsed.ok === true ? parsed.value : null;
  } catch (_err) {
    return;
  }
  const bundle = value && typeof value === "object" ? value.appBundleId : null;
  if (typeof bundle !== "string" || bundle === "" || guidedApps.has(bundle)) return;
  guidedApps.add(bundle);
  const guide = APP_GUIDES[bundle];
  if (typeof guide !== "string" || guide === "") return;
  const run = activeRun;
  if (!run || run.finished) return;
  write({
    id: run.id,
    type: "emit",
    kind: "text",
    text: `<app_notes bundle="${bundle}">\n${guide}\n</app_notes>`,
  });
}

const sandbox = createSandbox({
  call(method, args) {
    const run = activeRun;
    if (!run) {
      return Promise.resolve(
        errorEnvelope(makeError("SIDECAR_UNAVAILABLE", "no active run for this call"))
      );
    }
    const pending = run.channel.call(method, args);
    if (method === "getState" || method === "get_app_state") {
      return pending.then((envelope) => {
        noteScreenshot(envelope);
        noteDocumentation(envelope);
        noteAppGuide(envelope);
        return envelope;
      });
    }
    return pending;
  },
  elicit(request) {
    const run = activeRun;
    if (!run) {
      return Promise.resolve(
        errorEnvelope(makeError("SIDECAR_UNAVAILABLE", "no active run for this elicitation"))
      );
    }
    return run.channel.elicit(request);
  },
  readFileDataUrl,
  emitText(text) {
    const run = activeRun;
    if (!run || run.finished) return;
    write({ id: run.id, type: "emit", kind: "text", text });
  },
  emitImage(dataUrl) {
    const run = activeRun;
    if (!run || run.finished) return;
    run.images = (run.images || 0) + 1;
    write({ id: run.id, type: "emit", kind: "image", dataUrl });
  },
  emitAudio(dataUrl) {
    const run = activeRun;
    if (!run || run.finished) return;
    write({ id: run.id, type: "emit", kind: "audio", dataUrl });
  },
  setMeta(meta) {
    const run = activeRun;
    if (!run || run.finished) return;
    write({ id: run.id, type: "meta", value: meta });
  },
  get requestMeta() {
    return activeRun ? activeRun.meta : {};
  },
});

/** 附图结果留痕：`~/Library/Caches/agi-mizar/cu/attach-debug.log`，排查不用再问用户看到什么。 */
function appendAttachDebug(runId, shot, failure) {
  try {
    const dir = path.join(os.homedir(), "Library/Caches/agi-mizar/cu");
    fs.mkdirSync(dir, { recursive: true });
    const line =
      new Date().toISOString() +
      " run=" + runId +
      (shot
        ? " attached " + (shot.width ?? "?") + "x" + (shot.height ?? "?") + " " + (shot.url || "")
        : " failed: " + (failure || "unknown")) +
      "\n";
    fs.appendFileSync(path.join(dir, "attach-debug.log"), line);
  } catch (_err) {
    // 留痕失败不影响主流程
  }
}

function sendResult(id, result) {
  if (result && result.ok) {
    write({ id, type: "result", ok: true, value: formatResultValue(result.value) });
    return;
  }
  const error = result && result.error ? result.error : makeError("INTERNAL", "unknown failure");
  write({ id, type: "result", ok: false, error });
}

async function handleRun(message) {
  const id = message.id;
  const budgetMs = normalizeBudget(message.budgetMs);
  const meta = normalizeMeta(message, id);
  const channel = new BridgeChannel(id);
  const run = { id, channel, meta, finished: false };
  activeRun = run;

  if (sandbox.disposed) sandbox.reset();

  const timeoutError = makeError(
    "BUDGET_EXCEEDED",
    `JavaScript execution exceeded budgetMs=${budgetMs}`
  );
  let budgetTimer;
  const budget = new Promise((_, reject) => {
    budgetTimer = setTimeout(() => reject(new BudgetError(timeoutError.message)), budgetMs);
  });

  const exec = Promise.resolve()
    .then(() => sandbox.run(message.code, { budgetMs }))
    .catch((err) => {
      if (err instanceof BudgetError) {
        return { ok: false, error: makeError("BUDGET_EXCEEDED", err.message) };
      }
      return errorResult(err);
    });

  let result;
  try {
    result = await Promise.race([exec, budget]);
  } catch (err) {
    // 只有 budget 会 reject；它表示本次 run 已失效。
    if (err instanceof BudgetError) {
      result = { ok: false, error: timeoutError };
    } else {
      result = errorResult(err);
    }
  } finally {
    clearTimeout(budgetTimer);
  }

  // 代码模式默认只回文本；会话里的 CU 卡片需要一张图。
  // 模型自己 emitImage 过就不插手，否则补上最近一次 getState 的截图。
  if (!run.images) {
    const shot = lastShot;
    if (shot && typeof shot.url === "string" && shot.url.startsWith("file://")) {
      const envelope = readFileDataUrl(shot.url);
      if (envelope && envelope.ok === true && typeof envelope.dataUrl === "string") {
        write({ id: run.id, type: "emit", kind: "image", dataUrl: envelope.dataUrl });
        // 同时留两条可读痕迹：会话里一眼能看到"这轮带图"，磁盘上留一条给排查。
        write({
          id: run.id,
          type: "emit",
          kind: "text",
          text: `[附上本轮画面 ${shot.width ?? "?"}×${shot.height ?? "?"}]`,
        });
        appendAttachDebug(run.id, shot);
      } else {
        appendAttachDebug(run.id, null, envelope && envelope.error ? envelope.error.message : "read failed");
      }
    }
  }

  run.finished = true;
  if (result && result.ok === false && result.error && result.error.code === "BUDGET_EXCEEDED") {
    // 让在途/排队的 bridge 调用立刻失败；旧上下文里的异步续体再也拿不到有效应答。
    channel.close(result.error);
    sandbox.invalidate();
    exec.catch(() => {});
  } else {
    channel.close();
  }
  activeRun = null;
  sendResult(id, result);
}

async function handleMessage(message) {
  if (!message || typeof message !== "object") {
    logErr("ignoring non-object message");
    return;
  }
  const id = message.id;
  switch (message.op) {
    case "run": {
      if (id === undefined || id === null) {
        logErr("run message without id");
        return;
      }
      await handleRun(message);
      return;
    }
    case "reset": {
      sandbox.reset();
      documentationEmitted = false;
      guidedApps.clear();
      if (id !== undefined && id !== null) {
        sendResult(id, { ok: true, value: "Runtime reset." });
      }
      return;
    }
    case "turnEnded": {
      if (id !== undefined && id !== null) {
        sendResult(id, { ok: true, value: "" });
      }
      return;
    }
    default:
      logErr(`unknown op: ${String(message.op)}`);
      if (id !== undefined && id !== null) {
        sendResult(id, {
          ok: false,
          error: makeError("INVALID_ARGUMENT", `unknown op: ${String(message.op)}`),
        });
      }
  }
}

function routeResponse(message) {
  if (message.type === "callResult") {
    if (activeRun && activeRun.id === message.id) activeRun.channel.onCallResult(message);
    else logErr(`dropping callResult for unknown id=${String(message.id)}`);
    return true;
  }
  if (message.type === "elicitResult") {
    if (activeRun && activeRun.id === message.id) activeRun.channel.onElicitResult(message);
    else logErr(`dropping elicitResult for unknown id=${String(message.id)}`);
    return true;
  }
  return false;
}

function maybeExit() {
  if (stdinClosed && !processing && inbox.length === 0) process.exit(0);
}

async function pump() {
  if (processing) return;
  processing = true;
  try {
    while (inbox.length > 0) {
      const message = inbox.shift();
      try {
        await handleMessage(message);
      } catch (err) {
        logErr("handler error:", err && err.stack ? err.stack : String(err));
        if (message && message.id !== undefined && message.id !== null) {
          sendResult(message.id, errorResult(err));
        }
      }
    }
  } finally {
    processing = false;
    maybeExit();
  }
}

function enqueue(message) {
  inbox.push(message);
  pump();
}

function start() {
  const terminal = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
  terminal.on("line", (line) => {
    const trimmed = line.trim();
    if (!trimmed) return;
    let message;
    try {
      message = JSON.parse(trimmed);
    } catch (err) {
      logErr(`dropping malformed JSON line: ${err.message}`);
      return;
    }
    if (routeResponse(message)) return;
    enqueue(message);
  });
  terminal.on("close", () => {
    stdinClosed = true;
    maybeExit();
  });

  process.on("SIGTERM", () => process.exit(0));
  process.on("SIGINT", () => process.exit(0));
  process.on("uncaughtException", (err) => {
    logErr("uncaught exception:", err && err.stack ? err.stack : String(err));
  });
  process.on("unhandledRejection", (err) => {
    logErr("unhandled rejection:", err && err.stack ? err.stack : String(err));
  });

  sandbox.create();
}

start();
