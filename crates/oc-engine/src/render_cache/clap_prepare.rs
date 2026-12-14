//! Main-thread preparation of request-owned CLAP render owners.
use super::*;

/// A matching preset key alone cannot authorize writing state to a plugin.
/// Compare the resolved descriptor (including the bundle for duplicate IDs)
/// before the first state load. Missing owners still use the normal refusal.
pub(super) fn verify_contribution_owners<'a>(
    project: &Project,
    sample_rate: u32,
    owners: impl IntoIterator<Item = (&'a str, &'a str, &'a Path, u32, bool)>,
    resolve: impl Fn(&str) -> Option<(String, PathBuf)>,
) -> Result<(), String> {
    for (name, id, bundle, rate, processing) in owners {
        let expected = project
            .presets
            .iter()
            .find(|p| p.name == name && p.source.as_deref() == Some("clap"))
            .and_then(|p| p.plugin.as_deref())
            .filter(|selector| !selector.starts_with("builtin."))
            .and_then(&resolve);
        if processing
            || rate != sample_rate
            || !expected.is_some_and(|(plugin, path)| plugin == id && path == bundle)
        {
            return Err(format!(
                "Incompatible CLAP contribution owner for preset '{name}'"
            ));
        }
    }
    Ok(())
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
    let project = project.clone();
    let root = resource_root.map(Path::to_path_buf);
    let mut owned = std::mem::take(instances);
    let work = move || {
        let result = (|| {
            for preset in project
                .presets
                .iter()
                .filter(|preset| preset.source.as_deref() == Some("clap"))
            {
                let Some(instance) = owned.get_mut(&preset.name) else {
                    continue;
                };
                let plugin_id = instance.plugin_id().to_owned();
                let context =
                    PluginStateContext::new(PluginFormat::Clap, Some(&plugin_id), &preset.name);
                apply_clap_preset_state_at(instance, &preset.params, &context, root.as_deref())?;
                apply_clap_preset_params(instance, &preset.params)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contributions_require_the_resolved_clap_bundle_descriptor_and_rate() {
        let export = oc_dsl::authored::parse(
            r#"@preset p | source: clap, plugin: "Display Name"
@track row
  @clip lead [0 - 1]
    - one | preset: p
      C4 q"#,
        )
        .unwrap()
        .lower_with_contributions()
        .unwrap();
        let project = &export.score;
        let key = project
            .presets
            .iter()
            .find(|p| p.source.as_deref() == Some("clap"))
            .unwrap()
            .name
            .as_str();
        let bundle = Path::new("one.clap");
        let verify = |owner| {
            verify_contribution_owners(project, 48_000, [owner], |selector| {
                (selector == "Display Name").then(|| ("canonical.id".into(), bundle.to_owned()))
            })
        };
        verify((key, "canonical.id", bundle, 48_000, false)).unwrap();
        for stale in [
            (key, "Display Name", bundle, 48_000, false),
            (key, "canonical.id", Path::new("two.clap"), 48_000, false),
            (key, "canonical.id", bundle, 44_100, false),
            (key, "canonical.id", bundle, 48_000, true),
            ("obsolete", "canonical.id", bundle, 48_000, false),
        ] {
            assert!(verify(stale).is_err());
        }
    }
}
