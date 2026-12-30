//! Narrow an already authorized tool. Dispatch still validates against its original schema.
use super::ToolId;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(crate) struct Operation {
    pub schema: Value,
    pub example: Value,
    pub description: String,
}

const NOTES: &str = "clip(line).instrument(voice).range(0q,4q)";
const POINTS: &str = "clip(fade).range(0q,4q)";

/// Read the tag from the registry rather than maintaining another operation index.
fn tag(item: &Value) -> Option<&str> {
    item.pointer("/properties/op/enum/0")?.as_str()
}

fn contains_tag(schema: &Value, op: &str) -> bool {
    schema
        .pointer("/properties/op/enum")
        .and_then(Value::as_array)
        .is_some_and(|ops| ops.iter().any(|v| v == op))
}

fn references(node: &Value, names: &mut BTreeSet<String>) {
    match node {
        Value::Object(map) => {
            if let Some(name) = map
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|path| path.strip_prefix("#/definitions/"))
            {
                names.insert(name.to_owned());
            }
            for child in map.values() {
                references(child, names);
            }
        }
        Value::Array(items) => {
            for child in items {
                references(child, names);
            }
        }
        _ => {}
    }
}

/// Copy only reachable definitions, including nested control types.
fn include_definitions(source: &Value, schema: &mut Value) -> Option<()> {
    let mut pending = BTreeSet::new();
    references(schema, &mut pending);
    let mut kept = serde_json::Map::new();
    while let Some(name) = pending.pop_first() {
        if kept.contains_key(&name) {
            continue;
        }
        let definition = source.get("definitions")?.get(&name)?;
        references(definition, &mut pending);
        kept.insert(name, definition.clone());
    }
    if !kept.is_empty() {
        schema["definitions"] = Value::Object(kept);
    }
    Some(())
}

fn without(value: &Value, omitted: &[&str]) -> Option<Value> {
    let map = value
        .as_object()?
        .iter()
        .filter(|(key, _)| !omitted.contains(&key.as_str()))
        .map(|(key, child)| (key.clone(), child.clone()))
        .collect();
    Some(Value::Object(map))
}

pub(crate) fn project(id: ToolId, full: &Value, path: &str) -> Option<Operation> {
    // Do not duplicate the entire registry of variants to show one item.
    let mut schema = without(full, &["definitions", "properties"])?;
    let mut properties = without(&full["properties"], &["changes"])?;
    if let Some(changes) = full["properties"].get("changes") {
        properties["changes"] = without(changes, &["items"])?;
    }
    schema["properties"] = properties;
    let (op, example, description) = match id {
        ToolId::ClipQuery => query(&mut schema, path)?,
        ToolId::ClipEdit => edit(full, &mut schema, path)?,
        _ => return None,
    };
    if !contains_tag(full, op) {
        return None;
    }
    schema["properties"]["op"]["enum"] = json!([op]);
    include_definitions(full, &mut schema)?;
    Some(Operation {
        schema,
        example,
        description,
    })
}

