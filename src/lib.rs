//! zen-mcp: safe Rust port of the zen-mcp CLI and HTTP broker.
//!
//! The crate exposes a command-line client (`zen-mcp`) that proxies
//! tab/workspace commands to a local HTTP broker, and the broker itself
//! (`zen-mcp-broker`) that relays commands to the privileged Zen browser
//! bridge script.
//!
//! The CLI is the successor of the legacy stdio MCP server: every MCP tool is
//! now a subcommand, and `--json` reproduces the legacy tool result text
//! byte for byte.

#![forbid(unsafe_code)]

pub mod broker;
pub mod broker_client;
pub mod cli;
pub mod http;
pub mod pyjson;
pub mod tools;
