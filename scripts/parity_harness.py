#!/usr/bin/env python3
"""A/B differential parity harness for the zen-cli migration.

Two comparators:

``mcp``
    Runs the identical 29-request MCP session (plus one malformed line)
    against the legacy Python server and the Rust binary, each backed by the
    real legacy broker and the deterministic mock bridge, and diffs the
    stdout transcripts byte for byte. Protocol-layer deviations owned by
    rmcp are reported as ``known`` with an explanation.

``broker``
    Drives the same scripted HTTP matrix against a legacy broker and a Rust
    broker on separate ports, normalizes inherently dynamic fields (command
    ids, bridge age) and diffs status codes plus JSON bodies.

Everything is local: no Zen browser, no real credentials, no external
service is ever contacted.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import baseline_harness  # noqa: E402

TOKEN = baseline_harness.TOKEN
BROKER_PY = baseline_harness.BROKER

# Deviations that are owned by the rmcp protocol layer or are documented fixes.




def kebab(name: str) -> str:
    """Same conversion as the Rust `tools::kebab_case`."""
    out = []
    for ch in name:
        if ch == "_":
            out.append("-")
        elif ch.isupper():
            if out and out[-1] != "-":
                out.append("-")
            out.append(ch.lower())
        else:
            out.append(ch)
    return "".join(out)


def extract_tool_calls(transcript):
    """Pull (tool, arguments, text, is_error) from a legacy MCP transcript."""
    requests = {str(request["id"]): request for request in baseline_harness.SESSION if "id" in request}
    calls = []
    for line in transcript:
        try:
            message = json.loads(line)
        except Exception:
            continue
        if "result" not in message or "content" not in message.get("result", {}):
            continue
        request = requests.get(str(message.get("id")))
        if not request or request.get("method") != "tools/call":
            continue
        params = request.get("params") or {}
        calls.append({
            "id": message["id"],
            "tool": params["name"],
            "arguments": params.get("arguments", {}),
            "text": message["result"]["content"][0]["text"],
            "is_error": bool(message["result"].get("isError")),
        })
    return calls


def cli_arguments(call, use_flags):
    """Build CLI argv for one legacy call."""
    args = ["--json", "--broker", "{broker}", "--token", TOKEN, kebab(call["tool"])]
    if use_flags:
        for key, value in call["arguments"].items():
            flag = "--" + kebab(key)
            if isinstance(value, bool):
                args.append(flag if value else f"{flag}=false")
            elif isinstance(value, list):
                for item in value:
                    args.append(f"{flag}={item}")
            else:
                args.append(f"{flag}={value}")
    else:
        args += ["--params", json.dumps(call["arguments"])]
    return args


def run_cli_parity(rust_binary, seeds, use_flags) -> dict:
    report = {"mode": "cli-flags" if use_flags else "cli-params", "rust_binary": rust_binary,
              "seeds": [], "matched": 0, "diverged": 0}
    for seed in seeds:
        legacy = baseline_harness.run_session([sys.executable, baseline_harness.MCP_SERVER], seed)
        calls = extract_tool_calls(legacy["stdout"])
        port = free_port()
        broker = start_broker([sys.executable, BROKER_PY], port)
        bridge = baseline_harness.MockBridge(f"http://127.0.0.1:{port}", seed)
        bridge.start()
        results = []
        durations = []
        try:
            for call in calls:
                argv = cli_arguments(call, use_flags)
                argv = [arg.replace("{broker}", f"http://127.0.0.1:{port}") for arg in argv]
                started = time.perf_counter()
                proc = subprocess.run([rust_binary] + argv, capture_output=True, text=True)
                durations.append((time.perf_counter() - started) * 1000.0)
                expected_code = 1 if call["is_error"] else 0
                actual_text = proc.stdout[:-1] if proc.stdout.endswith("\n") else proc.stdout
                match = actual_text == call["text"] and proc.returncode == expected_code
                results.append({
                    "id": call["id"], "tool": call["tool"], "match": match,
                    "expected_text": call["text"], "actual_text": actual_text,
                    "expected_exit": expected_code, "actual_exit": proc.returncode,
                })
        finally:
            broker.kill()
            broker.wait()
            bridge.stop_event.set()
            bridge.join(timeout=2)
        matched = sum(1 for result in results if result["match"])
        diverged = len(results) - matched
        report["seeds"].append({"seed": seed, "calls": len(results), "matched": matched,
                                "diverged": diverged,
                                "total_wall_ms": round(sum(durations), 2),
                                "details": [r for r in results if not r["match"]]})
        if diverged == 0:
            report["matched"] += 1
        else:
            report["diverged"] += 1
    return report


def normalize_broker_payload(value, key=None):
    """Replace dynamic broker fields with stable placeholders."""
    if isinstance(value, dict):
        return {k: normalize_broker_payload(v, k) for k, v in value.items()}
    if isinstance(value, list):
        return [normalize_broker_payload(v) for v in value]
    if key in ("id",) and isinstance(value, str) and re.fullmatch(r"[0-9a-f]{32}", value):
        return "<id>"
    if key == "bridge_age" and value is not None:
        return "<age>"
    return value


# --------------------------------------------------------------------- mcp













# ------------------------------------------------------------------ broker

def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def wait_health(port: int, seconds: float = 10.0) -> None:
    end = time.time() + seconds
    while time.time() < end:
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/health", timeout=1):
                return
        except Exception:
            time.sleep(0.02)
    raise RuntimeError(f"broker on {port} did not start")


def http_call(port, method, path, body=None, token=TOKEN, timeout=15):
    headers = {}
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        headers["Content-Type"] = "application/json"
    if token is not None:
        headers["X-Zen-Mcp-Token"] = token
    request = urllib.request.Request(f"http://127.0.0.1:{port}{path}", data=data, method=method, headers=headers)
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            raw = response.read()
            status = response.status
    except urllib.error.HTTPError as exc:
        raw = exc.read()
        status = exc.code
    except Exception as exc:  # connection reset, refused, ...
        return {"status": None, "error": f"{type(exc).__name__}: {exc}"}
    try:
        payload = json.loads(raw.decode()) if raw else None
    except Exception:
        payload = raw.decode(errors="replace")
    return {"status": status, "payload": payload}


def round_trip(port, command, params, bridge_result, timeout=10):
    """Run one command through a broker with this process acting as the bridge."""
    outcome = {}

    def command_call():
        outcome["response"] = http_call(port, "POST", "/command",
                                        {"command": command, "params": params, "timeout": timeout},
                                        timeout=timeout + 5)

    thread = threading.Thread(target=command_call)
    thread.start()
    claimed = None
    for _ in range(1000):
        poll = http_call(port, "GET", "/poll?client=parity-bridge")
        commands = (poll.get("payload") or {}).get("commands") or []
        if commands:
            claimed = commands[0]
            break
        time.sleep(0.005)
    if claimed is None:
        thread.join()
        return {"error": "bridge never received the command", "command": outcome.get("response")}
    bridge_result = dict(bridge_result)
    bridge_result["id"] = claimed["id"]
    ack = http_call(port, "POST", "/result", bridge_result)
    thread.join()
    return {"claimed": claimed, "ack": ack, "command": outcome.get("response")}


def broker_matrix(port: int) -> dict:
    cases = {}
    cases["health_initial"] = http_call(port, "GET", "/health")
    cases["poll_unauthorized"] = http_call(port, "GET", "/poll", token=None)
    cases["poll_wrong_token"] = http_call(port, "GET", "/poll", token="wrong")
    cases["poll_empty"] = http_call(port, "GET", "/poll?client=x")
    cases["command_unauthorized"] = http_call(port, "POST", "/command", {}, token=None)
    cases["command_empty_body"] = http_call(port, "POST", "/command", {}, token=TOKEN)
    cases["command_missing"] = http_call(port, "POST", "/command", {"params": {}})
    cases["command_bad_params"] = http_call(port, "POST", "/command", {"command": "x", "params": []})
    cases["result_unknown"] = http_call(port, "POST", "/result", {"id": "nope"})
    cases["result_non_string_id"] = http_call(port, "POST", "/result", {"id": 5})
    cases["get_unknown"] = http_call(port, "GET", "/nope")
    cases["post_unknown"] = http_call(port, "POST", "/nope", {})
    cases["options"] = http_call(port, "OPTIONS", "/command")
    success = round_trip(port, "list_tabs", {"workspace": "Work"},
                         {"ok": True, "result": {"tabs": [{"id": "t1"}]}})
    cases["round_trip_success"] = success
    failure = round_trip(port, "activate_workspace", {"workspace": "missing"},
                         {"ok": False, "error": "Error: workspace not found: missing"})
    cases["round_trip_failure"] = failure
    cases["health_after"] = http_call(port, "GET", "/health")
    cases["command_timeout"] = http_call(port, "POST", "/command",
                                        {"command": "introspect", "timeout": 0.05}, timeout=20)
    return cases


def start_broker(command, port):
    env = dict(os.environ, ZEN_CLI_PORT=str(port), ZEN_CLI_HOST="127.0.0.1", ZEN_CLI_TOKEN=TOKEN)
    proc = subprocess.Popen(command, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    wait_health(port)
    return proc


def run_broker_parity(rust_broker: str) -> dict:
    python_port, rust_port = free_port(), free_port()
    python_proc = start_broker([sys.executable, BROKER_PY], python_port)
    rust_proc = start_broker([rust_broker], rust_port)
    try:
        python_cases = broker_matrix(python_port)
        rust_cases = broker_matrix(rust_port)
    finally:
        for proc in (python_proc, rust_proc):
            proc.kill()
            proc.wait()

    results = []
    matched = diverged = 0
    for name in python_cases:
        py = normalize_broker_payload(python_cases[name])
        rs = normalize_broker_payload(rust_cases[name])
        same = py == rs
        if same:
            matched += 1
        else:
            diverged += 1
        results.append({"case": name, "match": same, "python": py, "rust": rs})
    return {"mode": "broker", "cases": results, "matched": matched, "diverged": diverged}


# -------------------------------------------------------------------- main

def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--mode", choices=("cli", "broker", "all"), default="all")
    parser.add_argument("--rust-binary", required=True)
    parser.add_argument("--rust-broker", default=None,
                        help="path to the zen-cli-broker binary (defaults to the sibling of --rust-binary)")
    parser.add_argument("--seeds", default="0,1,2,3")
    parser.add_argument("--out-dir", default="artifacts/parity")
    args = parser.parse_args(argv)

    os.makedirs(args.out_dir, exist_ok=True)
    seeds = [int(seed) for seed in args.seeds.split(",") if seed.strip()]

    if args.mode in ("cli", "all"):
        for use_flags, filename in ((False, "cli-params.json"), (True, "cli-flags.json")):
            report = run_cli_parity(args.rust_binary, seeds, use_flags)
            with open(os.path.join(args.out_dir, filename), "w", encoding="utf-8") as handle:
                json.dump(report, handle, indent=2)
            print(f"{report['mode']}: {report['matched']} seeds matched, {report['diverged']} diverged")
            walls = [seed["total_wall_ms"] for seed in report["seeds"]]
            print(f"  replay wall per seed: {walls} (median {sorted(walls)[len(walls)//2]:.1f} ms)")
            for seed in report["seeds"]:
                print(f"  seed {seed['seed']}: {seed['matched']}/{seed['calls']} calls matched")
                for detail in seed["details"]:
                    print(f"    DIVERGED id={detail['id']} tool={detail['tool']}")
                    print(f"      expected ({detail['expected_exit']}): {detail['expected_text'][:220]!r}")
                    print(f"      actual   ({detail['actual_exit']}): {detail['actual_text'][:220]!r}")

    if args.mode in ("broker", "all"):
        rust_broker = args.rust_broker or os.path.join(
            os.path.dirname(args.rust_binary), "zen-cli-broker"
        )
        report = run_broker_parity(rust_broker)
        with open(os.path.join(args.out_dir, "broker-parity.json"), "w", encoding="utf-8") as handle:
            json.dump(report, handle, indent=2)
        print(f"broker parity: {report['matched']} matched, {report['diverged']} diverged")
        for case in report["cases"]:
            if not case["match"]:
                print(f"  DIVERGED {case['case']}")
                print(f"    python: {json.dumps(case['python'])[:400]}")
                print(f"    rust  : {json.dumps(case['rust'])[:400]}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
