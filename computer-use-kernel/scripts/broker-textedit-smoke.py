#!/usr/bin/env python3
"""Signed-bundle native broker TextEdit smoke test.

This proves bridge stdio MCP -> signed broker UDS -> broker-owned cua-mcp.
It does not prove that DSH or another real client loaded the bridge.
Every tool request is sent once; denial, timeout, and broker errors are surfaced
without automatic approval or retry.

TextEdit is started through LaunchServices (`open -n -a ... <doc>`), never by
exec'ing the binary inside the system app bundle: on current macOS the kernel
kills a directly exec'd platform binary (SIGKILL), and LaunchServices is the
only supported way to get an independent instance. The dedicated instance is
identified by a new pid plus the unique temporary document title, so no other
TextEdit window or process is ever touched, and cleanup only terminates the
instance this script started.
"""

import argparse
import contextlib
import io
import json
import os
import plistlib
import re
import select
import signal
import stat
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path

TEXTEDIT_BUNDLE_ID = "com.apple.TextEdit"
AGI_MIZAR_BUNDLE_ID = "me.shirazu.agimizar"
DEFAULT_APP = Path("/Applications/AGI Mizar.app")
DEFAULT_UDS = Path.home() / "Library/Application Support/AGI Mizar/computer-use/run/broker.sock"
PROTOCOL_VERSION = "2024-11-05"
FIXTURE = "BROKER_TEXTEDIT_FIXTURE"
TOOLS = [
    "list_apps", "get_app_state", "click", "perform_secondary_action", "set_value",
    "select_text", "scroll", "drag", "press_key", "type_text", "paste",
]
APPROVAL_TOOLS = set(TOOLS) - {"list_apps"}
AX_TEXT_AREA = re.compile(r"^\s*\[(\d+)\]\s+AXTextArea\b")
AX_FRAME = re.compile(r"@(-?\d+),(-?\d+) (\d+)x(\d+)")
TEXTEDIT_APP = Path("/System/Applications/TextEdit.app")
TEXTEDIT_APP_FALLBACK = Path("/Applications/TextEdit.app")


class SmokeError(Exception):
    pass


def run(cmd, timeout=10):
    return subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          text=True, timeout=timeout, check=False)


def bundle_info(app):
    try:
        with (app / "Contents/Info.plist").open("rb") as handle:
            return plistlib.load(handle), None
    except Exception as error:
        return None, f"cannot read {app}/Contents/Info.plist: {error}"


def parse_code_meta(text):
    teams = re.findall(r"^TeamIdentifier=(.+)$", text, re.MULTILINE)
    team = teams[-1].strip() if teams and teams[-1].strip() != "not set" else None
    flags = re.findall(r"flags=0x([0-9a-fA-F]+)", text)
    return {
        "team": team,
        "developer_id": "Authority=Developer ID Application:" in text,
        "runtime": any(int(value, 16) & 0x10000 for value in flags),
    }


def code_meta(path):
    completed = run(["codesign", "--display", "--verbose=4", str(path)])
    return parse_code_meta(completed.stderr + completed.stdout)


def code_issue(label, path, team=None):
    if not path.exists():
        return f"{label} is missing: {path}"
    if path.is_symlink() or not path.is_file() or not os.access(path, os.X_OK):
        return f"{label} is not a regular executable: {path}"
    verified = run(["codesign", "--verify", "--strict", "--verbose=2", str(path)])
    if verified.returncode:
        first = (verified.stderr + verified.stdout).strip().splitlines()
        return f"{label} signature verification failed: {first[0] if first else verified.returncode}"
    meta = code_meta(path)
    if not meta["developer_id"]:
        return f"{label} is not signed by Developer ID Application"
    if not meta["runtime"]:
        return f"{label} is missing the hardened runtime flag"
    if not meta["team"]:
        return f"{label} has no TeamIdentifier"
    if team and meta["team"] != team:
        return f"{label} TeamIdentifier {meta['team']} != app TeamIdentifier {team}"
    return None


def parse_doctor_issues(payload):
    issues = []
    if payload.get("platform") != "macos":
        issues.append(f"cua-mcp doctor: unexpected platform {payload.get('platform')!r}")
    if payload.get("accessibility") is not True:
        issues.append("cua-mcp doctor: accessibility is not granted")
    if payload.get("screenRecording") is not True:
        issues.append("cua-mcp doctor: screenRecording is not granted")
    return issues


