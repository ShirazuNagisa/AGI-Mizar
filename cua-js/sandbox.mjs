// Node vm 沙箱：创建隔离上下文、注入白名单全局、执行模型写的 JS。
//
// 与 runtime.mjs 的分工：本文件只负责“上下文 + 执行 + 结果/错误归一”，
// stdio 协议、budget 竞速、bridge 应答多路复用都在 runtime.mjs。
//
// 隔离要点（契约 §2）：
//   * vm.createContext(Object.create(null), {codeGeneration:{strings:true,wasm:false}})
//   * 只注入 cua / nodeRepl / console / setTimeout / clearTimeout
//   * 宿主函数一律先包成 context-realm 函数再交给沙箱，并删除全局引用，
//     避免 `fn.constructor("return process")()` 逃逸到宿主 realm
//   * process / require / import / fetch / Buffer / fs 不存在
//
// async 支持：先用 vm.Script 同步执行（天然返回最后一个表达式的 completion value）；
// 若语法上需要 top-level await，则改用编译出的 async IIFE，并尽量把最后一条语句
// 转成 `return (...)`，否则要求模型显式 `return`（见 README）。

import vm from "node:vm";
import os from "node:os";

import {
  ACTION_HINT,
  ACTION_METHODS,
  CONTRACT_DOC,
  CUA_ERROR_CODES,
  CUA_METHODS,
  cuaBootstrap,
  numericCodeFor,
} from "./cua-proxy.mjs";

const DEFAULT_DIRS = Object.freeze({
  cwd: process.cwd(),
  homeDir: os.homedir(),
  tmpDir: os.tmpdir(),
});

const FORBIDDEN_GLOBALS = new Set([
  "process",
  "require",
  "Buffer",
  "fetch",
  "module",
  "exports",
  "__dirname",
  "__filename",
  "global",
  "import",
]);

/**
 * nodeRepl bootstrap：同样被 toString 后送进 vm context，不得引用模块作用域。
 */
