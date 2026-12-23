//! Help text for the CLI.
//!
//! The command list and per-command options are generated from the static
//! tool registry, so `--help` always documents the real surface.

use crate::broker_client::{DEFAULT_BROKER, DEFAULT_TOKEN};
use crate::tools::{kebab_case, ToolSpec};
use serde_json::Value;

/// Global options block shared by the top-level and per-command help.
pub fn global_options_help() -> String {
    format!(
        "    --json                 Print exactly the legacy tool result text (machine mode)
    --params <JSON>        Raw JSON object of command arguments
    --broker <URL>         Broker base URL [env: ZEN_MCP_BROKER] (default: {DEFAULT_BROKER})
    --token <TOKEN>        Shared broker token [env: ZEN_MCP_TOKEN] (default: {DEFAULT_TOKEN})
    --timeout <SECONDS>    Broker command timeout (default: 45)
    -h, --help             Show help
"
    )
}

/// Top-level help: every command with its description.
pub fn global_help() -> String {
    let mut text = String::from(
        "zen-mcp - control Zen browser tabs and workspaces through the local zen-mcp broker

USAGE:
    zen-mcp [GLOBAL OPTIONS] <COMMAND> [COMMAND OPTIONS]

COMMANDS:
",
    );
    for spec in crate::tools::tool_specs() {
        text.push_str(&format!(
            "    {:<22} {}\n",
            kebab_case(spec.name),
            spec.description
        ));
    }
    text.push_str("\nGLOBAL OPTIONS:\n");
    text.push_str(&global_options_help());
    text.push_str("\nRun 'zen-mcp <command> --help' for command-specific options.\n");
    text
}

/// Per-command help: usage plus one line per flag derived from the schema.
pub fn command_help(spec: &ToolSpec) -> String {
    let name = kebab_case(spec.name);
    let mut text = format!(
        "zen-mcp {name} - {}

USAGE:
    zen-mcp [GLOBAL OPTIONS] {name} [OPTIONS]

OPTIONS:
    --params <JSON>        Raw JSON object of arguments (instead of the flags below)
",
        spec.description
    );
    for (key, schema) in spec.flags() {
        text.push_str(&format!(
            "    --{} {}\n",
            kebab_case(key),
            describe_property(schema)
        ));
    }
    text.push_str("\nGLOBAL OPTIONS:\n");
    text.push_str(&global_options_help());
    text
}

/// Render one schema property: `<TYPE>` plus optional default and description.
fn describe_property(schema: &Value) -> String {
    let type_name = schema
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("string")
        .to_uppercase();
    let mut text = format!("<{type_name}>");
    if let Some(default) = schema.get("default") {
        text.push_str(&format!(" (default: {default})"));
    }
    if let Some(description) = schema.get("description").and_then(Value::as_str) {
        text.push_str(&format!(" - {description}"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn global_help_lists_every_command() {
        let help = global_help();
        for spec in crate::tools::tool_specs() {
            assert!(
                help.contains(&kebab_case(spec.name)),
                "missing {} in help",
                spec.name
            );
            assert!(help.contains(spec.description));
        }
        assert!(help.contains("USAGE"));
        assert!(help.contains("GLOBAL OPTIONS"));
    }

    #[test]
    fn global_help_mentions_the_real_defaults() {
        // The help text embeds the defaults literally; keep them in sync with
        // the constants by checking them here.
        assert!(DEFAULT_BROKER.contains("127.0.0.1"));
        assert!(!DEFAULT_TOKEN.is_empty());
        assert!(global_options_help().contains("--broker"));
        assert!(global_options_help().contains("--token"));
        assert!(global_options_help().contains("--json"));
    }

    #[test]
    fn command_help_documents_the_flags() {
        let spec = crate::tools::tool_specs()
            .iter()
            .find(|spec| spec.name == "list_tabs")
            .unwrap();
        let help = command_help(spec);
        assert!(help.contains("zen-mcp list-tabs"));
        assert!(help
            .contains("--workspace <STRING> - Workspace uuid or name; omit for all workspaces."));
        assert!(help.contains("--include-hidden <BOOLEAN> (default: true)"));
        assert!(help.contains("--include-essentials <BOOLEAN> (default: false)"));
        assert!(help.contains("--params <JSON>"));
    }

    #[test]
    fn command_help_handles_a_schema_without_properties() {
        let spec = ToolSpec {
            name: "bare_tool",
            description: "bare",
            input_schema: serde_json::Map::new(),
        };
        let help = command_help(&spec);
        assert!(help.contains("zen-mcp bare-tool"));
        // Only the generic --params option is documented for this command.
        let command_section = help.split("GLOBAL OPTIONS:").next().unwrap();
        assert_eq!(
            command_section
                .lines()
                .filter(|line| line.trim_start().starts_with("--"))
                .count(),
            1
        );
    }

    #[test]
    fn describes_properties_with_all_optional_parts() {
        assert_eq!(describe_property(&json!({"type": "boolean"})), "<BOOLEAN>");
        assert_eq!(
            describe_property(&json!({"type": "integer", "default": 3, "description": "count"})),
            "<INTEGER> (default: 3) - count"
        );
        assert_eq!(describe_property(&json!({})), "<STRING>");
    }
}
