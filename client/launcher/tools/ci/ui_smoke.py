"""Launcher window smoke test for CI (UNIX-CI-PLAN.md). Standard library only.

ui_smoke.py <launcher binary> <output folder>

The binary must be built with `--features slint/mcp` and `SLINT_EMIT_DEBUG_INFO=1`; without the debug
info Slint MCP sees only the root element.

Starts a local stub server (the launcher never reaches production), runs the launcher with a fresh
data folder and Slint MCP, drives the login screen and the window controls, then runs
`--ui-proof` once. Writes result.json, screenshots and logs into the output folder. Exits 1 when
a check fails. Element lookups use accessible labels, never coordinates.
"""
from __future__ import annotations

import base64
import http.server
import json
import os
import re
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from pathlib import Path

# Log lines that are expected in this setup, each with the reason.
ALLOWED_ERRORS = [
    # Headless Weston runs without xdg-desktop-portal. winit asks the portal for the colour scheme
    # and logs an ERROR after its 100 ms timeout; desktop sessions normally have the portal.
    re.compile(r"XDG Settings Portal did not return response in time"),
]

# tracing colours its level names, so a raw line reads `\x1b[31mERROR`, where `\bERROR` never
# matches.
ANSI_ESCAPE = re.compile(r"\x1b\[[0-9;]*m")