export function nodeReplBootstrap() {
  const config = JSON.parse(globalThis.__nodeReplConfig);
  const host = globalThis.__replHost;
  delete globalThis.__nodeReplConfig;
  delete globalThis.__replHost;

  const hostWrite = (text) => host.write(String(text));
  const hostEmitImage = (dataUrl) => host.emitImage(String(dataUrl));
  const hostEmitAudio = (dataUrl) => host.emitAudio(String(dataUrl));
  const hostSetMeta = (json) => host.setMeta(String(json));
  const hostElicit = (json) => host.elicit(String(json));
  const hostReadFile = (url) => host.readFile(String(url));
  const ERROR_NUMBERS = config.errorCodes || {};

  function makeError(code, message, hint) {
    const err = new Error(message);
    err.name = "CuaError";
    err.code = code;
    err.numericCode =
      typeof ERROR_NUMBERS[code] === "number" ? ERROR_NUMBERS[code] : -10005;
    if (typeof hint === "string" && hint) err.hint = hint;
    return err;
  }

  function errorFrom(payload, fallbackCode, fallbackMessage) {
    const p = payload && typeof payload === "object" ? payload : {};
    const code =
      typeof p.code === "string" && p.code
        ? p.code
        : typeof fallbackCode === "string"
          ? fallbackCode
          : "INTERNAL";
    return makeError(
      code,
      typeof p.message === "string" && p.message
        ? p.message
        : typeof fallbackMessage === "string"
          ? fallbackMessage
          : code,
      typeof p.hint === "string" ? p.hint : undefined
    );
  }

  function format(value) {
    if (typeof value === "string") return value;
    if (value === undefined) return "undefined";
    if (typeof value === "function") return "[Function " + (value.name || "anonymous") + "]";
    if (typeof value === "symbol" || typeof value === "bigint") return String(value);
    try {
      const json = JSON.stringify(value);
      return json === undefined ? String(value) : json;
    } catch (_err) {
      return String(value);
    }
  }

  // ---- 图片归一化：dataURL / file:// / {bytes,mimeType} / Uint8Array → dataURL ----
  const B64 = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

  function toBase64(bytes) {
    let out = "";
    let i = 0;
    const len = bytes.length;
    for (; i + 2 < len; i += 3) {
      const n = (bytes[i] << 16) | (bytes[i + 1] << 8) | bytes[i + 2];
      out +=
        B64[(n >> 18) & 63] +
        B64[(n >> 12) & 63] +
        B64[(n >> 6) & 63] +
        B64[n & 63];
    }
    const rest = len - i;
    if (rest === 1) {
      const n = bytes[i] << 16;
      out += B64[(n >> 18) & 63] + B64[(n >> 12) & 63] + "==";
    } else if (rest === 2) {
      const n = (bytes[i] << 16) | (bytes[i + 1] << 8);
      out += B64[(n >> 18) & 63] + B64[(n >> 12) & 63] + B64[(n >> 6) & 63] + "=";
    }
    return out;
  }

  function sniffMime(bytes) {
    if (bytes.length >= 8 && bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4e && bytes[3] === 0x47) {
      return "image/png";
    }
    if (bytes.length >= 3 && bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff) {
      return "image/jpeg";
    }
    if (bytes.length >= 4 && bytes[0] === 0x47 && bytes[1] === 0x49 && bytes[2] === 0x46 && bytes[3] === 0x38) {
      return "image/gif";
    }
    if (
      bytes.length >= 12 &&
      bytes[8] === 0x57 &&
      bytes[9] === 0x45 &&
      bytes[10] === 0x42 &&
      bytes[11] === 0x50
    ) {
      return "image/webp";
    }
    return "";
  }

  function toBytes(input) {
    if (input instanceof Uint8Array) return input;
    if (typeof ArrayBuffer !== "undefined" && input instanceof ArrayBuffer) {
      return new Uint8Array(input);
    }
    if (Array.isArray(input)) return Uint8Array.from(input);
    if (input && typeof input === "object") {
      if (input.bytes !== undefined) return toBytes(input.bytes);
      if (input.data !== undefined) return toBytes(input.data);
    }
    return null;
  }

  function emitImage(input) {
    if (typeof input === "string") {
      if (/^data:/i.test(input)) {
        hostEmitImage(input);
        return;
      }
      if (/^file:\/\//i.test(input)) {
        let parsed;
        try {
          parsed = JSON.parse(hostReadFile(input));
        } catch (_err) {
          throw makeError("INVALID_ARGUMENT", "emitImage could not read " + input);
        }
        if (!parsed || parsed.ok !== true) {
          throw errorFrom(
            parsed && parsed.error,
            "INVALID_ARGUMENT",
            "emitImage could not read " + input
          );
        }
        hostEmitImage(parsed.dataUrl);
        return;
      }
      throw makeError(
        "INVALID_ARGUMENT",
        "emitImage expects a data URL, a file:// URL, a {bytes,mimeType} object, or a Uint8Array"
      );
    }
    const bytes = toBytes(input);
    if (!bytes) {
      throw makeError(
        "INVALID_ARGUMENT",
        "emitImage expects a data URL, a file:// URL, a {bytes,mimeType} object, or a Uint8Array"
      );
    }
    const mimeType =
      input && typeof input.mimeType === "string" && input.mimeType
        ? input.mimeType
        : sniffMime(bytes) || "image/png";
    hostEmitImage("data:" + mimeType + ";base64," + toBase64(bytes));
  }

  function emitAudio(input) {
    // 与 emitImage 一致：接受 data URL、file:// 路径、{ bytes, mimeType } 与字节数组。
    // 内核的音频接口只回 fileUrl，所以 file:// 必须由宿主读盘转成 data URL。
    if (typeof input === "string") {
      if (/^data:/i.test(input)) {
        hostEmitAudio(input);
        return;
      }
      if (/^file:\/\//i.test(input)) {
        // 宿主把文件读成 { ok, dataUrl }；内核只回 fileUrl，这一步是必需的。
        let parsed;
        try {
          parsed = JSON.parse(hostReadFile(input));
        } catch (_err) {
          throw makeError("INVALID_ARGUMENT", "emitAudio could not read " + input);
        }
        if (!parsed || parsed.ok !== true || typeof parsed.dataUrl !== "string") {
          throw errorFrom(parsed && parsed.error, "INVALID_ARGUMENT", "emitAudio could not read " + input);
        }
        hostEmitAudio(parsed.dataUrl);
        return;
      }
      throw makeError("INVALID_ARGUMENT", "emitAudio expects a data URL or a file:// path");
    }
    if (input && typeof input === "object" && input.bytes) {
      const mimeType = typeof input.mimeType === "string" && input.mimeType ? input.mimeType : "audio/wav";
      hostEmitAudio("data:" + mimeType + ";base64," + toBase64(input.bytes));
      return;
    }
    throw makeError("INVALID_ARGUMENT", "emitAudio expects an audio data URL");
  }

  function write(value) {
    hostWrite(format(value));
  }

  function setResponseMeta(meta) {
    let json;
    try {
      json = JSON.stringify(meta === undefined ? {} : meta);
    } catch (_err) {
      throw makeError("INVALID_ARGUMENT", "setResponseMeta expects a JSON-serializable value");
    }
    hostSetMeta(json);
  }

  async function createElicitation(request) {
    const req = request && typeof request === "object" ? request : { message: String(request) };
    let text;
    try {
      text = await hostElicit(JSON.stringify({ message: req.message, meta: req.meta }));
    } catch (err) {
      throw makeError("INTERNAL", "elicitation failed: " + (err && err.message ? err.message : String(err)));
    }
    let parsed;
    try {
      parsed = JSON.parse(text);
    } catch (_err) {
      throw makeError("INTERNAL", "bridge returned malformed elicitation result");
    }
    if (!parsed || parsed.ok !== true) throw errorFrom(parsed && parsed.error);
    const value = parsed.value && typeof parsed.value === "object" ? parsed.value : {};
    const action =
      value.action === "accept" || value.action === "decline" || value.action === "cancel"
        ? value.action
        : "cancel";
    const result = { action };
    if (value._meta !== undefined) result._meta = value._meta;
    return result;
  }

  const consoleObj = Object.freeze({
    log: (...args) => hostWrite(args.map(format).join(" ")),
    info: (...args) => hostWrite(args.map(format).join(" ")),
    warn: (...args) => hostWrite(args.map(format).join(" ")),
    error: (...args) => hostWrite(args.map(format).join(" ")),
    debug: (...args) => hostWrite(args.map(format).join(" ")),
    trace: (...args) => hostWrite(args.map(format).join(" ")),
    dir: (...args) => hostWrite(args.map(format).join(" ")),
  });

  const hostRoute = () => host.route();

  Object.defineProperty(globalThis, "console", {
    value: consoleObj,
    enumerable: true,
    writable: false,
    configurable: false,
  });
  const nodeReplApi = {
    write,
    emitImage,
    emitAudio,
    setResponseMeta,
    createElicitation,
    cwd: config.dirs.cwd,
    homeDir: config.dirs.homeDir,
    tmpDir: config.dirs.tmpDir,
  };
  // requestMeta 每次 run 都不同，用 getter 读当前路由，而不是建 context 时冻结。
  Object.defineProperty(nodeReplApi, "requestMeta", {
    enumerable: true,
    configurable: false,
    get() {
      let route = {};
      try {
        route = JSON.parse(hostRoute());
      } catch (_err) {
        route = {};
      }
      const meta = {
        sessionId: route.sessionId === undefined ? null : route.sessionId,
        turnId: route.turnId === undefined ? null : route.turnId,
        callId: route.callId === undefined ? null : route.callId,
      };
      if (typeof route.rootCallId === "string") meta.rootCallId = route.rootCallId;
      return Object.freeze(meta);
    },
  });
  Object.defineProperty(globalThis, "nodeRepl", {
    value: Object.freeze(nodeReplApi),
    enumerable: true,
    writable: false,
    configurable: false,
  });
}

