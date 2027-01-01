//! Add an instrument, inspect/replace presets safely, copy from another
//! project, and manage project presets.
pub(crate) mod external;
pub(crate) mod isolate;
mod manage;
pub(crate) mod plan;
mod replace;

use super::{
    clip_reply::EditReply,
    clip_scoped::{self, Base, Ids, Scope},
    shared::run_blocking,
};
use crate::state::{AppState, clip_document::Issue};
use oc_dsl::{
    ast::Pitch,
    authored::{
        ClipContent, ClipId, DefinitionSlot, DeviceKind, InstrumentDefinition, InstrumentId, Pad,
        PlacementId, PresetDefinition, PresetId, PresetSource, Project,
    },
};
use oc_host::{PluginCategory, PluginFormat, PluginInfo};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AddInstrument {
    base: Base,
    placement_id: Option<PlacementId>,
    clip_id: ClipId,
    scope: Scope,
    source: Source,
}

#[derive(Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Source {
    Reuse {
        preset_id: PresetId,
    },
    Synth {},
    Kit {},
    Soundfont {
        program: u8,
    },
    Plugin {
        format: PluginFormat,
        plugin_id: String,
        inventory_stamp: Option<u64>,
    },
    ExternalProject {
        path: String,
        preset_name: String,
    },
}

