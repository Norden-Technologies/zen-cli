# zen-cli (Rust)

A safe Rust port of the legacy `zen-mcp` project (original author: Nasr
Rizkallah), a local bridge that exposes Zen browser tab and workspace control.
The original Python project exposed its tools over MCP; this port is a plain
CLI plus the local HTTP broker, and `--json` reproduces the legacy tool result
text byte for byte.

The original Python project consists of:

| Original file | Role | Status in this port |
| --- | --- | --- |
| `mcp_server.py` | stdio MCP server, 10 tools, JSON-RPC proxy | ported to the `zen-cli` CLI (one subcommand per tool) |
| `broker.py` | local HTTP broker between MCP server and browser | ported to `zen-cli-broker` (bin) |
| `zen-bridge.uc.js` | privileged browser-side script | kept as-is (runs inside Zen; token/log names updated to zen-cli) |
| `fx-autoconfig/` | vendored Firefox auto-config loader | not ported (browser-side) |

## Attribution

This port is derived from the original zen-mcp project by its authors. The
source repository did not contain a license file at the time of migration, so
this port does not assert a license for the derived work; the original
project's terms apply. Tool names, descriptions, schemas and the broker HTTP
contract are preserved from the original.

## Binaries

- `zen-cli` -- command-line client. Every legacy MCP tool is a subcommand
  (`zen-cli list-tabs --workspace Work`), `--json` reproduces the legacy tool
  result text byte for byte, and `--params '<JSON>'` passes a raw argument
  object. Exit codes: 0 success, 1 broker/bridge error, 2 usage error.
- `zen-cli-broker` -- local HTTP broker on `127.0.0.1:8765` by default.

## Environment

| Variable | Default | Used by |
| --- | --- | --- |
| `ZEN_CLI_BROKER` | `http://127.0.0.1:8765` | CLI |
| `ZEN_CLI_TOKEN` | `zen-cli-local` | both |
| `ZEN_CLI_HOST` | `127.0.0.1` | broker |
| `ZEN_CLI_PORT` | `8765` | broker |
| `ZEN_CLI_SHUTDOWN_ON_STDIN_EOF` | unset | broker (exit cleanly on stdin EOF when set) |

## Build and test

The toolchain on this machine is provided by Nix:

```bash
nix shell nixpkgs#cargo nixpkgs#rustc -c cargo build --release
nix shell nixpkgs#cargo nixpkgs#rustc -c cargo test --all-targets
```

## CLI surface

`introspect`, `get-active-workspace`, `list-workspaces`, `list-tabs`,
`get-workspace-tabs`, `close-duplicate-tabs`, `move-tabs`,
`activate-workspace`, `open-tab`, `close-tab` -- one subcommand per legacy MCP
tool, with flags derived from the identical input schemas. `zen-cli --help`
documents every command.

## Migration artifacts

- `ARCHITECTURAL_BLUEPRINT.md` -- audit, findings and target architecture.
- `migration_telemetry.json` -- machine-readable migration ledger.
- `artifacts/migration_infographic.html` -- rendered report.
- `scripts/telemetry.py` -- ledger CLI and infographic renderer.
- `scripts/baseline_harness.py` -- deterministic legacy baseline/golden harness.
- `scripts/parity_harness.py` -- A/B differential parity across the CLI and
  broker surfaces.
