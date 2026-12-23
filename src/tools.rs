//! The public tool catalog.
//!
//! This module is the single source of truth for the externally visible
//! contract: command names, descriptions and hand-written JSON schemas. They
//! are byte-for-byte identical to the legacy Python server's `TOOLS` table,
//! including property order (which is visible on the wire).
//!
//! Schemas are built on demand: a normal CLI invocation only constructs the
//! schema of the one command it runs, while `--help` materializes the whole
//! catalog.
//!
//! ```
//! use zen_cli::tools::{find_by_cli_name, tool_specs};
//! assert_eq!(tool_specs().len(), 10);
//! assert_eq!(find_by_cli_name("list-tabs").unwrap().name, "list_tabs");
//! ```

use serde_json::{json, Map, Value};
use std::sync::LazyLock;

/// One tool definition.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSpec {
    /// Tool name used on the wire and as the broker command.
    pub name: &'static str,
    /// Human-readable description shown to users and clients.
    pub description: &'static str,
    /// JSON Schema for the tool arguments.
    pub input_schema: Map<String, Value>,
}

/// Schema builder for one command.
type SchemaBuilder = fn() -> Map<String, Value>;

/// One catalog entry: identity plus how to build its schema on demand.
struct ToolEntry {
    name: &'static str,
    description: &'static str,
    schema: SchemaBuilder,
}

impl ToolEntry {
    fn build(&self) -> ToolSpec {
        ToolSpec {
            name: self.name,
            description: self.description,
            input_schema: (self.schema)(),
        }
    }
}

/// Build the legacy `_schema()` helper: an object schema with optional
/// properties and required list, always open to additional properties.
/// Insertion order is the wire order.
fn schema(properties: Value, required: &[&str]) -> Map<String, Value> {
    let mut schema = Map::new();
    schema.insert("type".to_string(), json!("object"));
    schema.insert("properties".to_string(), properties);
    schema.insert("required".to_string(), json!(required));
    schema.insert("additionalProperties".to_string(), json!(true));
    schema
}

fn empty_schema() -> Map<String, Value> {
    schema(json!({}), &[])
}

fn list_tabs_schema() -> Map<String, Value> {
    schema(
        json!({
            "workspace": {"type": "string", "description": "Workspace uuid or name; omit for all workspaces."},
            "includeHidden": {"type": "boolean", "default": true},
            "includeEssentials": {"type": "boolean", "default": false},
        }),
        &[],
    )
}

fn get_workspace_tabs_schema() -> Map<String, Value> {
    schema(
        json!({
            "workspace": {"type": "string", "description": "Workspace uuid or name."},
        }),
        &["workspace"],
    )
}

fn close_duplicate_tabs_schema() -> Map<String, Value> {
    schema(
        json!({
            "dry_run": {"type": "boolean", "default": true},
            "workspace": {"type": "string", "description": "Limit to a workspace (uuid or name)."},
            "ignore_query": {"type": "boolean", "default": false,
                             "description": "Treat URLs differing only in query string as duplicates."},
            "ignore_fragment": {"type": "boolean", "default": true},
            "strip_tracking": {"type": "boolean", "default": true,
                               "description": "Strip common tracking query parameters before comparison."},
            "container_sensitive": {"type": "boolean", "default": true,
                                    "description": "Only compare tabs in the same container."},
        }),
        &[],
    )
}

fn move_tabs_schema() -> Map<String, Value> {
    schema(
        json!({
            "tab_ids": {
                "type": "array",
                "items": {"type": "string"},
                "description": "Tab ids from list_tabs.",
            },
            "workspace": {"type": "string", "description": "Destination workspace uuid or name."},
        }),
        &["tab_ids", "workspace"],
    )
}

fn activate_workspace_schema() -> Map<String, Value> {
    schema(
        json!({
            "workspace": {"type": "string"},
        }),
        &["workspace"],
    )
}

fn open_tab_schema() -> Map<String, Value> {
    schema(
        json!({
            "url": {"type": "string"},
            "workspace": {"type": "string"},
            "container_id": {"type": "integer", "description": "userContextId, e.g. 1, 2, 3."},
            "in_background": {"type": "boolean", "default": false},
        }),
        &["url"],
    )
}

