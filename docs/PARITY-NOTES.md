# Parity Notes: legacy Python vs. Rust port

This document records every known behavioral difference between the legacy
`zen-mcp` Python implementation and the Rust port, the test substitution used
to derive the baseline, and the final coverage accounting.

## Baseline substitution

The legacy stack is three processes: the stdio MCP server, the local HTTP
broker, and the privileged browser bridge (`zen-bridge.uc.js`). The bridge runs
inside Zen's chrome context and cannot be executed here, so the baseline
harness substitutes a **mock bridge**: a local fixture process that speaks the
broker's exact protocol (`GET /poll`, `POST /result`) and returns deterministic
results derived from a seed.

- Real: `mcp_server.py`, `broker.py`.
- Mocked: only the browser side (the external service boundary).
- No Zen browser, no real profile, no credentials and no external network
  service is ever involved.

## CLI surface (final architecture)

The stdio MCP server was replaced by a CLI: every MCP tool is a subcommand and
`--json` reproduces the legacy tool result content byte for byte (strings as-is,
everything else `json.dumps(indent=2)`, `ensure_ascii=True`).

| Legacy MCP | CLI |
| --- | --- |
| `introspect` | `zen-cli introspect` |
| `get_active_workspace` | `zen-cli get-active-workspace` |
| `list_workspaces` | `zen-cli list-workspaces` |
| `list_tabs` | `zen-cli list-tabs [--workspace W] [--include-hidden[=BOOL]] [--include-essentials[=BOOL]]` |
| `get_workspace_tabs` | `zen-cli get-workspace-tabs --workspace W` |
| `close_duplicate_tabs` | `zen-cli close-duplicate-tabs [--dry-run[=BOOL]] [--workspace W] ...` |
| `move_tabs` | `zen-cli move-tabs --tab-ids A,B --workspace W` |
| `activate_workspace` | `zen-cli activate-workspace --workspace W` |
| `open_tab` | `zen-cli open-tab --url URL [--workspace W] [--container-id N] [--in-background[=BOOL]]` |
| `close_tab` | `zen-cli close-tab --tab-id ID` |

Every subcommand also accepts `--params '<JSON object>'` to pass the raw
argument object instead of typed flags. Exit codes: `0` success, `1`
broker/bridge error, `2` usage error. Flags are derived from the same JSON
schemas the MCP server advertised, so the surface cannot drift.

**Parity result**: the legacy session was replayed through the CLI against the
same broker and mock-bridge fixtures across 4 seeds: **17/17 tool calls per
seed byte-identical in `--json` mode through `--params` (68 calls) and through
typed flags (68 calls)**, including exit codes for the two bridge-error cases.

## Historical MCP-layer deviations (no longer applicable)

Before the CLI conversion the server ran on rmcp (the official Rust MCP SDK).
Those protocol-layer differences were verified as rmcp-owned and documented;
the final architecture removes the MCP layer entirely, so they no longer
exist. The record: response reordering under concurrent serving, rmcp's own
JSON-RPC envelope/parse error text, no replies to notifications, and
`initialize` version negotiation. Ownership evidence: none of those strings
existed in this crate's source; the only error text the crate authored was
`Unknown tool: <name>`, identical to the legacy message.

## Broker HTTP contract

Routes, JSON field names, field order, status codes and the token header are
preserved. Intentional fixes:

| Case | Legacy | Rust |
| --- | --- | --- |
| `OPTIONS` reply | `204` with a `{}` body (violates RFC 9110) | `204`, bodyless |
| Non-numeric `timeout` in `/command` | uncaught `ValueError` -> HTML 500 traceback | `400 {"error": "timeout must be a number"}` |
| Unhashable `id` in `/result` | uncaught `TypeError` -> HTML 500 traceback | `404 {"error": "unknown command id"}` |
| Invalid `Content-Length` | `400 {"error": "invalid Content-Length"}` | same message, from the HTTP layer |
| Malformed JSON body | Python `json` error text | serde error text (documented difference) |
| Unsupported HTTP method | `501` HTML | `501 {"error": "unsupported method"}` |

The timeout race in the legacy `/command` waiter (a completed command could be
reported as `504`) is narrowed: the state is re-checked under the lock before
the record is dropped, so a result delivered before the deadline is honored.

Final broker A/B matrix: **17/17 cases identical** (command ids and
`bridge_age` normalized).

## Coverage (final)

`cargo llvm-cov --branch` on the nightly toolchain:

| Metric | Result |
| --- | --- |
| Branches | **100.00%** (212/212) |
| Lines | **99.84%** (4 residual regions) |
| Regions | 99.41% |
| Functions | 98.78% |

The four residual line regions, with one-line proofs:

1. `src/broker/mod.rs` - the poisoned `Condvar::wait_timeout` recovery closure.
   Proof it executes: the `poisoned_condvar_wait_is_recovered` test panics the
   mutex from another thread while a waiter is blocked, completes the command,
   and passes -- llvm-cov just attributes the outlined cold closure no counters.
2. `src/http.rs` - `FailingWriter::flush` (three region lines). Proof it cannot
   run through the public path: `write_response` calls `write_all` first, which
   already fails for that writer; the flush-error path is covered by the
   `FlushFailingWriter` assertions instead.

## Memory-safety note

`new_command_id()` originally used `std::fs::read("/dev/urandom")`, which reads
an endless stream to EOF. Under an address-space cap the allocation failure
surfaces as an `io::Error` and the fallback id is used (so capped runs look
healthy), while uncapped runs grow until the kernel OOM-kills the process at
~28-32 GB. It now opens the device and `read_exact`s 16 bytes, with the
timestamp/counter fallback for error cases.