/** 把预算/超时错误与普通 JS 错误区分开。 */
export class BudgetError extends Error {
  constructor(message = "JavaScript execution exceeded the time budget") {
    super(message);
    this.name = "BudgetError";
    this.code = "BUDGET_EXCEEDED";
    this.numericCode = numericCodeFor("BUDGET_EXCEEDED");
  }
}

function syntaxErrorResult(err) {
  const raw = err && err.message ? err.message : String(err);
  let line = 0;
  let column = 0;
  const stack = typeof err?.stack === "string" ? err.stack : "";
  const lines = stack.split("\n");
  const loc = /:(\d+)$/.exec(lines[0] || "");
  if (loc) line = Number(loc[1]);
  if (lines.length >= 3 && /^\s*\^+\s*$/.test(lines[2])) {
    column = lines[2].indexOf("^") + 1;
  }
  let message = raw;
  if (line > 0) message += ` (line ${line}${column > 0 ? `, column ${column}` : ""})`;
  return {
    ok: false,
    error: {
      code: "JS_SYNTAX_ERROR",
      numericCode: numericCodeFor("JS_SYNTAX_ERROR"),
      message,
    },
  };
}

/** VM 的同步执行超时（vm.Script timeout）也是预算超支。 */
function isVmTimeout(err) {
  return (
    err &&
    (err.code === "ERR_SCRIPT_EXECUTION_TIMEOUT" ||
      /Script execution timed out/i.test(err.message || ""))
  );
}