fn query<'a>(schema: &mut Value, op: &'a str) -> Option<(&'a str, Value, String)> {
    let mut example = json!({"op":op,"selector":"project"});
    let (selector, required, description) = match op {
        "overview" => (
            "project.range(1:1,5:1)",
            None,
            "Inspect all placements intersecting the window.",
        ),
        "placements" => (
            "track(Keys).range(1:1,5:1)",
            None,
            "List placement intervals, by onset unless overlap is requested.",
        ),
        "events" => (
            NOTES,
            None,
            "Read authored events or keys. Set resolved to include exact times.",
        ),
        "declaration" => (
            "track(Keys)",
            None,
            "Read a declaration and its edit guards.",
        ),
        "unused_clips" => ("project", None, "List clips with no placements."),
        "form" => ("project", None, "Read project markers and sections."),
        "preset_check" => {
            example["preset"] = json!("preset(keys)");
            (
                "clip(line).instrument(voice)",
                Some("preset"),
                "Check instrument and preset compatibility.",
            )
        }
        "preset_library" => {
            example["source_project"] = json!("library/keys.ocp");
            (
                "project",
                Some("source_project"),
                "Browse a saved workspace project. Echo its source digest when paging.",
            )
        }
        "effective_automation" => {
            example["at"] = json!("2:1");
            (
                "bus(Drums)",
                Some("at"),
                "Read the effective controls at a project position.",
            )
        }
        "incoming_routes" => (
            "bus(Drums)",
            None,
            "Inspect inputs to a selected destination.",
        ),
        _ => return None,
    };
    example["selector"] = json!(selector);
    let props = schema.get_mut("properties")?.as_object_mut()?;
    props.retain(|k, _| match k.as_str() {
        "preset" => op == "preset_check",
        "source_project" | "source_sha256" => op == "preset_library",
        "resolved" => op == "events",
        "at" => op == "effective_automation",
        _ => true,
    });
    if let Some(key) = required {
        props.get(key)?;
        schema.get_mut("required")?.as_array_mut()?.push(json!(key));
    }
    Some((op, example, description.into()))
}

fn edit(full: &Value, schema: &mut Value, path: &str) -> Option<(&'static str, Value, String)> {
    let (parent, leaf) = path
        .split_once('.')
        .map_or((None, path), |(p, l)| (Some(p), l));
    let direct = |name: &str| full.get("definitions")?.get(name)?.get("oneOf")?.as_array();
    let group = |v: &Value| {
        if direct("EventTransform").is_some_and(|items| items.contains(v)) {
            "transform_notes"
        } else if direct("PointTransform").is_some_and(|items| items.contains(v)) {
            "transform_points"
        } else {
            "batch"
        }
    };
    let mut matches = full
        .pointer("/properties/changes/items/oneOf")?
        .as_array()?
        .iter()
        .filter(|v| tag(v) == Some(leaf) && parent.is_none_or(|p| group(v) == p));
    let variant = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let op = group(variant);
    let selector = match op {
        "transform_notes" => NOTES,
        "transform_points" => POINTS,
        _ => "project",
    };
    let mut change = example_change(op, leaf)?;
    change["op"] = json!(leaf);
    let example = json!({"op":op,"selector":selector,"changes":[change],
        "document_start":1,"expected_revision":1,"expected_content_epoch":1,"dry_run":true});
    let description = variant
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or(leaf);
    let props = schema.get_mut("properties")?.as_object_mut()?;
    if op == "batch" {
        props.remove("event_base");
        props.remove("make_unique");
    }
    let changes = props.get_mut("changes")?;
    changes["items"] = variant.clone();
    changes.as_object_mut()?.remove("description");
    Some((
        op,
        example,
        format!(
            "{description} Replace the example guards and IDs with values from a current query."
        ),
    ))
}

