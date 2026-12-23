# Architectural Blueprint: zen-cli (Python -> Safe Rust)

Project: `zen-cli` · Source: `/home/youn/git/zen-mcp` (read-only, legacy upstream) ·
Target: `/home/youn/git/zen-cli` · Date: 2026-12-22

## 1. Executive Summary & Migration Scope

The legacy `zen-mcp` is a three-party bridge that exposes Zen browser tab/workspace control over
the Model Context Protocol (MCP):

```
MCP client ──stdio JSON-RPC──▶ mcp_server.py ──HTTP──▶ broker.py ──HTTP──▶ zen-bridge.uc.js (browser)
```

The migration ports the two Python components to safe Rust (512 lines of Python total):

| Legacy module | Lines | Rust destination |
| --- | --- | --- |
| `mcp_server.py` | 267 | `src/mcp/` (rmcp `ServerHandler`) + `src/tools.rs` + `src/broker_client.rs` |
| `broker.py` | 245 | `src/broker/` (std TCP HTTP server + typed command state) |

Out of scope by design: `zen-bridge.uc.js` (runs with Firefox chrome privileges inside
the browser) and `fx-autoconfig/` (vendored Firefox loader). They keep running unchanged;
the Rust broker speaks the exact same HTTP contract to them.

## 2. Legacy Architecture Audit

### 2.1 `mcp_server.py` (stdio MCP server)

- Newline-delimited JSON-RPC 2.0 over stdin/stdout; no framing headers.
- Methods: `initialize`, `ping`, `tools/list`, `tools/call`, two notification names.
- 10 tools, all proxied verbatim to the broker: `introspect`, `get_active_workspace`,
  `list_workspaces`, `list_tabs`, `get_workspace_tabs`, `close_duplicate_tabs`,
  `move_tabs`, `activate_workspace`, `open_tab`, `close_tab`.
- Tool schemas are hand-written JSON (`_schema()`), every schema has
  `additionalProperties: true`.
- Broker call: `POST {BROKER}/command` with `{"command", "params", "timeout": 45}` and the
  `X-Zen-Mcp-Token` header; `urlopen(timeout=50)`.
- Success -> `{"ok": true, "result": ...}`; bridge failure -> HTTP 500 body
  `{"ok": false, "error": ...}`; both are relayed as MCP tool results with
  `isError: not ok`.
- Result text: strings pass through unchanged; everything else is
  `json.dumps(value, indent=2, default=str)`.
- Errors: `-32700` parse, `-32600` invalid request, `-32601` unknown method,
  `-32602` invalid params / unknown tool / non-object arguments, `-32603` internal.

### 2.2 `broker.py` (local HTTP broker)

- `ThreadingHTTPServer` on `127.0.0.1:8765`, HTTP/1.1, CORS `*`.
- Token auth via `hmac.compare_digest` on `X-Zen-Mcp-Token`.
- Routes: `GET /health`, `GET /poll?client=...`, `POST /command`, `POST /result`,
  `OPTIONS *`, everything else 404 JSON.
- State: `_commands` dict (`id -> record`), `_pending` list, `_last_bridge_seen`,
  guarded by a single `threading.Condition`. Records carry a `threading.Event`.
- `/command` enqueues and blocks up to `timeout` (clamped to 1..120 s), then returns
  the bridge result or a 504 with an explanatory message.
- `/poll` atomically claims every queued command for the bridge that polls.
- `/result` completes a claimed command, wakes the waiter, drops it from the queue.
- Bodies are bounded to 8 MiB and must be JSON objects.

### 2.3 Protocol / data-flow invariants to preserve

- Exact MCP tool names, descriptions, schemas, `isError` semantics, and text formatting.
- Exact broker JSON field names and status codes for the normal/error paths.
- Token header name, 8 MiB body cap, timeout clamp.
- JSON object key order (Python dicts preserve insertion order) and ASCII-escaped output.

## 3. Findings: Opportunities & Latent Legacy Bugs

All 15 findings are recorded in `migration_telemetry.json` (`opportunities`). Summary:

### Latent legacy bugs (ported or deliberately fixed)

| # | Where | Bug | Rust decision |
| --- | --- | --- | --- |
| 1 | `broker.py:144` | non-numeric `timeout` raises and yields an HTML 500 | **fix**: 400 JSON |
| 2 | `broker.py:211` | unhashable `id` raises and yields an HTML 500 | **fix**: 400 JSON |
| 3 | `broker.py:171` | timeout race can report 504 for a completed command | **preserve semantics, narrow race** with a state check under the lock |
| 4 | `broker.py:84` | 204 carries a body | **fix**: bodyless 204 |
| 5 | `mcp_server.py:194` | unknown notifications get an error reply | **rmcp-owned**: spec-correct no-reply |
| 6 | `mcp_server.py:158` | broker parse failure reported as unreachable | **fix**: report the parse cause |
| 7 | `mcp_server.py:197` | `initialize` echoes any protocolVersion | **rmcp-owned**: version negotiation |
| 8 | `broker.py:44` | unbounded thread-per-connection | accepted limit, documented |