fn close_tab_schema() -> Map<String, Value> {
    schema(
        json!({
            "tab_id": {"type": "string"},
        }),
        &["tab_id"],
    )
}

/// The catalog, in wire order (the order is part of the visible contract).
static ENTRIES: &[ToolEntry] = &[
    ToolEntry {
        name: "introspect",
        description: "Inspect the running Zen browser internals: available workspace globals and methods, tab attributes, workspaces and tab counts. Use this first if a command reports an unsupported operation.",
        schema: empty_schema,
    },
    ToolEntry {
        name: "get_active_workspace",
        description: "Return the currently active workspace (space).",
        schema: empty_schema,
    },
    ToolEntry {
        name: "list_workspaces",
        description: "List all Zen workspaces with ids, names and containers.",
        schema: empty_schema,
    },
    ToolEntry {
        name: "list_tabs",
        description: "List tabs across ALL workspaces, including tabs hidden in inactive workspaces. Each tab has a stable id to use with move_tabs / close_tab.",
        schema: list_tabs_schema,
    },
    ToolEntry {
        name: "get_workspace_tabs",
        description: "List the tabs belonging to one workspace (uuid or name).",
        schema: get_workspace_tabs_schema,
    },
    ToolEntry {
        name: "close_duplicate_tabs",
        description: "Find duplicate tabs by normalized URL and container, across all workspaces or in one workspace. Defaults to a dry run; set dry_run=false to actually close the newer duplicates.",
        schema: close_duplicate_tabs_schema,
    },
    ToolEntry {
        name: "move_tabs",
        description: "Move tabs into a workspace without switching to it.",
        schema: move_tabs_schema,
    },
    ToolEntry {
        name: "activate_workspace",
        description: "Switch the browser window to a workspace (uuid or name).",
        schema: activate_workspace_schema,
    },
    ToolEntry {
        name: "open_tab",
        description: "Open a URL and optionally assign it to a workspace.",
        schema: open_tab_schema,
    },
    ToolEntry {
        name: "close_tab",
        description: "Close a tab by its stable id (works for hidden tabs too).",
        schema: close_tab_schema,
    },
];

fn build_specs() -> Vec<ToolSpec> {
    ENTRIES.iter().map(ToolEntry::build).collect()
}

/// All tool specs in wire order (the order is part of the visible contract).
pub fn tool_specs() -> &'static [ToolSpec] {
    static SPECS: LazyLock<Vec<ToolSpec>> = LazyLock::new(build_specs);
    &SPECS
}

/// Build only the command matching a CLI subcommand name (kebab-case).
///
/// This is the hot path of a normal CLI invocation: it constructs one schema
/// instead of the whole catalog.
pub fn find_by_cli_name(name: &str) -> Option<ToolSpec> {
    ENTRIES
        .iter()
        .find(|entry| kebab_case(entry.name) == name)
        .map(ToolEntry::build)
}

