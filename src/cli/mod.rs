//! Command-line interface for the zen-cli broker client.
//!
//! The CLI replaces the legacy stdio MCP server: every MCP tool is now a
//! subcommand and `--json` reproduces the legacy tool result text byte for
//! byte.
//!
//! ```
//! use zen_cli::cli::{parse_with, Env, ParseOutcome};
//! let args = vec!["list-tabs".to_string(), "--include-hidden=false".to_string()];
//! let ParseOutcome::Run(invocation) = parse_with(&args, &Env::default()).unwrap() else {
//!     panic!("expected a runnable invocation");
//! };
//! assert_eq!(invocation.spec.name, "list_tabs");
//! assert_eq!(invocation.arguments["includeHidden"], false);
//! ```

pub mod help;
pub mod parse;
pub mod run;

use std::io::Write;

pub use parse::{parse, parse_with, CliError, Env, Invocation, ParseOutcome};
pub use run::{execute, render_tool_value};

/// Full CLI entry point: parse, run, and return the process exit code.
///
/// Exit codes: `0` success or help, `1` broker/bridge error, `2` usage error.
/// Writers are injected (`&mut dyn Write`) so the whole surface is testable
/// in-process.
pub fn main_entry(args: Vec<String>, env: Env, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    match parse_with(&args, &env) {
        Ok(ParseOutcome::Help(text)) => {
            let _ = writeln!(out, "{text}");
            0
        }
        Ok(ParseOutcome::Run(invocation)) => execute(*invocation, out, err),
        Err(CliError(message)) => {
            let _ = writeln!(err, "zen-cli: {message}");
            let _ = writeln!(err, "Run 'zen-cli --help' for usage.");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_prints_help_and_succeeds() {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = main_entry(
            vec!["--help".to_string()],
            Env::default(),
            &mut out,
            &mut err,
        );
        assert_eq!(code, 0);
        assert!(String::from_utf8(out).unwrap().contains("USAGE"));
        assert!(err.is_empty());
    }

    #[test]
    fn entry_reports_usage_errors_with_exit_2() {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = main_entry(vec!["nope".to_string()], Env::default(), &mut out, &mut err);
        assert_eq!(code, 2);
        assert!(out.is_empty());
        let err = String::from_utf8(err).unwrap();
        assert!(err.contains("unknown command: nope"));
        assert!(err.contains("Run 'zen-cli --help' for usage."));
    }
}
