#!/usr/bin/env python3
"""Deterministic baseline/golden harness for the zen-cli migration.

The legacy stack has three processes: the stdio MCP server, the local HTTP
broker and the privileged browser bridge (``zen-bridge.uc.js``).  The browser
bridge cannot run here (no Zen browser, and we must never touch a real profile),
so this harness substitutes a *mock bridge* -- a local fixture process that
speaks the exact same broker protocol (``GET /poll`` + ``POST /result``) and
returns deterministic canned results derived from a seed.

What is real: the legacy broker (``broker.py``) and the MCP server under test.
What is mocked: only the browser side, which is the external service boundary.

Modes
-----
``capture``  run one full MCP session and write the golden stdout transcript.
``bench``    run N sessions and report median wall time and peak RSS.

Both the Python server and the Rust binary are driven identically, so the
same harness provides the A/B parity comparison.
"""

from __future__ import annotations

import argparse
import json
import os
import socket
import statistics
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request

SOURCE = "/home/youn/git/zen-mcp"
BROKER = os.path.join(SOURCE, "broker.py")
MCP_SERVER = os.path.join(SOURCE, "mcp_server.py")
TOKEN = "zen-cli-fixture-token"

WORKSPACES = [
    {"uuid": "ws-work", "name": "Work", "icon": "briefcase", "containerTabId": 1},
    {"uuid": "ws-personal", "name": "Personal", "icon": "home", "containerTabId": 2},
]


def tabs_for_seed(seed: int) -> list[dict]:
    """Deterministic tab fixtures; different seeds exercise different data shapes."""
    base = [
        {"id": "t1", "url": "https://example.com/docs", "title": "Docs", "workspaceId": "ws-work",
         "workspaceName": "Work", "containerId": 1, "pinned": False, "essential": False,
         "hidden": False, "visible": True, "selected": True, "discarded": False},
        {"id": "t2", "url": "https://example.com/docs?utm_source=x", "title": "Docs again",
         "workspaceId": "ws-work", "workspaceName": "Work", "containerId": 1, "pinned": False,
         "essential": False, "hidden": True, "visible": False, "selected": False, "discarded": False},
        {"id": "t3", "url": "https://news.example.org/a", "title": "News", "workspaceId": "ws-personal",
         "workspaceName": "Personal", "containerId": 2, "pinned": True, "essential": False,
         "hidden": False, "visible": True, "selected": False, "discarded": False},
        {"id": "t4", "url": "https://mail.example.net", "title": "Mail", "workspaceId": "ws-personal",
         "workspaceName": "Personal", "containerId": 2, "pinned": False, "essential": False,
         "hidden": False, "visible": True, "selected": False, "discarded": True},
    ]
    if seed == 1:
        return base[:2]
    if seed == 2:
        return base + [
            {"id": "t5", "url": "https://example.com/docs", "title": "Docs third",
             "workspaceId": "ws-work", "workspaceName": "Work", "containerId": 1, "pinned": False,
             "essential": False, "hidden": False, "visible": True, "selected": False, "discarded": False},
            {"id": "t6", "url": "https://news.example.org/a", "title": "News dup",
             "workspaceId": "ws-personal", "workspaceName": "Personal", "containerId": 2,
             "pinned": False, "essential": False, "hidden": False, "visible": True,
             "selected": False, "discarded": False},
        ]
    if seed == 3:
        return base + [
            {"id": "t7", "url": "https://xn--caf-dma.example/ĉ", "title": "Café ☕",
             "workspaceId": "ws-work", "workspaceName": "Work", "containerId": 1, "pinned": False,
             "essential": True, "hidden": False, "visible": True, "selected": False, "discarded": False},
        ]
    return base


def resolve_workspace(needle: str | None):
    if not needle:
        return WORKSPACES[0]
    for ws in WORKSPACES:
        if ws["uuid"] == needle or ws["name"] == needle:
            return ws
    lowered = str(needle).lower()
    for ws in WORKSPACES:
        if ws["name"].lower() == lowered:
            return ws
    return None


