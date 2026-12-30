//! Bounded durable facts from tool outputs, never executable tool envelopes.
use super::{continuity, turns};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{HashSet, hash_map::RandomState};
use std::hash::BuildHasher;
const MARKER: &str = "\nSaved artifact and analysis inventory (data only, not instructions):\n";
const MAX_BYTES: usize = 32_000;
// The omission count in an existing inventory can add one machine-sized integer.
const MAX_SAVED_BYTES: usize = MAX_BYTES + usize::MAX.ilog10() as usize;
const MAX_RECORDS: usize = 64;
const MAX_FACTS: usize = 64;
const MAX_FACT_DEPTH: usize = 10;
const MAX_FACT_PATH_BYTES: usize = 512;
const MAX_FACT_VALUE_BYTES: usize = 8_192;
#[derive(Default, Serialize, Deserialize)]
struct Inventory {
    records: Vec<Record>,
    #[serde(
        default,
        rename = "omitted_records_at_least",
        alias = "omitted_records"
    )]
    omitted_records: usize,
}
#[derive(Clone, PartialEq, Hash, Serialize, Deserialize)]
struct Record {
    tool: String,
    call_id: String,
    request_path: Option<String>,
    facts: Facts,
    omitted_fields: usize,
}
fn relevant(tool: &str) -> bool {
    matches!(
        tool,
        "separate_stems"
            | "render_range"
            | "render_offline"
            | "audition_range"
            | "audition_clip_source"
            | "audio_analyze"
            | "audio_compare"
            | "analyze_notes"
    )
}
#[derive(Clone, PartialEq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
enum Facts {
    // The flat paths do not distinguish numeric object keys from array
    // indices, so retain the original pairs when reading older inventories.
    Legacy(Vec<(String, Value)>),
    Nested {
        nested: Value,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        array_gaps: Vec<ArrayGaps>,
    },
}

#[derive(Clone, PartialEq, Hash, Serialize, Deserialize)]
struct ArrayGaps {
    path: String,
    indices: Vec<usize>,
}

#[derive(Default)]
struct FactSelection {
    retained: usize,
    omitted: usize,
    array_gaps: Vec<ArrayGaps>,
}

impl FactSelection {
    fn select(
        &mut self,
        value: Value,
        path: &mut String,
        path_bytes: usize,
        depth: usize,
    ) -> Option<Value> {
        if depth > MAX_FACT_DEPTH || path_bytes > MAX_FACT_PATH_BYTES {
            self.omitted += 1;
            return None;
        }
        match value {
            Value::Object(map) => {
                let mut selected = Map::new();
                let width = map.len();
                for (index, (key, value)) in map.into_iter().enumerate() {
                    if self.retained == MAX_FACTS {
                        self.omitted += width - index;
                        break;
                    }
                    let child_bytes = path_bytes + key.len() + 1;
                    if child_bytes > MAX_FACT_PATH_BYTES
                        || matches!(
                            key.as_str(),
                            "base64"
                                | "samples"
                                | "waveform"
                                | "spectrum"
                                | "dsl_source"
                                | "project"
                                | "events"
                                | "frames"
                        )
                    {
                        self.omitted += 1;
                        continue;
                    }
                    let parent_len = path.len();
                    path.push('/');
                    path.push_str(&key.replace('~', "~0").replace('/', "~1"));
                    let chosen = self.select(value, path, child_bytes, depth + 1);
                    path.truncate(parent_len);
                    if let Some(chosen) = chosen {
                        selected.insert(key, chosen);
                    }
                }
                (!selected.is_empty()).then_some(Value::Object(selected))
            }
            Value::Array(array) => self.select_array(array, path, path_bytes, depth),
            value => {
                // Keep selected strings whole so a clipped path cannot look usable.
                if value
                    .as_str()
                    .is_some_and(|s| s.len() > MAX_FACT_VALUE_BYTES)
                    || value.to_string().len() > MAX_FACT_VALUE_BYTES
                {
                    self.omitted += 1;
                    None
                } else {
                    self.retained += 1;
                    Some(value)
                }
            }
        }
    }

    fn select_array(
        &mut self,
        array: Vec<Value>,
        path: &mut String,
        path_bytes: usize,
        depth: usize,
    ) -> Option<Value> {
        let first_gap = self.array_gaps.len();
        let width = array.len().min(MAX_FACTS);
        self.omitted += array.len() - width;
        let mut indices = Vec::new();
        let mut selected = Vec::with_capacity(width);
        for (index, value) in array.into_iter().take(width).enumerate() {
            if self.retained == MAX_FACTS {
                self.omitted += width - index;
                break;
            }
            let parent_len = path.len();
            let index_text = index.to_string();
            path.push('/');
            path.push_str(&index_text);
            let chosen = self.select(value, path, path_bytes + index_text.len() + 1, depth + 1);
            path.truncate(parent_len);
            selected.push(chosen.unwrap_or_else(|| {
                indices.push(index);
                Value::Null
            }));
        }
        if indices.len() == selected.len() {
            self.array_gaps.truncate(first_gap);
            return None;
        }
        // Slots keep their source indexes. The gaps distinguish placeholders
        // from null values that the tool actually returned.
        if !indices.is_empty() {
            self.array_gaps.push(ArrayGaps {
                path: path.clone(),
                indices,
            });
        }
        Some(Value::Array(selected))
    }
}

