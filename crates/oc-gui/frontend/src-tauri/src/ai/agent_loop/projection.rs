//! Snapshot the eligible schemas once per turn. A lookup changes what the
//! provider sees, never the grant that dispatch checks for every operation.
use super::{READ_TOOLCALL, wire};
use crate::{
    ai::{self, ToolSpec},
    tool_registry::{self, ToolId},
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) const LOOKUP: &str = "lookup_tools";
const WINDOW: usize = 4;
const DEFAULT: &[ToolId] = &[
    ToolId::ClipQuery,
    ToolId::ClipEdit,
    ToolId::ProjectExtract,
    ToolId::EditSubtree,
    ToolId::ProjectInsert,
    ToolId::AuditionRange,
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    names: Vec<String>,
    op: Option<String>,
}

struct Schema {
    spec: ToolSpec,
    tokens: u64,
}

impl Schema {
    fn new(spec: ToolSpec) -> Self {
        Self {
            tokens: ai::sessions::tool_tokens(&spec),
            spec,
        }
    }
}

/// Keep the frequent member and point edits immediately available. Select exact
/// alternatives from the same schema that checks dispatch. The registry and
/// terminal always retain the full schema. Unknown shapes stay fully visible.
fn resident_edit(full: &ToolSpec) -> Option<ToolSpec> {
    let mut parameters = full.parameters.clone();
    let definitions = parameters.as_object_mut()?.remove("definitions")?;
    let mut direct = Vec::new();
    let mut listed = std::collections::BTreeSet::new();
    for (key, common) in [
        (
            "EventTransform",
            &["scale_velocity", "set_pitch", "replace_event"][..],
        ),
        ("PointTransform", &["set_value", "insert", "delete"][..]),
    ] {
        for variant in definitions.get(key)?.get("oneOf")?.as_array()? {
            let op = variant.pointer("/properties/op/enum/0")?.as_str()?;
            if common.contains(&op) {
                direct.push(variant.clone());
                listed.insert(op);
            }
        }
    }
    if direct.is_empty() {
        return None;
    }
    let properties = parameters.get_mut("properties")?;
    properties
        .pointer_mut("/op/enum")?
        .as_array_mut()?
        .retain(|op| op != "batch");
    // The flattened edit schema also owns the batch vocabulary. Keep names
    // discoverable when the full parameter sets are deferred to lookup.
    let mut more = Vec::new();
    for variant in properties.pointer("/changes/items/oneOf")?.as_array()? {
        let op = variant.pointer("/properties/op/enum/0")?.as_str()?;
        if listed.insert(op) {
            more.push(op);
        }
    }
    let deferred = more.join(", ");
    *properties.pointer_mut("/changes/items/oneOf")? = Value::Array(direct);
    properties
        .get_mut("changes")?
        .as_object_mut()?
        .remove("description");
    Some(ToolSpec {
        name: full.name.clone(),
        description: format!(
            "Apply ordered changes to selected events. For batch edits and {deferred} use lookup_tools with names=[\"edit\"] and optional op, e.g. move_range."
        ),
        parameters,
    })
}

pub(crate) struct Projection {
    persistent: Vec<Schema>,
    deferred: Vec<Schema>,
    recent: Vec<usize>,
    focused: Option<Schema>,
}

impl Projection {
    pub(crate) fn new(selection: Option<&[String]>, clips: bool) -> Self {
        let available = wire::offered_tool_specs(selection, true, clips);
        Self::from_specs(available, clips, ai::toolsets::clip_resident())
    }

    fn from_specs(tools: Vec<ToolSpec>, clips: bool, resident: Option<&[String]>) -> Self {
        let (mut persistent, mut deferred): (Vec<_>, Vec<_>) =
            tools.into_iter().map(Schema::new).partition(|tool| {
                let name = &tool.spec.name;
                !clips
                    || name == READ_TOOLCALL
                    || resident.map_or_else(
                        || ToolId::parse(name).is_some_and(|id| DEFAULT.contains(&id)),
                        |names| names.contains(name),
                    )
            });
        if clips
            && let Some(entry) = persistent
                .iter_mut()
                .find(|item| item.spec.name == ToolId::ClipEdit.name())
            && let Some(short) = resident_edit(&entry.spec)
        {
            deferred.push(std::mem::replace(entry, Schema::new(short)));
        }
        if !deferred.is_empty() {
            let directory = tool_registry::directory(
                deferred
                    .iter()
                    .filter_map(|tool| ToolId::parse(&tool.spec.name)),
            );
            persistent.push(Schema::new(ToolSpec {
                name: LOOKUP.into(),
                description: format!("Load 1–{WINDOW} operation schemas by exact name for the next request. Use the returned tools normally. Only the last {WINDOW} extra tools stay loaded in this turn. For one query or edit variant, pass one name and op such as move_range or transform_points.insert. The next successful lookup clears this focus. No operation is executed.\n{directory}"),
                parameters: json!({
                    "type":"object","properties":{"names":{"type":"array","minItems":1,
                        "maxItems":WINDOW,"items":{"type":"string"}}, "op":{"type":"string"}},
                    "required":["names"],"additionalProperties":false
                }),
            }));
        }
        Self {
            persistent,
            deferred,
            recent: Vec::new(),
            focused: None,
        }
    }

