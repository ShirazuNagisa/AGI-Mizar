// cua 懒加载 Proxy + 方法表 + 错误码映射。
//
// 该文件有两个角色：
//   1. 宿主（host realm）侧：导出方法表、动作集合、错误码，以及 cuaBootstrap 的源码；
//   2. 沙箱（vm context）侧：cuaBootstrap 被 `Function.prototype.toString()` 后送进
//      `vm.runInContext` 执行，因此它**只能**访问沙箱全局（__cuaHost / __cuaConfig /
//      setTimeout / JSON），不得引用本模块任何 import 或闭包变量。
//
// 约束来源：docs/desktop/cu-parity-2026-12-01/c-mode-contract.md §3、§7。

/** rewriteDocumentation() 返回的契约文本（本地实现，不经过 bridge）。 */
export const CONTRACT_DOC = `# C 模式（代码模式 CU）接口契约 v1

## 沙箱
Node vm 上下文，只注入 cua、nodeRepl、console、setTimeout/clearTimeout。
不提供 require / import / process / Buffer / fetch / fs。

## cua（懒加载 Proxy）
cua.listApps()
cua.getState({ appBundleId, windowId, includeScreenshot?, includeText?, disableDiff? })
cua.click({ appBundleId, windowId, elementIndex?|x?y?, mouseButton?, clickCount?, stateEpoch, snapshotId })
cua.performSecondaryAction({ ... })
cua.setValue / cua.selectText / cua.scroll / cua.drag / cua.pressKey / cua.typeText / cua.paste
cua.rewriteDocumentation()   // 返回本契约全文
cua.help()                   // 方法表

规则：
1. 动作类调用必须带 stateEpoch + snapshotId（来自最近一次 getState）。
2. getState 返回体含 stateEpoch、snapshotId、appBundleId、windowId、axText、axMode、screenshot。
3. listApps 不需要 epoch。
4. 每个动作成功后会在返回文本末尾追加：
   Action completed. Call get_app_state to fetch the updated UI state.

## nodeRepl
nodeRepl.write(value)
nodeRepl.emitImage(dataURL | file:// | {bytes,mimeType} | Uint8Array)
nodeRepl.emitAudio(dataUrl)
nodeRepl.setResponseMeta(obj)
nodeRepl.createElicitation({message, meta}) -> {action:"accept"|"decline"|"cancel", _meta?}
nodeRepl.requestMeta  // 只读 {sessionId, turnId, callId}
nodeRepl.cwd / nodeRepl.homeDir / nodeRepl.tmpDir

## 音频
cua.startAudioRecording({ maxDurationMs? })  // 默认 60000，上限 300000
cua.stopAudioRecording()                     // {present,fileUrl,durationMs,sampleRate,channels,source}

## 错误码
PERMISSION_DENIED, APP_NOT_FOUND, WINDOW_NOT_FOUND, STATE_REQUIRED, STALE_ELEMENT,
ELEMENT_NOT_FOUND, ACTION_UNSUPPORTED, INVALID_ARGUMENT, CAPTURE_FAILED,
APPROVAL_REQUIRED, APP_DENIED, TIMEOUT, INTERNAL, SANDBOX_VIOLATION,
JS_SYNTAX_ERROR, JS_RUNTIME_ERROR, BUDGET_EXCEEDED, APPROVAL_CANCELLED,
APPROVAL_DENIED, SIDECAR_UNAVAILABLE
每个错误同时带 code（字符串）与 numericCode（-10000…-10020）。
`;

/** 契约 §3 的动作类方法：成功后在返回文本末尾追加固定提示。 */
export const ACTION_HINT =
  "Action completed. Call get_app_state to fetch the updated UI state.";

/** 契约 §3 的方法（13 个 broker 内部工具 + rewriteDocumentation）。 */
export const CUA_METHODS = Object.freeze([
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
  "startAudioRecording",
  "stopAudioRecording",
  "rewriteDocumentation",
]);

/**
 * 最近一次 `getState` 提供的截图（`screenshot.url`）。
 *
 * 代码模式下模型通常只回文本，会话里的 CU 卡片就没图可画。runtime 在脚本结束时
 * 用它兜底附一张，保证"操作了什么"始终可见——这是 Codex 的默认观感。
 */
