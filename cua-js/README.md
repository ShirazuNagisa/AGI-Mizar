# cua-js — AGI Mizar C 模式 Node 沙箱运行时

零依赖 Node sidecar：bridge 通过 stdio 把模型写的 JS 交给它在 `node:vm` 里执行，
代码里的 `cua.*` / `nodeRepl.*` 通过换行分隔 JSON 协议回调 bridge。
接口契约：`docs/desktop/cu-parity-2026-12-01/c-mode-contract.md`（§2–§5、§7）；
模型侧操作全文：同目录 `CONTRACT.md`（首次 `cua.getState()` 注入，`rewriteDocumentation()` 重放）。

## 文件

| 文件 | 作用 |
|---|---|
| `runtime.mjs` | 主程序：stdin 分帧、op 分发（`run`/`reset`/`turnEnded`）、按 id 路由 `callResult`/`elicitResult`、预算竞速、输出 `call`/`emit`/`meta`/`elicit`/`result`。 |
| `sandbox.mjs` | 建 `vm` context、注入白名单全局、执行代码、错误归一、`nodeRepl` 与 `console` 的沙箱侧实现、`emitImage` 归一化（含 base64/图片类型嗅探）。 |
| `cua-proxy.mjs` | `cua` 懒加载 Proxy 的沙箱侧源码、方法/动作表、固定动作提示、错误码与 `numericCode` 映射、`rewriteDocumentation()` 本地契约全文（读同目录 `CONTRACT.md`）。 |
| `CONTRACT.md` | 模型侧操作全文：九条硬规则、API、快照生命周期、输出/音频、确认政策、错误码、turn 生命周期。自撰，不抄 OpenAI 文本。 |
| `app-guides.json` | 高频应用的自撰操作要点，按 bundleId 在首次成功 `getState()` 时注入一次。 |
| `package.json` | `{"type":"module"}`，无依赖；`npm test` = `node --test test/*.test.mjs`。 |
| `test/runtime.test.mjs` | 22 个 `node --test` 用例：spawn 真实 `runtime.mjs`，用假 bridge 驱动。 |

## 协议（契约 §5）

bridge → Node：`{id,op:"run",code,budgetMs?,meta?}`、`{id,op:"reset"}`、`{id,op:"turnEnded",payload}`。
`meta` 可选 `{sessionId,turnId,callId,rootCallId}`，暴露为 `nodeRepl.requestMeta`。

Node → bridge：

```jsonc
{ "id":"c1", "type":"call", "method":"click", "args":{…} }
{ "id":"c1", "type":"emit", "kind":"text",  "text":"…" }
{ "id":"c1", "type":"emit", "kind":"image", "dataUrl":"data:image/png;base64,…" }
{ "id":"c1", "type":"emit", "kind":"audio", "dataUrl":"…" }
{ "id":"c1", "type":"meta", "value":{…} }
{ "id":"c1", "type":"elicit", "request":{…} }
{ "id":"c1", "type":"result", "ok":true, "value":"<最后一个表达式，字符串>" }
{ "id":"c1", "type":"result", "ok":false, "error":{"code":"…","numericCode":-10005,"message":"…"} }
```

`reset` / `turnEnded` 也回一条 `result`（`value` 分别为 `"Runtime reset."` / `""`）。

多路复用：

- bridge 的 call 应答只带 run id、没有 callId，因此同一 run 内的 `cua.*` 调用在
  FIFO 队列里**串行化**；同一时刻只有一个在途 call，应答天然对得上。
- `callResult` 的 `value` 是 broker 的 `{content, structuredContent, isError}`，
  本运行时优先取 `structuredContent`，否则取 `content`。
- 出错的 `callResult`（`{ok:false,error:{code,numericCode,message}}`）在沙箱里还原成
  带 `code` / `numericCode` / `hint` 的 JS 异常，模型可 `try/catch`。
- `elicit` 的应答走独立队列，`createElicitation` 返回 `{action, _meta?}`。

## 沙箱隔离

