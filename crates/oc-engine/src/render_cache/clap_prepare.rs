//! Main-thread preparation of request-owned CLAP render owners.
use super::*;
use crate::render_cancel::{self, CancelToken};

/// Instantiate the lowered performance owners, keyed by their score preset.
/// Call after selection and outside document locks. The cache applies state
/// and parameters once per pass, before splitting the mix into batches.
pub fn load_project_clap_instances(
    project: &Project,
    sample_rate: u32,
    cancel: Option<&CancelToken>,
) -> Result<HashMap<String, ClapInstance>, String> {
    let mut instances = HashMap::new();
    if !project
        .presets
        .iter()
        .any(|p| p.source.as_deref() == Some("clap"))
    {
        return Ok(instances);
    }
    let score = oc_dsl::preset::resolve_cow(project)?;
    for preset in &score.presets {
        let Some(plugin_id) = preset
            .plugin
            .as_deref()
            .filter(|id| !id.starts_with("builtin."))
        else {
            continue;
        };
        if preset.source.as_deref() != Some("clap") {
            continue;
        }
        if render_cancel::stopped(cancel) {
            return Err(render_cancel::cancelled());
        }
        let info = find_plugin_info(plugin_id, PluginFormat::Clap).ok_or_else(|| {
            format!(
                "CLAP plugin '{}' for preset '{}' was not found",
                plugin_id, preset.name
            )
        })?;
        let executor = oc_host::clap_main::ClapMainExecutor::registered()?;
        let instance = executor
            .dispatch_control(move || {
                ClapInstance::load(Path::new(&info.path), &info.id, sample_rate, 512)
            })?
            .wait()?;
        instances.insert(preset.name.clone(), instance);
    }
    Ok(instances)
}

/// Native state, parameter metadata and declared latency/tail are prepared as
/// one owned operation. The map returns even on plugin rejection, preserving
/// the failed owner's first cause for the control-plane render boundary.
pub(super) fn prepare_clap_render_owners(
    project: &Project,
    instances: &mut HashMap<String, ClapInstance>,
    resource_root: Option<&Path>,
) -> Result<(), String> {
    if instances.is_empty() {
        return Ok(());
    }
    // Only the selected owners' state has to cross the main-thread boundary.
    let parameters: Vec<_> = project
        .presets
        .iter()
        .filter(|p| p.source.as_deref() == Some("clap") && instances.contains_key(&p.name))
        .map(|p| (p.name.clone(), p.params.clone()))
        .collect();
    let root = resource_root.map(Path::to_path_buf);
    let mut owned = std::mem::take(instances);
    let work = move || {
        let result = (|| {
            for (name, params) in &parameters {
                let Some(instance) = owned.get_mut(name) else {
                    continue;
                };
                let plugin_id = instance.plugin_id().to_owned();
                let context = PluginStateContext::new(PluginFormat::Clap, Some(&plugin_id), name);
                apply_clap_preset_state_at(instance, params, &context, root.as_deref())?;
                apply_clap_preset_params(instance, params)?;
                instance.refresh_control_metadata()?;
            }
            Ok(())
        })();
        Ok((owned, result))
    };
    let prepared = match oc_host::clap_main::ClapMainExecutor::registered() {
        Ok(executor) => executor.dispatch_control(work)?.wait()?,
        // Standalone callers retain the direct same-main preparation path.
        Err(_) => work()?,
    };
    *instances = prepared.0;
    prepared.1
}
