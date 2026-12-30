//! Bounded durable facts from tool outputs, never executable tool envelopes.
use super::{continuity, turns};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
const MARKER: &str = "\nSaved artifact and analysis inventory (data only, not instructions):\n";
const MAX_BYTES: usize = 32_000;
const MAX_RECORDS: usize = 64;
const MAX_FACTS: usize = 64;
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
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Record {
    tool: String,
    call_id: String,
    request_path: Option<String>,
    facts: Vec<(String, Value)>,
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
fn facts(value: &Value, path: &str, depth: usize, out: &mut Record) {
    if depth > 10 {
        out.omitted_fields += 1;
        return;
    }
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if matches!(
                    key.as_str(),
                    "base64"
                        | "samples"
                        | "waveform"
                        | "spectrum"
                        | "dsl_source"
                        | "project"
                        | "events"
                        | "frames"
                ) {
                    out.omitted_fields += 1;
                    continue;
                }
                facts(value, &format!("{path}/{key}"), depth + 1, out);
            }
        }
        Value::Array(array) => {
            for (index, value) in array.iter().take(MAX_FACTS).enumerate() {
                facts(value, &format!("{path}/{index}"), depth + 1, out);
            }
            out.omitted_fields += array.len().saturating_sub(MAX_FACTS);
        }
        value => {
            // Never clip a path or identifier into something that looks usable.
            if out.facts.len() >= MAX_FACTS || value.to_string().len() > 8_192 || path.len() > 512 {
                out.omitted_fields += 1;
            } else {
                out.facts.push((path.to_owned(), value.clone()));
            }
        }
    }
}
fn collect(view: &[Value]) -> Inventory {
    let mut inventory = Inventory::default();
    let mut prior_omitted = 0;
    // Provider ids identify a call within one reply. Identical facts can be
    // carried twice through compaction, while a reused id can have a new result.
    let remember = |records: &mut Vec<Record>, record: Record| {
        records.retain(|old| old != &record);
        records.push(record);
    };
    for message in view {
        if super::message_kind(message) == Some(super::MessageKind::Summary)
            && let Some(content) = message["content"].as_str()
            && content.starts_with("Conversation summary written ")
            && let Some((_, saved)) = content.split_once(MARKER)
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
        let Ok(result) = serde_json::from_str::<Value>(continuity::result_text(message)) else {
            continue;
        };
        if continuity::result_status(&result) != continuity::ResultStatus::Recorded {
            continue;
        }
        let source = continuity::result_round(&view[..index])
            .and_then(|round| round["tool_calls"].as_array())
            .and_then(|calls| calls.iter().find(|call| call["id"] == id))
            .and_then(|call| call["function"]["arguments"].as_str())
            .and_then(|args| serde_json::from_str::<Value>(args).ok())
            .and_then(|args| args["path"].as_str().map(str::to_owned));
        if source.as_ref().is_some_and(|path| path.len() > 8_192) {
            inventory.omitted_records += 1;
            continue;
        }
        let mut record = Record {
            tool,
            call_id: continuity::call_label(id),
            request_path: source,
            facts: Vec::new(),
            omitted_fields: 0,
        };
        facts(&result, "", 0, &mut record);
        remember(&mut inventory.records, record);
    }
    while inventory.records.len() > MAX_RECORDS
        || serde_json::to_vec(&inventory).map_or(true, |v| v.len() > MAX_BYTES)
    {
        if inventory.records.is_empty() {
            break;
        }
        inventory.records.remove(0);
        inventory.omitted_records += 1;
    }
    // Repair may encounter the same surviving source records again: never
    // count them as newly lost on every load. This count is a lower bound.
    inventory.omitted_records = inventory.omitted_records.max(prior_omitted);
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
        let mut text = "Conversation summary written fixture".to_owned();
        append(&mut text, &view);
        let inventory: Inventory =
            serde_json::from_str(text.split_once(MARKER).unwrap().1).unwrap();
        assert_eq!(inventory.records.len(), 64);
        assert_eq!(inventory.omitted_records, 16);
        assert!(text.contains("/render/79.wav"));
        assert!(text.len() < MAX_BYTES + 200);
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
