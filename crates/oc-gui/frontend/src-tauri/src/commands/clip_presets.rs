//! Authored `@preset` and `@kit` parameter editing, SoundFont program / sample
//! file updates, OpenSynth patch loading, randomization, and macro learn.
use super::{
    clip_effects::{authored_to_param_value, param_identity, param_value_to_authored},
    clip_reply::EditReply,
    clip_scoped::{Base, Ids, edit_staged, target},
    shared::{
        check_replacement_state, parse_effect_type, parse_param_value, replacement_state_path,
    },
    synth::{MacroLearnResult, MacroLearnStatus},
};
use crate::state::{
    AppState,
    clip_document::{Candidate, ClipSession, Issue},
};
use oc_dsl::{
    address::ParameterIdentity,
    ast::{ParamValue, Pitch},
    authored::{
        Effect, EffectId, Layer, Level, OutputEffects, OutputSelector, Pad, PresetDefinition,
        PresetSource, Project, Value,
    },
    units::ExactDecimal,
};
use serde::{Deserialize, Serialize};
use tauri::State;

mod synth_actions;
pub(crate) use synth_actions::{macro_learn_preset_params, randomized_preset_params};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EffectInput {
    pub(crate) effect_type: String,
    #[serde(default)]
    pub(crate) label: Option<String>,
    #[serde(default)]
    pub(crate) bypass: bool,
    #[serde(default)]
    pub(crate) params: Vec<(String, String)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub(crate) base: Base,
    pub(crate) preset_name: String,
    pub(crate) action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    SetParams {
        params: Vec<(String, Option<String>)>,
        #[serde(default)]
        replace_synth: bool,
        #[serde(default)]
        effects: Option<Vec<EffectInput>>,
        #[serde(default)]
        #[allow(dead_code)]
        patch_label: Option<String>,
    },
    SetProgram {
        program: u8,
    },
    SetFile {
        file: Option<String>,
    },
    Randomize {
        seed: u64,
    },
    MacroLearn {
        macro_index: usize,
        control: String,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MacroLearnEditReply {
    pub(crate) reply: EditReply,
    pub(crate) result: MacroLearnResult,
}

pub(super) fn canonical_opensynth_key(key: &str) -> String {
    let mut out = key.trim().to_owned();
    if let Some(param) = oc_engine::dsp::schema::synth::find_param(&out) {
        let shared_unison = matches!(
            param.canonical(),
            "osc.a.unison" | "osc.a.detune" | "osc.a.width"
        );
        if shared_unison || param.aliases.contains(&out.as_str()) {
            return param.canonical().to_owned();
        }
        return out;
    }
    if let Some(family) = oc_engine::dsp::schema::synth::find_family(&out) {
        let start = family.prefix.len();
        let digits = out[start..].split('.').next().unwrap_or_default();
        if digits.starts_with('0') && digits.len() > 1 {
            let keep = digits.trim_start_matches('0').len().max(1);
            out.replace_range(start..start + digits.len() - keep, "");
        }
    }
    out
}

fn upsert_param(params: &mut Vec<(ParameterIdentity, Value)>, key: ParameterIdentity, val: Value) {
    if let Some((_, existing)) = params.iter_mut().find(|(k, _)| k == &key) {
        *existing = val;
    } else {
        params.push((key, val));
    }
}

fn upsert_opensynth_param(
    params: &mut Vec<(ParameterIdentity, Value)>,
    key: ParameterIdentity,
    val: Value,
) {
    let target = canonical_opensynth_key(&key.canonical_text());
    let mut updated = false;
    params.retain_mut(|(existing_key, existing_val)| {
        if canonical_opensynth_key(&existing_key.canonical_text()) == target {
            if !updated {
                *existing_val = val.clone();
                updated = true;
                true
            } else {
                false
            }
        } else {
            true
        }
    });
    if !updated {
        params.push((key, val));
    }
}

fn remove_param(params: &mut Vec<(ParameterIdentity, Value)>, key: &ParameterIdentity) {
    params.retain(|(k, _)| k != key);
}

fn remove_opensynth_param(params: &mut Vec<(ParameterIdentity, Value)>, key: &ParameterIdentity) {
    let target = canonical_opensynth_key(&key.canonical_text());
    params.retain(|(k, _)| canonical_opensynth_key(&k.canonical_text()) != target);
}

fn midi_note_to_pitch(note: u8) -> Pitch {
    Pitch::from_midi(note.min(127)).expect("7-bit midi note")
}

fn parse_kit_param(
    kit_max_voices: &mut Option<u32>,
    pads: &mut Vec<Pad>,
    layers: &mut Vec<Layer>,
    extra_params: &mut Vec<(ParameterIdentity, Value)>,
    key: &str,
    raw: Option<&str>,
) -> Result<(), Issue> {
    if key == "kit.max_voices" {
        *kit_max_voices = match raw {
            None => None,
            Some(text) => {
                let parsed = parse_param_value(text)
                    .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
                parsed.as_f64().map(|v| v.round().clamp(1.0, 64.0) as u32)
            }
        };
        return Ok(());
    }

    if let Some(rest) = key.strip_prefix("pad.")
        && let Some((pad_name, field)) = rest.split_once('.')
        && !pad_name.is_empty()
    {
        match field {
            "note" => {
                if let Some(text) = raw {
                    let parsed = parse_param_value(text)
                        .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
                    let midi = parsed
                        .as_f64()
                        .ok_or_else(|| {
                            Issue::refusal("clip.invalid_param", "Pad note must be numeric.")
                        })?
                        .round()
                        .clamp(0.0, 127.0) as u8;
                    let pitch = midi_note_to_pitch(midi);
                    if let Some(pad) = pads.iter_mut().find(|p| p.name == pad_name) {
                        pad.note = pitch;
                    } else {
                        pads.push(Pad {
                            name: pad_name.to_owned(),
                            note: pitch,
                            gain: None,
                            decay: None,
                            one_shot: None,
                            choke: None,
                        });
                    }
                } else {
                    pads.retain(|p| p.name != pad_name);
                    layers.retain(|l| l.pad != pad_name);
                }
                return Ok(());
            }
            "gain" => {
                if let Some(pad) = pads.iter_mut().find(|p| p.name == pad_name) {
                    pad.gain = match raw {
                        None => None,
                        Some(text) => match parse_param_value(text)
                            .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?
                        {
                            ParamValue::Percentage(percent) => Some(Level::Percent(percent)),
                            other => other.as_f64().map(Level::Db),
                        },
                    };
                }
                return Ok(());
            }
            "decay" => {
                if let Some(pad) = pads.iter_mut().find(|p| p.name == pad_name) {
                    pad.decay = match raw {
                        None => None,
                        Some(text) => {
                            let parsed = parse_param_value(text)
                                .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
                            parsed.as_f64().and_then(|v| {
                                let formatted = format!("{v:.6}");
                                let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
                                ExactDecimal::parse_decimal(if trimmed.is_empty() {
                                    "0"
                                } else {
                                    trimmed
                                })
                                .ok()
                            })
                        }
                    };
                }
                return Ok(());
            }
            "one_shot" => {
                if let Some(pad) = pads.iter_mut().find(|p| p.name == pad_name) {
                    pad.one_shot = match raw {
                        None => None,
                        Some(text) => match parse_param_value(text)
                            .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?
                        {
                            ParamValue::Bool(b) => Some(b),
                            other => other.as_f64().map(|v| v != 0.0),
                        },
                    };
                }
                return Ok(());
            }
            "choke" => {
                if let Some(pad) = pads.iter_mut().find(|p| p.name == pad_name) {
                    pad.choke = match raw {
                        None => None,
                        Some(text) => {
                            let parsed = parse_param_value(text)
                                .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
                            let group = parsed.as_f64().unwrap_or(0.0).round().max(0.0) as u32;
                            (group > 0).then_some(group)
                        }
                    };
                }
                return Ok(());
            }
            _ => {
                // Keep extra pad parameters (pan, tune_semitones, tune_cents,
                // release, reverse, voice) on `preset.params` so lowering preserves them.
            }
        }
    }

    if let Some(rest) = key.strip_prefix("layer.") {
        let mut segs = rest.split('.');
        if let (Some(pad_name), Some(idx_str), Some(field), None) =
            (segs.next(), segs.next(), segs.next(), segs.next())
            && let Ok(idx) = idx_str.parse::<usize>()
            && matches!(field, "sample" | "low" | "high")
        {
            let matching_indices: Vec<usize> = layers
                .iter()
                .enumerate()
                .filter_map(|(i, l)| (l.pad == pad_name).then_some(i))
                .collect();
            match field {
                "sample" => {
                    if let Some(text) = raw {
                        let sample = match parse_param_value(text)
                            .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?
                        {
                            ParamValue::String(s) => s,
                            _ => text.trim_matches('"').to_owned(),
                        };
                        if let Some(&layer_pos) = matching_indices.get(idx) {
                            layers[layer_pos].sample = sample;
                        } else {
                            layers.push(Layer {
                                pad: pad_name.to_owned(),
                                low: 1,
                                high: 127,
                                sample,
                            });
                        }
                    } else if let Some(&layer_pos) = matching_indices.get(idx) {
                        layers.remove(layer_pos);
                    }
                    return Ok(());
                }
                "low" => {
                    if let (Some(text), Some(&layer_pos)) = (raw, matching_indices.get(idx)) {
                        let parsed = parse_param_value(text)
                            .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
                        if let Some(v) = parsed.as_f64() {
                            layers[layer_pos].low = v.round().clamp(1.0, 127.0) as u8;
                        }
                    }
                    return Ok(());
                }
                "high" => {
                    if let (Some(text), Some(&layer_pos)) = (raw, matching_indices.get(idx)) {
                        let parsed = parse_param_value(text)
                            .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
                        if let Some(v) = parsed.as_f64() {
                            layers[layer_pos].high = v.round().clamp(1.0, 127.0) as u8;
                        }
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    let id = param_identity(key)?;
    match raw {
        None => remove_param(extra_params, &id),
        Some(text) => {
            let parsed =
                parse_param_value(text).map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
            let val = param_value_to_authored(&parsed)?;
            upsert_param(extra_params, id, val);
        }
    }
    Ok(())
}

fn build_effects(
    project: &Project,
    proof: Option<&oc_dsl::authored::SessionProof>,
    inputs: &[EffectInput],
) -> Result<Vec<Effect>, Issue> {
    let anchor = project
        .definitions()
        .next()
        .map(|c| c.id)
        .unwrap_or(oc_dsl::authored::ClipId(1));
    let mut ids = Ids::for_project(project, anchor, proof)?;
    let mut out = Vec::with_capacity(inputs.len());
    for entry in inputs {
        let device = parse_effect_type(&entry.effect_type)
            .map_err(|msg| Issue::refusal("clip.fx_device", msg))?;
        let mut attributes = Vec::new();
        if entry.bypass {
            attributes.push((param_identity("bypass")?, Value::Bool(true)));
        }
        for (name, raw) in &entry.params {
            if name == "bypass" {
                continue;
            }
            let parsed =
                parse_param_value(raw).map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
            let key = param_identity(name)?;
            let val = param_value_to_authored(&parsed)?;
            upsert_attr(&mut attributes, key, val);
        }
        out.push(Effect {
            id: EffectId(ids.next()?),
            label: entry.label.clone(),
            device,
            attributes,
        });
    }
    Ok(out)
}

fn upsert_attr(
    attributes: &mut Vec<(ParameterIdentity, Value)>,
    key: ParameterIdentity,
    val: Value,
) {
    if let Some((_, existing)) = attributes.iter_mut().find(|(k, _)| k == &key) {
        *existing = val;
    } else {
        attributes.push((key, val));
    }
}

pub(super) fn is_opensynth_preset(preset: &PresetDefinition) -> bool {
    matches!(
        &preset.source,
        PresetSource::Device {
            kind: oc_dsl::authored::DeviceKind::Builtin,
            plugin,
            ..
        } if plugin.as_deref().is_none_or(|id| id == oc_synth::synth::PLUGIN_ID)
    )
}

pub(super) fn stage(
    mut project: Project,
    session: Option<&ClipSession>,
    root: Option<&std::path::Path>,
    request: Request,
) -> Result<(Option<Candidate>, Option<MacroLearnResult>), Issue> {
    let proof = session.map(|session| &**session);
    let pos = project
        .presets
        .iter()
        .position(|p| p.name == request.preset_name)
        .ok_or_else(target)?;

    let mut learn_result = None;
    match request.action {
        Action::SetParams {
            params,
            replace_synth,
            effects,
            patch_label: _,
        } => {
            let built_effects = match effects.as_deref() {
                Some(inputs) => Some(build_effects(&project, proof, inputs)?),
                None => None,
            };
            let preset = project.presets[pos].make_mut();
            let open_synth = is_opensynth_preset(preset);
            let check_mpe = open_synth
                && (replace_synth
                    || params.iter().any(|(name, _)| {
                        let name = name.trim();
                        oc_synth::synth::MpeConfig::is_parameter(name)
                            || super::synth::is_provenance_file(name)
                    }));
            match &mut preset.source {
                PresetSource::Kit {
                    max_voices,
                    pads,
                    layers,
                } => {
                    for (key, value) in &params {
                        parse_kit_param(
                            max_voices,
                            pads,
                            layers,
                            &mut preset.params,
                            key,
                            value.as_deref(),
                        )?;
                    }
                }
                PresetSource::Device { .. } => {
                    if replace_synth {
                        preset.params.clear();
                        // Replacing the whole synth patch detaches any prior
                        // external state or origin so it cannot bleed underneath.
                        preset.state = None;
                        preset.create_from = None;
                    }
                    for (key, value) in &params {
                        let id = param_identity(key)?;
                        match value.as_deref().filter(|raw| !raw.trim().is_empty()) {
                            None => {
                                if open_synth {
                                    remove_opensynth_param(&mut preset.params, &id);
                                } else {
                                    remove_param(&mut preset.params, &id);
                                }
                            }
                            Some(raw) => {
                                let parsed = parse_param_value(raw)
                                    .map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
                                let val = param_value_to_authored(&parsed)?;
                                if open_synth {
                                    upsert_opensynth_param(&mut preset.params, id, val);
                                } else {
                                    upsert_param(&mut preset.params, id, val);
                                }
                            }
                        }
                    }
                }
            }
            if check_mpe {
                let params: Vec<_> = preset
                    .params
                    .iter()
                    .filter_map(|(key, value)| {
                        authored_to_param_value(value).map(|value| (key.canonical_text(), value))
                    })
                    .collect();
                oc_synth::synth::validate_project_mpe_params(&params)
                    .map_err(|error| Issue::refusal("clip.invalid_param", error.to_string()))?;
            }
            if let Some(chain) = built_effects {
                if chain.is_empty() {
                    // Remove empty main-port groups so the writer never emits
                    // an empty `effects:` block that the parser rejects.
                    preset.effects.retain(|g| !g.selector.is_main_port());
                } else if let Some(group) = preset
                    .effects
                    .iter_mut()
                    .find(|g| g.selector.is_main_port())
                {
                    group.chain = chain;
                } else {
                    preset.effects.push(OutputEffects {
                        selector: OutputSelector::Main,
                        chain,
                    });
                }
            }
        }
        Action::SetProgram { program } => {
            let preset = project.presets[pos].make_mut();
            let PresetSource::Device { program: slot, .. } = &mut preset.source else {
                return Err(Issue::refusal(
                    "clip.preset_kind",
                    "Program number applies only to device presets.",
                ));
            };
            if *slot == Some(program) {
                return Ok((None, None));
            }
            *slot = Some(program);
        }
        Action::SetFile { file } => {
            let preset = project.presets[pos].make_mut();
            let PresetSource::Device { file: slot, .. } = &mut preset.source else {
                return Err(Issue::refusal(
                    "clip.preset_kind",
                    "File path applies only to device presets.",
                ));
            };
            if *slot == file {
                return Ok((None, None));
            }
            *slot = file;
        }
        Action::Randomize { seed } => {
            let params = randomized_preset_params(&project.presets[pos], seed)?;
            let preset = project.presets[pos].make_mut();
            preset.params = params;
            preset.state = None;
            preset.create_from = None;
        }
        Action::MacroLearn {
            macro_index,
            control,
        } => {
            let learned =
                macro_learn_preset_params(&project.presets[pos], macro_index, &control, root)?;
            learn_result = Some(learned.result);
            let Some(params) = learned.params else {
                return Ok((None, learn_result));
            };
            project.presets[pos].make_mut().params = params;
        }
    }

    let candidate = Candidate::from_edit_reusing(project, proof, |canonical| {
        Ok(canonical.source.text.to_owned())
    })?;
    Ok((Some(candidate), learn_result))
}

pub(crate) async fn apply(state: &AppState, request: Request) -> Result<EditReply, Issue> {
    let label = match &request.action {
        Action::SetParams { .. } => "Edit preset parameters",
        Action::SetProgram { .. } => "Set preset program",
        Action::SetFile { .. } => "Set preset file",
        Action::Randomize { .. } => "Randomize preset",
        Action::MacroLearn { .. } => "Macro learn",
    };
    let patch_label_to_record = match &request.action {
        Action::SetParams {
            replace_synth: true,
            patch_label: Some(name),
            ..
        } if !name.trim().is_empty() => Some(name.clone()),
        _ => None,
    };
    let base = request.base;
    let reply = edit_staged(
        state,
        base,
        label,
        move |project, session, _, root| {
            if let Action::SetParams {
                params,
                replace_synth: true,
                ..
            } = &request.action
                && let Some(path) = replacement_state_path(params)
            {
                check_replacement_state(path, root)
                    .map_err(|error| Issue::refusal("clip.patch_state", error))?;
            }
            stage(project, session, root, request).map(|(candidate, _)| candidate)
        },
        |_| Ok(()),
    )
    .await?;
    if let Some(patch_label) = patch_label_to_record {
        let _ = crate::commands::shared::run_blocking(move || {
            super::patch::record_patch_use(&patch_label);
            Ok(())
        })
        .await;
    }
    Ok(reply)
}

#[tauri::command]
pub(crate) async fn clip_edit_preset(
    request: Request,
    state: State<'_, AppState>,
) -> Result<EditReply, Issue> {
    apply(&state, request).await
}

#[tauri::command]
pub(crate) async fn clip_macro_learn(
    base: Base,
    preset_name: String,
    macro_index: usize,
    control: String,
    state: State<'_, AppState>,
) -> Result<MacroLearnEditReply, Issue> {
    let result_slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let capture = std::sync::Arc::clone(&result_slot);
    let reply = edit_staged(
        &state,
        base,
        "Macro learn",
        move |project, session, _, root| {
            let (candidate, res) = stage(
                project,
                session,
                root,
                Request {
                    base,
                    preset_name,
                    action: Action::MacroLearn {
                        macro_index,
                        control,
                    },
                },
            )?;
            *capture.lock().unwrap_or_else(|e| e.into_inner()) = res;
            Ok(candidate)
        },
        |_| Ok(()),
    )
    .await?;
    let result = result_slot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .unwrap_or(MacroLearnResult {
            status: MacroLearnStatus::Unsupported,
            slot: None,
            destination: None,
            source: None,
        });
    Ok(MacroLearnEditReply { reply, result })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_state(source: &str) -> (tempfile::TempDir, AppState, Base) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("preset-test.ocp");
        let state = AppState::new();
        {
            let mut inner = state.lock_inner();
            crate::commands::install_clip_project(
                &mut inner,
                path,
                Candidate::parse(source.into()).expect("parse fixture"),
                true,
            )
            .expect("install fixture");
        }
        let base = Base::capture(&state.lock_inner());
        (dir, state, base)
    }

    #[tokio::test]
    async fn authored_mpe_edit_refuses_overlap_without_publishing_the_candidate() {
        let source = r#"@project "MPE Test"
@preset lead | source: builtin, plugin: "builtin.open_synth"
  params: {mpe.lower_first: 2, mpe.lower_last: 8, mpe.upper_first: 9, mpe.upper_last: 15}
@clip c
  - v | preset: lead
    @0 C4 q

@track T1
  clip: c [0 - 4]
"#;
        let (_dir, state, base) = open_state(source);
        let (before, undo) = {
            let inner = state.lock_inner();
            (inner.dsl_source.clone(), inner.undo.undo_entries().len())
        };
        let result = apply(
            &state,
            Request {
                base,
                preset_name: "lead".into(),
                action: Action::SetParams {
                    params: vec![("mpe.lower_last".into(), Some("9".into()))],
                    replace_synth: false,
                    effects: None,
                    patch_label: None,
                },
            },
        )
        .await;
        let error = result.expect_err("overlapping MPE preset must be refused");
        assert_eq!(error.code, "clip.invalid_param");
        assert!(error.message.contains("MPE lower and upper zones"));
        let inner = state.lock_inner();
        assert_eq!(inner.dsl_source, before);
        assert_eq!(inner.undo.undo_entries().len(), undo);
    }

    #[tokio::test]
    async fn whole_patch_load_with_an_unsupported_state_preserves_authored_source_and_undo() {
        let source = r#"@ocp "0.1.0"
@project "Preset Test"
@preset lead | source: builtin, plugin: "builtin.open_synth"
  params: {filter.cutoff: 2000Hz}
"#;
        let (dir, state, base) = open_state(source);
        let library = oc_engine::preset::PresetLibrary::at(dir.path());
        let preset = crate::commands::patch::capture_sound_preset(
            &state.lock_inner(),
            "lead",
            "Library lead",
            None,
            vec![],
        )
        .unwrap();
        library.save_project_patch(&preset, None, false).unwrap();
        let saved = library.scan().presets.pop().unwrap();
        let (_, ParamValue::String(path)) = saved
            .params
            .iter()
            .find(|(key, _)| key == "open_synth_state_file")
            .unwrap()
        else {
            panic!("library patch must store a native voice");
        };
        let path = std::path::Path::new(path);
        let mut document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        document["version"] = 1.into();
        std::fs::write(path, serde_json::to_vec(&document).unwrap()).unwrap();
        let before = {
            let inner = state.lock_inner();
            (inner.dsl_source.clone(), inner.undo.undo_entries().len())
        };
        let relative = path.strip_prefix(dir.path()).unwrap().to_str().unwrap();
        let result = apply(
            &state,
            Request {
                base,
                preset_name: "lead".into(),
                action: Action::SetParams {
                    params: vec![("open_synth_state_file".into(), Some(relative.into()))],
                    replace_synth: true,
                    effects: Some(vec![]),
                    patch_label: Some(saved.name),
                },
            },
        )
        .await;
        let Err(issue) = result else {
            panic!("an unsupported native patch must not be published");
        };
        assert_eq!(issue.code, "clip.patch_state");
        assert!(
            issue
                .message
                .contains("unsupported OpenSynth document version"),
            "{issue:?}"
        );
        let inner = state.lock_inner();
        assert_eq!(Base::capture(&inner), base);
        assert_eq!(inner.dsl_source, before.0);
        assert_eq!(inner.undo.undo_entries().len(), before.1);
    }

    #[tokio::test]
    async fn authored_preset_edits_opensynth_params_kit_pads_and_randomize() {
        let source = r#"@project "Preset Test"
  tempo: 120
@preset lead | source: builtin, plugin: "builtin.open_synth"
  params: {filter.cutoff: 2000Hz}
@kit drums | max_voices: 16
  pad kick | note: C2
@clip c
  - v | preset: lead
    @0 C4 q

@track T1
  clip: c [0 - 4]
"#;
        let (_dir, state, base) = open_state(source);

        // Edit OpenSynth parameter.
        apply(
            &state,
            Request {
                base,
                preset_name: "lead".into(),
                action: Action::SetParams {
                    params: vec![
                        ("filter.cutoff".into(), Some("4500Hz".into())),
                        ("osc.a.unison".into(), Some("4".into())),
                    ],
                    replace_synth: false,
                    effects: None,
                    patch_label: None,
                },
            },
        )
        .await
        .expect("set opensynth params");

        // Edit Kit pad note + decay + layer sample.
        let base = Base::capture(&state.lock_inner());
        apply(
            &state,
            Request {
                base,
                preset_name: "drums".into(),
                action: Action::SetParams {
                    params: vec![
                        ("pad.snare.note".into(), Some("38".into())),
                        ("pad.snare.decay".into(), Some("0.35s".into())),
                        ("layer.snare.0.sample".into(), Some("\"snare.wav\"".into())),
                    ],
                    replace_synth: false,
                    effects: None,
                    patch_label: None,
                },
            },
        )
        .await
        .expect("set kit pad params");

        // Randomize OpenSynth preset.
        let base = Base::capture(&state.lock_inner());
        apply(
            &state,
            Request {
                base,
                preset_name: "lead".into(),
                action: Action::Randomize { seed: 42 },
            },
        )
        .await
        .expect("randomize preset");

        let inner = state.lock_inner();
        let authored = inner.authored.as_ref().unwrap();
        let drums = authored
            .project
            .presets
            .iter()
            .find(|p| p.name == "drums")
            .unwrap();
        let PresetSource::Kit { pads, layers, .. } = &drums.source else {
            panic!("expected kit");
        };
        assert_eq!(pads.len(), 2);
        assert_eq!(pads[1].name, "snare");
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0].sample, "snare.wav");
    }

    #[tokio::test]
    async fn authored_macro_learn_binds_unbinds_and_reports_unsupported() {
        let source = r#"@project "Macro Test"
  tempo: 120
@preset lead | source: builtin, plugin: "builtin.open_synth"
  params: {filter.cutoff: 2000Hz}
@clip c
  - v | preset: lead
    @0 C4 q

@track T1
  clip: c [0 - 4]
"#;
        let (_dir, state, base) = open_state(source);

        // Bind macro 1 to filter.cutoff.
        let (project, session) = {
            let inner = state.lock_inner();
            let authored = inner.authored.as_ref().unwrap();
            (authored.project.clone(), authored.session.clone())
        };
        let (cand, bound) = stage(
            project,
            session.as_ref(),
            None,
            Request {
                base,
                preset_name: "lead".into(),
                action: Action::MacroLearn {
                    macro_index: 1,
                    control: "filter.cutoff".into(),
                },
            },
        )
        .expect("bind macro 1");
        let bound = bound.expect("bound result");
        assert_eq!(bound.status, MacroLearnStatus::Bound);
        assert_eq!(bound.slot, Some(1));
        let bound_project = cand.expect("candidate").document.project;

        // Same macro + control unbinds cleanly.
        let (cand2, unbound) = stage(
            bound_project.clone(),
            None,
            None,
            Request {
                base,
                preset_name: "lead".into(),
                action: Action::MacroLearn {
                    macro_index: 1,
                    control: "filter.cutoff".into(),
                },
            },
        )
        .expect("unbind macro 1");
        let unbound = unbound.expect("unbound result");
        assert_eq!(unbound.status, MacroLearnStatus::Unbound);
        assert_eq!(unbound.slot, Some(1));
        assert!(cand2.is_some());

        // Unsupported control returns Unsupported with no document change.
        let (cand3, unsupported) = stage(
            bound_project,
            None,
            None,
            Request {
                base,
                preset_name: "lead".into(),
                action: Action::MacroLearn {
                    macro_index: 1,
                    control: "nonexistent.param".into(),
                },
            },
        )
        .expect("unsupported macro learn");
        assert!(cand3.is_none());
        assert_eq!(
            unsupported.expect("unsupported result").status,
            MacroLearnStatus::Unsupported
        );
    }

    #[tokio::test]
    async fn authored_opensynth_single_batch_clear_and_lfo_edits_save_undo_redo_and_reopen() {
        let source = r#"@ocp "0.1.0"

@project "Playable Authored Synth"
  tempo: 120
  time_signature: 4/4

@preset Tone | source: builtin, plugin: "builtin.open_synth"
  params: {osc.a.waveform: 1, filter.cutoff: 1200Hz, lfo.shape: 1, lfo.shape.points: 5, lfo.shape.x: [0, 0.25, 0.5, 0.75, 1], lfo.shape.y: [0, 0.75, 1, 0.35, 0], lfo.shape.curve: [0.5, 0.5, 0.5, 0.5, 0.5], fx.count: 2, fx.1.type: delay, fx.1.mix: 0.2, fx.1.time: 0.375, fx.2.type: conv, fx.2.mix: 0.1, fx.2.ir_file: "assets/Impulse.wav"}

@clip Note
  - tone | preset: Tone
    @0 C4 h mp

@track "Synth"
  clip: Note [1:1 - 2:1]
"#;
        let (dir, state, base) = open_state(source);
        let param_of = |name: &str| -> Option<Value> {
            let inner = state.lock_inner();
            let preset = inner
                .authored
                .as_ref()
                .expect("authored document")
                .project
                .presets
                .iter()
                .find(|p| p.name == "Tone")
                .expect("Tone preset");
            preset
                .params
                .iter()
                .find(|(key, _)| key.canonical_text() == name)
                .map(|(_, value)| value.clone())
        };

        // 1. Atomic single edit: filter.routing = Reverse serial (2).
        apply(
            &state,
            Request {
                base,
                preset_name: "Tone".into(),
                action: Action::SetParams {
                    params: vec![("filter.routing".into(), Some("2".into()))],
                    replace_synth: false,
                    effects: None,
                    patch_label: None,
                },
            },
        )
        .await
        .expect("set filter.routing");
        assert_eq!(param_of("filter.routing"), Some(Value::Number(2.0)));

        // 2. Batch edit: add FX modulation route 1.
        let base = Base::capture(&state.lock_inner());
        apply(
            &state,
            Request {
                base,
                preset_name: "Tone".into(),
                action: Action::SetParams {
                    params: vec![
                        ("fxmod.1.source".into(), Some("0".into())),
                        ("fxmod.1.fx_index".into(), Some("0".into())),
                        ("fxmod.1.parameter".into(), Some("1".into())),
                        ("fxmod.1.amount".into(), Some("0.5".into())),
                        ("fxmod.1.bipolar".into(), Some("0".into())),
                    ],
                    replace_synth: false,
                    effects: None,
                    patch_label: None,
                },
            },
        )
        .await
        .expect("add fxmod route");
        assert_eq!(param_of("fxmod.1.amount"), Some(Value::Number(0.5)));

        // 3. Clear convolution impulse file.
        let base = Base::capture(&state.lock_inner());
        apply(
            &state,
            Request {
                base,
                preset_name: "Tone".into(),
                action: Action::SetParams {
                    params: vec![("fx.2.ir_file".into(), None)],
                    replace_synth: false,
                    effects: None,
                    patch_label: None,
                },
            },
        )
        .await
        .expect("clear fx.2.ir_file");
        assert_eq!(param_of("fx.2.ir_file"), None);

        // 4. Batch LFO curve preset edit (Triangle: 3 points + arrays).
        let base = Base::capture(&state.lock_inner());
        apply(
            &state,
            Request {
                base,
                preset_name: "Tone".into(),
                action: Action::SetParams {
                    params: vec![
                        ("lfo.shape".into(), Some("1".into())),
                        ("lfo.shape.points".into(), Some("3".into())),
                        ("lfo.shape.x".into(), Some("[0, 0.5, 1]".into())),
                        ("lfo.shape.y".into(), Some("[0, 1, 0]".into())),
                        ("lfo.shape.curve".into(), Some("[0.5, 0.5, 0.5]".into())),
                    ],
                    replace_synth: false,
                    effects: None,
                    patch_label: None,
                },
            },
        )
        .await
        .expect("apply triangle LFO batch");
        assert_eq!(param_of("lfo.shape.points"), Some(Value::Number(3.0)));
        assert_eq!(
            param_of("lfo.shape.x"),
            Some(Value::Array(vec![0.0, 0.5, 1.0]))
        );

        // Save to disk and verify reopening parses cleanly with zero playback gap and exact params.
        let saved_path = dir.path().join("saved-opensynth.ocp");
        let saved_source = state.lock_inner().dsl_source.clone();
        std::fs::write(&saved_path, &saved_source).expect("write saved ocp");
        let reopened = Candidate::parse(std::fs::read_to_string(&saved_path).expect("read ocp"))
            .expect("reopen saved ocp");
        assert!(
            reopened.document.playback_gap.is_none(),
            "reopened document must stay playable: {:?}",
            reopened.document.playback_gap
        );
        let reopened_tone = reopened
            .document
            .project
            .presets
            .iter()
            .find(|p| p.name == "Tone")
            .expect("reopened Tone preset");
        let reopened_param = |name: &str| {
            reopened_tone
                .params
                .iter()
                .find(|(key, _)| key.canonical_text() == name)
                .map(|(_, value)| value.clone())
        };
        assert_eq!(reopened_param("filter.routing"), Some(Value::Number(2.0)));
        assert_eq!(reopened_param("fxmod.1.amount"), Some(Value::Number(0.5)));
        assert_eq!(reopened_param("fx.2.ir_file"), None);
        assert_eq!(reopened_param("lfo.shape.points"), Some(Value::Number(3.0)));
        assert_eq!(
            reopened_param("lfo.shape.y"),
            Some(Value::Array(vec![0.0, 1.0, 0.0]))
        );

        // Undo all four atomic steps one by one, then Redo back to the final state.
        state.lock_inner().undo_step().expect("undo LFO batch");
        assert_eq!(param_of("lfo.shape.points"), Some(Value::Number(5.0)));
        assert_eq!(param_of("fx.2.ir_file"), None);

        state.lock_inner().undo_step().expect("undo IR clear");
        assert_eq!(
            param_of("fx.2.ir_file"),
            Some(Value::Text("assets/Impulse.wav".into()))
        );
        assert_eq!(param_of("fxmod.1.amount"), Some(Value::Number(0.5)));

        state.lock_inner().undo_step().expect("undo fxmod batch");
        assert_eq!(param_of("fxmod.1.amount"), None);
        assert_eq!(param_of("filter.routing"), Some(Value::Number(2.0)));

        state.lock_inner().undo_step().expect("undo filter.routing");
        assert_eq!(param_of("filter.routing"), None);

        for _ in 0..4 {
            state.lock_inner().redo_step().expect("redo step");
        }
        assert_eq!(param_of("filter.routing"), Some(Value::Number(2.0)));
        assert_eq!(param_of("fxmod.1.amount"), Some(Value::Number(0.5)));
        assert_eq!(param_of("fx.2.ir_file"), None);
        assert_eq!(param_of("lfo.shape.points"), Some(Value::Number(3.0)));
    }

    #[tokio::test]
    async fn whole_patch_replace_clears_prior_state_and_undo_restores_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state_file = dir.path().join("base.json");
        let document = oc_synth::synth::document::PatchDocument {
            version: oc_synth::synth::document::PatchDocument::PORTABLE_VERSION,
            name: "Base".into(),
            author: "OpenCompose".into(),
            category: "Synth".into(),
            use_policy: "free".into(),
            patch: oc_synth::synth::SynthPatch::default(),
        };
        std::fs::write(&state_file, document.to_json().expect("serialize patch"))
            .expect("write portable patch state");

        let source = r#"@ocp "0.1.0"
@project "Replace State Test"
@preset Lead | source: builtin, plugin: "builtin.open_synth", state: "base.json"
  params: {filter.cutoff: 800Hz}
"#;
        let path = dir.path().join("replace-state.ocp");
        let state = AppState::new();
        {
            let mut inner = state.lock_inner();
            crate::commands::install_clip_project(
                &mut inner,
                path,
                Candidate::parse(source.into()).expect("parse fixture"),
                true,
            )
            .expect("install fixture");
        }
        let base = Base::capture(&state.lock_inner());
        apply(
            &state,
            Request {
                base,
                preset_name: "Lead".into(),
                action: Action::SetParams {
                    params: vec![("filter.cutoff".into(), Some("2400".into()))],
                    replace_synth: true,
                    effects: Some(vec![]),
                    patch_label: Some("Init".into()),
                },
            },
        )
        .await
        .expect("replace synth patch");

        {
            let inner = state.lock_inner();
            let lead = &inner.authored.as_ref().unwrap().project.presets[0];
            assert_eq!(
                lead.state, None,
                "replace_synth must detach prior state file"
            );
            assert_eq!(lead.create_from, None);
        }

        state.lock_inner().undo_step().expect("undo replace");
        {
            let inner = state.lock_inner();
            let lead = &inner.authored.as_ref().unwrap().project.presets[0];
            assert_eq!(lead.state.as_deref(), Some("base.json"));
        }
    }

    #[test]
    fn authored_audition_resolves_unplaced_opensynth_preset_and_inserts() {
        let source = r#"@ocp "0.1.0"
@project "Unplaced Audition"
@preset UnplacedLead | source: builtin, plugin: "builtin.open_synth"
  params: {osc.a.waveform: saw, osc.a.level: 70%, fx.count: 1, fx.1.type: delay, fx.1.time: 375ms}
  effects:
    - reverb: mix=25%
"#;
        let (_dir, state, _base) = open_state(source);
        let inner = state.lock_inner();
        assert!(
            inner
                .project
                .presets
                .iter()
                .all(|p| p.name != "UnplacedLead"),
            "lowered score omits unplaced authored presets"
        );
        let resolved = crate::commands::resolve_audition_preset(&inner, "UnplacedLead")
            .expect("resolve unplaced authored OpenSynth preset");
        assert_eq!(resolved.plugin.as_deref(), Some(oc_synth::synth::PLUGIN_ID));
        let param = |key: &str| {
            resolved
                .params
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(param("osc.a.waveform"), Some(ParamValue::Number(1.0)));
        assert_eq!(param("osc.a.level"), Some(ParamValue::Number(0.7)));
        assert_eq!(param("fx.1.time"), Some(ParamValue::Number(0.375)));
        assert_eq!(
            resolved.effects.len(),
            1,
            "main-port preset insert must be preserved for audition"
        );
    }

    #[tokio::test]
    async fn factory_replace_clears_inserts_dedups_aliases_and_inspects_inherited_fx() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut base_patch = oc_synth::synth::SynthPatch::default();
        let mut delay = oc_synth::synth::SynthFx::new(oc_synth::synth::SynthFxType::Delay);
        delay.set_param("time", 0.25);
        delay.set_param("feedback", 0.45);
        base_patch.fx.push(delay);
        base_patch.mod_routes[0] = oc_synth::synth::ModRoute {
            source: oc_synth::synth::ModSource::Macro1,
            destination: oc_synth::synth::ModDestination::FilterCutoff,
            amount: 0.6,
            bipolar: false,
            pitch_range: 12.0,
            ..Default::default()
        };
        let doc = oc_synth::synth::document::PatchDocument {
            version: oc_synth::synth::document::PatchDocument::PORTABLE_VERSION,
            name: "Base Delay".into(),
            author: "OpenCompose".into(),
            category: "Synth".into(),
            use_policy: "free".into(),
            patch: base_patch,
        };
        std::fs::write(dir.path().join("delay.json"), doc.to_json().unwrap()).unwrap();

        let source = r#"@ocp "0.1.0"
@project "Inherited FX Inspect"
@preset Lead | source: builtin, plugin: "builtin.open_synth"
  params: {open_synth_state_file: "delay.json", fx.1.time: 375ms}
  effects:
    - reverb: mix=25%
@clip c
  - v | preset: Lead
    @0 C4 q
@track T1
  clip: c [1:1 - 2:1]
"#;
        let path = dir.path().join("project.ocp");
        let state = AppState::new();
        {
            let mut inner = state.lock_inner();
            crate::commands::install_clip_project(
                &mut inner,
                path,
                Candidate::parse(source.into()).expect("parse fixture"),
                true,
            )
            .expect("install fixture");
        }

        // 1. Inspecting the inherited rack returns the pure base inherited slot
        //    (without baking scalar overrides so edits/undos overlay client-side
        //    without re-reading external state), and preserves pre-compaction
        //    source slot indices for sparse racks.
        {
            let inner = state.lock_inner();
            let slots = crate::commands::inspect_synth_fx_rack_inner(&inner, "Lead")
                .expect("inspect inherited FX rack");
            assert_eq!(slots.len(), 1);
            assert_eq!(slots[0].kind, "delay");
            assert_eq!(slots[0].index, 1);
            assert!(
                slots[0]
                    .params
                    .iter()
                    .any(|(k, v)| k == "time" && v.as_f64() == Some(0.25))
            );
            assert!(
                slots[0]
                    .params
                    .iter()
                    .any(|(k, v)| k == "feedback" && v.as_f64() == Some(0.45))
            );
        }
        let sparse_source = r#"@ocp "0.1.0"
@project "Sparse FX Inspect"
@preset Lead | source: builtin, plugin: "builtin.open_synth"
  params: {open_synth_state_file: "delay.json", fx.3.type: reverb}
@clip c
  - v | preset: Lead
    @0 C4 q
@track T1
  clip: c [1:1 - 2:1]
"#;
        {
            let sparse_state = AppState::new();
            let mut inner = sparse_state.lock_inner();
            crate::commands::install_clip_project(
                &mut inner,
                dir.path().join("sparse.ocp"),
                Candidate::parse(sparse_source.into()).expect("parse sparse fixture"),
                true,
            )
            .expect("install sparse fixture");
            let slots = crate::commands::inspect_synth_fx_rack_inner(&inner, "Lead")
                .expect("inspect sparse inherited FX rack");
            assert_eq!(slots.len(), 2);
            assert_eq!(slots[0].index, 1);
            assert_eq!(slots[0].kind, "delay");
            assert_eq!(slots[1].index, 3);
            assert_eq!(slots[1].kind, "reverb");
        }

        // 2. Macro learn on an inherited Macro1->FilterCutoff route mutes it explicitly (mod.1.amount = 0).
        let base = Base::capture(&state.lock_inner());
        let _reply = apply(
            &state,
            Request {
                base,
                preset_name: "Lead".into(),
                action: Action::MacroLearn {
                    macro_index: 1,
                    control: "filter.cutoff".into(),
                },
            },
        )
        .await
        .expect("macro learn unbind inherited route");
        {
            let inner = state.lock_inner();
            let lead = &inner.authored.as_ref().unwrap().project.presets[0];
            assert!(lead.params.iter().any(|(k, v)| {
                k.canonical_text() == "mod.1.amount" && *v == Value::Number(0.0)
            }));
        }

        // 3. Whole-patch replace with empty effects clears the existing `effects:` block cleanly
        //    and deduplicates alias pairs in the same batch without `authored.duplicate`.
        let base = Base::capture(&state.lock_inner());
        apply(
            &state,
            Request {
                base,
                preset_name: "Lead".into(),
                action: Action::SetParams {
                    params: vec![
                        ("osc.a.unison".into(), Some("7".into())),
                        ("unison.voices".into(), Some("5".into())),
                    ],
                    replace_synth: true,
                    effects: Some(vec![]),
                    patch_label: Some("Factory Init".into()),
                },
            },
        )
        .await
        .expect("replace synth with empty effects and alias pair must succeed");
        {
            let inner = state.lock_inner();
            let lead = &inner.authored.as_ref().unwrap().project.presets[0];
            assert!(
                lead.effects.is_empty(),
                "empty effects replace must remove the main-port insert group"
            );
            let unison_entries: Vec<_> = lead
                .params
                .iter()
                .filter(|(k, _)| {
                    matches!(
                        k.canonical_text().as_str(),
                        "osc.a.unison" | "unison.voices"
                    )
                })
                .collect();
            assert_eq!(unison_entries.len(), 1);
            assert_eq!(unison_entries[0].1, Value::Number(5.0));
        }
    }
}
