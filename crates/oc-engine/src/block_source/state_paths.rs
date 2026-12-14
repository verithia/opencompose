//! Project-relative instrument state for the streaming loader. Inserts and
//! native instruments have their own resource owners.
use super::{ParamValue, Path, Project};
use crate::render_cache::{PluginStateInput, streaming_state_input};
use oc_dsl::media::{PluginStateEncoding, normalized_plugin_state_parameter};
use oc_host::preset_parameters::host_parameter_key;
use std::collections::HashMap;

fn file_alias((name, value): &(String, ParamValue)) -> bool {
    matches!(value, ParamValue::String(path) if Path::new(path).is_relative())
        && matches!(
            normalized_plugin_state_parameter(&host_parameter_key(name)),
            Some((
                _,
                PluginStateEncoding::File | PluginStateEncoding::ImportedVst3Resource
            ))
        )
}

/// Hosted reads receive the root again during both initial build and rebuild.
/// Make the selected path absolute without touching the file or resolving
/// symlinks. Never re-encode a non-Unicode project directory lossily.
fn prepare_file(value: &mut ParamValue, root: Option<&Path>) -> Result<(), String> {
    let ParamValue::String(text) = value else {
        return Ok(());
    };
    let path = Path::new(text);
    if path.is_absolute() {
        return Ok(());
    }
    let root = root.ok_or("Relative instrument asset requires a saved project directory")?;
    #[cfg(windows)]
    if matches!(
        path.components().next(),
        Some(std::path::Component::Prefix(_))
    ) {
        return Err("Drive-relative instrument state requires an absolute path".into());
    }
    let resolved = std::path::absolute(root.join(path))
        .map_err(|error| format!("Cannot resolve instrument state path: {error}"))?;
    *text = resolved
        .into_os_string()
        .into_string()
        .map_err(|_| "Instrument state path is not valid Unicode")?;
    Ok(())
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Owner {
    Preset(usize, usize),
    Track(usize, usize),
}

pub(super) fn prepare(project: &mut Project, root: Option<&Path>) -> Result<(), String> {
    if !project
        .presets
        .iter()
        .flat_map(|preset| &preset.params)
        .chain(
            project
                .tracks
                .iter()
                .flat_map(|track| track.engine_params.iter().flatten()),
        )
        .any(file_alias)
    {
        return Ok(());
    }

    let definitions: HashMap<_, _> = project
        .presets
        .iter()
        .enumerate()
        // The DSL resolver and streaming lane lookup use the first declaration.
        .rev()
        .map(|(index, preset)| (preset.name.as_str(), index))
        .collect();
    let mut files = Vec::new();
    let mut select = |index: usize, track: Option<usize>| {
        let preset = &project.presets[index];
        let Some(format @ ("vst2" | "vst3" | "clap" | "lv2" | "au")) = preset.source.as_deref()
        else {
            return;
        };
        let overrides = track
            .and_then(|t| project.tracks[t].engine_params.as_deref())
            .unwrap_or_default();
        let params = preset.params.iter().chain(overrides);
        // VST3 import has its own resolver ahead of hex and file aliases.
        let (position, path) = if format == "vst3"
            && let Some((position, (_, ParamValue::String(path)))) =
                params.clone().enumerate().find(|(_, (key, value))| {
                    matches!(value, ParamValue::String(_))
                        && matches!(
                            normalized_plugin_state_parameter(&host_parameter_key(key)),
                            Some((_, PluginStateEncoding::ImportedVst3Resource))
                        )
                }) {
            (position, path.as_str())
        } else if let Some((position, PluginStateInput::File(path))) = streaming_state_input(
            params,
            &format!("{format}statehex"),
            &format!("{format}statefile"),
        ) {
            (position, path)
        } else {
            return;
        };
        if Path::new(path).is_relative() {
            if position < preset.params.len() {
                files.push(Owner::Preset(index, position));
            } else if let Some(t) = track {
                files.push(Owner::Track(t, position - preset.params.len()));
            }
        }
    };
    // A standalone preset can be prepared before any track exists. Otherwise
    // only lane winners require a root. An inherited or shadowed definition
    // must not force a saved directory when all its uses select inline state.
    if project.tracks.is_empty() {
        for index in 0..project.presets.len() {
            select(index, None);
        }
    } else {
        let mut visited = std::collections::HashSet::new();
        crate::source_lanes::visit_instrument_presets(project, |owner, preset| {
            if let Some(&index) = definitions.get(preset)
                && visited.insert((owner, index))
            {
                select(index, Some(owner));
            }
        });
    }
    files.sort_unstable();
    files.dedup();
    for file in files {
        let value = match file {
            Owner::Preset(index, position) => &mut project.presets[index].params[position].1,
            Owner::Track(index, position) => {
                &mut project.tracks[index]
                    .engine_params
                    .as_mut()
                    .ok_or("Missing instrument state parameters on selected track")?[position]
                    .1
            }
        };
        prepare_file(value, root)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
