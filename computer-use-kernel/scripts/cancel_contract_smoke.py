#!/usr/bin/env python3
"""No-GUI SIGUSR1/cua_stop cancellation contract smoke."""

import json
import os
import signal
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = os.environ.get("CUA_MCP_BIN", os.path.join(ROOT, ".build", "debug", "cua-mcp"))
CONTRACT = os.path.normpath(os.path.join(ROOT, "..", "crates", "agi-computer-use", "cua-contract.json"))
PROTOCOL_VERSION = "2025-03-26"


def load_handshake_contract():
    with open(CONTRACT, "r", encoding="utf-8") as handle:
        contract = json.load(handle)
    fingerprint = contract.get("protocolFingerprint")
    capabilities = contract.get("schema", {}).get("capabilities", {}).get("sidecarRequired")
    if not isinstance(fingerprint, str) or not fingerprint:
        raise RuntimeError(f"{CONTRACT} is missing protocolFingerprint")
    if not isinstance(capabilities, list) or not all(isinstance(item, str) for item in capabilities):
        raise RuntimeError(f"{CONTRACT} is missing schema.capabilities.sidecarRequired")
    return fingerprint, capabilities


class MCP:
    def __init__(self, binary, fingerprint, capabilities):
        self.proc = subprocess.Popen(
            [binary, "--broker"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
        )
        self.next_id = 1
        expected_meta = {
            "protocolFingerprint": fingerprint,
            "capabilities": capabilities,
        }
        try:
            result = self.request("initialize", {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "cancel-smoke", "version": "1"},
                "_meta": expected_meta,
            })
            if result.get("protocolVersion") != PROTOCOL_VERSION:
                raise RuntimeError(
                    f"initialize protocolVersion mismatch: {result.get('protocolVersion')!r}"
                )
            if result.get("_meta") != expected_meta:
                raise RuntimeError(
                    f"initialize _meta mismatch: expected {expected_meta!r}, got {result.get('_meta')!r}"
                )
        except Exception:
            self.close()
            raise
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def send(self, payload):
        self.proc.stdin.write(json.dumps(payload) + "\n")
        self.proc.stdin.flush()

    def request(self, method, params):
        request_id = self.next_id
        self.next_id += 1
        self.send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
        line = self.proc.stdout.readline()
        if not line:
            stderr = self.proc.stderr.read()
            raise RuntimeError(f"MCP exited before response: {stderr}")
        message = json.loads(line)
        if "error" in message:
            raise RuntimeError(f"JSON-RPC error: {message['error']}")
        return message.get("result", {})

    def call(self, name, arguments):
        result = self.request("tools/call", {"name": name, "arguments": arguments})
        text = "\n".join(
            item.get("text", "")
            for item in result.get("content", [])
            if item.get("type") == "text"
        )
        return result.get("isError", False), text

    def close(self):
        try:
            self.proc.stdin.close()
        except Exception:
            pass
        try:
            self.proc.wait(timeout=2)
        except subprocess.TimeoutExpired:
            self.proc.terminate()
            self.proc.wait(timeout=2)


def main():
    if not os.path.exists(BIN):
        sys.exit(f"missing {BIN}; run swift build first")
    fingerprint, capabilities = load_handshake_contract()
    mcp = MCP(BIN, fingerprint, capabilities)
    try:
        os.kill(mcp.proc.pid, signal.SIGUSR1)
        time.sleep(0.15)

        is_error, text = mcp.call("type_text", {"app": "not.bundle", "text": "x"})
        if not is_error or "ERROR CANCELLED" not in text:
            raise RuntimeError(f"cancellation was not observed before action: {text}")

        is_error, text = mcp.call("cua_stop", {})
        if is_error:
            raise RuntimeError(f"cua_stop cleanup failed: {text}")

        is_error, text = mcp.call("type_text", {"app": "not.bundle", "text": "x"})
        if "ERROR CANCELLED" in text:
            raise RuntimeError("cua_stop did not clear cancellation state")
        if not is_error:
            raise RuntimeError("post-stop no-app call unexpectedly succeeded")
    finally:
        mcp.close()
    print("PASS: SIGUSR1 cancels actions; cua_stop drains, releases, and resets without replay")


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        print(f"FAIL: {error}", file=sys.stderr)
        sys.exit(1)
