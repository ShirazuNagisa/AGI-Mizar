#!/usr/bin/env python3
"""cua-mcp 的端到端冒烟测试：真跑一遍「读状态 → 点元素 → 打字 → 再读状态」。

用法：
    open -a TextEdit /tmp/cua-smoke.txt      # 准备一个可写的文本窗口
    python3 scripts/smoke_mcp.py [--app 文本编辑]

会临时启动 .build/debug/cua-mcp，通过 stdio MCP 协议驱动，结束后清理。
"""
import argparse
import json
import os
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = os.path.join(ROOT, ".build", "debug", "cua-mcp")


class MCP:
    def __init__(self, binary):
        self.proc = subprocess.Popen([binary, "--dev"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                     stderr=subprocess.DEVNULL, text=True, bufsize=1)
        self.next_id = 1
        self.request("initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                                    "clientInfo": {"name": "smoke", "version": "1"}})
        self.notify("notifications/initialized")

    def send(self, payload):
        self.proc.stdin.write(json.dumps(payload) + "\n")
        self.proc.stdin.flush()

    def notify(self, method):
        self.send({"jsonrpc": "2.0", "method": method})

    def request(self, method, params):
        request_id = self.next_id
        self.next_id += 1
        self.send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
        line = self.proc.stdout.readline()
        if not line:
            raise RuntimeError("MCP 进程没有响应")
        message = json.loads(line)
        if "error" in message:
            raise RuntimeError(f"JSON-RPC 错误: {message['error']}")
        return message.get("result", {})

    def call(self, name, arguments):
        result = self.request("tools/call", {"name": name, "arguments": arguments})
        content = result.get("content") or []
        text = "\n".join(item.get("text", "") for item in content if item.get("type") == "text")
        return result.get("isError", False), text

    def close(self):
        try:
            self.proc.stdin.close()
        except Exception:
            pass
        self.proc.terminate()


def find_text_area(tree_text):
    for line in tree_text.splitlines():
        if "AXTextArea" in line and "[" in line:
            start = line.index("[") + 1
            end = line.index("]", start)
            return line[start:end]
    return None


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--app", default="文本编辑", help="被控应用（默认 TextEdit 的中文名）")
    parser.add_argument("--text", default=" kernel-smoke-ok", help="要输入的文本")
    args = parser.parse_args()

    if not os.path.exists(BIN):
        sys.exit(f"找不到 {BIN}，先跑 `swift build`")

    mcp = MCP(BIN)
    failures = []
    try:
        ok, text = mcp.call("list_apps", {"include_installed": False})
        print(f"[1] list_apps isError={ok} 行数={len(text.splitlines())}")
        if ok:
            failures.append("list_apps 返回错误")

        ok, text = mcp.call("get_app_state", {"app": args.app, "include_screenshot": False})
        print(f"[2] get_app_state isError={ok}")
        if ok:
            failures.append("get_app_state 返回错误：" + text.splitlines()[0])
            raise SystemExit(1)
        index = find_text_area(text)
        print(f"    AXTextArea index={index}")
        if index is None:
            failures.append("没找到 AXTextArea")

        ok, text = mcp.call("click", {"app": args.app, "element_index": index})
        print(f"[3] click isError={ok} -> {text.splitlines()[0] if text else ''}")
        if ok:
            failures.append("click 返回错误")

        ok, text = mcp.call("type_text", {"app": args.app, "text": args.text})
        print(f"[4] type_text isError={ok}")
        if ok:
            failures.append("type_text 返回错误")

        ok, text = mcp.call("get_app_state", {"app": args.app, "include_screenshot": False})
        print(f"[5] get_app_state(again) isError={ok}")
        if args.text.strip() not in text:
            failures.append("第二次状态里没有看到刚输入的文本")
        else:
            print("    文本已出现在 AX 树里 ✓")

        ok, text = mcp.call("click", {"app": args.app, "element_index": "9999"})
        print(f"[6] 故意用坏索引 isError={ok}（期望 True） {text.splitlines()[0] if text else ''}")
        if not ok:
            failures.append("坏索引没有返回错误")
    finally:
        mcp.close()

    if failures:
        print("\n失败：")
        for item in failures:
            print(" -", item)
        sys.exit(1)
    print("\nPASS：读状态 → 点元素 → 输入 → 复读 全部通过")


if __name__ == "__main__":
    main()