def doctor_issues(cua_mcp):
    completed = run([str(cua_mcp), "--doctor", "--json"], timeout=15)
    if completed.returncode:
        return [f"same-bundle cua-mcp --doctor --json failed: "
                f"{completed.stderr.strip() or completed.stdout.strip() or completed.returncode}"]
    try:
        payload = json.loads(completed.stdout)
    except json.JSONDecodeError as error:
        return [f"same-bundle cua-mcp doctor JSON is invalid: {error}"]
    if not isinstance(payload, dict):
        return ["same-bundle cua-mcp doctor JSON is not an object"]
    return parse_doctor_issues(payload)


def socket_issues(uds):
    parent = uds.parent
    try:
        parent_stat = os.lstat(parent)
    except OSError as error:
        return [f"broker run directory is unavailable: {parent}: {error}"]
    issues = []
    if stat.S_ISLNK(parent_stat.st_mode) or not stat.S_ISDIR(parent_stat.st_mode):
        issues.append(f"broker run path is not a real directory: {parent}")
    elif parent_stat.st_uid != os.geteuid():
        issues.append(f"broker run directory is not owned by uid {os.geteuid()}")
    elif stat.S_IMODE(parent_stat.st_mode) & 0o077:
        issues.append(f"broker run directory is {oct(stat.S_IMODE(parent_stat.st_mode))}, expected 0700")
    try:
        uds_stat = os.lstat(uds)
    except OSError as error:
        issues.append(f"broker socket is unavailable: {uds}: {error}")
        return issues
    if stat.S_ISLNK(uds_stat.st_mode) or not stat.S_ISSOCK(uds_stat.st_mode):
        issues.append(f"broker path is not a real Unix socket: {uds}")
    elif uds_stat.st_uid != os.geteuid():
        issues.append(f"broker socket is not owned by uid {os.geteuid()}")
    elif stat.S_IMODE(uds_stat.st_mode) & 0o077:
        issues.append(f"broker socket is {oct(stat.S_IMODE(uds_stat.st_mode))}, expected 0600")
    return issues


def preflight(app, uds):
    if sys.platform != "darwin":
        return None, ["this smoke test only runs on macOS"]
    try:
        app = app.expanduser().resolve(strict=True)
    except OSError as error:
        return None, [f"AGI Mizar app bundle is missing: {app}: {error}"]
    if not app.is_dir() or app.suffix != ".app":
        return None, [f"expected an .app bundle: {app}"]
    info, error = bundle_info(app)
    issues = [error] if error else []
    if not error and info.get("CFBundleIdentifier") != AGI_MIZAR_BUNDLE_ID:
        issues.append(f"unexpected bundle id {info.get('CFBundleIdentifier')!r}")
    executable = info.get("CFBundleExecutable") if info else None
    main = app / "Contents/MacOS" / executable if executable and "/" not in executable else None
    resources = app / "Contents/Resources"
    cua_mcp, bridge = resources / "cua-mcp", resources / "agi-cua-bridge"
    if main is None:
        issues.append("Info.plist CFBundleExecutable is missing or unsafe")
    else:
        issue = code_issue("app main executable", main)
        if issue:
            issues.append(issue)
    verified = run(["codesign", "--verify", "--deep", "--strict", "--verbose=2", str(app)])
    if verified.returncode:
        issues.append(f"app bundle signature verification failed: "
                      f"{(verified.stderr or verified.stdout).strip()}")
    app_meta = code_meta(app)
    if not app_meta["developer_id"]:
        issues.append("app bundle is not signed by Developer ID Application")
    if not app_meta["runtime"]:
        issues.append("app bundle is missing the hardened runtime flag")
    if not app_meta["team"]:
        issues.append("app bundle has no TeamIdentifier")
    for label, path in (("same-bundle cua-mcp", cua_mcp),
                        ("same-bundle agi-cua-bridge", bridge)):
        issue = code_issue(label, path, app_meta["team"])
        if issue:
            issues.append(issue)
    if cua_mcp.exists() and os.access(cua_mcp, os.X_OK):
        issues.extend(doctor_issues(cua_mcp))
    try:
        uds = uds.expanduser().resolve(strict=False)
    except OSError:
        uds = uds.expanduser()
    issues.extend(socket_issues(uds))
    if issues:
        return None, issues
    return {"app": app, "cua_mcp": cua_mcp, "bridge": bridge, "uds": uds}, []


def validate_tools(tools):
    if not isinstance(tools, list):
        raise SmokeError("tools/list result.tools is not an array")
    names = [tool.get("name") for tool in tools if isinstance(tool, dict)]
    if names != TOOLS:
        raise SmokeError(f"tools/list mismatch: expected {TOOLS!r}, got {names!r}")
    for tool in tools:
        name, schema = tool.get("name"), tool.get("inputSchema")
        if not tool.get("description"):
            raise SmokeError(f"tool {name!r} has no description")
        if not isinstance(schema, dict) or schema.get("type") != "object":
            raise SmokeError(f"tool {name!r} has no object inputSchema")
        if schema.get("additionalProperties") is not False:
            raise SmokeError(f"tool {name!r} allows unknown fields")
    state_props = tools[1]["inputSchema"].get("properties", {})
    if state_props.get("includeScreenshot", {}).get("type") != "boolean":
        raise SmokeError("get_app_state includeScreenshot schema is not boolean")
    type_props = tools[9]["inputSchema"].get("properties", {})
    if type_props.get("text", {}).get("type") != "string":
        raise SmokeError("type_text schema is missing text")