### Migration opportunities

1. Typed command state machine (`Queued -> Claimed -> Done/Failed/TimedOut`).
2. `VecDeque` pending queue instead of repeated list comprehension scans.
3. Constant-time token comparison in Rust (replacing `hmac.compare_digest`).
4. Byte-exact Python-compatible JSON serializer (`ensure_ascii`, `indent=2`, `(",", ":")`).
5. Static tool registry that is the single source of truth for the public contract.
6. rmcp for the MCP protocol layer (framing, lifecycle, notifications, error codes).
7. Bounded HTTP reads with read timeouts instead of an unbounded `rfile.read`.

## 4. Target Rust Architecture

Single crate `zen-cli`, two binaries, `#![forbid(unsafe_code)]`.

```
src/
  lib.rs            crate docs, forbid(unsafe_code), module tree
  pyjson.rs         Python-compatible JSON serialization (compact + indent=2)
  tools.rs          static TOOLS registry: name, description, inputSchema
  broker_client.rs  HTTP POST /command client -> (ok, Value) exactly like call_broker
  http.rs           minimal HTTP/1.1 wire types: request parsing, response writing
  mcp/
    mod.rs          ZenCli server type + shared state
    handler.rs      rmcp ServerHandler: get_info, list_tools, call_tool
  broker/
    mod.rs          BrokerState: Mutex<State> + Condvar, typed CommandState
    server.rs       TcpListener accept loop, thread per connection, routing
    handlers.rs     /health, /poll, /command, /result implementations
  bin/
    zen-cli.rs        CLI main -> broker client
    zen-cli-broker.rs main -> broker TCP loop
```

Dependencies (deliberately few): `rmcp` (official MCP SDK, server + stdio transport),
`tokio` (async runtime required by rmcp), `serde_json` with `preserve_order`.
Dev: `proptest`. HTTP is hand-rolled over `std::net` to keep the dependency surface minimal.

### Key type-level decisions

- `enum CommandState { Queued, Claimed { client: String }, Done { result: Option<Value>, error: Option<String> }, TimedOut }`
  so impossible states cannot be constructed.
- `struct State { commands: HashMap<String, CommandRecord>, pending: VecDeque<String>, last_bridge_seen: Option<Instant>, last_bridge_client: Option<String> }`
  behind `Mutex<State>` + `Condvar`.
- Constant-time token compare on `&[u8]` (length check + XOR fold).
- `pyjson` typed formatter with explicit `Indent::Compact | Indent::Two`.

## 5. Verification Strategy

1. **Unit + doc tests** for `pyjson`, `tools`, `http`, `broker_client`, broker state.
2. **Property tests** (`proptest`): JSON serialize -> parse round-trip; ASCII output
   invariant; broker state machine invariants (no command both pending and completed).
3. **Integration tests**: in-process rmcp client over a duplex transport against the
   real handler with a mock broker; broker server on an ephemeral port driven by raw HTTP.
4. **A/B differential parity**: the same 29-request MCP session and the same mock bridge
   fixtures across 4 seeds, comparing byte-for-byte transcripts between Python and Rust
   servers; plus broker endpoint transcripts (legacy vs Rust).
5. **Coverage** via `cargo-llvm-cov` (>= 95% branch target).
6. **Benchmarks**: `legacy_baseline`, `safe_rust`, `pgo_lto`; `soa_simd` is omitted with
   a documented reason (no numeric kernels in a protocol server).

## 6. Risks, Non-Goals & Definition of Done

Risks: rmcp version churn (pin the resolved version in Cargo.lock); Python JSON formatting
edge cases (mitigated by property tests + byte-level golden diff); HTTP keep-alive
differences (mitigated by explicit Content-Length handling); threading races in the
broker (mitigated by typed state + tests).

Non-goals: porting the browser-side JS bridge; changing the MCP tool surface; replacing
the broker protocol with anything else.

Definition of done:

- [ ] `cargo clippy --all-targets -- -D warnings` clean.
- [ ] `cargo test --all-targets` and `cargo test --doc` green, >= 95% branch coverage.
- [ ] Byte-identical MCP transcripts across 4 seeds (protocol-layer deviations documented).
- [ ] Broker endpoint parity on the scripted HTTP matrix (intentional fixes documented).
- [ ] All benchmark stages measured or cleanly omitted; infographic rendered.