function isKnownCuaCode(code) {
  return typeof code === "string" && Object.prototype.hasOwnProperty.call(CUA_ERROR_CODES, code);
}

function classifyError(err) {
  if (isVmTimeout(err)) return "BUDGET_EXCEEDED";
  // 注意：vm context 抛出的 Error 属于另一个 realm，instanceof 在宿主侧为 false，
  // 因此按 name 判断。
  if (err && err.name === "SyntaxError") return "JS_SYNTAX_ERROR";
  if (err && isKnownCuaCode(err.code)) return err.code;
  if (err && err.name === "ReferenceError") {
    const match = /^(\w+) is not defined/.exec(err.message || "");
    if (match && FORBIDDEN_GLOBALS.has(match[1])) return "SANDBOX_VIOLATION";
  }
  return "JS_RUNTIME_ERROR";
}

export function errorResult(err) {
  if (err instanceof BudgetError) {
    return {
      ok: false,
      error: {
        code: "BUDGET_EXCEEDED",
        numericCode: numericCodeFor("BUDGET_EXCEEDED"),
        message: err.message,
      },
    };
  }
  if (err && err.name === "SyntaxError") return syntaxErrorResult(err);
  const code = classifyError(err);
  if (code === "BUDGET_EXCEEDED") {
    return {
      ok: false,
      error: {
        code,
        numericCode: numericCodeFor(code),
        message: (err && err.message) || "JavaScript execution exceeded the time budget",
      },
    };
  }
  const name = err && err.name ? err.name : "Error";
  const rawMessage = err && err.message ? err.message : String(err);
  const error = {
    code,
    numericCode:
      err && typeof err.numericCode === "number" ? err.numericCode : numericCodeFor(code),
    message: code === "JS_RUNTIME_ERROR" ? `${name}: ${rawMessage}` : rawMessage,
  };
  if (err && typeof err.hint === "string" && err.hint) error.hint = err.hint;
  if (err && typeof err.errorCode === "string") error.errorCode = err.errorCode;
  const stack = err && typeof err.stack === "string" ? err.stack : "";
  const stackLines = stack.split("\n").slice(0, 8);
  if (stackLines.length > 1) error.stack = stackLines.join("\n");
  return { ok: false, error };
}

// ---------------------------------------------------------------------------
// async 执行路径：把最后一条顶层语句转成 return 表达式。
// 该扫描器只做结构分隔（字符串/注释/括号深度），不追求完整 JS 解析；
// 生成的源码会先编译验证，失败就退回“要求显式 return”的包装。
// ---------------------------------------------------------------------------

const CONTINUATION_BEFORE_NEWLINE = new Set([
  "=", "+", "-", "*", "/", "%", "&", "|", "^", "!", "~", "<", ">", "?", ":", ",", ".", "(", "[", "{",
]);
const CONTINUATION_AFTER_NEWLINE = new Set([
  "=", "+", "-", "*", "/", "%", "&", "|", "^", "?", ":", ",", ".", ")", "]", "}", "(",
]);