def window_match(payload, pid, title):
    matches = []
    for app in payload.get("apps", []):
        if app.get("bundleId") != TEXTEDIT_BUNDLE_ID or app.get("pid") != pid:
            continue
        for window in app.get("windows", []):
            if window.get("pid") == pid and window.get("title") == title:
                matches.append(window)
    if len(matches) > 1:
        raise SmokeError(f"multiple TextEdit pid={pid} windows match title={title!r}")
    return matches[0] if matches else None


def fixture_index(text):
    matches = [(int(m.group(1)), line) for line in text.splitlines()
               if (m := AX_TEXT_AREA.match(line))]
    if len(matches) != 1 or FIXTURE not in matches[0][1]:
        raise SmokeError(f"expected one fixture AXTextArea; got {len(matches)}")
    return matches[0][0]


def decode_tool_result(name, result):
    text = "\n".join(item.get("text", "") for item in result.get("content", [])
                     if item.get("type") == "text")
    if result.get("isError") is True:
        raise SmokeError(f"{name} returned isError=true: {text or 'no text'}")
    structured = result.get("structuredContent")
    if isinstance(structured, dict) and structured.get("status") == "approvalRequired":
        raise SmokeError(f"{name} returned approvalRequired; no automatic retry is allowed")
    return text, structured if isinstance(structured, dict) else {}


class Bridge:
    def __init__(self, executable, client_id, uds, stderr_path):
        self.next_id = 1
        self.last_text = ""
        self.last_result = {}
        self.stderr = stderr_path.open("w+", encoding="utf-8")
        self.proc = subprocess.Popen(
            [str(executable), "--client-id", client_id, "--session-id", "auto",
             "--uds", str(uds)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.stderr,
            text=True, bufsize=1, start_new_session=True,
        )

    def send(self, value):
        self.proc.stdin.write(json.dumps(value, separators=(",", ":")) + "\n")
        self.proc.stdin.flush()

    def request(self, method, params, timeout):
        request_id = self.next_id
        self.next_id += 1
        self.send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
        ready, _, _ = select.select([self.proc.stdout], [], [], timeout)
        if not ready:
            raise SmokeError(f"bridge timed out after {timeout:.0f}s waiting for {method}")
        line = self.proc.stdout.readline()
        if not line:
            raise SmokeError(f"bridge exited before replying to {method}")
        message = json.loads(line)
        if message.get("id") != request_id:
            raise SmokeError(f"bridge reply id mismatch for {method}")
        if "error" in message:
            data = message["error"].get("data", {})
            code = data.get("code")
            detail = data.get("message") or message["error"].get("message")
            raise SmokeError(f"{method} failed: {code + ': ' if code else ''}{detail}")
        return message.get("result", {})

    def initialize(self, timeout):
        result = self.request("initialize", {
            "protocolVersion": PROTOCOL_VERSION, "capabilities": {},
            "clientInfo": {"name": "broker-textedit-smoke", "version": "1"},
        }, timeout)
        if result.get("protocolVersion") != PROTOCOL_VERSION:
            raise SmokeError("bridge initialize protocolVersion mismatch")
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def tool(self, name, arguments, timeout):
        if name in APPROVAL_TOOLS:
            print(f"APPROVAL: {name} requires normal host approval. Keep AGI Mizar "
                  "as the foreground application for each C-prototype approval; "
                  "this script never approves or retries it.", flush=True)
        result = self.request("tools/call", {"name": name, "arguments": arguments}, timeout)
        self.last_result = result
        self.last_text, structured = decode_tool_result(name, result)
        return structured

    def close(self):
        try:
            self.proc.stdin.close()
        except Exception:
            pass
        try:
            self.proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=3)
        self.stderr.close()

    def stderr_tail(self):
        try:
            self.stderr.flush()
            self.stderr.seek(0)
            return self.stderr.read()[-3000:]
        except Exception:
            return ""


def textedit_bundle():
    for app in (TEXTEDIT_APP, TEXTEDIT_APP_FALLBACK):
        info, error = bundle_info(app)
        if error or info.get("CFBundleIdentifier") != TEXTEDIT_BUNDLE_ID:
            continue
        return app
    raise SmokeError("cannot find Apple TextEdit.app")


