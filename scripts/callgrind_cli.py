#!/usr/bin/env python3
"""Profile one CLI invocation with Valgrind/Callgrind.

Starts the Rust broker plus the deterministic mock browser bridge, runs the
`zen-cli` binary under Callgrind for a single command, stops everything and
prints the annotated hot spots. `perf` is unavailable on this host (it is
blocked by `perf_event_paranoid=2`), so Callgrind instruction counts are the
measurement of record.

Usage:
    uv run scripts/callgrind_cli.py --binary target/release/zen-cli \
        --command introspect --out /tmp/opencode/callgrind.before
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import baseline_harness as bh  # noqa: E402


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", default="target/release/zen-cli")
    parser.add_argument("--broker-binary", default="target/release/zen-cli-broker")
    parser.add_argument("--command", default="introspect")
    parser.add_argument("--params", default=None, help="arguments as a raw JSON object")
    parser.add_argument("--out", default="/tmp/opencode/callgrind.out")
    parser.add_argument("--annotate", action="store_true", help="print callgrind_annotate output")
    args = parser.parse_args(argv)

    valgrind = shutil.which("valgrind")
    if not valgrind:
        parser.error("valgrind is not on PATH (nix shell nixpkgs#valgrind)")
    annotate = shutil.which("callgrind_annotate")

    port = bh.free_port()
    url = f"http://127.0.0.1:{port}"
    env = dict(os.environ, ZEN_CLI_PORT=str(port), ZEN_CLI_HOST="127.0.0.1",
               ZEN_CLI_TOKEN=bh.TOKEN, ZEN_CLI_SHUTDOWN_ON_STDIN_EOF="1")
    broker = subprocess.Popen([args.broker_binary], env=env, stdin=subprocess.PIPE,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    bridge = None
    try:
        bh.wait_for_health(url)
        bridge = bh.MockBridge(url, 0)
        bridge.start()
        command = [valgrind, "--tool=callgrind", "--callgrind-out-file=" + args.out,
                   args.binary, "--json", "--broker", url, "--token", bh.TOKEN,
                   args.command]
        if args.params:
            command += ["--params", args.params]
        completed = subprocess.run(command, capture_output=True, text=True)
        if completed.returncode != 0:
            print(completed.stdout, file=sys.stderr)
            print(completed.stderr, file=sys.stderr)
            return completed.returncode
        print(f"callgrind output: {args.out}")
        if args.annotate and annotate:
            subprocess.run([annotate, "--auto=yes", "--threshold=90", args.out])
    finally:
        broker.stdin.close()
        broker.wait()
        if bridge:
            bridge.stop_event.set()
            bridge.join(timeout=2)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
