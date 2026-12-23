//! zen-cli: safe Rust command-line client and HTTP broker for Zen browser
//! automation, ported from the legacy zen-mcp project.
//!
//! The crate exposes a command-line client (`zen-cli`) that proxies
//! tab/workspace commands to a local HTTP broker, and the broker itself
//! (`zen-cli-broker`) that relays commands to the privileged Zen browser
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