def launch_textedit(bundle, doc, timeout=30):
    """Launch one independent TextEdit instance through LaunchServices."""
    completed = run(["open", "-n", "-a", str(bundle), str(doc)], timeout=timeout)
    if completed.returncode:
        detail = (completed.stderr or completed.stdout).strip()
        raise SmokeError(f"open -n -a {bundle} failed ({completed.returncode}): "
                         f"{detail or 'no output'}")
    return completed


def textedit_apps(payload):
    return [app for app in payload.get("apps", [])
            if app.get("bundleId") == TEXTEDIT_BUNDLE_ID
            and isinstance(app.get("pid"), int)]


def textedit_pids(payload):
    return {app["pid"] for app in textedit_apps(payload)}


def fixture_line(text):
    matches = [line for line in text.splitlines() if AX_TEXT_AREA.match(line)]
    if len(matches) != 1 or FIXTURE not in matches[0]:
        raise SmokeError(f"expected one fixture AXTextArea; got {len(matches)}")
    return matches[0]


def parse_frame(line):
    match = AX_FRAME.search(line)
    if not match:
        raise SmokeError("fixture AXTextArea has no frame; coordinates cannot be proved")
    x, y, width, height = (int(value) for value in match.groups())
    if width <= 0 or height <= 0:
        raise SmokeError(f"fixture AXTextArea has an empty frame: {width}x{height}")
    return {"x": x, "y": y, "width": width, "height": height}


def screenshot_point(frame, window_frame, width, height, scale):
    """Map the fixture's screen-point center into screenshot pixel coordinates."""
    if width <= 0 or height <= 0 or scale <= 0:
        raise SmokeError(f"invalid screenshot geometry {width}x{height} scale={scale}")
    px = (frame["x"] + frame["width"] / 2.0 - window_frame["x"]) * scale
    py = (frame["y"] + frame["height"] / 2.0 - window_frame["y"]) * scale
    if not (0 <= px <= width and 0 <= py <= height):
        raise SmokeError(f"fixture center ({px:.1f},{py:.1f}) falls outside the "
                         f"{width}x{height}px screenshot")
    return px, py


def state(bridge, window_id, expected_title, expected_pid, timeout, query,
          include_screenshot):
    payload = bridge.tool("get_app_state", {
        "appBundleId": TEXTEDIT_BUNDLE_ID, "windowId": window_id,
        "includeScreenshot": include_screenshot, "disableDiff": True, "query": query,
    }, timeout)
    app = payload.get("app", {})
    window = payload.get("window", {})
    screenshot = payload.get("screenshot", {})
    if app.get("bundleId") != TEXTEDIT_BUNDLE_ID:
        raise SmokeError("get_app_state returned the wrong bundle")
    if app.get("pid") != expected_pid:
        raise SmokeError(f"get_app_state resolved the wrong TextEdit instance: "
                         f"pid={app.get('pid')} expected={expected_pid}")
    if window.get("id") != window_id:
        raise SmokeError("get_app_state returned the wrong window")
    if window.get("pid") != expected_pid:
        raise SmokeError("get_app_state window pid is not the dedicated instance")
    if window.get("title") != expected_title:
        raise SmokeError(f"get_app_state returned the wrong title: {window.get('title')!r}")
    if not isinstance(payload.get("stateEpoch"), int) or not isinstance(payload.get("snapshotId"), str):
        raise SmokeError("get_app_state omitted stateEpoch/snapshotId")
    if not isinstance(window.get("frame"), dict):
        raise SmokeError("get_app_state omitted the window frame")
    if include_screenshot:
        if screenshot.get("present") is not True:
            raise SmokeError("get_app_state reported no screenshot pixels")
        for field in ("width", "height"):
            if not isinstance(screenshot.get(field), int) or screenshot[field] <= 0:
                raise SmokeError(f"get_app_state screenshot {field} is invalid")
        scale = screenshot.get("scale")
        if not isinstance(scale, (int, float)) or scale <= 0:
            raise SmokeError("get_app_state screenshot scale is invalid")
        images = [item for item in bridge.last_result.get("content", [])
                  if isinstance(item, dict) and item.get("type") == "image"]
        if len(images) != 1:
            raise SmokeError(f"expected exactly one screenshot image content item; got {len(images)}")
        data = images[0].get("data")
        if not isinstance(data, str) or len(data) < 64:
            raise SmokeError("get_app_state image content has no base64 payload")
        if not str(images[0].get("mimeType", "")).startswith("image/"):
            raise SmokeError("get_app_state image content has an invalid mimeType")
    else:
        if screenshot.get("present") is not False:
            raise SmokeError("get_app_state returned a screenshot while it was disabled")
        if screenshot.get("width") is not None or screenshot.get("height") is not None:
            raise SmokeError("get_app_state reported screenshot geometry while it was disabled")
        if any(isinstance(item, dict) and item.get("type") == "image"
               for item in bridge.last_result.get("content", [])):
            raise SmokeError("get_app_state returned image content while it was disabled")
    return payload