/// Convert an argument name to the CLI's kebab-case form.
///
/// Handles both legacy styles: snake_case (`dry_run` -> `dry-run`) and
/// camelCase (`includeHidden` -> `include-hidden`).
pub fn kebab_case(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if ch == '_' {
            out.push('-');
        } else if ch.is_ascii_uppercase() {
            if !out.is_empty() && !out.ends_with('-') {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

impl ToolSpec {
    /// Iterate the schema properties as `(argument name, schema)` pairs.
    pub fn flags(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.input_schema
            .get("properties")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|properties| properties.iter())
            .map(|(key, schema)| (key.as_str(), schema))
    }

    /// Find a schema property by its kebab-case CLI flag name.
    pub fn find_flag(&self, flag: &str) -> Option<(&str, &Value)> {
        self.flags().find(|(key, _)| kebab_case(key) == flag)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// Test oracle: resolve a tool by name.
    fn spec(name: &str) -> &'static ToolSpec {
        tool_specs().iter().find(|spec| spec.name == name).unwrap()
    }

    #[test]
    fn preserves_the_legacy_tool_order() {
        let names: Vec<&str> = tool_specs().iter().map(|spec| spec.name).collect();
        assert_eq!(
            names,
            [
                "introspect",
                "get_active_workspace",
                "list_workspaces",
                "list_tabs",
                "get_workspace_tabs",
                "close_duplicate_tabs",
                "move_tabs",
                "activate_workspace",
                "open_tab",
                "close_tab",
            ]
        );
    }

    #[test]
    fn names_are_unique_and_resolvable() {
        let mut seen = HashSet::new();
        for tool in tool_specs() {
            assert!(seen.insert(tool.name), "duplicate tool name {}", tool.name);
            assert_eq!(spec(tool.name).name, tool.name);
        }
        assert!(tool_specs().iter().all(|tool| tool.name != "no_such_tool"));
    }

    #[test]
    fn finds_a_single_command_lazily() {
        let found = find_by_cli_name("close-duplicate-tabs").unwrap();
        assert_eq!(found.name, "close_duplicate_tabs");
        assert_eq!(found.input_schema.get("type"), Some(&json!("object")));
        assert_eq!(found.flags().count(), 6);
        assert!(find_by_cli_name("no-such-command").is_none());
    }

    #[test]
    fn every_schema_is_an_open_object_schema() {
        for spec in tool_specs() {
            let schema = &spec.input_schema;
            assert_eq!(schema.get("type"), Some(&json!("object")), "{}", spec.name);
            assert_eq!(
                schema.get("additionalProperties"),
                Some(&json!(true)),
                "{}",
                spec.name
            );
            let properties = schema.get("properties").unwrap();
            assert!(properties.is_object(), "{}", spec.name);
            let required = schema
                .get("required")
                .unwrap()
                .as_array()
                .expect("required array");
            for name in required {
                let name = name.as_str().expect("required entry is a string");
                assert!(
                    properties.get(name).is_some(),
                    "{} requires unknown {name}",
                    spec.name
                );
            }
        }
    }

    #[test]
    fn empty_schema_matches_the_legacy_helper() {
        assert_eq!(
            to_compact(&Value::Object(tool_specs()[0].input_schema.clone())),
            r#"{"type":"object","properties":{},"required":[],"additionalProperties":true}"#
        );
    }

    #[test]
    fn list_tabs_schema_keeps_property_order() {
        let spec = spec("list_tabs");
        assert_eq!(
            to_compact(&Value::Object(spec.input_schema.clone())),
            r#"{"type":"object","properties":{"workspace":{"type":"string","description":"Workspace uuid or name; omit for all workspaces."},"includeHidden":{"type":"boolean","default":true},"includeEssentials":{"type":"boolean","default":false}},"required":[],"additionalProperties":true}"#
        );
    }

    #[test]
    fn kebab_case_maps_the_cli_names() {
        assert_eq!(kebab_case("get_active_workspace"), "get-active-workspace");
        assert_eq!(kebab_case("includeHidden"), "include-hidden");
        assert_eq!(kebab_case("dry_run"), "dry-run");
        assert_eq!(kebab_case("Hidden"), "hidden");
        assert_eq!(kebab_case("a_Hidden"), "a-hidden");
        assert_eq!(kebab_case(""), "");
    }

    #[test]
    fn flags_lookup_by_kebab_name() {
        let spec = spec("list_tabs");
        let flags: Vec<&str> = spec.flags().map(|(key, _)| key).collect();
        assert_eq!(flags, ["workspace", "includeHidden", "includeEssentials"]);
        assert_eq!(
            spec.find_flag("include-hidden").map(|(key, _)| key),
            Some("includeHidden")
        );
        assert!(spec.find_flag("nope").is_none());

        let bare = ToolSpec {
            name: "bare",
            description: "d",
            input_schema: serde_json::Map::new(),
        };
        assert_eq!(bare.flags().count(), 0);
        assert!(bare.find_flag("x").is_none());

        let not_object = ToolSpec {
            name: "odd",
            description: "d",
            input_schema: serde_json::json!({"properties": [1, 2]})
                .as_object()
                .unwrap()
                .clone(),
        };
        assert_eq!(not_object.flags().count(), 0);
    }

    fn to_compact(value: &Value) -> String {
        crate::pyjson::to_compact(value)
    }
}
