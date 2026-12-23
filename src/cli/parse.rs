//! Schema-driven argument parsing.
//!
//! The command list and per-command flags are derived from the static tool
//! registry ([`crate::tools`]), so the CLI surface cannot drift from the
//! legacy MCP tool surface. Flag types come from the same JSON schemas the MCP
//! server advertised.

use crate::broker_client::{COMMAND_TIMEOUT_SECS, DEFAULT_BROKER, DEFAULT_TOKEN};
use crate::tools::{kebab_case, ToolSpec};
use serde_json::{Map, Value};

/// Environment defaults captured before parsing.
///
/// Passing them explicitly keeps parsing deterministic and testable without
/// mutating the process environment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Env {
    /// `ZEN_CLI_BROKER` when set.
    pub broker: Option<String>,
    /// `ZEN_CLI_TOKEN` when set.
    pub token: Option<String>,
}

impl Env {
    /// Capture the current process environment.
    pub fn from_process() -> Self {
        Self {
            broker: std::env::var("ZEN_CLI_BROKER").ok(),
            token: std::env::var("ZEN_CLI_TOKEN").ok(),
        }
    }
}

/// A fully resolved command invocation.
#[derive(Clone, Debug, PartialEq)]
pub struct Invocation {
    /// Tool being invoked (carries name, description and schema).
    pub spec: ToolSpec,
    /// Arguments to send to the broker.
    pub arguments: Map<String, Value>,
    /// Machine mode: print exactly the legacy tool result text.
    pub json: bool,
    /// Broker base URL.
    pub broker: String,
    /// Shared broker token.
    pub token: String,
    /// Broker command timeout in seconds.
    pub timeout: u64,
}

/// Result of parsing: run something or print help.
#[derive(Clone, Debug, PartialEq)]
pub enum ParseOutcome {
    /// Print this text and exit successfully.
    Help(String),
    /// Execute this invocation.
    Run(Box<Invocation>),
}

impl ParseOutcome {
    /// The invocation when this outcome is a run, `None` for help.
    pub fn invocation(&self) -> Option<Invocation> {
        match self {
            ParseOutcome::Run(invocation) => Some((**invocation).clone()),
            ParseOutcome::Help(_) => None,
        }
    }

    /// The help text when this outcome is help, `None` for a run.
    pub fn help_text(&self) -> Option<String> {
        match self {
            ParseOutcome::Help(text) => Some(text.clone()),
            ParseOutcome::Run(_) => None,
        }
    }
}

/// Usage error (exit code 2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliError(pub String);

impl std::fmt::Display for CliError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for CliError {}

/// Global option values collected while scanning.
#[derive(Clone, Debug)]
struct Options {
    json: bool,
    params: Option<String>,
    broker: Option<String>,
    token: Option<String>,
    timeout: u64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            json: false,
            params: None,
            broker: None,
            token: None,
            timeout: COMMAND_TIMEOUT_SECS,
        }
    }
}

/// Parse CLI arguments using the process environment for defaults.
pub fn parse(args: &[String]) -> Result<ParseOutcome, CliError> {
    parse_with(args, &Env::from_process())
}