def report_state(label, payload):
    app = payload["app"]
    window = payload["window"]
    screenshot = payload["screenshot"]
    frame = window["frame"]
    print(f"{label}: app={app.get('name')}[{app.get('bundleId')}] pid={app.get('pid')} "
          f"window={window.get('id')} title={window.get('title')!r} "
          f"frame={frame.get('x')},{frame.get('y')} "
          f"{frame.get('width')}x{frame.get('height')}pt "
          f"epoch={payload['stateEpoch']} snapshot={payload['snapshotId']} "
          f"elements={payload.get('elements', {}).get('count')}", flush=True)
    if screenshot.get("present"):
        print(f"{label} SCREENSHOT: {screenshot.get('width')}x{screenshot.get('height')}px "
              f"scale={screenshot.get('scale')} (base64 image content omitted)", flush=True)
    else:
        print(f"{label} SCREENSHOT: skipped (includeScreenshot=false)", flush=True)


def summarize(text, limit=140):
    line = " / ".join(part.strip() for part in text.splitlines() if part.strip())
    return line if len(line) <= limit else line[:limit] + "…"


def stop_textedit(pid, title, proven):
    """Terminate only the dedicated instance this script launched."""
    if pid is None:
        return
    if not proven:
        print(f"LEFTOVER: TextEdit pid={pid} was never bound to title {title!r}; "
              "it is not proven to be this script's instance, so it is left running",
              flush=True)
        return
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        print(f"CLEANUP: dedicated TextEdit pid={pid} already exited", flush=True)
        return
    except OSError as error:
        print(f"CLEANUP: cannot probe dedicated TextEdit pid={pid}: {error}", flush=True)
        return
    print(f"CLEANUP: terminating the dedicated TextEdit instance pid={pid} "
          f"title={title!r}; no other TextEdit process is touched", flush=True)
    try:
        os.kill(pid, signal.SIGTERM)
    except OSError:
        return
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        try:
            os.kill(pid, 0)
        except OSError:
            print(f"CLEANUP: dedicated TextEdit pid={pid} exited", flush=True)
            return
        time.sleep(0.1)
    try:
        os.kill(pid, signal.SIGKILL)
        print(f"CLEANUP: dedicated TextEdit pid={pid} did not exit on SIGTERM; SIGKILL sent",
              flush=True)
    except OSError:
        pass