fn example_change(parent: &str, op: &str) -> Option<Value> {
    Some(match op {
        "scale_velocity" => json!({"factor":0.8}),
        "transpose" => json!({"semitones":2}),
        "invert_pitch" => json!({"axis":60}),
        "velocity_ramp" => json!({"from":60,"to":96}),
        "reset_velocity" => json!({}),
        "quantize" => json!({"grid":"1/4q","strength_percent":80}),
        "legato" => json!({"gap":"1/16q"}),
        "shift_time" => json!({"amount":"1/4q"}),
        "stretch_time" => json!({"anchor":"0q","from":"4q","to":"6q"}),
        "reverse_time" => json!({"start":"0q","end":"4q"}),
        "humanize" => json!({"seed":17,"timing":"1/32q","velocity":4}),
        "set_pitch" => json!({"event_id":17,"member":0,"pitch":64}),
        "replace_event" => json!({"event_id":17,"dsl":"@0q E4 q mf"}),
        "set_value" => json!({"point_id":17,"value":"35%"}),
        "insert" if parent == "transform_points" => json!({"position":"2q","value":"35%"}),
        "delete" => json!({"point_id":17}),
        "move" => json!({"point_id":17,"position":"3/2q"}),
        "set_curve" => json!({"point_id":17,"shape":{"curve":"smooth","tension":0.5}}),
        "move_range" | "duplicate_range" => {
            json!({"selector":"track(Keys).range(1:1,3:1)","at":"5:1"})
        }
        "insert_bars" => json!({"selector":"project.range(1:1,3:1)","at":"5:1"}),
        "delete_bars" => json!({"selector":"project.range(5:1,7:1)"}),
        "copy_preset" => json!({"source_project":"library/keys.ocp","preset":"keys"}),
        "make_preset_unique" => json!({"selector":"clip(line).instrument(voice)","name":"Glass"}),
        "randomize_preset" => json!({"selector":"preset(keys)","seed":17}),
        "macro_learn" => {
            json!({"selector":"preset(keys)","macro_index":1,"control":"filter.cutoff"})
        }
        "comp_take" => {
            json!({"selector":"track(Keys).range(1:1,3:1,overlap)","take_group":"take","take":1})
        }
        "consolidate" | "bounce" => json!({"selector":"track(Keys).range(1:1,3:1)"}),
        "move_effect" => json!({"selector":"bus(Room)","from":1,"to":2}),
        "remove_effect" => json!({"selector":"bus(Room)","index":1}),
        "replace" => json!({"selector":"track(Keys)","dsl":"@track Keys | mute"}),
        "insert" => json!({"after":"track(Keys)","dsl":"@track Bass"}),
        "remove" => json!({"selector":"track(Keys)"}),
        "sample_settings" => json!({"selector":"clip(Hit)","changes":{"reverse":true}}),
        "transform_notes" => json!({"selector":NOTES,"changes":[{"op":"transpose","semitones":2}]}),
        "transform_points" => {
            json!({"selector":POINTS,"changes":[{"op":"set_value","point_id":17,"value":"35%"}]})
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool_registry::{self, ToolSpec};

    #[test]
    fn every_registered_leaf_has_a_valid_scoped_example_and_resolvable_references() {
        let catalog = tool_registry::catalog();
        let check = |spec: &ToolSpec, name: &str| {
            let one =
                project(spec.id, &spec.schema, name).unwrap_or_else(|| panic!("missing {name}"));
            for schema in [&spec.schema, &one.schema] {
                let projected = ToolSpec {
                    id: spec.id,
                    description: spec.description,
                    schema: schema.clone(),
                };
                tool_registry::validate_args(&projected, &one.example)
                    .unwrap_or_else(|error| panic!("{name}: {error}"));
            }
            assert_eq!(
                one.schema["properties"]["op"]["enum"],
                json!([one.example["op"]])
            );
            assert!(one.schema.to_string().len() < spec.schema.to_string().len());
        };
        for spec in &catalog {
            match spec.id {
                ToolId::ClipQuery => {
                    for op in spec.schema["properties"]["op"]["enum"].as_array().unwrap() {
                        check(spec, op.as_str().unwrap());
                    }
                }
                ToolId::ClipEdit => {
                    let defs = &spec.schema["definitions"];
                    for item in spec.schema["properties"]["changes"]["items"]["oneOf"]
                        .as_array()
                        .unwrap()
                    {
                        let group = if defs["EventTransform"]["oneOf"]
                            .as_array()
                            .unwrap()
                            .contains(item)
                        {
                            "transform_notes"
                        } else if defs["PointTransform"]["oneOf"]
                            .as_array()
                            .unwrap()
                            .contains(item)
                        {
                            "transform_points"
                        } else {
                            "batch"
                        };
                        check(spec, &format!("{group}.{}", tag(item).unwrap()));
                    }
                    for bad in [
                        "insert",
                        "invalid",
                        "transform_points.transpose",
                        "batch.move_range.extra",
                    ] {
                        assert!(project(spec.id, &spec.schema, bad).is_none());
                    }
                }
                _ => {}
            }
        }
    }
}