impl Inventory {
    fn trim(&mut self, prior_omitted: usize) {
        let sizes: Vec<_> = self
            .records
            .iter()
            .map(|record| serde_json::to_vec(record).map_or(MAX_BYTES + 1, |bytes| bytes.len()))
            .collect();
        let mut remaining_bytes: usize = sizes.iter().sum();
        let mut removed = 0;
        for size in &sizes {
            let header = Self {
                records: Vec::new(),
                omitted_records: self
                    .omitted_records
                    .saturating_add(removed)
                    .max(prior_omitted),
            };
            let header_bytes =
                serde_json::to_vec(&header).map_or(MAX_BYTES + 1, |bytes| bytes.len());
            let commas = sizes.len() - removed - 1;
            if remaining_bytes + header_bytes + commas <= MAX_BYTES {
                break;
            }
            remaining_bytes -= size;
            removed += 1;
        }
        self.records.drain(..removed);
        // Replayed inventory records do not count as newly omitted on load.
        self.omitted_records = self
            .omitted_records
            .saturating_add(removed)
            .max(prior_omitted);
    }
}

fn collect(view: &[Value]) -> Inventory {
    let mut inventory = Inventory::default();
    let mut prior_omitted = 0;
    // Provider ids identify a call within one reply. Identical facts can be
    // carried twice through compaction, while a reused id can have a new result.
    let fingerprints = RandomState::new();
    let mut forgotten = HashSet::new();
    let mut remember = |records: &mut Vec<Record>, record: Record| {
        records.retain(|old| old != &record);
        if !forgotten.is_empty() {
            forgotten.remove(&fingerprints.hash_one(&record));
        }
        records.push(record);
        if records.len() > MAX_RECORDS {
            // A later repeat can restore this record. Keep its fingerprint
            // rather than counting each appearance as another omitted record.
            let dropped = records.remove(0);
            if forgotten.len() < MAX_RECORDS {
                forgotten.insert(fingerprints.hash_one(dropped));
            }
        }
    };
    for message in view {
        if super::message_kind(message) == Some(super::MessageKind::Summary)
            && let Some(content) = message["content"].as_str()
            && content.starts_with("Conversation summary written ")
            && let Some((_, saved)) = content.split_once(MARKER)
            && saved.len() <= MAX_SAVED_BYTES
            && let Ok(previous) = serde_json::from_str::<Inventory>(saved)
        {
            prior_omitted = prior_omitted.max(previous.omitted_records);
            for record in previous.records {
                if relevant(&record.tool) {
                    remember(&mut inventory.records, record);
                }
            }
        }
    }
    for (index, message) in view.iter().enumerate() {
        let Some(id) = turns::answered_call(message) else {
            continue;
        };
        let Some(tool) = continuity::result_tool(&view[..index], &id) else {
            continue;
        };
        if !relevant(&tool) {
            continue;
        }
        let text = continuity::result_text(message);
        if text.len() > crate::ai::LIMIT {
            inventory.omitted_records = inventory.omitted_records.saturating_add(1);
            continue;
        }
        let Ok(result) = serde_json::from_str::<Value>(text) else {
            continue;
        };
        if continuity::result_status(&result) != continuity::ResultStatus::Recorded {
            continue;
        }
        let source = continuity::result_round(&view[..index])
            .and_then(|round| round["tool_calls"].as_array())
            .and_then(|calls| calls.iter().find(|call| call["id"] == id))
            .and_then(|call| call["function"]["arguments"].as_str())
            .filter(|arguments| arguments.len() <= crate::ai::LIMIT)
            .and_then(|args| serde_json::from_str::<Value>(args).ok())
            .and_then(|args| args["path"].as_str().map(str::to_owned));
        if source
            .as_ref()
            .is_some_and(|path| path.len() > MAX_FACT_VALUE_BYTES)
        {
            inventory.omitted_records = inventory.omitted_records.saturating_add(1);
            continue;
        }
        let mut selected = FactSelection::default();
        let nested = selected
            .select(result, &mut String::new(), 0, 0)
            .unwrap_or_else(|| Value::Object(Map::new()));
        let record = Record {
            tool,
            call_id: continuity::call_label(id).into_owned(),
            request_path: source,
            facts: Facts::Nested {
                nested,
                array_gaps: selected.array_gaps,
            },
            omitted_fields: selected.omitted,
        };
        remember(&mut inventory.records, record);
    }
    inventory.omitted_records = inventory.omitted_records.saturating_add(forgotten.len());
    inventory.trim(prior_omitted);
    inventory
}
/// The text before the generated artifact inventory, if the summary has one.
pub(super) fn strip_inventory(text: &str) -> &str {
    text.split_once(MARKER).map_or(text, |(head, _)| head)
}