def smoke(args):
    if not args.client_id or not re.fullmatch(r"[A-Za-z0-9._-]{1,128}", args.client_id):
        print("PREFLIGHT FAILED; TextEdit was not launched.", file=sys.stderr)
        print(" - --client-id is required and must be the exact authorized "
              "Computer Use enrollment ID", file=sys.stderr)
        print("The current native UI does not expose it. Retrieve it locally from "
              "the AGI Mizar-managed cordis.patch.yml enrollment entry; do not paste "
              "it into logs, tickets, or shared output.",
              file=sys.stderr)
        return 2
    ready, issues = preflight(args.app_bundle, args.uds)
    if issues:
        print("PREFLIGHT FAILED; TextEdit was not launched.", file=sys.stderr)
        for issue in issues:
            print(f" - {issue}", file=sys.stderr)
        print("Need Developer ID + hardened runtime, both same-bundle sidecars, "
              "two granted TCC permissions, and a running broker socket.", file=sys.stderr)
        return 2
    marker = f"broker-textedit-smoke-{uuid.uuid4().hex}"
    title = f"broker-textedit-smoke-{uuid.uuid4().hex}"
    bridge, owned_pid, owned = None, None, False
    with tempfile.TemporaryDirectory(prefix="broker-textedit-smoke-") as temporary:
        temp = Path(temporary)
        stderr_path = temp / "bridge.stderr.log"
        bridge = Bridge(ready["bridge"], args.client_id, ready["uds"], stderr_path)
        try:
            bridge.initialize(args.timeout)
            validate_tools(bridge.request("tools/list", {}, args.timeout).get("tools"))
            print("PASS: tools/list returned exactly 11 Agent tools", flush=True)
            doc = temp / title
            doc.write_text(f"{FIXTURE}\n\nsmoke\n", encoding="utf-8")
            before_payload = bridge.tool("list_apps", {"includeInstalled": False}, args.timeout)
            before = textedit_pids(before_payload)
            print(f"PRE-EXISTING: TextEdit pids before launch={sorted(before) or 'none'}", flush=True)
            bundle = textedit_bundle()
            launch_textedit(bundle, doc)
            print(f"LAUNCH: open -n -a {bundle} {doc} (LaunchServices, not a direct exec)",
                  flush=True)
            deadline, window, apps = time.monotonic() + args.launch_timeout, None, before_payload
            new_seen = set()
            while time.monotonic() < deadline:
                apps = bridge.tool("list_apps", {"includeInstalled": False}, args.timeout)
                pids = textedit_pids(apps)
                new = pids - before
                new_seen |= new
                for pid in sorted(new):
                    candidate = window_match(apps, pid, title)
                    if candidate is not None:
                        owned_pid, owned, window = pid, True, candidate
                        break
                if window is not None:
                    break
                if new_seen and new_seen.isdisjoint(pids):
                    raise SmokeError(
                        f"dedicated TextEdit process pid={sorted(new_seen)} exited before "
                        f"binding title {title!r}")
                time.sleep(0.25)
            if not window:
                raise SmokeError(
                    f"timed out after {args.launch_timeout:.0f}s waiting for a new TextEdit "
                    f"pid with title {title!r}; pre-existing pids={sorted(before)}, "
                    f"current pids={sorted(textedit_pids(apps))}")
            window_id = window["id"]
            print(f"BOUND: {TEXTEDIT_BUNDLE_ID} pid={owned_pid} window={window_id} "
                  f"title={title!r} (new pid, not present before launch)", flush=True)

            first = state(bridge, window_id, title, owned_pid, args.timeout, FIXTURE, True)
            report_state("STATE#1", first)
            element = fixture_index(bridge.last_text)
            frame = parse_frame(fixture_line(bridge.last_text))
            px, py = screenshot_point(
                frame, first["window"]["frame"], first["screenshot"]["width"],
                first["screenshot"]["height"], first["screenshot"]["scale"])
            print(f"COORDINATE: fixture AXTextArea@{frame['x']},{frame['y']} "
                  f"{frame['width']}x{frame['height']}pt -> center ({px:.1f},{py:.1f})px "
                  f"inside {first['screenshot']['width']}x{first['screenshot']['height']}px",
                  flush=True)
            bridge.tool("click", {
                "appBundleId": TEXTEDIT_BUNDLE_ID, "windowId": window_id,
                "stateEpoch": first["stateEpoch"], "snapshotId": first["snapshotId"],
                "elementIndex": element,
            }, args.timeout)
            print(f"CLICK: elementIndex={element} -> {summarize(bridge.last_text)}", flush=True)
            second = state(bridge, window_id, title, owned_pid, args.timeout, FIXTURE, False)
            report_state("STATE#2", second)
            if second["stateEpoch"] <= first["stateEpoch"]:
                raise SmokeError("stateEpoch did not advance after click")
            typed = f" {marker}"
            bridge.tool("type_text", {
                "appBundleId": TEXTEDIT_BUNDLE_ID, "windowId": window_id,
                "stateEpoch": second["stateEpoch"], "snapshotId": second["snapshotId"],
                "text": typed,
            }, args.timeout)
            print(f"TYPE: {len(typed)} chars -> {summarize(bridge.last_text)}", flush=True)
            third = state(bridge, window_id, title, owned_pid, args.timeout, marker, True)
            report_state("STATE#3", third)
            if marker not in bridge.last_text:
                raise SmokeError("typed marker is absent from final AX state")
            if third["stateEpoch"] <= second["stateEpoch"]:
                raise SmokeError("stateEpoch did not advance after type_text")
            readback = [line for line in bridge.last_text.splitlines()
                        if marker in line and AX_TEXT_AREA.match(line)]
            print(f"READBACK: {readback[0].strip() if readback else summarize(bridge.last_text)}",
                  flush=True)
            print("PASS: state(screenshot) -> click -> state -> type -> state(readback) verified",
                  flush=True)
            print("SCOPE: native signed broker chain only; real DSH client loading needs separate evidence.",
                  flush=True)
            if args.hold_seconds > 0:
                # Keep the broker session alive so the HUD has time to poll the
                # frame before `bridge_disconnected` clears it. Read-only: no
                # tool call happens during the hold.
                print(f"HOLD: keeping the session open for {args.hold_seconds:.0f}s "
                      "so the floating indicator can show this frame", flush=True)
                time.sleep(args.hold_seconds)
            return 0
        except (OSError, ValueError, json.JSONDecodeError,
                subprocess.SubprocessError, SmokeError) as error:
            print(f"FAIL: {error}", file=sys.stderr)
            try:
                tail = bridge.stderr_tail()
            except Exception as read_error:
                tail = ""
                print(f"bridge stderr could not be read: {read_error}", file=sys.stderr)
            if tail.strip():
                print("bridge stderr tail:\n" + tail, file=sys.stderr)
            else:
                print(f"bridge stderr is empty (log: {stderr_path}); the bridge only logs "
                      "failures it observes itself.", file=sys.stderr)
            return 1
        finally:
            stop_textedit(owned_pid, title, owned)
            if bridge:
                bridge.close()