let lastScreenshot = null;

/** 供 runtime 在脚本收尾时附图用。 */
export function lastStateScreenshot() {
  return lastScreenshot;
}

/** 会修改 UI / 需要重读状态的动作类方法（getState 只读，listApps 只读）。 */
export const ACTION_METHODS = Object.freeze([
  "click",
  "performSecondaryAction",
  "setValue",
  "selectText",
  "scroll",
  "drag",
  "pressKey",
  "typeText",
  "paste",
]);

/**
 * String 码 → numericCode。以 WP1（Rust `crates/agi-computer-use/src/error.rs`
 * 的 `CuaErrorCode::numeric_code`）为准：契约 §7 把映射指向主规范 §6.2，
 * 但该节缺失，实际映射以 WP1 交付代码为唯一对齐目标。
 * 未登记的 code 落到 -10005（JS_RUNTIME_ERROR 的数字码）。
 */
export const CUA_ERROR_CODES = Object.freeze({
  // WP1 CuaErrorCode（15 个）
  STATE_REQUIRED: -10011,
  STALE_ELEMENT: -10008,
  APP_DENIED: -10006,
  APPROVAL_DENIED: -10016,
  BUSY: -10016,
  WINDOW_GONE: -10011,
  WINDOW_NOT_FRONT: -10011,
  PERMISSION_MISSING: -10009,
  SIDECAR_UNAVAILABLE: -10019,
  PROTOCOL_MISMATCH: -10013,
  SANDBOX_VIOLATION: -10004,
  JS_SYNTAX_ERROR: -10003,
  JS_RUNTIME_ERROR: -10005,
  BUDGET_EXCEEDED: -10005,
  APPROVAL_CANCELLED: -10016,
  INPUT_FOCUS_UNAVAILABLE: -10011,
  // Node 侧自用的补充码（WP1 无对应枚举，映射到最近语义）
  INVALID_ARGUMENT: -10005,
  INTERNAL: -10005,
  TIMEOUT: -10011,
  // 兼容契约 §7 早期列出的别名
  PERMISSION_DENIED: -10009,
  APP_NOT_FOUND: -10011,
  WINDOW_NOT_FOUND: -10011,
  ELEMENT_NOT_FOUND: -10008,
  ACTION_UNSUPPORTED: -10006,
  CAPTURE_FAILED: -10005,
  APPROVAL_REQUIRED: -10016,
});

/** 未登记的 code 统一落到 INTERNAL 的数字。 */
export function numericCodeFor(code) {
  return CUA_ERROR_CODES[code] !== undefined ? CUA_ERROR_CODES[code] : CUA_ERROR_CODES.JS_RUNTIME_ERROR;
}

export function isKnownErrorCode(code) {
  return typeof code === "string" && Object.prototype.hasOwnProperty.call(CUA_ERROR_CODES, code);
}

/**
 * 宿主侧的动作提示追加（与沙箱内 withActionHint 行为一致，供测试与文档引用）。
 * - 字符串：直接拼接；
 * - 对象：优先写回 text/message/content，没有就补 text 字段；
 * - 其它：提示本身。
 */
export function appendActionHint(value, hint = ACTION_HINT) {
  if (typeof value === "string") {
    return value.length > 0 ? `${value}\n\n${hint}` : hint;
  }
  if (value && typeof value === "object" && !Array.isArray(value)) {
    const copy = { ...value };
    for (const key of ["text", "message", "content"]) {
      if (typeof copy[key] === "string") {
        copy[key] = copy[key].length > 0 ? `${copy[key]}\n\n${hint}` : hint;
        return copy;
      }
    }
    copy.text = hint;
    return copy;
  }
  return hint;
}

/**
 * 沙箱侧 bootstrap。调用方式（宿主）：
 *   ctx.__cuaConfig = JSON.stringify(config);
 *   ctx.__cuaHost = { call(method, argsJson) -> Promise<jsonString> };
 *   vm.runInContext(`(${cuaBootstrap.toString()})()`, ctx);
 *
 * 返回的 JSON 字符串形如 {ok:true,value} / {ok:false,error:{code,message,numericCode,hint}}。
 * 所有宿主函数在沙箱内先被包成 context-realm 函数再使用，随后删除全局引用，
 * 因此模型拿不到宿主函数，也就拿不到宿主的 Function 构造器。
 */