/// Parse CLI arguments with explicit environment defaults.
#[inline(never)]
pub fn parse_with(args: &[String], env: &Env) -> Result<ParseOutcome, CliError> {
    let mut options = Options::default();
    let mut command: Option<ToolSpec> = None;
    let mut typed: Map<String, Value> = Map::new();
    let mut index = 0;

    while index < args.len() {
        let raw = args[index].clone();
        index += 1;
        let (name, inline) = split_option(&raw);

        if name == "-h" || name == "--help" {
            let text = match command {
                Some(spec) => super::help::command_help(&spec),
                None => super::help::global_help(),
            };
            return Ok(ParseOutcome::Help(text));
        }
        match name.as_str() {
            "--json" => {
                options.json = parse_boolean("--json", inline.as_deref(), true)?;
                continue;
            }
            "--broker" => {
                options.broker = Some(take_value("--broker", inline, args, &mut index)?);
                continue;
            }
            "--token" => {
                options.token = Some(take_value("--token", inline, args, &mut index)?);
                continue;
            }
            "--timeout" => {
                let text = take_value("--timeout", inline, args, &mut index)?;
                options.timeout = text
                    .parse::<u64>()
                    .map_err(|_| CliError(format!("invalid --timeout: {text}")))?;
                continue;
            }
            "--params" => {
                options.params = Some(take_value("--params", inline, args, &mut index)?);
                continue;
            }
            _ => {}
        }

        if name.starts_with('-') {
            let Some(spec) = command.as_ref() else {
                return Err(CliError(format!("unknown option: {name}")));
            };
            let Some((key, schema)) = spec.find_flag(name.trim_start_matches("--")) else {
                return Err(CliError(format!(
                    "unknown option: {name} for command {}",
                    kebab_case(spec.name)
                )));
            };
            let key = key.to_string();
            let value = match schema.get("type").and_then(Value::as_str) {
                Some("boolean") => Value::Bool(parse_boolean(&name, inline.as_deref(), true)?),
                Some("integer") => {
                    let text = take_value(&name, inline, args, &mut index)?;
                    let number = text
                        .parse::<i64>()
                        .map_err(|_| CliError(format!("invalid integer for {name}: {text}")))?;
                    Value::from(number)
                }
                Some("array") => {
                    let text = take_value(&name, inline, args, &mut index)?;
                    let mut items = match typed.remove(&key) {
                        Some(Value::Array(items)) => items,
                        _ => Vec::new(),
                    };
                    items.extend(text.split(',').map(|item| Value::String(item.to_string())));
                    Value::Array(items)
                }
                _ => Value::String(take_value(&name, inline, args, &mut index)?),
            };
            typed.insert(key, value);
            continue;
        }

        if command.is_some() {
            return Err(CliError(format!("unexpected argument: {raw}")));
        }
        let Some(spec) = crate::tools::find_by_cli_name(&name) else {
            return Err(CliError(format!("unknown command: {name}")));
        };
        command = Some(spec);
    }

    let Some(spec) = command else {
        return Err(CliError("no command given".to_string()));
    };
    let arguments = match options.params {
        Some(raw) => {
            if !typed.is_empty() {
                return Err(CliError(
                    "use either --params or typed flags, not both".to_string(),
                ));
            }
            let value: Value = serde_json::from_str(&raw)
                .map_err(|err| CliError(format!("invalid --params JSON: {err}")))?;
            match value {
                Value::Object(map) => map,
                _ => return Err(CliError("--params must be a JSON object".to_string())),
            }
        }
        None => typed,
    };

    Ok(ParseOutcome::Run(Box::new(Invocation {
        spec,
        arguments,
        json: options.json,
        broker: options.broker.unwrap_or_else(|| {
            env.broker
                .clone()
                .unwrap_or_else(|| DEFAULT_BROKER.to_string())
        }),
        token: options.token.unwrap_or_else(|| {
            env.token
                .clone()
                .unwrap_or_else(|| DEFAULT_TOKEN.to_string())
        }),
        timeout: options.timeout,
    })))
}

/// Split `--name=value` into its parts.
#[inline(never)]
fn split_option(raw: &str) -> (String, Option<String>) {
    match raw.split_once('=') {
        Some((name, value)) => (name.to_string(), Some(value.to_string())),
        None => (raw.to_string(), None),
    }
}

/// Consume a required option value (inline `=` form or the next argument).
#[inline(never)]
fn take_value(
    name: &str,
    inline: Option<String>,
    args: &[String],
    index: &mut usize,
) -> Result<String, CliError> {
    if let Some(value) = inline {
        return Ok(value);
    }
    let Some(value) = args.get(*index) else {
        return Err(CliError(format!("missing value for {name}")));
    };
    *index += 1;
    Ok(value.clone())
}

