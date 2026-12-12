//! The tools in groups, so a client is not handed all of them at once.
//!
//! Every tool's description goes into the model's context with the tool list,
//! and with them all that is tens of thousands of tokens before any work is
//! done. So `tools/list` gives the core tools (reading the project, looking
//! at it, editing, files and items, undo and checkpoints) and `load_tools`,
//! which adds a group on request and tells the client the list has changed.
//! A tool in a group that is not loaded still answers if it is called by
//! name: the groups only shape what is listed.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::{blast, edit, failed, files, items, jobs, ok, planning, production, read, solids, style, survey, view};
use crate::app::App;

/// The tools listed whatever is loaded.
fn core() -> Vec<Value> {
    let mut tools = read::definitions();
    tools.extend(view::definitions());
    tools.extend(edit::definitions());
    tools.extend(items::definitions());
    tools.extend(files::definitions());
    tools.extend(jobs::definitions().into_iter().filter(|tool| tool["name"] == "get_tasks"));
    tools.push(load_tools_definition());
    tools
}

fn design() -> Vec<Value> {
    let mut tools = super::objects::definitions();
    tools.extend(super::pit_design::definitions());
    tools
}

fn surfaces() -> Vec<Value> {
    jobs::definitions().into_iter().filter(|tool| tool["name"] != "get_tasks").collect()
}

fn planning_tools() -> Vec<Value> {
    let mut tools = solids::definitions();
    tools.extend(planning::definitions());
    tools
}

/// A group of tools `load_tools` adds.
struct Group {
    name: &'static str,
    about: &'static str,
    tools: fn() -> Vec<Value>,
}

const GROUPS: [Group; 7] = [
    Group {
        name: "design",
        about: "drawing and editing design objects: move, offset, batters and berms, explode, insert points, drape; designing pits and dumps bench by bench, with their haul ramps",
        tools: design,
    },
    Group {
        name: "surfaces",
        about: "building and cutting surfaces, contours, solids, point cloud surfaces, block model estimation",
        tools: surfaces,
    },
    Group {
        name: "display",
        about: "colours and styles of surfaces, block models and drillholes, draped rasters, display options",
        tools: style::definitions,
    },
    Group {
        name: "planning",
        about: "the Planning setup's solids and reserves, and pit optimisation scenarios",
        tools: planning_tools,
    },
    Group {
        name: "schedule",
        about: "the production schedule and haul network, its report and video",
        tools: production::definitions,
    },
    Group {
        name: "blasting",
        about: "drill patterns, initiation, tie-ins and charging",
        tools: blast::definitions,
    },
    Group {
        name: "survey",
        about: "coordinate systems, reference surfaces and points, geophysics, rain simulation",
        tools: survey::definitions,
    },
];

fn load_tools_definition() -> Value {
    let groups: Vec<String> = GROUPS.iter().map(|group| format!("{} ({})", group.name, group.about)).collect();
    json!({
        "name": "load_tools",
        "title": "Load more tools",
        "description": format!(
            "Add a group of tools to those listed, for work the ones listed do not cover. The groups: {}. Loads what is asked for and answers with the names of the tools added; the tool list then includes them, with their schemas.",
            groups.join("; ")
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "groups": {
                    "type": "array",
                    "items": { "type": "string", "enum": GROUPS.iter().map(|group| group.name).chain(["all"]).collect::<Vec<_>>() },
                    "description": "The groups to load; all loads every group.",
                },
                "schemas": { "type": "boolean", "description": "Answer with each added tool's description and schema too, for a client that does not fetch the tool list again when told it changed. False if left out: the names only." },
            },
            "required": ["groups"],
            "additionalProperties": false,
        },
        "annotations": { "readOnlyHint": true },
    })
}

/// The tools `tools/list` gives with `loaded` loaded.
///
/// Each is marked to be loaded as it is listed. A client may hold back an
/// MCP server's tools until the model searches for them (Claude Code's tool
/// search does), which would cost a round trip for every tool and undo what
/// `load_tools` is for: the groups already keep the list short, so what is
/// listed is meant to be callable at once.
pub(super) fn listed(loaded: &BTreeSet<&'static str>) -> Vec<Value> {
    let mut tools = core();
    for group in GROUPS.iter().filter(|group| loaded.contains(group.name)) {
        tools.extend((group.tools)());
    }
    for tool in &mut tools {
        tool["_meta"] = json!({ "anthropic/alwaysLoad": true });
    }
    tools
}

/// The definition of the tool named `name`, loaded or not.
pub(super) fn definition(name: &str) -> Option<Value> {
    core().into_iter().chain(GROUPS.iter().flat_map(|group| (group.tools)())).find(|tool| tool["name"] == name)
}

