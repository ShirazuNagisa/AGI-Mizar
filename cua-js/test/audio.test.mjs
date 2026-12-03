// cua-proxy 的音频方法表与沙箱分发：camelCase 由 bridge 机械转换成
// start_audio_recording / stop_audio_recording（见 agi-cua-bridge.rs
// resolve_action_tool 与其单元测试）。这里验证模型能看到的两个方法和它们
// 发出的 method 名。

import { test } from "node:test";
import assert from "node:assert/strict";
import vm from "node:vm";

import { CUA_METHODS, ACTION_METHODS, cuaBootstrap } from "../cua-proxy.mjs";

function bootstrap() {
  const calls = [];
  const context = vm.createContext({ console, setTimeout, clearTimeout });
  context.__cuaConfig = JSON.stringify({
    methods: CUA_METHODS,
    actions: ACTION_METHODS,
    errorCodes: {},
    documentation: "doc",
    actionHint: "Action completed. Call get_app_state to fetch the updated UI state.",
  });
  context.__cuaHost = {
    call(method, argsJson) {
      calls.push([method, JSON.parse(argsJson)]);
      return Promise.resolve(JSON.stringify({ ok: true, value: { method } }));
    },
  };
  vm.runInContext(`(${cuaBootstrap.toString()})()`, context);
  return { context, calls };
}

test("audio methods are exposed in camelCase on the cua proxy", () => {
  assert.ok(CUA_METHODS.includes("startAudioRecording"));
  assert.ok(CUA_METHODS.includes("stopAudioRecording"));
  // 音频不追加 "call get_app_state" 的动作提示：它不改变界面状态。
  assert.ok(!ACTION_METHODS.includes("startAudioRecording"));
  assert.ok(!ACTION_METHODS.includes("stopAudioRecording"));
});

test("startAudioRecording forwards maxDurationMs under its camelCase method name", async () => {
  const { context, calls } = bootstrap();
  const result = await vm.runInContext(
    "cua.startAudioRecording({ maxDurationMs: 5000 })",
    context
  );
  assert.equal(result.method, "startAudioRecording");
  assert.deepEqual(calls, [["startAudioRecording", { maxDurationMs: 5000 }]]);
});

test("stopAudioRecording forwards an empty argument object", async () => {
  const { context, calls } = bootstrap();
  await vm.runInContext("cua.stopAudioRecording()", context);
  assert.deepEqual(calls, [["stopAudioRecording", {}]]);
});

test("help() lists both audio methods", async () => {
  const { context } = bootstrap();
  const help = await vm.runInContext("cua.help()", context);
  assert.ok(help.methods.includes("startAudioRecording"));
  assert.ok(help.methods.includes("stopAudioRecording"));
});