    fn visible(&self) -> impl Iterator<Item = &Schema> {
        // An expanded schema shadows its compact counterpart until eviction.
        self.persistent
            .iter()
            .filter(|entry| {
                !self
                    .recent
                    .iter()
                    .any(|&i| self.deferred[i].spec.name == entry.spec.name)
            })
            .chain(self.recent.iter().map(|&index| &self.deferred[index]))
            .filter(|entry| {
                self.focused
                    .as_ref()
                    .is_none_or(|one| one.spec.name != entry.spec.name)
            })
            .chain(self.focused.iter())
    }

    pub(super) fn tokens(&self) -> u64 {
        self.visible().map(|entry| entry.tokens).sum()
    }

    pub(crate) fn specs(&self) -> Vec<ToolSpec> {
        self.visible().map(|entry| entry.spec.clone()).collect()
    }

    /// This goes in session metadata. Evicting a schema cannot revoke a tool
    /// in an attached client or announce a change of the user's permissions.
    pub(super) fn available_names(&self) -> Vec<String> {
        let mut names: Vec<_> = self
            .persistent
            .iter()
            .chain(&self.deferred)
            .filter(|entry| entry.spec.name != LOOKUP)
            .map(|entry| entry.spec.name.clone())
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    pub(crate) fn lookup(
        &mut self,
        args: Value,
        text_protocol: bool,
    ) -> Result<Value, &'static str> {
        let invalid = "Request one to four exact names from the available tool directory.";
        if !args["names"]
            .as_array()
            .is_some_and(|names| (1..=WINDOW).contains(&names.len()))
            || !self.persistent.iter().any(|s| s.spec.name == LOOKUP)
        {
            return Err(invalid);
        }
        let request: Request = serde_json::from_value(args).map_err(|_| invalid)?;
        if let Some(op) = request.op {
            let [name] = request.names.as_slice() else {
                return Err(invalid);
            };
            // Resolve against the offered set, even if an earlier lookup hid
            // the compact form. No catalog-wide lookup can expand this grant.
            let source = self
                .deferred
                .iter()
                .chain(&self.persistent)
                .find(|s| s.spec.name == *name)
                .ok_or(invalid)?;
            let one=tool_registry::operation::project(ToolId::parse(name).ok_or(invalid)?,&source.spec.parameters,&op)
                .ok_or("Choose a query or edit operation. Qualify ambiguous names, e.g. batch.insert or transform_points.insert.")?;
            let spec = ToolSpec {
                name: name.clone(),
                description: one.description,
                parameters: one.schema,
            };
            let mut result = json!({"loaded":request.names,"op":op,"example":one.example});
            if text_protocol {
                result["tools"] = json!([{"name":spec.name,"description":spec.description,"inputSchema":spec.parameters}]);
            }
            self.recent.retain(|&i| self.deferred[i].spec.name != *name);
            if self.recent.len() == WINDOW {
                self.recent.remove(0);
            }
            self.focused = Some(Schema::new(spec));
            return Ok(result);
        }
        // Stage the complete request. An unavailable name must not evict
        // or install any other schema in a partially valid lookup.
        let mut next = self.recent.clone();
        for name in &request.names {
            let Some(index) = self.deferred.iter().position(|s| s.spec.name == *name) else {
                if name != LOOKUP && self.persistent.iter().any(|s| s.spec.name == *name) {
                    continue;
                }
                return Err(invalid);
            };
            next.retain(|&i| i != index);
            next.push(index);
        }
        next.drain(..next.len().saturating_sub(WINDOW));
        self.focused = None;
        self.recent = next;
        let mut result = json!({"loaded": request.names});
        // Text-only adapters may not serialize native function declarations.
        if text_protocol {
            let schemas: Vec<_> = self
                .visible()
                .map(|entry| &entry.spec)
                .filter(|spec| request.names.contains(&spec.name))
                .map(|spec| {
                    json!({"name":spec.name,"description":spec.description,
                    "inputSchema":spec.parameters})
                })
                .collect();
            result["tools"] = json!(schemas);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focused_lookup_is_temporary_and_preserves_the_grants_on_rejection() {
        let mut deck = Projection::new(None, true);
        let original = deck.specs();
        let grants = deck.available_names();
        let reply = deck
            .lookup(json!({"names":["edit"],"op":"move_range"}), true)
            .unwrap();
        assert_eq!(reply["example"]["changes"][0]["op"], "move_range");
        let spec = &reply["tools"][0];
        assert_eq!(
            spec["inputSchema"]["properties"]["changes"]["items"]["properties"]["op"]["enum"],
            json!(["move_range"])
        );
        assert!(spec["inputSchema"].get("definitions").is_none());
        let visible = deck.specs();
        assert_eq!(visible.iter().filter(|s| s.name == "edit").count(), 1);
        for bad in [
            json!({"names":["edit"],"op":"insert"}),
            json!({"names":["edit","query"],"op":"move_range"}),
            json!({"names":["plugins_open_gui"],"op":"move_range"}),
        ] {
            assert!(deck.lookup(bad, false).is_err());
            assert_eq!(visible, deck.specs());
        }
        let query = deck
            .lookup(json!({"names":["query"],"op":"preset_check"}), false)
            .unwrap();
        assert!(query.get("tools").is_none());
        assert!(query["example"].get("preset").is_some());
        assert_eq!(grants, deck.available_names());
        deck.lookup(json!({"names":["query"]}), false).unwrap();
        assert_eq!(original, deck.specs());
    }

    #[test]
    fn full_edit_schema_shadows_only_the_resident_copy_until_eviction() {
        let mut deck = Projection::new(None, true);
        let full = wire::offered_tool_specs(None, true, true)
            .into_iter()
            .find(|s| s.name == "edit")
            .unwrap();
        let original = deck.specs();
        let edit = original.iter().find(|s| s.name == "edit").unwrap();
        let short = &edit.parameters;
        assert!(edit.description.contains("humanize") && edit.description.contains("lookup_tools"));
        for op in [
            "make_preset_unique",
            "copy_preset",
            "move_range",
            "duplicate_range",
            "insert_bars",
            "delete_bars",
        ] {
            assert!(edit.description.contains(op), "missing deferred edit {op}");
        }
        assert!(short.get("definitions").is_none());
        assert!(short.to_string().contains("set_pitch"));
        assert!(!short.to_string().contains("stretch_time"));
        assert!(ai::sessions::tool_tokens(edit) < ai::sessions::tool_tokens(&full));
        let before = deck.available_names();
        assert!(
            deck.lookup(json!({"names":["edit","not_a_tool"]}), false)
                .is_err()
        );
        assert_eq!(deck.specs(), original);
        let response = deck.lookup(json!({"names":["edit"]}), true).unwrap();
        assert_eq!(response["tools"][0]["inputSchema"], full.parameters);
        let visible = deck.specs();
        assert_eq!(visible.iter().filter(|s| s.name == "edit").count(), 1);
        assert!(visible.contains(&full));
        assert_eq!(
            deck.tokens(),
            visible.iter().map(ai::sessions::tool_tokens).sum::<u64>()
        );
        deck.lookup(
            json!({"names":["audio_compare","project_get","clip_operation","project_validate"]}),
            false,
        )
        .unwrap();
        assert_eq!(deck.specs().iter().find(|s| s.name == "edit"), Some(edit));
        assert_eq!(before, deck.available_names());
    }

    #[test]
    fn pinned_tools_preserve_grants_and_recent_schemas_are_bounded() {
        let all = wire::offered_tool_specs(None, true, true);
        let mut deck = Projection::from_specs(
            all,
            true,
            Some(&["query".into(), "plugins_open_gui".into()]),
        );
        let grants = deck.available_names();
        assert_eq!(grants, wire::offered_tool_names(None, true));
        let original = deck.specs();
        assert_eq!(original.len(), 3);
        assert!(original.iter().any(|spec| spec.name == "query"));
        let catalog = &original
            .iter()
            .find(|spec| spec.name == LOOKUP)
            .unwrap()
            .description;
        assert!(catalog.contains("audio_compare") && !catalog.contains("plugins_open_gui"));
        for invalid in [
            json!({"names":[]}),
            json!({"names":["edit","plugins_open_gui"]}),
            json!({"names":["edit"],"arguments":{}}),
            json!({"names":["a","b","c","d","e"]}),
        ] {
            assert!(deck.lookup(invalid, false).is_err());
            assert_eq!(deck.specs(), original);
        }
        deck.lookup(
            json!({"names":["project_get","audio_compare","edit","project_extract"]}),
            false,
        )
        .unwrap();
        deck.lookup(
            json!({"names":["audio_compare","audio_compare","project_insert"]}),
            false,
        )
        .unwrap();
        let visible = deck.specs();
        assert_eq!(visible.len(), original.len() + WINDOW);
        assert!(!visible.iter().any(|s| s.name == "project_get"));
        assert_eq!(deck.available_names(), grants);
        assert_eq!(
            deck.tokens(),
            visible.iter().map(ai::sessions::tool_tokens).sum::<u64>()
        );
    }
}