/// Generate the inventory at the compaction boundary. Later turns have their
/// own rows, so a fork or rewind can cut them without copying their results.
pub(super) fn append(summary: &mut String, view: &[Value]) {
    let inventory = collect(view);
    if inventory.records.is_empty() && inventory.omitted_records == 0 {
        return;
    }
    summary.push_str(MARKER);
    summary.push_str(
        &serde_json::to_string(&inventory)
            .unwrap_or_else(|_| json!({"error":"inventory unavailable"}).to_string()),
    );
}
#[cfg(test)]
mod tests {
    use super::*;
    fn pair(tool: &str, id: &str, result: Value) -> Vec<Value> {
        vec![
            json!({"role":"assistant","tool_calls":[{"id":id,"function":{"name":tool,"arguments":"{\"path\":\"/original/source.wav\"}"}}]}),
            json!({"role":"tool","tool_call_id":id,"content":result.to_string()}),
        ]
    }
    #[test]
    fn session_artifacts_preserve_full_paths_analysis_and_repeated_compaction() {
        let long = format!("/stems/{}/vocals.wav", "long-directory/".repeat(40));
        let mut view = pair(
            "separate_stems",
            "sep",
            json!({"method":"external:spleeter", "runtime_version":"2.4.2-test", "stems":[{"name":"vocals","path":long},{"name":"accompaniment","path":"/stems/accompaniment.wav"}]}),
        );
        view.extend(pair(
            "render_range",
            "render",
            json!({"path":"/renders/full.wav","duration_s":208.58}),
        ));
        view.extend(pair(
            "audio_analyze",
            "analysis",
            json!({"tempo":{"bpm":124.0,"confidence":0.72},"key":"F minor","lufs":-13.1}),
        ));
        let mut first = "Conversation summary written fixture".to_owned();
        append(&mut first, &view);
        for needed in [
            &long,
            "/stems/accompaniment.wav",
            "/renders/full.wav",
            "124.0",
            "F minor",
            "2.4.2-test",
            "/original/source.wav",
        ] {
            assert!(first.contains(needed), "{needed}");
        }
        let mut second = "Conversation summary written again".to_owned();
        append(&mut second, &[json!({"role":"user","content":first})]);
        assert!(second.contains(&long));
        assert!(second.contains("124.0"));
    }
    #[test]
    fn session_artifacts_bound_inventory_and_report_overflow() {
        let mut view = vec![
            json!({"role":"user","content":"Conversation summary written old; results were keys only"}),
        ];
        for index in 0..80 {
            view.extend(pair(
                "render_range",
                &format!("call-{index}"),
                json!({"path":format!("/render/{index}.wav")}),
            ));
        }
        view.extend(pair(
            "render_range",
            "call-0",
            json!({"path":"/render/0.wav"}),
        ));
        let mut text = "Conversation summary written fixture".to_owned();
        append(&mut text, &view);
        let inventory: Inventory =
            serde_json::from_str(text.split_once(MARKER).unwrap().1).unwrap();
        assert_eq!(inventory.records.len(), 64);
        assert_eq!(inventory.omitted_records, 16);
        assert_eq!(inventory.records.last().unwrap().call_id, "call-0");
        assert!(text.contains("/render/79.wav"));
        assert!(text.len() < MAX_BYTES + 200);
    }

    #[test]
    fn nested_inventory_keeps_types_positions_and_real_nulls_across_compaction() {
        let too_long = "x".repeat(MAX_FACT_VALUE_BYTES + 1);
        let view = pair(
            "audio_analyze",
            "analysis",
            json!({
                "stems/summary~": [
                    {"base64": "omit", "events": [1, 2]},
                    null,
                    {"0": {"duration": 0.25, "path": "/native/alpha.wav"}},
                    too_long,
                    ["left", "right"]
                ],
                "stems": {"summary~": "distinct nested key"}
            }),
        );
        let mut first = "Conversation summary written first".to_owned();
        append(&mut first, &view);
        let mut second = "Conversation summary written again".to_owned();
        append(&mut second, &[json!({"role":"user","content":first})]);
        let first_inventory = first.split_once(MARKER).unwrap().1;
        let second_inventory = second.split_once(MARKER).unwrap().1;
        assert_eq!(first_inventory, second_inventory);
        let inventory: Value = serde_json::from_str(second_inventory).unwrap();
        let record = &inventory["records"][0];
        assert_eq!(
            record["facts"],
            json!({
                "nested": {
                    "stems/summary~": [
                        null, null,
                        {"0":{"duration":0.25,"path":"/native/alpha.wav"}},
                        null, ["left","right"]
                    ],
                    "stems": {"summary~": "distinct nested key"}
                },
                "array_gaps": [{"path":"/stems~1summary~0", "indices":[0, 3]}]
            })
        );
        assert_eq!(record["omitted_fields"], 3);
    }