export function cuaBootstrap() {
  const config = JSON.parse(globalThis.__cuaConfig);
  const host = globalThis.__cuaHost;
  delete globalThis.__cuaConfig;
  delete globalThis.__cuaHost;

  // context-realm 包装：宿主函数只存在于闭包里，不暴露给模型。
  const hostCall = (method, argsJson) => host.call(method, argsJson);

  const BUILTIN = new Set(config.methods || []);
  const ACTIONS = new Set(config.actions || []);
  const ERROR_NUMBERS = config.errorCodes || {};
  const RESERVED = new Set([
    "then",
    "constructor",
    "__proto__",
    "prototype",
    "toJSON",
    "inspect",
    "valueOf",
    "toString",
  ]);

  function makeError(code, message, hint) {
    const err = new Error(message);
    err.name = "CuaError";
    err.code = code;
    err.numericCode =
      typeof ERROR_NUMBERS[code] === "number" ? ERROR_NUMBERS[code] : -10005;
    if (typeof hint === "string" && hint) err.hint = hint;
    return err;
  }

  function errorFrom(payload) {
    const p = payload && typeof payload === "object" ? payload : {};
    const code = typeof p.code === "string" && p.code ? p.code : "INTERNAL";
    const err = makeError(
      code,
      typeof p.message === "string" && p.message ? p.message : code,
      typeof p.hint === "string" ? p.hint : undefined
    );
    if (typeof p.numericCode === "number") err.numericCode = p.numericCode;
    if (typeof p.errorCode === "string") err.errorCode = p.errorCode;
    return err;
  }

  async function invoke(method, args) {
    let text;
    try {
      text = await hostCall(method, JSON.stringify(args === undefined ? {} : args));
    } catch (err) {
      throw makeError(
        "INTERNAL",
        "bridge call failed for " +
          method +
          ": " +
          (err && err.message ? err.message : String(err))
      );
    }
    let parsed;
    try {
      parsed = JSON.parse(text);
    } catch (_err) {
      throw makeError("INTERNAL", "bridge returned malformed JSON for " + method);
    }
    if (!parsed || parsed.ok !== true) throw errorFrom(parsed && parsed.error);
    return unwrap(parsed.value);
  }


/**
 * broker 的 ToolResult 形状是 `{content, structuredContent, isError}`。
 * 模型期望的是动作本身的返回值，所以这里拆包：优先 structuredContent，
 * 其次把单条 text 当 JSON 解析，解析不了就当纯文本。
 */
function collectText(value) {
  if (!value || !Array.isArray(value.content)) return "";
  return value.content
    .filter((item) => item && item.type === "text" && typeof item.text === "string")
    .map((item) => item.text)
    .join("\n");
}

function unwrap(value) {
  if (!value || typeof value !== "object" || Array.isArray(value)) return value;
  const text = collectText(value);
  const structured =
    value.structuredContent !== undefined && value.structuredContent !== null
      ? value.structuredContent
      : null;
  if (structured && typeof structured === "object") {
    // 内核把 AX 文本放在 content 里，结构化字段里没有；补回 axText/axMode，
    // 否则模型只能拿到 elements.count 这类摘要，看不到界面树。
    const out = { ...structured };
    if (out.axText === undefined && text) out.axText = text;
    if (out.axMode === undefined && text) {
      out.axMode = /diff from the previous accessibility tree|There has been no change/.test(text)
        ? "diff"
        : "full";
    }
    return out;
  }
  if (text) {
    try {
      return JSON.parse(text);
    } catch (_err) {
      return text;
    }
  }
  return value;
}

  function withActionHint(value) {
    const hint = config.actionHint;
    if (typeof value === "string") {
      return value.length > 0 ? value + "\n\n" + hint : hint;
    }
    if (value && typeof value === "object" && !Array.isArray(value)) {
      const copy = {};
      for (const key of Object.keys(value)) copy[key] = value[key];
      for (const key of ["text", "message", "content"]) {
        if (typeof copy[key] === "string") {
          copy[key] = copy[key].length > 0 ? copy[key] + "\n\n" + hint : hint;
          return copy;
        }
      }
      copy.text = hint;
      return copy;
    }
    return hint;
  }

  const METHOD_LIST = Array.from(BUILTIN);
  const ACTION_LIST = Array.from(ACTIONS);

  // 方法表是契约固定内容，直接本地提供：bridge 只实现 11 个动作工具，
  // 没有 `help` method（发过去会得到 PROTOCOL_MISMATCH）。
  // `get_app_state` 的 broker 契约要求 windowId，但模型只知道 appBundleId。
  // 这里用 list_apps（免审批）解析该应用的首个窗口，缓存到本次运行结束。
  const windowCache = new Map();
  async function resolveWindowId(bundleId) {
    if (windowCache.has(bundleId)) return windowCache.get(bundleId);
    const apps = await invoke("list_apps", undefined);
    const list = Array.isArray(apps) ? apps : (apps && apps.apps) || [];
    const match = list.find(
      (app) =>
        app &&
        (app.bundleId === bundleId ||
          app.id === bundleId ||
          app.appBundleId === bundleId ||
          app.bundleIdentifier === bundleId ||
          app.displayName === bundleId ||
          app.name === bundleId)
    );
    const windowId = match && Array.isArray(match.windows) && match.windows.length > 0
      ? (match.windows[0].id ?? match.windows[0].windowId)
      : null;
    if (windowId !== null && windowId !== undefined) windowCache.set(bundleId, windowId);
    return windowId;
  }

  function makeMethod(name) {
    return async function cuaMethod(...args) {
      let input = args.length > 0 ? args[0] : undefined;
      if (input && typeof input === "object" && name !== "listApps" && name !== "list_apps") {
        const hasWindow = input.windowId !== undefined && input.windowId !== null;
        if (!hasWindow && typeof input.appBundleId === "string") {
          const windowId = await resolveWindowId(input.appBundleId);
          if (windowId === null || windowId === undefined) {
            throw makeError("WINDOW_GONE", 'No window is available for "' + input.appBundleId + '".');
          }
          input = { ...input, windowId };
        }
      }
      const value = await invoke(name, input);
      if (name === "getState" && value && typeof value === "object") {
        const shot = value.screenshot;
        if (shot && shot.present === true && typeof shot.url === "string" && shot.url) {
          lastScreenshot = shot;
        }
      }
      return ACTIONS.has(name) ? withActionHint(value) : value;
    };
  }

  function unknownMethod(name) {
    return async function cuaUnknownMethod() {
      throw makeError(
        "INVALID_ARGUMENT",
        'Unknown cua method "' + name + '". Call cua.help() to list the supported methods.'
      );
    };
  }

  const target = Object.create(null);
  const proxy = new Proxy(target, {
    get(_target, prop) {
      if (typeof prop !== "string") return undefined;
      if (RESERVED.has(prop)) return undefined;
      if (prop === "help") {
        return async function help() {
          return {
            methods: METHOD_LIST.slice(),
            actions: ACTION_LIST.slice(),
            documentation: config.documentation,
          };
        };
      }
      if (prop === "rewriteDocumentation") {
        // 契约要求“重新注入契约全文”。bridge 不实现该 method，这里本地返回。
        return async function rewriteDocumentation() {
          return config.documentation;
        };
      }
      // 契约早期写成 `cua.getAppState()`，模型会照着写；这里接受别名，
      // 别让一次命名不一致把整轮 CU 变成错误（真实代价：模型反复失败、没有画面、卡片不出）。
      if (prop === "getAppState") return makeMethod("getState");
      if (BUILTIN.has(prop)) return makeMethod(prop);
      return unknownMethod(prop);
    },
    has(_target, prop) {
      return typeof prop === "string" && (BUILTIN.has(prop) || prop === "help");
    },
  });

  Object.defineProperty(globalThis, "cua", {
    value: proxy,
    enumerable: true,
    writable: false,
    configurable: false,
  });
}
