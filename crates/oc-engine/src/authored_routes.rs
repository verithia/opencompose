//! Bind authored names with facts from the playback source's native layout.
use crate::block_source::BlockSource;
use oc_dsl::{
    ast::Project as Score,
    authored::{
        Project,
        lowering::ScorePurpose,
        routing::{NativeOutputPort, NativePortRef, PortSupport},
        validation::{Capabilities, Severity},
    },
};
use oc_host::ports::AudioPort;
use std::path::Path;

/// Resolve named routes before the score hands flat pairs to the renderer.
/// Each probe applies the document's preset state through the normal source
/// owner. Numeric-only projects do not instantiate an inventory probe.
pub fn capabilities(
    project: &Project,
    sample_rate: u32,
    root: Option<&Path>,
) -> Result<Capabilities, String> {
    let mut capabilities = Capabilities::default();
    let probes = project
        .native_output_probes()
        .map_err(|error| error.to_string())?;
    if !probes.is_empty() {
        crate::encode::validate_sample_rate(sample_rate)?;
    }
    for (id, preset) in probes {
        if preset.state.is_some() || preset.create_from.is_some() {
            return Err(format!(
                "Cannot verify named outputs for preset '{}' with a native state selector",
                preset.name
            ));
        }
        let source = BlockSource::new(
            Some(&preset),
            &preset.params,
            Path::new(""),
            sample_rate,
            project.properties().tempo,
            root,
        )?;
        let names: Vec<_> = match &source {
            BlockSource::Clap(plugin) => plugin
                .output_port_names()
                .map(|name| name.map(str::to_owned))
                .collect(),
            BlockSource::Vst3(plugin) => plugin
                .output_port_names()
                .map(|name| name.map(str::to_owned))
                .collect(),
            _ => continue,
        };
        let ports = source.output_ports();
        if names.len() == ports.len() {
            capabilities
                .native_outputs
                .insert(id, inventory(&ports, names)?);
        }
    }
    Ok(capabilities)
}

/// Recheck authored relationships that could not be decided when the
/// document opened without a device inventory.
pub fn validate_captured(project: &Project, caps: &Capabilities) -> Result<(), String> {
    if !caps.native_outputs.is_empty()
        && let Some(finding) = project
            .validate_with(caps)
            .into_iter()
            .find(|finding| finding.severity() == Severity::Error)
    {
        return Err(finding.to_string());
    }
    Ok(())
}

pub fn lower(
    project: &Project,
    purpose: ScorePurpose,
    sample_rate: u32,
    root: Option<&Path>,
) -> Result<Score, String> {
    let caps = capabilities(project, sample_rate, root)?;
    validate_captured(project, &caps)?;
    project
        .lower_with_capabilities(purpose, &caps)
        .map_err(|error| error.to_string())
}

fn inventory(
    buses: &[AudioPort],
    names: Vec<Option<String>>,
) -> Result<Vec<NativeOutputPort>, String> {
    let total = buses
        .iter()
        .try_fold(0u32, |total, port| total.checked_add(port.channels))
        .filter(|&total| total as usize <= oc_dsl::authored::MAX_EDGES)
        .ok_or("Native audio output layout is too large")?;
    let mut inventory: Vec<_> = (1..=total.div_ceil(2))
        .map(|number| NativeOutputPort::declared(number, None))
        .collect();
    let mut first = 0;
    for (bus, (port, name)) in buses.iter().zip(names).enumerate() {
        let end = first + port.channels;
        // A flat pair can straddle two odd-width buses. Such a pair stays
        // selectable by number but has no single native bus identity.
        if first % 2 == 0 && port.first_pair == first as usize / 2 {
            for flat in first / 2..end / 2 {
                inventory[flat as usize] = NativeOutputPort::hosted(
                    flat + 1,
                    (port.channels == 2).then(|| name.clone()).flatten(),
                    NativePortRef {
                        bus: bus as u32,
                        pair: flat - first / 2,
                        channels: port.channels,
                        pairs: port.pair_count() as u32,
                    },
                    PortSupport::Ready,
                );
            }
        }
        first = end;
    }
    Ok(inventory)
}