def preflight_only(args):
    try:
        _, issues = preflight(args.app_bundle, args.uds)
    except Exception as error:
        issues = [f"preflight-only check failed unexpectedly: {error}"]
    payload = {
        "mode": "preflight-only",
        "status": "passed" if not issues else "failed",
        "appBundle": os.fspath(args.app_bundle.expanduser()),
        "brokerSocket": os.fspath(args.uds.expanduser()),
        "issues": issues,
        "sideEffects": {
            "bridgeLaunched": False,
            "dshProfileWritten": False,
            "permissionPromptRequested": False,
            "temporaryDocumentCreated": False,
            "textEditLaunched": False,
            "toolCallSent": False,
        },
    }
    print(json.dumps(payload, ensure_ascii=True, sort_keys=True))
    return 0 if not issues else 2


def selftest():
    schemas = []
    for name in TOOLS:
        props = {"includeScreenshot": {"type": "boolean"}} if name == "get_app_state" else \
                {"text": {"type": "string"}} if name == "type_text" else {}
        schemas.append({"name": name, "description": name, "inputSchema": {
            "type": "object", "properties": props, "required": [],
            "additionalProperties": False,
        }})
    validate_tools(schemas)
    try:
        validate_tools(schemas + [{"name": "cua_extra", "description": "x", "inputSchema": {}}])
    except SmokeError:
        pass
    else:
        raise AssertionError("extra tool was accepted")
    apps = {"apps": [{"bundleId": TEXTEDIT_BUNDLE_ID, "pid": 7, "windows": [
        {"id": 11, "pid": 7, "title": "unique"}, {"id": 12, "pid": 7, "title": "other"},
    ]}]}
    assert window_match(apps, 7, "unique")["id"] == 11
    assert window_match(apps, 7, "missing") is None
    apps["apps"][0]["windows"].append({"id": 13, "pid": 7, "title": "unique"})
    try:
        window_match(apps, 7, "unique")
    except SmokeError:
        pass
    else:
        raise AssertionError("multiple exact windows were accepted")
    assert fixture_index('  [4] AXTextArea value="BROKER_TEXTEDIT_FIXTURE"') == 4
    line = '  [4] AXTextArea value="BROKER_TEXTEDIT_FIXTURE" @100,200 300x20'
    assert fixture_index(line) == 4 and fixture_line("x\n" + line + "\ny") == line
    assert parse_frame(line) == {"x": 100, "y": 200, "width": 300, "height": 20}
    for bad in ('  [4] AXTextArea value="BROKER_TEXTEDIT_FIXTURE"',
                '  [4] AXTextArea value="BROKER_TEXTEDIT_FIXTURE" @100,200 0x20'):
        try:
            parse_frame(bad)
        except SmokeError:
            pass
        else:
            raise AssertionError(f"bad AX frame accepted: {bad!r}")
    frame = {"x": 100, "y": 200, "width": 300, "height": 20}
    assert screenshot_point(frame, {"x": 100, "y": 200}, 1600, 1200, 2.0) == (300.0, 20.0)
    for bad_frame, window in (
        (frame, {"x": 5000, "y": 200}),
        (frame, {"x": 100, "y": 5000}),
    ):
        try:
            screenshot_point(bad_frame, window, 1600, 1200, 2.0)
        except SmokeError:
            pass
        else:
            raise AssertionError("out-of-bounds screenshot point was accepted")
    apps = {"apps": [
        {"bundleId": TEXTEDIT_BUNDLE_ID, "pid": 7, "windows": []},
        {"bundleId": "com.example.other", "pid": 8, "windows": []},
    ]}
    assert textedit_pids(apps) == {7}
    assert textedit_pids({"apps": []}) == set()
    with contextlib.redirect_stdout(io.StringIO()):
        stop_textedit(None, "unused", False)
        stop_textedit(999999, "unused", False)
    for bad in ('  [4] AXTextField value="BROKER_TEXTEDIT_FIXTURE"',
                '  [4] AXTextArea value="other"',
                '  [4] AXTextArea value="BROKER_TEXTEDIT_FIXTURE"\n'
                '  [5] AXTextArea value="BROKER_TEXTEDIT_FIXTURE"'):
        try:
            fixture_index(bad)
        except SmokeError:
            pass
        else:
            raise AssertionError(f"bad AX fixture accepted: {bad!r}")
    meta = parse_code_meta(
        "CodeDirectory flags=0x10000(runtime)\n"
        "Authority=Developer ID Application: Example (TEAM123456)\n"
        "TeamIdentifier=TEAM123456\n"
    )
    assert meta == {"team": "TEAM123456", "developer_id": True, "runtime": True}
    assert len(parse_doctor_issues(
        {"platform": "macos", "accessibility": False, "screenRecording": False}
    )) == 2
    preflight_only_args = parse_args(["--preflight-only"])
    assert preflight_only_args.preflight_only is True
    assert preflight_only_args.client_id is None
    routed = []
    original_dispatch_preflight = globals()["preflight_only"]
    original_dispatch_smoke = globals()["smoke"]
    globals()["preflight_only"] = lambda parsed: routed.append(parsed) or 0
    globals()["smoke"] = lambda _parsed: (_ for _ in ()).throw(
        AssertionError("preflight-only was routed to smoke")
    )
    try:
        assert dispatch(preflight_only_args) == 0
    finally:
        globals()["preflight_only"] = original_dispatch_preflight
        globals()["smoke"] = original_dispatch_smoke
    assert routed == [preflight_only_args]

    original_preflight = globals()["preflight"]
    formal_preflight_calls = []
    globals()["preflight"] = lambda *_args, **_kwargs: formal_preflight_calls.append(True)
    try:
        with contextlib.redirect_stderr(io.StringIO()):
            assert smoke(parse_args([])) == 2
    finally:
        globals()["preflight"] = original_preflight
    assert formal_preflight_calls == []
    text, structured = decode_tool_result("get_app_state", {
        "content": [{"type": "text", "text": "state"}],
        "structuredContent": {"stateEpoch": 1, "snapshotId": "snapshot-1"},
        "isError": False,
    })
    assert text == "state" and structured["snapshotId"] == "snapshot-1"
    try:
        decode_tool_result("click", {
            "content": [{"type": "text", "text": "denied"}],
            "structuredContent": {"code": "APPROVAL_DENIED"},
            "isError": True,
        })
    except SmokeError:
        pass
    else:
        raise AssertionError("tool error result was swallowed")
    rust = Path(__file__).resolve().parents[2] / "crates/agi-computer-use/src/contract.rs"
    source = rust.read_text(encoding="utf-8")
    match = re.search(r"AGENT_TOOL_NAMES:[^\n]*=\s*&?\[(.*?)\];", source, re.DOTALL)
    assert match and re.findall(r'"([^"]+)"', match.group(1)) == TOOLS
    assert len(TOOLS) == 11
    print("SELFTEST PASS: Rust registry/result shapes, exact window, AX fixture, "
          "signature/doctor helpers, preflight-only routing, and fail-closed no-ID path")
    return 0


