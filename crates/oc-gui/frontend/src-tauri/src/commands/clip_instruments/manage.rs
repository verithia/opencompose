//! Project preset management (rename, duplicate, delete) on authored documents.
use super::*;
use crate::state::clip_document::Candidate;
use oc_dsl::authored::{
    EffectId,
    ops::{Definition, Edit, EditError, Editor, Target as OpTarget},
    parse_document,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManageRequest {
    base: Base,
    action: ManageAction,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ManageAction {
    Create {
        name: String,
        source: String,
        #[serde(default)]
        program: Option<u8>,
        #[serde(default)]
        plugin: Option<String>,
        #[serde(default)]
        file: Option<String>,
    },
    Rename {
        preset_id: PresetId,
        name: String,
    },
    Duplicate {
        preset_id: PresetId,
        name: Option<String>,
    },
    Delete {
        preset_id: PresetId,
    },
}

fn parse_device_kind(source: &str) -> Result<oc_dsl::authored::DeviceKind, Issue> {
    use oc_dsl::authored::DeviceKind;
    match source.to_ascii_lowercase().as_str() {
        "builtin" => Ok(DeviceKind::Builtin),
        "soundfont" => Ok(DeviceKind::Soundfont),
        "sample" => Ok(DeviceKind::Sample),
        "clap" => Ok(DeviceKind::Clap),
        "vst3" => Ok(DeviceKind::Vst3),
        "vst2" => Ok(DeviceKind::Vst2),
        "au" => Ok(DeviceKind::Au),
        "lv2" => Ok(DeviceKind::Lv2),
        other => Err(Issue::refusal(
            "clip.preset_source",
            format!("Unsupported preset source '{other}'."),
        )),
    }
}

fn validate_preset_name(name: &str) -> Result<String, Issue> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(Issue::refusal(
            "clip.preset_name",
            "Choose a valid preset name.",
        ));
    }
    Ok(trimmed.to_owned())
}