/// Why `arguments` cannot be what a call of `name` meant, when the arguments
/// its schema requires are missing: said up front, and saying when none came
/// at all, which is a client that sent the call before it knew the tool's
/// schema (one just loaded), rather than one that left a value out.
pub(super) fn missing_arguments(name: &str, arguments: &Value) -> Option<String> {
    let tool = definition(name)?;
    let missing: Vec<&str> = tool["inputSchema"]["required"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .filter(|key| arguments.get(*key).is_none())
        .collect();
    if missing.is_empty() {
        return None;
    }
    let empty = arguments.as_object().is_none_or(serde_json::Map::is_empty);
    Some(if empty {
        format!(
            "No arguments arrived with this call of {name}, which needs {}. If they were given, the client sent the call before it had the tool's schema (a tool just loaded with load_tools): call it again.",
            missing.join(", ")
        )
    } else {
        format!("{name} needs {}, which did not arrive with this call.", missing.join(", "))
    })
}

/// Whether the tool named `name` only reads, as its `readOnlyHint` says,
/// loaded or not. A name no tool has reads nothing.
pub(super) fn reads_only(name: &str) -> bool {
    core()
        .into_iter()
        .chain(GROUPS.iter().flat_map(|group| (group.tools)()))
        .find(|tool| tool["name"] == name)
        .is_none_or(|tool| tool["annotations"]["readOnlyHint"].as_bool().unwrap_or(false))
}

impl App<'_> {
    /// The tools as `tools/list` gives them now.
    pub(crate) fn mcp_listed_tools(&self) -> Vec<Value> {
        listed(&self.mcp_loaded_groups)
    }

    /// A client has (re)connected: it starts from the core tools.
    pub(crate) fn reset_mcp_tool_groups(&mut self) {
        self.mcp_loaded_groups.clear();
    }

    pub(super) fn mcp_load_tools(&mut self, arguments: &Value) -> Value {
        let Some(asked) = arguments["groups"].as_array() else {
            return failed("Give the groups to load.");
        };
        let mut wanted = BTreeSet::new();
        for name in asked.iter().filter_map(Value::as_str) {
            if name == "all" {
                wanted.extend(GROUPS.iter().map(|group| group.name));
                continue;
            }
            match GROUPS.iter().find(|group| group.name == name) {
                Some(group) => {
                    wanted.insert(group.name);
                }
                None => return failed(format!("There is no group {name}. They are {}.", GROUPS.map(|group| group.name).join(", "))),
            }
        }
        let added: Vec<&'static str> = wanted.difference(&self.mcp_loaded_groups).copied().collect();
        self.mcp_loaded_groups.extend(added.iter().copied());
        if !added.is_empty() {
            self.mcp_outbox.push(json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" }));
        }
        // Names only: the client fetches the list again on the notice, and
        // the schemas of a whole group run to tens of thousands of tokens,
        // which a client that keeps results in context pays for twice. A
        // client that does not refetch asks for them with schemas.
        let tools = GROUPS.iter().filter(|group| added.contains(&group.name)).flat_map(|group| (group.tools)());
        let added_tools: Vec<Value> = if arguments["schemas"].as_bool().unwrap_or(false) {
            tools
                .map(|tool| json!({ "name": tool["name"], "description": tool["description"], "inputSchema": tool["inputSchema"] }))
                .collect()
        } else {
            tools.map(|tool| tool["name"].clone()).collect()
        };
        ok(&json!({
            "loaded": self.mcp_loaded_groups.iter().collect::<Vec<_>>(),
            "added": added_tools,
        }))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{missing_arguments, reads_only};

    #[test]
    fn says_when_required_arguments_did_not_arrive() {
        let none = missing_arguments("style_drillholes", &json!({})).expect("id is required");
        assert!(none.contains("No arguments arrived"), "{none}");
        let some = missing_arguments("set_visibility", &json!({ "kind": "surface", "id": 1 })).expect("visible is required");
        assert!(some.contains("visible"), "{some}");
        assert!(missing_arguments("set_visibility", &json!({ "items": [], "visible": true })).is_none());
        assert!(missing_arguments("get_project", &json!({})).is_none());
        assert!(missing_arguments("no_such_tool", &json!({})).is_none());
    }

    #[test]
    fn only_changes_count_as_work() {
        assert!(reads_only("get_project"));
        assert!(reads_only("render_view"));
        assert!(reads_only("get_tasks"));
        assert!(reads_only("load_tools"));
        assert!(!reads_only("add_objects"));
        assert!(!reads_only("show_in_window"));
        assert!(!reads_only("design_benches"));
        assert!(reads_only("no_such_tool"));
    }
}