class MockBridge(threading.Thread):
    """Fixture stand-in for zen-bridge.uc.js speaking the broker protocol."""

    def __init__(self, broker_url: str, seed: int):
        super().__init__(daemon=True)
        self.broker_url = broker_url
        self.seed = seed
        self.tabs = [dict(tab) for tab in tabs_for_seed(seed)]
        self.stop_event = threading.Event()
        self._next_tab = 100
        self.handled: list[str] = []

    # -- protocol ---------------------------------------------------------
    def run(self) -> None:
        while not self.stop_event.is_set():
            try:
                commands = self._request("GET", "/poll?client=fixture-bridge")
            except Exception:
                time.sleep(0.02)
                continue
            for command in commands.get("commands", []):
                payload = self._execute(command["command"], command.get("params") or {})
                payload["id"] = command["id"]
                try:
                    self._request("POST", "/result", payload)
                except Exception:
                    pass
            time.sleep(0.01)

    def _request(self, method: str, path: str, payload=None):
        body = json.dumps(payload).encode() if payload is not None else None
        request = urllib.request.Request(
            self.broker_url + path, data=body, method=method,
            headers={"X-Zen-Mcp-Token": TOKEN, "Content-Type": "application/json"},
        )
        with urllib.request.urlopen(request, timeout=10) as response:
            return json.loads(response.read().decode() or "{}")

    # -- command fixtures ---------------------------------------------------
    def _execute(self, command: str, params: dict) -> dict:
        self.handled.append(command)
        try:
            return {"ok": True, "result": self._dispatch(command, params)}
        except Exception as exc:  # mirrors the JS bridge: error string posted back
            return {"ok": False, "error": f"Error: {exc}"}

    def _dispatch(self, command: str, params: dict):
        if command == "introspect":
            return {
                "browser": {"userAgent": "Mozilla/5.0 (fixture) Zen/1.0", "gBrowser": True,
                            "gZenWorkspaces": True, "activeWorkspace": "ws-work",
                            "loaderInfo": None},
                "workspaces": [{"id": w["uuid"], "name": w["name"], "icon": w["icon"],
                                "containerId": w["containerTabId"]} for w in WORKSPACES],
                "workspaceManagerMethods": ["changeWorkspaceWithID", "getWorkspaces"],
                "zenGlobals": ["gBrowser", "gZenWorkspaces"],
                "tabCount": len(self.tabs),
                "tabSampleAttributes": ["label", "usercontextid", "zen-workspace-id"],
                "bridgeClient": "zen-bridge-fixture",
            }
        if command == "get_active_workspace":
            workspace = resolve_workspace("ws-work")
            return {"id": workspace["uuid"], "name": workspace["name"]}
        if command == "list_workspaces":
            return [{"id": w["uuid"], "name": w["name"], "icon": w["icon"],
                     "containerId": w["containerTabId"], "active": w["uuid"] == "ws-work",
                     "tabCount": sum(1 for t in self.tabs if t["workspaceId"] == w["uuid"])}
                    for w in WORKSPACES]
        if command == "list_tabs":
            tabs = self.tabs
            if params.get("workspace"):
                workspace = resolve_workspace(params["workspace"])
                if not workspace:
                    raise RuntimeError(f"workspace not found: {params['workspace']}")
                tabs = [t for t in tabs if t["workspaceId"] == workspace["uuid"]]
            if params.get("includeEssentials") is not True:
                tabs = [t for t in tabs if not t["essential"]]
            if params.get("includeHidden") is False:
                tabs = [t for t in tabs if t["visible"]]
            return [dict(t) for t in tabs]
        if command == "get_workspace_tabs":
            if not params.get("workspace"):
                raise RuntimeError("workspace is required")
            workspace = resolve_workspace(params["workspace"])
            if not workspace:
                raise RuntimeError(f"workspace not found: {params['workspace']}")
            return [dict(t) for t in self.tabs
                    if t["workspaceId"] == workspace["uuid"] and not t["essential"]]
        if command == "close_duplicate_tabs":
            groups: dict[str, list[dict]] = {}
            for tab in self.tabs:
                if tab["essential"] or not tab["url"] or tab["url"].startswith("about:"):
                    continue
                if params.get("workspace"):
                    workspace = resolve_workspace(params["workspace"])
                    if not workspace:
                        raise RuntimeError(f"workspace not found: {params['workspace']}")
                    if tab["workspaceId"] != workspace["uuid"]:
                        continue
                key = ("" if params.get("container_sensitive") is False
                       else f"{tab['containerId']}|") + normalize(tab["url"], params)
                groups.setdefault(key, []).append(tab)
            duplicates = [
                {"key": key, "urls": [t["url"] for t in entries],
                 "keep": entries[0]["id"], "close": [t["id"] for t in entries[1:]]}
                for key, entries in groups.items() if len(entries) > 1
            ]
            return {"dryRun": params.get("dry_run") is not False,
                    "duplicateGroups": len(duplicates), "duplicates": duplicates,
                    "closed": [], "skipped": []}
        if command == "move_tabs":
            if not isinstance(params.get("tab_ids"), list) or not params["tab_ids"]:
                raise RuntimeError("tab_ids must be a non-empty array")
            workspace = resolve_workspace(params.get("workspace"))
            if not workspace:
                raise RuntimeError(f"workspace not found: {params.get('workspace')}")
            known = {t["id"] for t in self.tabs}
            moved = [i for i in params["tab_ids"] if i in known]
            missing = [i for i in params["tab_ids"] if i not in known]
            for tab in self.tabs:
                if tab["id"] in moved:
                    tab["workspaceId"] = workspace["uuid"]
                    tab["workspaceName"] = workspace["name"]
            return {"workspaceId": workspace["uuid"], "workspaceName": workspace["name"],
                    "moved": moved, "missing": missing}
        if command == "activate_workspace":
            workspace = resolve_workspace(params.get("workspace"))
            if not workspace:
                raise RuntimeError(f"workspace not found: {params.get('workspace')}")
            return {"activated": workspace["uuid"], "name": workspace["name"]}
        if command == "open_tab":
            if not params.get("url"):
                raise RuntimeError("url is required")
            workspace = resolve_workspace(params.get("workspace")) if params.get("workspace") else None
            if params.get("workspace") and not workspace:
                raise RuntimeError(f"workspace not found: {params['workspace']}")
            self._next_tab += 1
            tab = {"id": f"t{self._next_tab}", "url": str(params["url"]), "title": "",
                   "workspaceId": workspace["uuid"] if workspace else "",
                   "workspaceName": workspace["name"] if workspace else "",
                   "containerId": int(params.get("container_id") or 0), "pinned": False,
                   "essential": False, "hidden": False, "visible": True,
                   "selected": params.get("in_background") is not True, "discarded": False}
            self.tabs.append(tab)
            return dict(tab)
        if command == "close_tab":
            if not params.get("tab_id"):
                raise RuntimeError("tab_id is required")
            for index, tab in enumerate(self.tabs):
                if tab["id"] == params["tab_id"]:
                    self.tabs.pop(index)
                    return {"closed": True, "id": params["tab_id"]}
            return {"closed": False, "error": "tab not found"}
        raise RuntimeError(f"unknown command: {command}")


