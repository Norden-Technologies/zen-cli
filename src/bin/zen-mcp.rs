//! `zen-mcp` command-line entry point.
//!
//! Thin process shim: collect arguments, delegate to
//! [`zen_mcp::cli::main_entry`] and exit with its code. Every MCP tool is a
//! subcommand; `--json` reproduces the legacy tool result text exactly.

#![forbid(unsafe_code)]

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    let code = zen_mcp::cli::main_entry(
        args,
        zen_mcp::cli::Env::from_process(),
        &mut stdout,
        &mut stderr,
    );
    std::process::exit(code);
}
