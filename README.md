# zen-cli

A small utility in NordenOS for managing Zen Browser sessions and workspaces agentically.

`zen-cli` lets agents and scripts inspect workspaces, list and move tabs, switch
active workspaces, open or close tabs, and clean up duplicate tabs in Zen
Browser. It pairs with a lightweight loopback broker (`zen-cli-broker`) that
relays commands to the privileged browser-side bridge (`zen-bridge.uc.js`).

## Components

- `zen-cli` — command-line client.
- `zen-cli-broker` — local HTTP broker on `127.0.0.1:8765` by default.
- `zen-bridge.uc.js` and `fx-autoconfig/` — browser-side bridge loaded by Zen.

## Usage

Start the broker, then run a command:

```bash
zen-cli-broker
zen-cli --help
zen-cli introspect
zen-cli list-workspaces
zen-cli list-tabs --workspace Work
zen-cli activate-workspace --workspace Work
zen-cli open-tab --url https://example.com --workspace Work
```

Every command supports `--json` for machine-readable output and
`--params '<JSON>'` for raw argument objects. Exit codes are `0` success, `1`
broker/bridge error, and `2` usage error.

## Configuration

| Variable | Default | Used by |
| --- | --- | --- |
| `ZEN_CLI_BROKER` | `http://127.0.0.1:8765` | CLI |
| `ZEN_CLI_TOKEN` | `zen-cli-local` | CLI and broker |
| `ZEN_CLI_HOST` | `127.0.0.1` | broker |
| `ZEN_CLI_PORT` | `8765` | broker |

## Building

```bash
nix build
./result/bin/zen-cli --help
```

Or with Cargo:

```bash
cargo build --release
cargo test --all-targets
```