impl Source {
    pub(super) fn inventory_stamp(&self) -> Option<u64> {
        match self {
            Self::Plugin {
                inventory_stamp, ..
            } => *inventory_stamp,
            _ => None,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Sources {
    plugins: Vec<Plugin>,
    programs: Vec<Program>,
    inventory_stamp: Option<u64>,
    plugin_inventory: PluginInventoryStatus,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PluginInventoryStatus {
    Ready,
    Unavailable,
    Incomplete,
}

#[derive(Serialize)]
struct Plugin {
    format: PluginFormat,
    id: String,
    name: String,
    vendor: String,
}

#[derive(Serialize)]
struct Program {
    program: u8,
    name: String,
}

fn unavailable() -> Issue {
    Issue::refusal(
        "clip.instrument",
        "The instrument source is unavailable. Choose another source.",
    )
}

// Use the published instrument list. Opening a picker never probes a plug-in or
// exposes an arbitrary path supplied by the client to the native loader.
fn plugins(inventory: &[PluginInfo]) -> Vec<Plugin> {
    let mut seen = HashSet::new();
    let mut ambiguous = HashSet::new();
    let key = |p: &PluginInfo| {
        (
            p.format,
            oc_host::persisted_plugin_selector(p).to_ascii_lowercase(),
        )
    };
    for info in inventory {
        if !seen.insert(key(info)) {
            ambiguous.insert(key(info));
        }
    }
    inventory
        .iter()
        .filter(|p| {
            p.format != PluginFormat::Internal
                && matches!(
                    p.category,
                    PluginCategory::Instrument | PluginCategory::ShellChild
                )
                && !p.id.trim().is_empty()
                && !p.name.trim().is_empty()
                && !ambiguous.contains(&key(p))
                && !p.path.is_empty()
        })
        .map(|p| Plugin {
            format: p.format,
            id: oc_host::persisted_plugin_selector(p),
            name: p.name.clone(),
            vendor: p.vendor.clone(),
        })
        .collect()
}

// Only bank zero is addressed by an authored SoundFont program. Inspect the
// configured bank so a reduced or custom font cannot advertise 128 GM sounds.
fn programs(path: Option<&Path>) -> Vec<Program> {
    let Some(path) = path else { return vec![] };
    let mut programs = Vec::new();
    let mut seen = HashSet::new();
    let mut offset = 0;
    loop {
        let Ok(page) = crate::soundfont_store::inspect_page(path, Some(0), None, offset, Some(128))
        else {
            return vec![];
        };
        for entry in page.programs {
            if entry.program <= 127 && entry.zones > 0 && seen.insert(entry.program) {
                programs.push(Program {
                    program: entry.program as u8,
                    name: entry.name,
                });
            }
        }
        let Some(next) = page.next_offset else {
            return programs;
        };
        offset = next;
    }
}

fn plugin_section(
    snapshot: Option<&oc_host::InventorySnapshot>,
) -> (Vec<Plugin>, Option<u64>, PluginInventoryStatus) {
    let Some(snapshot) = snapshot else {
        return (Vec::new(), None, PluginInventoryStatus::Unavailable);
    };
    let available: Vec<_> = snapshot
        .plugins
        .iter()
        .filter(|info| snapshot.bundle_available(info))
        .cloned()
        .collect();
    (
        plugins(&available),
        Some(snapshot.generation),
        if snapshot.is_complete() {
            PluginInventoryStatus::Ready
        } else {
            PluginInventoryStatus::Incomplete
        },
    )
}

pub(super) fn stale_inventory() -> Issue {
    Issue::refusal(
        "clip.instrument_source_stale",
        "The plugin inventory changed. Select the instrument again.",
    )
}

fn check_inventory_stamp(stamp: Option<u64>, current: Option<u64>) -> Result<(), Issue> {
    if stamp.is_none() || stamp != current {
        return Err(stale_inventory());
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn clip_instrument_sources(
    state: tauri::State<'_, AppState>,
) -> Result<Sources, String> {
    let font = state.lock_inner().audio.soundfont_path.clone();
    run_blocking(move || {
        let snapshot = oc_host::published_scan_snapshot();
        let (plugins, inventory_stamp, plugin_inventory) = plugin_section(snapshot.as_deref());
        Ok(Sources {
            plugins,
            programs: programs(font.as_deref()),
            inventory_stamp,
            plugin_inventory,
        })
    })
    .await
}

fn device(kind: DeviceKind, plugin: Option<String>, program: Option<u8>) -> PresetSource {
    PresetSource::Device {
        kind,
        plugin,
        program,
        file: None,
        root_note: None,
    }
}

fn kit() -> PresetSource {
    // Use the seven real synthesized voices, with no placeholder sample files.
    let pads = [36, 37, 38, 39, 41, 42, 46]
        .into_iter()
        .map(|n| Pad {
            name: oc_synth::drumkit::VoiceKind::from_note(n)
                .unwrap()
                .as_str()
                .into(),
            note: Pitch::from_midi(n).unwrap(),
            gain: None,
            decay: None,
            one_shot: None,
            choke: None,
        })
        .collect();
    PresetSource::Kit {
        max_voices: None,
        pads,
        layers: vec![],
    }
}

fn available<'a>(base: &str, names: impl Iterator<Item = &'a str>) -> String {
    let used: HashSet<_> = names.collect();
    if !used.contains(base) {
        return base.into();
    }
    let mut n = 2;
    loop {
        let name = format!("{base} {n}");
        if !used.contains(name.as_str()) {
            return name;
        }
        n += 1;
    }
}

pub(super) fn build_new_preset(
    project: &Project,
    ids: &mut Ids,
    source: Source,
    font: Option<&Path>,
    dest_project_path: Option<&Path>,
) -> Result<(PresetDefinition, external::StagedFiles), Issue> {
    if let Source::ExternalProject { path, preset_name } = source {
        let existing_names: Vec<String> = project.presets.iter().map(|p| p.name.clone()).collect();
        return external::stage_external_preset(
            Path::new(&path),
            &preset_name,
            dest_project_path,
            &existing_names,
            ids,
        );
    }
    let new = match source {
        Source::Reuse { .. } | Source::ExternalProject { .. } => return Err(unavailable()),
        Source::Synth {} => (
            "OpenSynth".into(),
            device(
                DeviceKind::Builtin,
                Some(oc_synth::synth::PLUGIN_ID.into()),
                None,
            ),
        ),
        Source::Kit {} => ("Drum Kit".into(), kit()),
        Source::Soundfont { program } => {
            let entry = programs(font)
                .into_iter()
                .find(|p| p.program == program)
                .ok_or_else(unavailable)?;
            let name = entry.name.trim();
            let name = if name.is_empty() {
                format!("SoundFont {program}")
            } else {
                name.to_owned()
            };
            (name, device(DeviceKind::Soundfont, None, Some(program)))
        }
        Source::Plugin {
            format,
            plugin_id,
            inventory_stamp,
        } => {
            let snapshot = oc_host::published_scan_snapshot();
            check_inventory_stamp(
                inventory_stamp,
                snapshot.as_ref().map(|scan| scan.generation),
            )?;
            let snapshot = snapshot.ok_or_else(stale_inventory)?;
            let info = oc_host::resolve_inventory_selector(&snapshot.plugins, format, &plugin_id)
                .filter(|info| {
                    snapshot.bundle_available(info)
                        && matches!(
                            info.category,
                            PluginCategory::Instrument | PluginCategory::ShellChild
                        )
                })
                .ok_or_else(stale_inventory)?;
            if !Path::new(&info.path).exists() {
                return Err(unavailable());
            }
            let kind = match format {
                PluginFormat::Internal => return Err(unavailable()),
                PluginFormat::Vst2 => DeviceKind::Vst2,
                PluginFormat::Vst3 => DeviceKind::Vst3,
                PluginFormat::Clap => DeviceKind::Clap,
                PluginFormat::Au => DeviceKind::Au,
                PluginFormat::Lv2 => DeviceKind::Lv2,
            };
            (
                info.name.clone(),
                device(kind, Some(oc_host::persisted_plugin_selector(info)), None),
            )
        }
    };
    let name = available(&new.0, project.presets.iter().map(|p| p.name.as_str()));
    let id = PresetId(ids.next()?);
    Ok((
        PresetDefinition {
            id,
            name,
            source: new.1,
            create_from: None,
            state: None,
            bend_range: None,
            params: vec![],
            effects: vec![],
        },
        external::StagedFiles::empty(),
    ))
}

pub(super) fn add(
    project: &mut Project,
    definition: DefinitionSlot,
    ids: &mut Ids,
    source: Source,
    font: Option<&Path>,
    dest_project_path: Option<&Path>,
) -> Result<external::StagedFiles, Issue> {
    if let Source::Reuse { preset_id } = source {
        let preset = project
            .presets
            .iter()
            .find(|p| p.id == preset_id)
            .map(|p| p.name.clone())
            .ok_or_else(unavailable)?;
        append(project, definition, ids, preset)?;
        return Ok(external::StagedFiles::empty());
    }
    let (preset, staged) = build_new_preset(project, ids, source, font, dest_project_path)?;
    append(project, definition, ids, preset.name.clone())?;
    project.presets.push(oc_dsl::authored::Shared::new(preset));
    Ok(staged)
}

fn append(
    project: &mut Project,
    definition: DefinitionSlot,
    ids: &mut Ids,
    preset: String,
) -> Result<(), Issue> {
    let ClipContent::Instrument(clip) = &mut definition
        .get_mut(project)
        .ok_or_else(clip_scoped::target)?
        .content
    else {
        return Err(clip_scoped::target());
    };
    let name = available(
        &preset,
        clip.instruments.iter().map(|part| part.name.as_str()),
    );
    clip.instruments.push(InstrumentDefinition {
        id: InstrumentId(ids.next()?),
        name,
        preset,
        midi_channel: None,
        transpose: None,
        events: vec![],
        main_mix: None,
    });
    Ok(())
}

#[tauri::command]
pub(crate) async fn clip_inspect_preset_replacement(
    request: plan::InspectRequest,
    state: tauri::State<'_, AppState>,
) -> Result<plan::InspectReply, Issue> {
    plan::inspect_command(request, &state).await
}

#[tauri::command]
pub(crate) async fn clip_external_project_presets(
    path: String,
) -> Result<external::ExternalProjectCatalog, Issue> {
    external::list_presets(path).await
}

#[tauri::command]
pub(crate) async fn clip_manage_preset(
    request: manage::ManageRequest,
    state: tauri::State<'_, AppState>,
) -> Result<EditReply, Issue> {
    manage::apply(&state, request).await
}

#[tauri::command]
pub(crate) async fn clip_replace_preset(
    request: replace::Request,
    state: tauri::State<'_, AppState>,
) -> Result<EditReply, Issue> {
    replace::apply(&state, request).await
}

#[tauri::command]
pub(crate) async fn clip_add_instrument(
    request: AddInstrument,
    state: tauri::State<'_, AppState>,
) -> Result<EditReply, Issue> {
    apply(&state, request).await
}

async fn apply(state: &AppState, request: AddInstrument) -> Result<EditReply, Issue> {
    let (font, dest_project_path) = {
        let inner = state.lock_inner();
        (inner.audio.soundfont_path.clone(), inner.file_path.clone())
    };
    let stamp = request.source.inventory_stamp();
    let staged_files = std::sync::Arc::new(std::sync::Mutex::new(external::StagedFiles::empty()));
    let staged_for_edit = std::sync::Arc::clone(&staged_files);
    let reply = clip_scoped::edit_if(
        state,
        request.base,
        clip_scoped::Target::request(request.placement_id, Some(request.clip_id), request.scope)?,
        "Add instrument",
        move |project, _, ids, _| {
            let staged = add(
                project,
                ids.selected_definition_slot()?,
                ids,
                request.source,
                font.as_deref(),
                dest_project_path.as_deref(),
            )?;
            staged_for_edit
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend(staged);
            Ok(())
        },
        move |_| {
            stamp
                .map(|stamp| {
                    oc_host::pin_plugin_inventory_generation(stamp).ok_or_else(stale_inventory)
                })
                .transpose()
        },
    )
    .await?;
    staged_files
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear_keep();
    Ok(reply)
}

#[cfg(test)]
mod tests;