/// Parse a boolean flag: bare means `default`, `=true`/`=false` are explicit.
#[inline(never)]
fn parse_boolean(name: &str, inline: Option<&str>, default: bool) -> Result<bool, CliError> {
    match inline {
        None => Ok(default),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(other) => Err(CliError(format!("invalid boolean for {name}: {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    /// Parse and unwrap to a runnable invocation (panics in tests on help).
    fn invocation(items: &[&str], env: &Env) -> Invocation {
        parse_with(&args(items), env)
            .unwrap()
            .invocation()
            .expect("expected a run outcome")
    }

    #[test]
    fn parses_a_minimal_command() {
        let parsed = invocation(&["introspect"], &Env::default());
        assert_eq!(parsed.spec.name, "introspect");
        assert!(parsed.arguments.is_empty());
        assert!(!parsed.json);
        assert_eq!(parsed.broker, DEFAULT_BROKER);
        assert_eq!(parsed.token, DEFAULT_TOKEN);
        assert_eq!(parsed.timeout, COMMAND_TIMEOUT_SECS);
    }

    #[test]
    fn environment_defaults_apply_when_set() {
        let env = Env {
            broker: Some("http://10.0.0.1:9".into()),
            token: Some("sekret".into()),
        };
        let parsed = invocation(&["introspect"], &env);
        assert_eq!(parsed.broker, "http://10.0.0.1:9");
        assert_eq!(parsed.token, "sekret");
    }

    #[test]
    fn explicit_options_beat_environment_defaults() {
        let env = Env {
            broker: Some("http://10.0.0.1:9".into()),
            token: Some("sekret".into()),
        };
        let parsed = invocation(
            &[
                "introspect",
                "--broker=http://x:1",
                "--token",
                "tok",
                "--timeout",
                "7",
                "--json",
            ],
            &env,
        );
        assert_eq!(parsed.broker, "http://x:1");
        assert_eq!(parsed.token, "tok");
        assert_eq!(parsed.timeout, 7);
        assert!(parsed.json);
    }

    #[test]
    fn global_option_errors_are_reported() {
        assert_eq!(
            parse_with(&args(&["--timeout", "soon", "introspect"]), &Env::default())
                .unwrap_err()
                .0,
            "invalid --timeout: soon"
        );
        assert_eq!(
            parse_with(&args(&["--broker"]), &Env::default())
                .unwrap_err()
                .0,
            "missing value for --broker"
        );
        assert_eq!(
            parse_with(&args(&["--json=maybe", "introspect"]), &Env::default())
                .unwrap_err()
                .0,
            "invalid boolean for --json: maybe"
        );
        assert_eq!(
            parse_with(&args(&["--nope"]), &Env::default())
                .unwrap_err()
                .0,
            "unknown option: --nope"
        );
    }

    #[test]
    fn boolean_flags_accept_bare_and_explicit_forms() {
        let parsed = invocation(
            &["close-duplicate-tabs", "--dry-run", "--ignore-query=false"],
            &Env::default(),
        );
        assert_eq!(parsed.arguments["dry_run"], true);
        assert_eq!(parsed.arguments["ignore_query"], false);
        assert!(!invocation(&["introspect", "--json=false"], &Env::default()).json);
        assert_eq!(
            parse_with(
                &args(&["close-duplicate-tabs", "--dry-run=maybe"]),
                &Env::default()
            )
            .unwrap_err()
            .0,
            "invalid boolean for --dry-run: maybe"
        );
    }

    #[test]
    fn integer_and_array_flags_are_typed() {
        let parsed = invocation(
            &["open-tab", "--url", "https://x", "--container-id", "3"],
            &Env::default(),
        );
        assert_eq!(parsed.arguments["container_id"], 3);
        assert_eq!(parsed.arguments["url"], "https://x");

        let parsed = invocation(
            &[
                "move-tabs",
                "--tab-ids",
                "t1,t2",
                "--tab-ids",
                "t3",
                "--workspace",
                "Work",
            ],
            &Env::default(),
        );
        assert_eq!(
            parsed.arguments["tab_ids"],
            serde_json::json!(["t1", "t2", "t3"])
        );

        assert_eq!(
            parse_with(&args(&["open-tab", "--container-id", "x"]), &Env::default())
                .unwrap_err()
                .0,
            "invalid integer for --container-id: x"
        );
        assert_eq!(
            parse_with(&args(&["open-tab", "--url"]), &Env::default())
                .unwrap_err()
                .0,
            "missing value for --url"
        );
    }

    #[test]
    fn rejects_unknown_and_misplaced_arguments() {
        assert_eq!(
            parse_with(&args(&["list-tabs", "--nope"]), &Env::default())
                .unwrap_err()
                .0,
            "unknown option: --nope for command list-tabs"
        );
        assert_eq!(
            parse_with(&args(&["list-tabs", "extra"]), &Env::default())
                .unwrap_err()
                .0,
            "unexpected argument: extra"
        );
        assert_eq!(
            parse_with(&args(&[]), &Env::default()).unwrap_err().0,
            "no command given"
        );
        assert_eq!(
            parse_with(&args(&["nope"]), &Env::default()).unwrap_err().0,
            "unknown command: nope"
        );
    }

    #[test]
    fn raw_params_replace_typed_flags() {
        let parsed = invocation(
            &[
                "list-tabs",
                "--params",
                r#"{"workspace":"Work","includeHidden":false}"#,
            ],
            &Env::default(),
        );
        assert_eq!(parsed.arguments["workspace"], "Work");
        assert_eq!(parsed.arguments["includeHidden"], false);

        assert_eq!(
            parse_with(
                &args(&["list-tabs", "--params", "{}", "--workspace", "x"]),
                &Env::default()
            )
            .unwrap_err()
            .0,
            "use either --params or typed flags, not both"
        );
        assert!(
            parse_with(&args(&["list-tabs", "--params", "{oops"]), &Env::default())
                .unwrap_err()
                .0
                .starts_with("invalid --params JSON: ")
        );
        assert_eq!(
            parse_with(&args(&["list-tabs", "--params", "[1]"]), &Env::default())
                .unwrap_err()
                .0,
            "--params must be a JSON object"
        );
    }

    #[test]
    fn help_is_context_sensitive() {
        let global = parse_with(&args(&["--help"]), &Env::default()).unwrap();
        assert!(global
            .help_text()
            .expect("global help")
            .contains("COMMANDS"));
        assert!(global.invocation().is_none());
        let command = parse_with(&args(&["list-tabs", "-h"]), &Env::default()).unwrap();
        assert!(command
            .help_text()
            .expect("command help")
            .contains("zen-cli list-tabs"));
    }

    #[test]
    fn split_option_handles_both_forms() {
        assert_eq!(split_option("--json"), ("--json".to_string(), None));
        assert_eq!(
            split_option("--json=false"),
            ("--json".to_string(), Some("false".to_string()))
        );
    }

    #[test]
    fn value_errors_and_explicit_true() {
        assert_eq!(
            parse_with(&args(&["--token"]), &Env::default())
                .unwrap_err()
                .0,
            "missing value for --token"
        );
        assert_eq!(
            parse_with(&args(&["--params"]), &Env::default())
                .unwrap_err()
                .0,
            "missing value for --params"
        );
        assert_eq!(
            parse_with(&args(&["--timeout"]), &Env::default())
                .unwrap_err()
                .0,
            "missing value for --timeout"
        );
        assert!(invocation(&["introspect", "--json=true"], &Env::default()).json);
        assert!(parse_with(&args(&["introspect"]), &Env::default())
            .unwrap()
            .help_text()
            .is_none());
        assert_eq!(CliError("boom".to_string()).to_string(), "boom");
    }

    #[test]
    fn parse_uses_the_process_environment() {
        // No env mutation here: just prove the wrapper delegates.
        assert_eq!(
            parse(&args(&["ping"])).unwrap_err().0,
            "unknown command: ping"
        );
    }
}