class Stub(http.server.BaseHTTPRequestHandler):
    """Every POST is a wrong password, every GET is not found, in the master's envelope."""

    requests: list[str] = []

    def _answer(self, status: int, code: int, msg: str) -> None:
        length = int(self.headers.get("Content-Length") or 0)
        if length:
            self.rfile.read(length)
        Stub.requests.append(f"{self.command} {self.path}")
        body = json.dumps({"code": code, "msg": msg, "data": None}, ensure_ascii=False).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self) -> None:  # noqa: N802
        self._answer(404, -404, "找不到请求的内容")

    def do_POST(self) -> None:  # noqa: N802
        self._answer(401, -401, "密码错误")

    def log_message(self, *args) -> None:
        pass


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class Mcp:
    def __init__(self, port: int) -> None:
        self.url = f"http://127.0.0.1:{port}/mcp"
        self.session: str | None = None
        self.next_id = 0

    def _post(self, payload: dict) -> dict:
        data = json.dumps(payload).encode()
        headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
        if self.session:
            headers["Mcp-Session-Id"] = self.session
        request = urllib.request.Request(self.url, data=data, headers=headers)
        with urllib.request.urlopen(request, timeout=30) as response:
            self.session = response.headers.get("Mcp-Session-Id") or self.session
            text = response.read().decode()
        if text.startswith("event:") or text.startswith("data:"):
            text = "\n".join(line[5:] for line in text.splitlines() if line.startswith("data:"))
        return json.loads(text) if text.strip() else {}

    def request(self, method: str, params: dict | None = None) -> dict:
        self.next_id += 1
        reply = self._post({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params or {}})
        if "error" in reply:
            raise RuntimeError(f"{method}: {reply['error']}")
        return reply.get("result", {})

    def connect(self, deadline: float) -> None:
        while True:
            try:
                self.request("initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                                            "clientInfo": {"name": "rdi-ci", "version": "1"}})
                self._post({"jsonrpc": "2.0", "method": "notifications/initialized"})
                return
            except OSError:
                if time.time() > deadline:
                    raise
                time.sleep(1)

    def call(self, tool: str, **arguments) -> dict:
        result = self.request("tools/call", {"name": tool, "arguments": arguments})
        if result.get("isError"):
            raise RuntimeError(f"{tool}: {result.get('content')}")
        return result

    def call_json(self, tool: str, **arguments):
        for part in self.call(tool, **arguments).get("content", []):
            if part.get("type") == "text":
                return json.loads(part["text"])
        return None


class Run:
    def __init__(self, binary: Path, out: Path, name: str, extra_args: list[str], server: str) -> None:
        self.out, self.name = out, name
        self.port = free_port()
        self.data = Path(tempfile.mkdtemp(prefix=f"rdi-ci-{name}-"))
        env = dict(os.environ)
        for secret in ("RDI_PROTO_USR", "RDI_PROTO_PWD"):
            env.pop(secret, None)
        env.update({"RDI_DATA_DIR": str(self.data), "RDI_PROTO_SERVER": server, "SLINT_MCP_PORT": str(self.port)})
        self.log_path = out / f"{name}-launcher.log"
        self.log = self.log_path.open("w", encoding="utf-8")
        self.process = subprocess.Popen([str(binary), "--log", "debug", *extra_args], env=env,
                                        stdout=self.log, stderr=subprocess.STDOUT)
        self.mcp = Mcp(self.port)
        self.mcp.connect(time.time() + 90)
        self.window = self._window(time.time() + 60)
        self.shots = 0

    def _window(self, deadline: float) -> dict:
        while True:
            windows = self.mcp.call_json("list_windows") or {}
            handles = windows.get("windowHandles") or []
            if handles:
                return handles[0]
            if time.time() > deadline:
                raise RuntimeError("no window")
            time.sleep(1)

    def root(self) -> dict:
        return self.mcp.call_json("get_window_properties", windowHandle=self.window)["rootElementHandle"]

    def find(self, label: str, timeout: float = 15) -> dict:
        deadline = time.time() + timeout
        while True:
            found = self.mcp.call_json("query_element_descendants", elementHandle=self.root(), findAll=False,
                                       queryStack=[{"matchDescendants": True}, {"matchElementAccessibleLabel": label}])
            handles = (found or {}).get("elementHandles") or []
            if handles:
                return handles[0]
            if time.time() > deadline:
                raise RuntimeError(f"no element labelled {label!r}")
            time.sleep(0.5)

    def gone(self, label: str, timeout: float = 5) -> None:
        """Waits until nothing visible carries [label]; Slint MCP leaves out invisible elements."""
        deadline = time.time() + timeout
        while True:
            found = self.mcp.call_json("query_element_descendants", elementHandle=self.root(), findAll=False,
                                       queryStack=[{"matchDescendants": True}, {"matchElementAccessibleLabel": label}])
            if not (found or {}).get("elementHandles"):
                return
            if time.time() > deadline:
                raise RuntimeError(f"{label!r} is still shown")
            time.sleep(0.5)

    def properties(self, handle: dict) -> dict:
        return self.mcp.call_json("get_element_properties", elementHandle=handle) or {}

    def window_state(self) -> dict:
        return self.mcp.call_json("get_window_properties", windowHandle=self.window) or {}

    def click(self, label: str) -> None:
        self.mcp.call("click_element", elementHandle=self.find(label))

    def screenshot(self, step: str) -> str:
        self.shots += 1
        result = self.mcp.call("take_screenshot", windowHandle=self.window, imageMimeType="image/png")
        for part in result.get("content", []):
            if part.get("type") == "image":
                path = self.out / f"{self.name}-{self.shots:02d}-{step}.png"
                path.write_bytes(base64.b64decode(part["data"]))
                return path.name
        raise RuntimeError("take_screenshot returned no image")

    def wait_exit(self, timeout: float) -> int | None:
        try:
            return self.process.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            return None

    def stop(self) -> None:
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.kill()
        self.log.close()

    def unexpected_errors(self) -> list[str]:
        text = ANSI_ESCAPE.sub("", self.log_path.read_text(encoding="utf-8", errors="replace"))
        lines = text.splitlines()
        bad = [l for l in lines if re.search(r"\bERROR\b|panicked", l)]
        return [l for l in bad if not any(p.search(l) for p in ALLOWED_ERRORS)]


class Checks:
    def __init__(self) -> None:
        self.items: list[dict] = []

    def run(self, name: str, action) -> None:
        started = time.time()
        try:
            detail = action()
            self.items.append({"check": name, "result": "pass", "detail": detail, "seconds": round(time.time() - started, 1)})
        except Exception as error:  # noqa: BLE001 - every failure is reported, never raised
            self.items.append({"check": name, "result": "fail", "detail": f"{type(error).__name__}: {error}",
                               "seconds": round(time.time() - started, 1)})

    def skip(self, name: str, reason: str) -> None:
        self.items.append({"check": name, "result": "not verified", "detail": reason})

    @property
    def failed(self) -> bool:
        return any(item["result"] == "fail" for item in self.items)


def login_run(binary: Path, out: Path, server: str, checks: Checks) -> None:
    run = None

    def start():
        nonlocal run
        run = Run(binary, out, "login", [], server)
        run.find("登录", timeout=60)
        return run.screenshot("login")

    checks.run("window starts on the login screen", start)
    if run is None:
        checks.skip("rest of the login run", "the window did not start")
        return
    try:
        def wrong_password():
            # By id: a hidden read-only TextInput (`AppWindow::mcp-clip`) comes first by role.
            fields = run.mcp.call_json("query_element_descendants", elementHandle=run.root(), findAll=True,
                                       queryStack=[{"matchDescendants": True}, {"matchElementId": "TextField::edit"}])
            handles = (fields or {}).get("elementHandles") or []
            if len(handles) < 2:
                raise RuntimeError(f"expected account and password fields, found {len(handles)}")
            run.mcp.call("set_element_value", elementHandle=handles[0], value="10001")
            run.mcp.call("set_element_value", elementHandle=handles[1], value="wrong-password")
            run.click("登录")
            message = run.find("密码错误", timeout=20)
            return {"message": run.properties(message).get("accessibleLabel"), "shot": run.screenshot("wrong-password")}

        checks.run("sign-in error from the stub is shown", wrong_password)

        def page(open_label: str, step: str, close_label: str | None):
            # 注册 is a dialog closed with Escape; 忘记密码 is a page with a 返回 button.
            def action():
                run.click(open_label)
                time.sleep(1)
                shot = run.screenshot(step)
                if close_label:
                    run.click(close_label)
                else:
                    run.mcp.call("dispatch_key_event", windowHandle=run.window, text="\u001b")
                time.sleep(1)
                run.find("登录")
                return shot
            return action

        checks.run("注册 opens and closes", page("注册", "register", None))
        checks.run("忘记密码 opens and closes", page("忘记密码", "forgot", "返回"))

        def maximize_restore():
            # The window size is the evidence: on macOS Slint MCP reports isMaximized false even
            # while the window fills the screen.
            def size(state: dict) -> tuple:
                value = state.get("size") or {}
                return value.get("width"), value.get("height")

            before = size(run.window_state())
            run.click("最大化")
            time.sleep(1)
            state = run.window_state()
            maximized = size(state)
            if not state.get("isMaximized") and maximized == before:
                raise RuntimeError(f"最大化 left the window at {before}")
            run.click("最大化")
            time.sleep(1)
            state = run.window_state()
            restored = size(state)
            if state.get("isMaximized") or restored != before:
                raise RuntimeError(f"second 最大化 left the window at {restored}, maximized={state.get('isMaximized')}, "
                                   f"started at {before}")
            return f"{before} -> {maximized} -> {restored}"

        checks.run("title bar maximize and restore", maximize_restore)

        def close():
            run.click("关闭")
            code = run.wait_exit(10)
            if code != 0:
                raise RuntimeError(f"exit code {code}")
            return "exit 0"

        checks.run("close through the title bar exits with 0", close)
    finally:
        run.stop()
        checks.run("no unexpected ERROR or panic in the login run log", lambda: _no_errors(run))


def proof_run(binary: Path, out: Path, server: str, checks: Checks) -> None:
    run = None

    def start():
        nonlocal run
        run = Run(binary, out, "proof", ["--ui-proof"], server)
        time.sleep(3)
        return run.screenshot("proof")

    checks.run("--ui-proof window starts", start)
    if run is None:
        return
    try:
        def scroll():
            lists = run.mcp.call_json("query_element_descendants", elementHandle=run.root(), findAll=False,
                                      queryStack=[{"matchDescendants": True}, {"matchElementTypeNameOrBase": "ListView"}])
            handles = (lists or {}).get("elementHandles") or []
            if not handles:
                raise RuntimeError("no ListView")
            for _ in range(10):
                run.mcp.call("scroll_element", elementHandle=handles[0], deltaY=-300)
                time.sleep(0.2)
            return run.screenshot("proof-scrolled")

        checks.run("--ui-proof list scrolls", scroll)

        def dialog():
            run.click("打开对话框")
            run.find("确定", timeout=5)
            shot = run.screenshot("proof-dialog")
            run.click("确定")
            run.gone("确定")
            return shot

        checks.run("--ui-proof dialog opens and closes", dialog)

        # Last, because Slint MCP cannot bring the window back, and on Windows a click on the
        # minimized window's 关闭 does not reach the button. This run is stopped afterwards anyway.
        def minimize():
            run.click("最小化")
            time.sleep(1)
            if run.window_state().get("isMinimized"):
                return "minimized"
            # Wayland gives a client no way to learn that it was minimized.
            if os.environ.get("RDI_CI_NO_MINIMIZE_STATE") == "1":
                return "minimize clicked, state not reported on this platform"
            raise RuntimeError("isMinimized is false after 最小化")

        checks.run("title bar minimize", minimize)
    finally:
        run.stop()
        checks.run("no unexpected ERROR or panic in the proof run log", lambda: _no_errors(run))


def _no_errors(run: Run) -> str:
    errors = run.unexpected_errors()
    if errors:
        raise RuntimeError("; ".join(errors[:5]))
    return "clean"


def main() -> int:
    sys.stdout.reconfigure(encoding="utf-8")
    binary, out = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    out.mkdir(parents=True, exist_ok=True)
    stub = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub)
    threading.Thread(target=stub.serve_forever, daemon=True).start()
    server = f"http://127.0.0.1:{stub.server_address[1]}"
    checks = Checks()
    login_run(binary, out, server, checks)
    proof_run(binary, out, server, checks)
    stub.shutdown()
    result = {"platform": sys.platform, "checks": checks.items, "stub_requests": Stub.requests}
    (out / "result.json").write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")
    for item in checks.items:
        print(f"{item['result']:>13}  {item['check']}  {item.get('detail', '')}")
    return 1 if checks.failed else 0


if __name__ == "__main__":
    sys.exit(main())