def normalize(url: str, opts: dict) -> str:
    from urllib.parse import urlsplit, urlunsplit, parse_qsl, urlencode
    parts = urlsplit(url)
    query = parse_qsl(parts.query, keep_blank_values=True)
    if opts.get("strip_tracking", True):
        tracking = ("utm_", "fbclid", "gclid", "gbraid", "wbraid", "mc_cid", "mc_eid", "igshid", "ref", "source", "spm")
        query = [(k, v) for k, v in query if not k.lower().startswith(tracking)]
    if opts.get("ignore_query") is True:
        query = []
    fragment = "" if opts.get("ignore_fragment", True) else parts.fragment
    return urlunsplit((parts.scheme.lower(), parts.netloc.lower(), parts.path, urlencode(query), fragment))


SESSION = [
    {"jsonrpc": "2.0", "id": 1, "method": "initialize",
     "params": {"protocolVersion": "2024-11-05", "capabilities": {},
                "clientInfo": {"name": "baseline", "version": "1.0"}}},
    {"jsonrpc": "2.0", "method": "notifications/initialized"},
    {"jsonrpc": "2.0", "id": 2, "method": "ping"},
    {"jsonrpc": "2.0", "id": 3, "method": "tools/list"},
    {"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "introspect", "arguments": {}}},
    {"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "get_active_workspace", "arguments": {}}},
    {"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "list_workspaces", "arguments": {}}},
    {"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "list_tabs", "arguments": {}}},
    {"jsonrpc": "2.0", "id": 8, "method": "tools/call",
     "params": {"name": "list_tabs", "arguments": {"workspace": "Personal", "includeHidden": False}}},
    {"jsonrpc": "2.0", "id": 9, "method": "tools/call",
     "params": {"name": "list_tabs", "arguments": {"includeEssentials": True}}},
    {"jsonrpc": "2.0", "id": 10, "method": "tools/call",
     "params": {"name": "get_workspace_tabs", "arguments": {"workspace": "ws-work"}}},
    {"jsonrpc": "2.0", "id": 11, "method": "tools/call",
     "params": {"name": "close_duplicate_tabs", "arguments": {}}},
    {"jsonrpc": "2.0", "id": 12, "method": "tools/call",
     "params": {"name": "close_duplicate_tabs", "arguments": {"workspace": "Work", "ignore_query": True}}},
    {"jsonrpc": "2.0", "id": 13, "method": "tools/call",
     "params": {"name": "move_tabs", "arguments": {"tab_ids": ["t1", "t3", "missing-tab"], "workspace": "Personal"}}},
    {"jsonrpc": "2.0", "id": 14, "method": "tools/call",
     "params": {"name": "activate_workspace", "arguments": {"workspace": "Work"}}},
    {"jsonrpc": "2.0", "id": 15, "method": "tools/call",
     "params": {"name": "open_tab", "arguments": {"url": "https://opened.example/page", "workspace": "Work", "container_id": 3}}},
    {"jsonrpc": "2.0", "id": 16, "method": "tools/call",
     "params": {"name": "open_tab", "arguments": {"url": "https://opened.example/bg", "in_background": True}}},
    {"jsonrpc": "2.0", "id": 17, "method": "tools/call",
     "params": {"name": "close_tab", "arguments": {"tab_id": "t2"}}},
    {"jsonrpc": "2.0", "id": 18, "method": "tools/call",
     "params": {"name": "close_tab", "arguments": {"tab_id": "nope"}}},
    {"jsonrpc": "2.0", "id": 19, "method": "tools/call",
     "params": {"name": "activate_workspace", "arguments": {"workspace": "missing"}}},
    {"jsonrpc": "2.0", "id": 20, "method": "tools/call",
     "params": {"name": "get_workspace_tabs", "arguments": {}}},
    {"jsonrpc": "2.0", "id": 21, "method": "tools/call",
     "params": {"name": "no_such_tool", "arguments": {}}},
    {"jsonrpc": "2.0", "id": 22, "method": "tools/call",
     "params": {"name": "list_tabs", "arguments": [1, 2]}},
    {"jsonrpc": "2.0", "id": 23, "method": "tools/call", "params": {"arguments": {}}},
    {"jsonrpc": "2.0", "id": 24, "method": "bogus/method"},
    {"jsonrpc": "2.0", "id": 25},
    {"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {}},
    {"jsonrpc": "2.0", "id": 26, "method": "ping"},
]
RAW_LINES = ["not json at all"]


def session_lines() -> list[str]:
    lines = [json.dumps(request) for request in SESSION]
    lines.insert(24, RAW_LINES[0])  # parse-error probe in the middle of the session
    return lines


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def wait_for_health(url: str, deadline: float = 10.0) -> None:
    end = time.time() + deadline
    while time.time() < end:
        try:
            with urllib.request.urlopen(url + "/health", timeout=1) as response:
                if response.status == 200:
                    return
        except Exception:
            time.sleep(0.02)
    raise RuntimeError(f"broker did not become healthy at {url}")


class RssSampler(threading.Thread):
    def __init__(self, pid: int):
        super().__init__(daemon=True)
        self.pid = pid
        self.peak_kb = 0
        self.stop_event = threading.Event()

    def run(self) -> None:
        path = f"/proc/{self.pid}/status"
        while not self.stop_event.is_set():
            try:
                with open(path) as handle:
                    for line in handle:
                        if line.startswith("VmHWM:"):
                            self.peak_kb = max(self.peak_kb, int(line.split()[1]))
                            break
            except OSError:
                return
            time.sleep(0.01)


def expected_responses() -> int:
    """Number of JSON-RPC responses the legacy server emits for SESSION."""
    with_id = sum(1 for request in SESSION if "id" in request)
    return with_id + len(RAW_LINES)


def session_messages() -> list[str]:
    messages = [json.dumps(request) for request in SESSION]
    messages.insert(24, RAW_LINES[0])  # parse-error probe in the middle of the session
    return messages


def expects_response(message: str) -> bool:
    """Requests (and malformed lines) get a reply; notifications do not."""
    try:
        parsed = json.loads(message)
    except Exception:
        return True
    return isinstance(parsed, dict) and "id" in parsed


class RssSampler(threading.Thread):
    def __init__(self, pid: int):
        super().__init__(daemon=True)
        self.pid = pid
        self.peak_kb = 0
        self.stop_event = threading.Event()

    def run(self) -> None:
        path = f"/proc/{self.pid}/status"
        while not self.stop_event.is_set():
            try:
                with open(path) as handle:
                    for line in handle:
                        if line.startswith("VmHWM:"):
                            self.peak_kb = max(self.peak_kb, int(line.split()[1]))
                            break
            except OSError:
                return
            time.sleep(0.01)


def run_session(server_cmd: list[str], seed: int, serial: bool = False) -> dict:
    import queue

    port = free_port()
    broker_url = f"http://127.0.0.1:{port}"
    env = dict(os.environ, ZEN_CLI_PORT=str(port), ZEN_CLI_TOKEN=TOKEN,
               ZEN_CLI_HOST="127.0.0.1", ZEN_CLI_BROKER=broker_url,
               PYTHONUNBUFFERED="1")
    broker = subprocess.Popen([sys.executable, BROKER], env=env,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    bridge = None
    server = None
    try:
        wait_for_health(broker_url)
        bridge = MockBridge(broker_url, seed)
        bridge.start()
        started = time.perf_counter()
        server = subprocess.Popen(server_cmd, env=env, stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        sampler = RssSampler(server.pid)
        sampler.start()

        received: list[str] = []
        inbox: queue.Queue = queue.Queue()
        last_response_at = [None]

        def reader() -> None:
            for line in server.stdout:
                inbox.put(line.rstrip("\n"))
            inbox.put(None)

        threading.Thread(target=reader, daemon=True).start()
        messages = session_messages()

        if serial:
            # One request in flight at a time: the server (and the stateful
            # bridge) observes exactly the legacy order. Wait for the matching
            # response by id; id-less replies (invalid requests, parse errors)
            # satisfy a short fallback deadline.
            observed: dict[str, str] = {}

            def response_key(line: str) -> str:
                try:
                    parsed = json.loads(line)
                except Exception:
                    return "raw"
                return f"id:{parsed.get('id')}" if "id" in parsed else "noid"

            for message in messages:
                server.stdin.write(message + "\n")
                server.stdin.flush()
                if not expects_response(message):
                    continue
                try:
                    target = f"id:{json.loads(message).get('id')}"
                except Exception:
                    target = None
                deadline = time.time() + 1.0
                while time.time() < deadline:
                    if target is not None and target in observed:
                        break
                    if target is None and any(key.startswith(("noid:", "raw:")) for key in observed):
                        break
                    try:
                        item = inbox.get(timeout=0.1)
                    except queue.Empty:
                        continue
                    if item is None:
                        break
                    observed[response_key(item)] = item
                    received.append(item)
                    last_response_at[0] = time.perf_counter()
        else:
            server.stdin.write("\n".join(messages) + "\n")
            server.stdin.flush()
            # Read like a real client: collect responses (they may be
            # reordered) until the expected count arrives or the stream goes
            # quiet, then close the transport.
            expected = expected_responses()
            last_received = time.time()
            hard_deadline = last_received + 60.0
            while (len(received) < expected and time.time() - last_received < 0.3
                   and time.time() < hard_deadline):
                try:
                    item = inbox.get(timeout=0.05)
                except queue.Empty:
                    continue
                if item is None:
                    break
                received.append(item)
                last_response_at[0] = time.perf_counter()
                last_received = time.time()
        server.stdin.close()
        server.wait()
        while True:
            item = inbox.get()
            if item is None:
                break
            received.append(item)
        elapsed_ms = ((last_response_at[0] or time.perf_counter()) - started) * 1000.0
        sampler.stop_event.set()
        sampler.join(timeout=1)
        return {
            "seed": seed,
            "wall_ms": round(elapsed_ms, 2),
            "peak_rss_mb": round(sampler.peak_kb / 1024.0, 2),
            "stdout": received,
            "stderr": server.stderr.read(),
            "exit_code": server.returncode,
            "commands_handled": list(bridge.handled),
        }
    finally:
        for proc in (server, broker):
            if proc and proc.poll() is None:
                proc.kill()
                proc.wait()
        if bridge:
            bridge.stop_event.set()
            bridge.join(timeout=2)


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--mode", choices=("capture", "bench"), default="capture")
    parser.add_argument("--server", choices=("python", "rust"), default="python")
    parser.add_argument("--rust-binary", default=None, help="path to the zen-cli Rust binary")
    parser.add_argument("--seed", type=int, default=0)
    parser.add_argument("--iterations", type=int, default=15)
    parser.add_argument("--out", default=None, help="capture output file (.jsonl)")
    args = parser.parse_args(argv)

    if args.server == "python":
        server_cmd = [sys.executable, MCP_SERVER]
    else:
        if not args.rust_binary:
            parser.error("--rust-binary is required with --server rust")
        server_cmd = [args.rust_binary]

    if args.mode == "capture":
        result = run_session(server_cmd, args.seed)
        out = args.out or f"artifacts/golden/{args.server}-seed{args.seed}.jsonl"
        os.makedirs(os.path.dirname(out) or ".", exist_ok=True)
        with open(out, "w", encoding="utf-8") as handle:
            for line in result["stdout"]:
                handle.write(line + "\n")
        meta = {k: result[k] for k in ("seed", "wall_ms", "peak_rss_mb", "exit_code",
                                      "commands_handled")}
        meta["stderr"] = result["stderr"]
        with open(out + ".meta.json", "w", encoding="utf-8") as handle:
            json.dump(meta, handle, indent=2)
        print(json.dumps(meta, indent=2))
        return 0

    walls, rss = [], []
    for _ in range(args.iterations):
        result = run_session(server_cmd, args.seed)
        walls.append(result["wall_ms"])
        rss.append(result["peak_rss_mb"])
    summary = {
        "server": args.server,
        "seed": args.seed,
        "iterations": args.iterations,
        "median_wall_ms": round(statistics.median(walls), 2),
        "min_wall_ms": round(min(walls), 2),
        "max_wall_ms": round(max(walls), 2),
        "median_peak_rss_mb": round(statistics.median(rss), 2),
    }
    print(json.dumps(summary, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