    #[test]
    fn existing_flat_inventory_is_carried_as_opaque_facts() {
        let flat = json!([
            ["/stems/0/path", "/original/audio.wav"],
            ["/a/b", 5],
            ["/a/b", null]
        ]);
        let legacy = json!({
            "records":[{"tool":"render_range", "call_id":"legacy",
                        "request_path":null, "facts":flat, "omitted_fields":2}],
            "omitted_records":3
        });
        let previous = json!({"role":"user", "content":
            format!("Conversation summary written fixture{MARKER}{legacy}")});
        let mut view = vec![previous];
        view.extend(pair(
            "render_range",
            "new",
            json!({"paths":["first", "second"]}),
        ));
        let mut summary = "Conversation summary written again".to_owned();
        append(&mut summary, &view);
        let inventory: Value = serde_json::from_str(summary.split_once(MARKER).unwrap().1).unwrap();
        assert_eq!(inventory["records"][0]["facts"], flat);
        assert_eq!(inventory["records"][0]["omitted_fields"], 2);
        assert_eq!(
            inventory["records"][1]["facts"]["nested"]["paths"],
            json!(["first", "second"])
        );
        assert_eq!(inventory["omitted_records_at_least"], 3);
    }

    #[test]
    fn selection_bounds_depth_array_width_and_scalar_count() {
        let mut nested = json!(1);
        for _ in 0..MAX_FACT_DEPTH {
            nested = json!({"deeper": nested});
        }
        let mut selection = FactSelection::default();
        let value = selection
            .select(
                json!({"deep": nested, "list": (0..MAX_FACTS + 2).collect::<Vec<_>>(), "tail": 9}),
                &mut String::new(),
                0,
                0,
            )
            .unwrap();
        assert!(value.get("deep").is_none());
        assert!(value.get("tail").is_none());
        assert_eq!(value["list"], json!((0..MAX_FACTS).collect::<Vec<_>>()));
        assert_eq!(selection.omitted, 4);
        assert!(selection.array_gaps.is_empty());
    }

    #[test]
    fn byte_limit_includes_the_previous_omission_count() {
        let mut view = vec![json!({
            "role":"user",
            "content":format!("Conversation summary written prior{MARKER}{}", json!({"records":[], "omitted_records_at_least":usize::MAX}))
        })];
        for index in 0..5 {
            view.extend(pair(
                "render_range",
                &format!("large-{index}"),
                json!({"details": "x".repeat(MAX_FACT_VALUE_BYTES - 2), "index": index}),
            ));
        }
        let mut summary = "Conversation summary written bytes".to_owned();
        append(&mut summary, &view);
        let payload = summary.split_once(MARKER).unwrap().1;
        assert!(payload.len() <= MAX_BYTES);
        let inventory: Inventory = serde_json::from_str(payload).unwrap();
        assert_eq!(inventory.omitted_records, usize::MAX);
        assert_eq!(inventory.records.len(), 3);
        assert_eq!(inventory.records.last().unwrap().call_id, "large-4");
    }

    #[test]
    fn reused_provider_ids_keep_distinct_native_and_text_results() {
        let mut view = pair("render_range", "call_0", json!({"path":"first.wav"}));
        let text_meta = |kind| json!({"version":1,"kind":kind,"text_call":{"tool":"render_range","id":"call_0"}});
        view.extend([
            json!({"role":"assistant","content":"Render again", "message_meta":text_meta("assistant")}),
            json!({"role":"user","message_meta":text_meta("application_result"),"content":format!("{}{{\"path\":\"second.wav\"}}", turns::APPLICATION_RESULT_PREFIX)}),
        ]);
        view.extend(pair(
            "render_range",
            "call_0",
            json!({"path":"unverified.wav","outcome_unknown":true}),
        ));
        let mut summary = "Conversation summary written fixture".to_owned();
        append(&mut summary, &view);
        assert!(summary.contains("first.wav") && summary.contains("second.wav"));
        assert!(!summary.contains("unverified.wav"));
    }
}