function skipQuoted(code, start, quote) {
  let i = start + 1;
  while (i < code.length) {
    const ch = code[i];
    if (ch === "\\") {
      i += 2;
      continue;
    }
    if (ch === quote) return i + 1;
    i += 1;
  }
  return code.length;
}

function skipTemplate(code, start) {
  let i = start + 1;
  let depth = 0;
  while (i < code.length) {
    const ch = code[i];
    if (ch === "\\") {
      i += 2;
      continue;
    }
    if (depth === 0 && ch === "`") return i + 1;
    if (ch === "$" && code[i + 1] === "{") {
      depth += 1;
      i += 2;
      continue;
    }
    if (depth > 0 && ch === "}") {
      depth -= 1;
      i += 1;
      continue;
    }
    i += 1;
  }
  return code.length;
}

/** 返回最后一条顶层语句的起始下标；找不到时返回 0。 */
export function findLastStatementStart(code) {
  let depth = 0;
  let last = 0;
  let prev = "";
  let i = 0;
  while (i < code.length) {
    const ch = code[i];
    const next = code[i + 1];
    if (ch === "/" && next === "/") {
      const nl = code.indexOf("\n", i);
      if (nl < 0) break;
      i = nl;
      continue;
    }
    if (ch === "/" && next === "*") {
      const end = code.indexOf("*/", i + 2);
      if (end < 0) break;
      i = end + 2;
      continue;
    }
    if (ch === "'" || ch === '"') {
      i = skipQuoted(code, i, ch);
      prev = "x";
      continue;
    }
    if (ch === "`") {
      i = skipTemplate(code, i);
      prev = "x";
      continue;
    }
    if (ch === "(" || ch === "[" || ch === "{") {
      depth += 1;
      prev = ch;
      i += 1;
      continue;
    }
    if (ch === ")" || ch === "]" || ch === "}") {
      depth = Math.max(0, depth - 1);
      prev = ch;
      i += 1;
      continue;
    }
    if (depth === 0 && ch === ";") {
      last = i + 1;
      prev = ";";
      i += 1;
      continue;
    }
    if (depth === 0 && ch === "\n") {
      if (!CONTINUATION_BEFORE_NEWLINE.has(prev)) {
        let j = i + 1;
        while (j < code.length && /\s/.test(code[j])) j += 1;
        if (j < code.length && !CONTINUATION_AFTER_NEWLINE.has(code[j])) last = j;
        i = j;
        continue;
      }
      i += 1;
      continue;
    }
    if (!/\s/.test(ch)) prev = ch;
    i += 1;
  }
  return last;
}

function buildAsyncFunction(code, parsingContext) {
  const candidates = [];
  const tailStart = findLastStatementStart(code);
  if (tailStart > 0) {
    const head = code.slice(0, tailStart);
    const tail = code.slice(tailStart).trim();
    if (tail) candidates.push(`return (async () => {\n${head}\nreturn (${tail});\n})();`);
  }
  // 单条语句 / 整个片段本身就是一个表达式（例如 `await cua.click(...)`）。
  const whole = code.trim();
  if (whole) candidates.push(`return (async () => {\nreturn (${whole});\n})();`);
  candidates.push(`return (async () => {\n${code}\n})();`);
  for (const source of candidates) {
    try {
      return vm.compileFunction(source, [], {
        parsingContext,
        filename: "cua-run-async.js",
      });
    } catch (_err) {
      // 试下一个候选
    }
  }
  return null;
}

// ---------------------------------------------------------------------------

/**
 * 创建沙箱。io 由 runtime.mjs 提供：
 *   call(method, args) -> Promise<{ok:true,value}|{ok:false,error}>
 *   readFileDataUrl(url) -> {ok:true,dataUrl}|{ok:false,error}
 *   emitText(text) / emitImage(dataUrl) / emitAudio(dataUrl)
 *   setMeta(object) / elicit(request) -> Promise<envelope>
 *   requestMeta: {sessionId, turnId, callId}
 */