```js
const ctx = vm.createContext(Object.create(null), {
  codeGeneration: { strings: true, wasm: false },
});
// 宿主函数先包成 context-realm 函数，再删掉全局引用：
//   const host = globalThis.__cuaHost;
//   const hostCall = (m, a) => host.call(m, a);   // 闭包里，模型拿不到
//   delete globalThis.__cuaHost;
// 图片来源值只以 JSON 字符串/原始值跨边界，避免宿主对象泄漏原型。
```

- 只注入 `cua`、`nodeRepl`、`console`、`setTimeout`、`clearTimeout`；
  `require` / `import` / `process` / `Buffer` / `fetch` / `fs` 都不存在。
- 跨 realm 的返回对象统一 `JSON.parse(JSON.stringify(...))` 式的字符串中转；
  宿主 `Error` 不会直接抛进沙箱。
- 访问 `process` 等禁用全局抛 `ReferenceError` → `SANDBOX_VIOLATION`。

### async 支持（选型说明）

先 `new vm.Script(code)` 同步执行，completion value 天然就是“最后一个表达式”。
若编译失败，则再尝试编译成 async IIFE（`return (async () => { … })()`）；
对需要 top-level await 的代码，会用一个轻量顶层语句扫描器把最后一条语句转成
`return (…)`，编译不通过就退回“要求模型显式 `return`”的包装。
代价：扫描器不解析正则字面量，极端写法可能取不到最后表达式（不会误报成功，只是值为 `""`）。

## 超时与已知限制

- `budgetMs` 到点：`Promise.race` 立即拒绝本次 run、关闭在途 bridge 调用、丢弃 vm context；
  同步部分另有 `vm.Script.runInContext(..., {timeout})` 的真实中断。
- **`vm` context 无法被异步地“杀线程”**：代码在 `await` 之后进入纯同步死循环
  （`while(true){}`）时，事件循环被占满，宿主定时器不会触发，本进程会一直卡住。
  真正的兜底是契约 §5 的 bridge 行为（SIGTERM，5 s 后 SIGKILL）以及 `vm.Script` 的
  timeout 只覆盖同步顶层执行。这一点无法在 Node 侧彻底解决。
- 同理，超时后旧 async 续体已经拿到 `BUDGET_EXCEEDED`，但若它不 `await` 而继续同步跑，
  无法抢占；只能丢弃 context（后续 run 用新 context）。
- `nodeRepl.emitImage("file://…")` 会读取本地文件并转成 dataURL —— 这是契约 §4 明示的
  能力，也意味着模型有读取用户可读文件的通道；是否接受由上层策略决定。
- `rewriteDocumentation()` 本地返回 `CONTRACT.md` 全文（bridge 未实现该 method）。
  第一次成功的 `getState()` 也会在结果前注入同一全文；`js_reset` 后重新注入。
- `cua.help()` / `cua.rewriteDocumentation()` 都在**本地**返回（方法表 + 契约摘要）：
  WP1 的 bridge 只实现 11 个动作工具，`resolve_action_tool` 对这两个名字没有映射。
- 契约 §3 写的是“第一次属性访问时向 bridge 要方法表”；本实现改为本地固定表，
  以避免一次无法被 bridge 应答的 `help` 调用堵住 FIFO 队列（bridge 的 call 应答没有
  callId，无法与并发的真实调用区分）。
- 结果 `value` 是**字符串**（契约 §5 的 `"<最后一个表达式>"`），不是原始 JSON 值。

## 错误码

与 WP1 `crates/agi-computer-use/src/error.rs` 的 `numeric_code()` 对齐：
`JS_SYNTAX_ERROR` -10003、`SANDBOX_VIOLATION` -10004、`JS_RUNTIME_ERROR` /
`BUDGET_EXCEEDED` -10005、`STATE_REQUIRED` -10011、`STALE_ELEMENT` -10008、
`APPROVAL_DENIED` / `APPROVAL_CANCELLED` / `BUSY` -10016、`SIDECAR_UNAVAILABLE` -10019、
`PROTOCOL_MISMATCH` -10013。未登记码落到 -10005。`cua.help()` 返回的 `actions` 标记动作类方法。

## 运行与测试

```sh
cd "AGI Mizar/cua-js"
node --test test/*.test.mjs        # 22/22
printf '%s\n' '{"id":"c1","op":"run","code":"1+1"}' | node runtime.mjs
# {"id":"c1","type":"result","ok":true,"value":"2"}
```