pub(super) async fn apply(state: &AppState, request: ManageRequest) -> Result<EditReply, Issue> {
    let label = match &request.action {
        ManageAction::Create { .. } => "Add preset",
        ManageAction::Rename { .. } => "Rename preset",
        ManageAction::Duplicate { .. } => "Duplicate preset",
        ManageAction::Delete { .. } => "Delete preset",
    };
    clip_scoped::edit_staged(
        state,
        request.base,
        label,
        move |project, session, source, _| {
            let proof = session.map(|s| &**s);
            match request.action {
                ManageAction::Create {
                    name,
                    source: kind_str,
                    program,
                    plugin,
                    file,
                } => {
                    let next_name = validate_preset_name(&name)?;
                    if project.presets.iter().any(|p| p.name == next_name) {
                        return Err(Issue::refusal(
                            "clip.duplicate",
                            "A preset with this name already exists.",
                        ));
                    }
                    let mut project = project;
                    let mut ids = Ids::for_project(&project, ClipId(0), proof)?;
                    let is_kit = kind_str.eq_ignore_ascii_case("builtin")
                        && plugin.as_deref() == Some("builtin.drumkit");
                    let preset_source = if is_kit {
                        oc_dsl::authored::PresetSource::Kit {
                            max_voices: Some(16),
                            pads: Vec::new(),
                            layers: Vec::new(),
                        }
                    } else {
                        let kind = parse_device_kind(&kind_str)?;
                        oc_dsl::authored::PresetSource::Device {
                            kind,
                            plugin: if kind == oc_dsl::authored::DeviceKind::Builtin {
                                Some(
                                    plugin
                                        .unwrap_or_else(|| oc_synth::synth::PLUGIN_ID.to_owned()),
                                )
                            } else {
                                plugin
                            },
                            program,
                            file,
                            root_note: None,
                        }
                    };
                    let before_presets = project.presets.len();
                    let before_clips = project.clips.len();
                    project.presets.push(oc_dsl::authored::Shared::new(
                        oc_dsl::authored::PresetDefinition {
                            id: PresetId(ids.next()?),
                            name: next_name,
                            source: preset_source,
                            create_from: None,
                            state: None,
                            bend_range: None,
                            params: Vec::new(),
                            effects: Vec::new(),
                        },
                    ));
                    Candidate::from_edit_reusing(project, proof, |canonical| {
                        crate::state::clip_document::splice::append_definitions(
                            source.to_owned(),
                            canonical,
                            before_presets,
                            before_clips,
                            false,
                        )
                    })
                    .map(Some)
                }
                ManageAction::Rename { preset_id, name } => {
                    let next_name = validate_preset_name(&name)?;
                    let Some(existing) = project.presets.iter().find(|p| p.id == preset_id) else {
                        return Err(clip_scoped::target());
                    };
                    if existing.name == next_name {
                        return Ok(None);
                    }
                    if project.presets.iter().any(|p| p.name == next_name) {
                        return Err(Issue::refusal(
                            "clip.duplicate",
                            "A preset with this name already exists.",
                        ));
                    }
                    let editor = Editor::with_proof(project, 1, proof)
                        .map_err(clip_scoped::operation)?;
                    let mut gesture = editor.begin();
                    gesture
                        .push(Edit::Rename {
                            target: OpTarget::Definition(Definition::Preset(preset_id)),
                            name: next_name,
                        })
                        .map_err(clip_scoped::operation)?;
                    let updated = editor.preview(&gesture).map_err(clip_scoped::operation)?;
                    Candidate::from_edit_reusing(updated, proof, |canonical| {
                        Ok(canonical.source.text.to_owned())
                    })
                    .map(Some)
                }
                ManageAction::Duplicate { preset_id, name } => {
                    let Some(existing) = project
                        .presets
                        .iter()
                        .find(|p| p.id == preset_id)
                        .cloned()
                    else {
                        return Err(clip_scoped::target());
                    };
                    let mut project = project;
                    let base_name = match name {
                        Some(custom) => validate_preset_name(&custom)?,
                        None => existing.name.clone(),
                    };
                    let new_name = available(
                        &base_name,
                        project.presets.iter().map(|p| p.name.as_str()),
                    );
                    let mut ids = Ids::for_project(&project, ClipId(0), proof)?;
                    let mut copy = (*existing).clone();
                    copy.id = PresetId(ids.next()?);
                    copy.name = new_name;
                    for group in &mut copy.effects {
                        for effect in &mut group.chain {
                            effect.id = EffectId(ids.next()?);
                        }
                    }
                    let before_presets = project.presets.len();
                    let before_clips = project.clips.len();
                    project.presets.push(oc_dsl::authored::Shared::new(copy));
                    Candidate::from_edit_reusing(project, proof, |canonical| {
                        crate::state::clip_document::splice::append_definitions(
                            source.to_owned(),
                            canonical,
                            before_presets,
                            before_clips,
                            false,
                        )
                    })
                    .map(Some)
                }
                ManageAction::Delete { preset_id } => {
                    if !project.presets.iter().any(|p| p.id == preset_id) {
                        return Err(clip_scoped::target());
                    }
                    let editor = Editor::with_proof(project, 1, proof)
                        .map_err(clip_scoped::operation)?;
                    let mut gesture = editor.begin();
                    gesture
                        .push(Edit::Delete(Definition::Preset(preset_id)))
                        .map_err(clip_scoped::operation)?;
                    let updated = editor.preview(&gesture).map_err(|err| match err {
                        EditError::Dependency(_) => Issue::refusal(
                            "clip.preset_in_use",
                            "Cannot delete a preset while a clip, automation lane, or control link still uses it.",
                        ),
                        other => clip_scoped::operation(other),
                    })?;
                    Candidate::from_edit_reusing(updated, proof, |canonical| {
                        // Preserve comments outside the deleted preset declaration.
                        let old = parse_document(source)?;
                        if let Some(index) = old.project.presets.iter().position(|p| p.id == preset_id)
                            && let Some(line) = crate::state::clip_document::splice::document_line(
                                &old,
                                old.project.presets[index].id.0,
                            )
                        {
                            let mut end = line.span.end();
                            let mut tail = line;
                            while let Some(child) = tail.children.last() {
                                end = child.span.end();
                                tail = child;
                            }
                            let rest = &source[end..];
                            let trailing = if rest.starts_with("\r\n") {
                                2
                            } else if rest.starts_with('\n') {
                                1
                            } else {
                                0
                            };
                            let start = source[..line.span.start()]
                                .rfind('\n')
                                .map_or(0, |pos| pos + 1);
                            let mut out = String::with_capacity(source.len());
                            out.push_str(&source[..start]);
                            out.push_str(&source[end + trailing..]);
                            return Ok(out);
                        }
                        Ok(canonical.source.text.to_owned())
                    })
                    .map(Some)
                }
            }
        },
        |_| Ok(()),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_dsl::authored::{DeviceKind, PresetSource};

    #[tokio::test]
    async fn create_authored_opensynth_kit_and_soundfont_presets() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new();
        {
            let mut inner = state.lock_inner();
            crate::commands::install_clip_project(
                &mut inner,
                dir.path().join("create-presets.ocp"),
                Candidate::parse("@project \"Test\"\n  tempo: 120\n".into()).unwrap(),
                true,
            )
            .unwrap();
        }

        let base = Base::capture(&state.lock_inner());
        apply(
            &state,
            ManageRequest {
                base,
                action: ManageAction::Create {
                    name: "Lead".into(),
                    source: "builtin".into(),
                    program: None,
                    plugin: Some("builtin.open_synth".into()),
                    file: None,
                },
            },
        )
        .await
        .expect("create opensynth");

        let base = Base::capture(&state.lock_inner());
        apply(
            &state,
            ManageRequest {
                base,
                action: ManageAction::Create {
                    name: "Drums".into(),
                    source: "builtin".into(),
                    program: None,
                    plugin: Some("builtin.drumkit".into()),
                    file: None,
                },
            },
        )
        .await
        .expect("create kit");

        let base = Base::capture(&state.lock_inner());
        apply(
            &state,
            ManageRequest {
                base,
                action: ManageAction::Create {
                    name: "Piano".into(),
                    source: "soundfont".into(),
                    program: Some(0),
                    plugin: None,
                    file: None,
                },
            },
        )
        .await
        .expect("create soundfont");

        // Duplicate name is refused.
        let base = Base::capture(&state.lock_inner());
        let dup = apply(
            &state,
            ManageRequest {
                base,
                action: ManageAction::Create {
                    name: "Lead".into(),
                    source: "builtin".into(),
                    program: None,
                    plugin: None,
                    file: None,
                },
            },
        )
        .await
        .unwrap_err();
        assert_eq!(dup.code, "clip.duplicate");

        let inner = state.lock_inner();
        let presets = &inner.authored.as_ref().unwrap().project.presets;
        assert_eq!(presets.len(), 3);
        assert!(matches!(
            &presets[0].source,
            PresetSource::Device {
                kind: DeviceKind::Builtin,
                plugin: Some(p),
                ..
            } if p == "builtin.open_synth"
        ));
        assert!(matches!(&presets[1].source, PresetSource::Kit { .. }));
        assert!(matches!(
            &presets[2].source,
            PresetSource::Device {
                kind: DeviceKind::Soundfont,
                program: Some(0),
                ..
            }
        ));
    }
}