export function createSandbox(io, options = {}) {
  const dirs = { ...DEFAULT_DIRS, ...(options.dirs || {}) };
  let context = null;
  let hostTimers = null;
  let timerSeq = 0;
  let disposed = false;

  function clearHostTimers() {
    if (!hostTimers) return;
    for (const timer of hostTimers.values()) clearTimeout(timer);
    hostTimers.clear();
  }

  function buildContext() {
    clearHostTimers();
    hostTimers = new Map();
    timerSeq = 0;

    const ctx = vm.createContext(Object.create(null), {
      name: "cua-js-sandbox",
      codeGeneration: { strings: true, wasm: false },
    });

    // ---- 宿主导入：全部只给 JSON 字符串 / 原始值，不给宿主对象 ----
    ctx.__cuaHost = {
      call(method, argsJson) {
        let args;
        try {
          args = JSON.parse(argsJson);
        } catch (_err) {
          return Promise.resolve(
            JSON.stringify({
              ok: false,
              error: { code: "INVALID_ARGUMENT", message: "arguments must be JSON-serializable" },
            })
          );
        }
        return io.call(method, args).then(
          (envelope) => JSON.stringify(envelope),
          (err) =>
            JSON.stringify({
              ok: false,
              error: {
                code: "INTERNAL",
                message: err && err.message ? err.message : String(err),
              },
            })
        );
      },
      readFileDataUrl(url) {
        try {
          const envelope = io.readFileDataUrl(url);
          return JSON.stringify(envelope);
        } catch (err) {
          return JSON.stringify({
            ok: false,
            error: {
              code: "INVALID_ARGUMENT",
              message: err && err.message ? err.message : String(err),
            },
          });
        }
      },
    };

    ctx.__cuaConfig = JSON.stringify({
      methods: CUA_METHODS,
      actions: ACTION_METHODS,
      actionHint: ACTION_HINT,
      errorCodes: CUA_ERROR_CODES,
      documentation: CONTRACT_DOC,
    });

    ctx.__replHost = {
      write(text) {
        io.emitText(String(text));
      },
      emitImage(dataUrl) {
        io.emitImage(String(dataUrl));
      },
      emitAudio(dataUrl) {
        io.emitAudio(String(dataUrl));
      },
      setMeta(json) {
        try {
          io.setMeta(JSON.parse(json));
        } catch (err) {
          io.emitText(`[setResponseMeta] ${err && err.message ? err.message : String(err)}`);
        }
      },
      elicit(requestJson) {
        let request;
        try {
          request = JSON.parse(requestJson);
        } catch (_err) {
          return Promise.resolve(
            JSON.stringify({
              ok: false,
              error: { code: "INVALID_ARGUMENT", message: "elicitation request must be JSON" },
            })
          );
        }
        return io.elicit(request).then(
          (envelope) => JSON.stringify(envelope),
          (err) =>
            JSON.stringify({
              ok: false,
              error: {
                code: "INTERNAL",
                message: err && err.message ? err.message : String(err),
              },
            })
        );
      },
      route() {
        return JSON.stringify(io.requestMeta || {});
      },
      readFile(url) {
        try {
          return JSON.stringify(io.readFileDataUrl(url));
        } catch (err) {
          return JSON.stringify({
            ok: false,
            error: {
              code: "INVALID_ARGUMENT",
              message: err && err.message ? err.message : String(err),
            },
          });
        }
      },
    };

    ctx.__nodeReplConfig = JSON.stringify({
      dirs,
      route: io.requestMeta || {},
      errorCodes: CUA_ERROR_CODES,
    });

    // ---- setTimeout / clearTimeout（契约 §2，受总预算约束）----
    ctx.__timerHost = {
      set(fn, ms, args) {
        const delay = Number.isFinite(Number(ms)) ? Math.max(0, Number(ms)) : 0;
        const id = ++timerSeq;
        const timer = setTimeout(() => {
          hostTimers.delete(id);
          try {
            fn(...args);
          } catch (err) {
            io.emitText(`[timer] ${err && err.message ? err.message : String(err)}`);
          }
        }, delay);
        hostTimers.set(id, timer);
        return id;
      },
      clear(id) {
        const timer = hostTimers.get(Number(id));
        if (timer !== undefined) {
          clearTimeout(timer);
          hostTimers.delete(Number(id));
        }
      },
    };

    // 用 IIFE 把宿主 timer 对象关进局部变量，避免 `__timerHost` 作为全局标识符
    // 在后续脚本里可见（否则 `__timerHost.set.constructor` 又能摸到宿主 realm）。
    vm.runInContext(
      `globalThis.setTimeout = (() => {` +
        `  const host = globalThis.__timerHost;` +
        `  return (fn, ms, ...args) => host.set(fn, ms, args);` +
        `})();` +
        `globalThis.clearTimeout = (() => {` +
        `  const host = globalThis.__timerHost;` +
        `  return (id) => host.clear(id);` +
        `})();` +
        `delete globalThis.__timerHost;`,
      ctx,
      { filename: "cua-shared-bootstrap.js" }
    );

    // ---- 注入 cua / nodeRepl / console ----
    // 传入的是宿主函数，但 bootstrap 会先把它们包成 context-realm 函数并删除全局引用。
    const runCuaBootstrap = vm.runInContext(`(${cuaBootstrap.toString()})`, ctx, {
      filename: "cua-proxy-bootstrap.js",
    });
    runCuaBootstrap();

    const runReplBootstrap = vm.runInContext(`(${nodeReplBootstrap.toString()})`, ctx, {
      filename: "cua-repl-bootstrap.js",
    });
    runReplBootstrap();

    return ctx;
  }

  function assertUsable() {
    if (disposed) throw new BudgetError("sandbox was invalidated after the previous run");
  }

  async function runAsyncCode(code, deadline, compileError) {
    assertUsable();
    if (!context) context = buildContext();
    const fn = buildAsyncFunction(code, context);
    if (!fn) {
      return errorResult(
        compileError || new SyntaxError("Unable to compile the code as an async function")
      );
    }
    const remaining = Math.max(1, deadline - Date.now());
    let budgetTimer;
    const budget = new Promise((_, reject) => {
      budgetTimer = setTimeout(() => {
        reject(new BudgetError("async execution exceeded the time budget"));
      }, remaining);
    });
    try {
      budgetTimer.unref?.();
      const value = await Promise.race([fn(), budget]);
      return { ok: true, value };
    } catch (err) {
      return errorResult(err);
    } finally {
      clearTimeout(budgetTimer);
      clearHostTimers();
    }
  }

  async function runCode(code, { budgetMs = 120000 } = {}) {
    assertUsable();
    if (!context) context = buildContext();
    if (typeof code !== "string") {
      return {
        ok: false,
        error: {
          code: "JS_RUNTIME_ERROR",
          numericCode: numericCodeFor("JS_RUNTIME_ERROR"),
          message: "code must be a string",
        },
      };
    }
    const deadline = Date.now() + Math.max(1, budgetMs);

    let script = null;
    let compileError = null;
    try {
      script = new vm.Script(code, { filename: "cua-run.js" });
    } catch (err) {
      compileError = err;
    }

    let result;
    if (script) {
      try {
        const remaining = Math.max(1, deadline - Date.now());
        result = {
          ok: true,
          value: script.runInContext(context, { timeout: remaining, displayErrors: false }),
        };
      } catch (err) {
        result = errorResult(err);
      }
    } else {
      // 任何语法错误都再给 async 包装一次机会：`(await x)` 在 Script 里的报错
      // 不是 “await is only valid…”，只靠 message 判断会漏。
      result = await runAsyncCode(code, deadline, compileError);
    }

    clearHostTimers();
    return result;
  }

  return {
    create() {
      context = buildContext();
    },

    reset() {
      disposed = false;
      context = buildContext();
    },

    /** 预算超支后调用：丢弃旧上下文，下一次 reset()/run() 会重新建。 */
    invalidate() {
      disposed = true;
      clearHostTimers();
      context = null;
    },

    get disposed() {
      return disposed;
    },

    run: runCode,

    /** 仅供调试/测试：拿到当前 context（不要交给模型） */
    peekContext() {
      return context;
    },
  };
}

export { FORBIDDEN_GLOBALS };