def build_parser():
    parser = argparse.ArgumentParser(
        description=__doc__,
        epilog=(
            "Use --preflight-only to inspect the signed bundle, TCC preflight, and "
            "broker socket without an enrollment ID; it never launches TextEdit or "
            "the bridge. "
            "Real runs require --client-id with the exact enrollment ID. The current "
            "native UI does not expose it; retrieve it locally from the AGI "
            "Mizar-managed cordis.patch.yml enrollment entry. Do not paste it into "
            "logs, tickets, chat, or shared output. This script never prints the ID. "
            "For every C-prototype approval, keep AGI Mizar as the foreground "
            "application."
        ),
    )
    parser.add_argument("--app-bundle", type=Path, default=DEFAULT_APP)
    parser.add_argument("--uds", type=Path, default=DEFAULT_UDS)
    parser.add_argument(
        "--client-id", metavar="ID",
        help="Exact authorized enrollment ID from the AGI Mizar-managed "
             "cordis.patch.yml entry; required for a real run",
    )
    parser.add_argument("--timeout", type=float, default=85.0)
    parser.add_argument("--launch-timeout", type=float, default=15.0)
    parser.add_argument(
        "--hold-seconds",
        type=float,
        default=0.0,
        help="after PASS, keep the broker session open this long (for HUD capture)",
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--preflight-only", action="store_true",
        help="Check bundle/signatures/TCC/socket and emit JSON; no TextEdit, bridge, "
             "tool calls, permission prompts, or DSH profile writes",
    )
    mode.add_argument("--selftest", action="store_true")
    return parser


def parse_args(argv=None):
    return build_parser().parse_args(argv)


def dispatch(args):
    if args.selftest:
        return selftest()
    if args.preflight_only:
        return preflight_only(args)
    return smoke(args)


def main(argv=None):
    return dispatch(parse_args(argv))


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        print("INTERRUPTED: cleanup completed", file=sys.stderr)
        sys.exit(130)
