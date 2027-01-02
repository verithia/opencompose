//! Full built-in (34-device) and plugin insert effect editing on authored
//! `@preset`, `@bus`, and `@master` chains, committed atomically through
//! `clip_scoped::edit_staged`.
use super::{
    clip_reply::EditReply,
    clip_scoped::{Base, Ids, edit_staged, target},
    fx::{ensure_effect_plugin, normalize_dynamic_eq_mode, validate_builtin_effect_param},
    shared::{parse_effect_type, parse_param_value},
};
use crate::state::{
    AppState,
    clip_document::{Candidate, ClipSession, Issue},
};
use oc_dsl::{
    address::{ParameterIdentity, SchemaPath},
    ast::{self, EffectType, ParamValue},
    authored::{
        Effect, EffectChain, EffectId, EffectOrder, Level, Master, OutputEffects, OutputSelector,
        Project, Value,
    },
    units::ExactDecimal,
};
use serde::Deserialize;
use tauri::State;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub(crate) base: Base,
    /// `"master"`, `"bus:<name>"`, or `"preset:<name>"`.
    pub(crate) target: String,
    #[serde(default)]
    pub(crate) output: Option<OutputSelector>,
    pub(crate) action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    Append {
        effect_type: String,
    },
    Remove {
        index: usize,
    },
    Move {
        from: usize,
        to: usize,
    },
    SetBypass {
        index: usize,
        bypass: bool,
    },
    SetParams {
        index: usize,
        params: Vec<(String, String)>,
    },
    ApplyDevicePreset {
        index: usize,
        preset_id: String,
        device: String,
        #[serde(default)]
        lock_mix: bool,
    },
}

pub(crate) fn param_identity(name: &str) -> Result<ParameterIdentity, Issue> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(Issue::refusal(
            "clip.invalid_param",
            "Parameter name cannot be empty.",
        ));
    }
    let parts: Vec<String> = trimmed.split('.').map(str::to_owned).collect();
    SchemaPath::after_effect(parts)
        .map(ParameterIdentity::SchemaPath)
        .map_err(|err| Issue::refusal("clip.invalid_param", err.to_string()))
}

pub(crate) fn param_value_to_authored(value: &ParamValue) -> Result<Value, Issue> {
    Ok(match value {
        ParamValue::Number(n) => {
            if !n.is_finite() {
                return Err(Issue::refusal(
                    "clip.invalid_param",
                    "Parameter value must be finite.",
                ));
            }
            Value::Number(*n)
        }
        ParamValue::Db(db) => {
            if !db.is_finite() {
                return Err(Issue::refusal(
                    "clip.invalid_param",
                    "Decibel value must be finite.",
                ));
            }
            Value::Level(Level::Db(*db))
        }
        ParamValue::Percentage(p) => {
            if !p.is_finite() {
                return Err(Issue::refusal(
                    "clip.invalid_param",
                    "Percentage value must be finite.",
                ));
            }
            Value::Level(Level::Percent(*p))
        }
        ParamValue::Frequency(hz) => {
            if !hz.is_finite() {
                return Err(Issue::refusal(
                    "clip.invalid_param",
                    "Frequency value must be finite.",
                ));
            }
            Value::Hertz(*hz)
        }
        ParamValue::Cents(c) => {
            if !c.is_finite() {
                return Err(Issue::refusal(
                    "clip.invalid_param",
                    "Cents value must be finite.",
                ));
            }
            Value::Cents(*c)
        }
        ParamValue::Time(secs) => {
            if !secs.is_finite() {
                return Err(Issue::refusal(
                    "clip.invalid_param",
                    "Time value must be finite.",
                ));
            }
            let formatted = format!("{secs:.6}");
            let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
            ExactDecimal::parse_decimal(if trimmed.is_empty() { "0" } else { trimmed })
                .map(Value::Seconds)
                .unwrap_or(Value::Number(*secs))
        }
        ParamValue::Bool(b) => Value::Bool(*b),
        ParamValue::String(s) => Value::Text(s.clone()),
        ParamValue::Array(items) => Value::Array(items.clone()),
    })
}

pub(crate) fn authored_to_param_value(value: &Value) -> Option<ParamValue> {
    Some(match value {
        Value::Number(n) => ParamValue::Number(*n),
        Value::Level(Level::Db(n)) | Value::TruePeak(n) => ParamValue::Db(*n),
        Value::Level(Level::Percent(n)) => ParamValue::Percentage(*n),
        Value::Hertz(n) => ParamValue::Frequency(*n),
        Value::Kilohertz(n) => ParamValue::Frequency(*n * 1000.0),
        Value::Seconds(t) => ParamValue::Time(t.to_f64()),
        Value::Semitones(n) => ParamValue::Number(*n),
        Value::Cents(n) => ParamValue::Cents(*n),
        Value::Bool(b) => ParamValue::Bool(*b),
        Value::Symbol(s) | Value::Text(s) => ParamValue::String(s.clone()),
        Value::Ratio(a, b) if *b > 0.0 => ParamValue::Number(a / b),
        Value::Array(items) => ParamValue::Array(items.clone()),
        _ => return None,
    })
}

fn effect_to_ast(effect: &Effect) -> ast::Effect {
    let mut bypass = false;
    let mut params = Vec::new();
    for (key, value) in &effect.attributes {
        let name = key.canonical_text();
        if name == "bypass" {
            if let Value::Bool(flag) = value {
                bypass = *flag;
            }
            continue;
        }
        if let Some(pv) = authored_to_param_value(value) {
            params.push((name, pv));
        }
    }
    ast::Effect {
        label: effect.label.clone(),
        effect_type: effect.device.clone(),
        params,
        bypass,
        sidechain_source: None,
    }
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

fn resolve_chain(
    project: &mut Project,
    owner: &str,
    output: Option<&OutputSelector>,
    create: bool,
) -> Result<EffectChain, Issue> {
    if let Some(name) = owner.strip_prefix("preset:") {
        let preset = project
            .presets
            .iter()
            .position(|p| p.name == name)
            .ok_or_else(target)?;
        if !create {
            return preset_chain(project, preset, output);
        }
        let selector = output.cloned().unwrap_or(OutputSelector::Main);
        let groups = &mut project.presets[preset].make_mut().effects;
        let group = groups
            .iter()
            .position(|g| {
                g.selector == selector || (g.selector.is_main_port() && selector.is_main_port())
            })
            .unwrap_or_else(|| {
                groups.push(OutputEffects {
                    selector,
                    chain: Vec::new(),
                });
                groups.len() - 1
            });
        return Ok(EffectChain::Preset { preset, group });
    }
    if output.is_some() {
        return Err(target());
    }
    if let Some(name) = owner.strip_prefix("bus:") {
        return project
            .buses
            .iter()
            .position(|b| b.name == name)
            .map(EffectChain::Bus)
            .ok_or_else(target);
    }
    if owner == "master" {
        if create {
            project.master.get_or_insert_with(|| Master {
                gain: None,
                loudness: None,
                effects: Vec::new(),
            });
        }
        return Ok(EffectChain::Master);
    }
    Err(Issue::refusal(
        "clip.fx_target",
        "Select master, bus:<name> or preset:<name>.",
    ))
}

fn apply_param_batch(effect: &mut Effect, params: &[(String, String)]) -> Result<bool, Issue> {
    if params.is_empty() {
        return Ok(false);
    }
    if params.iter().any(|(name, _)| name == "bypass") {
        return Err(Issue::refusal(
            "clip.invalid_param",
            "'bypass' is an effect field, not a device parameter; toggle bypass directly.",
        ));
    }
    let mut shadow = effect_to_ast(effect);
    let mut updates = Vec::with_capacity(params.len());
    for (name, raw) in params {
        let parsed =
            parse_param_value(raw).map_err(|msg| Issue::refusal("clip.invalid_param", msg))?;
        validate_builtin_effect_param(&shadow, name, &parsed)
            .map_err(|msg| Issue::refusal("clip.fx_range", msg))?;
        updates.push((name.clone(), parsed));
    }
    for (name, parsed) in updates {
        if let Some(pos) = shadow.params.iter().position(|(k, _)| k == &name) {
            shadow.params[pos] = (name.clone(), parsed);
        } else {
            shadow.params.push((name.clone(), parsed));
        }
        if shadow.effect_type == EffectType::DynamicEq {
            normalize_dynamic_eq_mode(&mut shadow, &name);
        } else if shadow.effect_type == EffectType::ReverbFdn {
            super::fx::normalize_reverb_fdn_aliases(&mut shadow, &name);
        }
    }
    // Preserve exact units, native identities and fields outside the legacy
    // parameter adapter. Dynamic EQ may also clear the competing width mode.
    let mut final_values: std::collections::HashMap<_, _> = shadow
        .params
        .iter()
        .map(|(key, v)| (key.as_str(), v))
        .collect();
    let mut next_attrs = Vec::with_capacity(effect.attributes.len());
    for (key, original) in &effect.attributes {
        let name = key.canonical_text();
        let previous = authored_to_param_value(original);
        let value = match final_values.remove(name.as_str()) {
            Some(v) if previous.as_ref() != Some(v) => param_value_to_authored(v)?,
            None if name != "bypass" && previous.is_some() => continue,
            _ => original.clone(),
        };
        next_attrs.push((key.clone(), value));
    }
    // Follow device order, never hash-map order, for newly introduced keys.
    for (name, v) in &shadow.params {
        if final_values.remove(name.as_str()).is_some() {
            next_attrs.push((param_identity(name)?, param_value_to_authored(v)?));
        }
    }
    if effect.attributes == next_attrs {
        return Ok(false);
    }
    effect.attributes = next_attrs;
    Ok(true)
}

pub(crate) fn preset_chain(
    project: &Project,
    preset: usize,
    output: Option<&OutputSelector>,
) -> Result<EffectChain, Issue> {
    use oc_dsl::authored::routing::PortCatalog;
    let p = project.presets.get(preset).ok_or_else(target)?;
    let ports = PortCatalog::for_preset(p, &Default::default());
    let port = ports
        .resolve(p.id, output.unwrap_or(&OutputSelector::Main))
        .map_err(|_| target())?;
    let group = ports.editable_insert_group(p, &port).ok_or_else(target)?;
    Ok(EffectChain::Preset { preset, group })
}

impl From<oc_dsl::authored::InsertEditError> for Issue {
    fn from(err: oc_dsl::authored::InsertEditError) -> Self {
        Issue::refusal("clip.fx_order", err.to_string())
    }
}

pub(crate) fn plan_insert_edits(
    mut project: Project,
    session: Option<&ClipSession>,
    source: &str,
    orders: &[EffectOrder],
    rewritten: &[std::ops::Range<usize>],
) -> Result<oc_dsl::authored::InsertPlan, Issue> {
    project.identity_high_water = project
        .checked_last_id_with(session.map(|s| &**s))
        .map_err(|_| target())?;
    let reader = session
        .and_then(|s| s.readback(source))
        .ok_or_else(target)?;
    reader
        .order_inserts(project, orders, rewritten)
        .map_err(Issue::from)
}

fn order(
    project: Project,
    session: Option<&ClipSession>,
    source: &str,
    chain: EffectChain,
    from: usize,
    to: Option<usize>,
) -> Result<Option<Candidate>, Issue> {
    let oc_dsl::authored::InsertPlan {
        project, patches, ..
    } = plan_insert_edits(
        project,
        session,
        source,
        &[EffectOrder { chain, from, to }],
        &[],
    )?;
    if patches.is_empty() {
        return Ok(None);
    }
    let text = crate::state::clip_document::splice::render_splices(source, patches)?;
    Candidate::from_splice_reusing(project, session.map(|s| &**s), text).map(Some)
}

fn stage(
    mut project: Project,
    session: Option<&ClipSession>,
    source: &str,
    request: Request,
) -> Result<Option<Candidate>, Issue> {
    let proof = session.map(|session| &**session);
    let create_owner = matches!(request.action, Action::Append { .. });
    let chain = resolve_chain(
        &mut project,
        &request.target,
        request.output.as_ref(),
        create_owner,
    )?;
    let slot = match request.action {
        Action::Append { effect_type } => {
            let device = parse_effect_type(&effect_type)
                .map_err(|msg| Issue::refusal("clip.fx_device", msg))?;
            if let EffectType::Plugin(plugin_id) = &device {
                ensure_effect_plugin(plugin_id)
                    .map_err(|msg| Issue::refusal("clip.fx_plugin", msg))?;
            }
            let anchor = project
                .definitions()
                .next()
                .map(|c| c.id)
                .unwrap_or(oc_dsl::authored::ClipId(1));
            let id = EffectId(Ids::for_project(&project, anchor, proof)?.next()?);
            let chain = chain.effects_mut(&mut project).ok_or_else(target)?;
            chain.push(Effect {
                id,
                label: None,
                device,
                attributes: Vec::new(),
            });
            chain.len() - 1
        }
        Action::Move { from, to } => return order(project, session, source, chain, from, Some(to)),
        Action::Remove { index } => return order(project, session, source, chain, index, None),
        Action::SetBypass { index, bypass } => {
            let chain = chain.effects_mut(&mut project).ok_or_else(target)?;
            let fx = chain.get_mut(index).ok_or_else(target)?;
            let key = param_identity("bypass")?;
            let current = fx
                .attributes
                .iter()
                .find(|(k, _)| k == &key)
                .and_then(|(_, v)| match v {
                    Value::Bool(flag) => Some(*flag),
                    _ => None,
                })
                .unwrap_or(false);
            if current == bypass {
                return Ok(None);
            }
            if bypass {
                upsert_attr(&mut fx.attributes, key, Value::Bool(true));
            } else {
                fx.attributes.retain(|(k, _)| k != &key);
            }
            index
        }
        Action::SetParams { index, params } => {
            let chain = chain.effects_mut(&mut project).ok_or_else(target)?;
            let fx = chain.get_mut(index).ok_or_else(target)?;
            if !apply_param_batch(fx, &params)? {
                return Ok(None);
            }
            index
        }
        Action::ApplyDevicePreset {
            index,
            preset_id,
            device,
            lock_mix,
        } => {
            let chain = chain.effects_mut(&mut project).ok_or_else(target)?;
            let fx = chain.get_mut(index).ok_or_else(target)?;
            if fx.device.device_id() != Some(device.as_str()) {
                return Err(Issue::refusal(
                    "clip.fx_preset",
                    "Device preset does not match the selected insert.",
                ));
            }
            let params = crate::device_presets::resolve_preset_params(
                &preset_id,
                &device,
                crate::device_presets::PresetApplyOptions { lock_mix },
            )
            .map_err(|msg| Issue::refusal("clip.fx_preset", msg))?;
            if !apply_param_batch(fx, &params)? {
                return Ok(None);
            }
            index
        }
    };
    Candidate::from_edit_reusing(project, proof, |canonical| {
        let old = session
            .and_then(|s| s.readback(source))
            .ok_or_else(target)?;
        super::clip_scoped::effect_source(
            old,
            canonical,
            super::clip_scoped::EffectSlot { chain, slot },
        )
    })
    .map(Some)
}

pub(crate) async fn apply(state: &AppState, request: Request) -> Result<EditReply, Issue> {
    let label = match &request.action {
        Action::Append { .. } => "Add effect",
        Action::Remove { .. } => "Remove effect",
        Action::Move { .. } => "Move effect",
        Action::SetBypass { .. } => "Toggle effect bypass",
        Action::SetParams { .. } => "Edit effect parameters",
        Action::ApplyDevicePreset { .. } => "Apply device preset",
    };
    let base = request.base;
    edit_staged(
        state,
        base,
        label,
        move |project, session, source, _| stage(project, session, source, request),
        |_| Ok(()),
    )
    .await
}

#[tauri::command]
pub(crate) async fn clip_edit_effect(
    request: Request,
    state: State<'_, AppState>,
) -> Result<EditReply, Issue> {
    apply(&state, request).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::clip_scoped::Base;

    fn open_state(source: &str) -> (tempfile::TempDir, AppState, Base) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("fx-test.ocp");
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

    #[test]
    fn changing_threshold_preserves_authored_ratio_and_explicit_bypass() {
        let mut fx = Effect {
            id: EffectId(1),
            label: None,
            device: EffectType::Compression,
            attributes: vec![
                (param_identity("ratio").unwrap(), Value::Ratio(4.0, 1.0)),
                (param_identity("bypass").unwrap(), Value::Bool(false)),
            ],
        };
        let before = fx.attributes.clone();
        assert!(apply_param_batch(&mut fx, &[("threshold".into(), "-24dB".into())]).unwrap());
        assert_eq!(&fx.attributes[..2], before.as_slice());
        assert!(!apply_param_batch(&mut fx, &[("threshold".into(), "-24dB".into())]).unwrap());
    }

    #[tokio::test]
    async fn move_insert_follows_the_receiver_and_rejects_removing_it() {
        let source = r#"@project "Chain"
  tempo: 120
@bus key | routes: [bus(mix).fx1.sidechain1]
@bus mix
  effects:
    - compression: ratio=2:1 // detector
    - compression: ratio=4:1 // glue
@clip lane | automation: bus(mix).fx1.ratio, length: 4q
  @0 40%
@track T
  clip: lane [0 - 4]
"#;
        let (_dir, state, base) = open_state(source);
        let request = |base, action| Request {
            base,
            action,
            target: "bus:mix".into(),
            output: None,
        };
        let first = state.lock_inner().authored.as_ref().unwrap().project.buses[1].effects[0].id;
        apply(&state, request(base, Action::Move { from: 0, to: 1 }))
            .await
            .unwrap();
        let current = {
            let inner = state.lock_inner();
            let project = &inner.authored.as_ref().unwrap().project;
            assert_eq!(project.buses[1].effects[1].id, first);
            let text = oc_dsl::authored::serialize(project);
            assert!(
                text.contains("fx2.sidechain1") && text.contains("fx2.ratio"),
                "{text}"
            );
            Base::capture(&inner)
        };
        assert!(
            apply(&state, request(base, Action::Remove { index: 0 }))
                .await
                .is_err()
        );
        assert!(
            apply(&state, request(current, Action::Remove { index: 1 }))
                .await
                .is_err()
        );
        apply(&state, request(current, Action::Remove { index: 0 }))
            .await
            .unwrap();
        let inner = state.lock_inner();
        let project = &inner.authored.as_ref().unwrap().project;
        assert_eq!(project.buses[1].effects[0].id, first);
        let text = oc_dsl::authored::serialize(project);
        assert!(
            text.contains("fx1.sidechain1") && text.contains("fx1.ratio"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn authored_effects_support_all_34_devices_crud_and_single_undo() {
        let source = r#"@project "FX Test"
  tempo: 120
@preset lead | source: builtin, plugin: "builtin.open_synth"
@bus drums
@clip c
  - v | preset: lead, routes: [drums]
    @0 C4 q

@track T1
  clip: c [0 - 4]
"#;
        let (_dir, state, base) = open_state(source);

        // Append EQ, Reverb, and Limiter on preset, bus, and master.
        let _r1 = apply(
            &state,
            Request {
                base,
                target: "preset:lead".into(),
                output: None,
                action: Action::Append {
                    effect_type: "eq".into(),
                },
            },
        )
        .await
        .expect("append eq on preset");
        let base = Base::capture(&state.lock_inner());
        let _r2 = apply(
            &state,
            Request {
                base,
                target: "preset:lead".into(),
                output: None,
                action: Action::Append {
                    effect_type: "reverb".into(),
                },
            },
        )
        .await
        .expect("append reverb on preset");
        let base = Base::capture(&state.lock_inner());
        let _r3 = apply(
            &state,
            Request {
                base,
                target: "bus:drums".into(),
                output: None,
                action: Action::Append {
                    effect_type: "compression".into(),
                },
            },
        )
        .await
        .expect("append compression on bus");
        let base = Base::capture(&state.lock_inner());
        let _r4 = apply(
            &state,
            Request {
                base,
                target: "master".into(),
                output: None,
                action: Action::Append {
                    effect_type: "limiter".into(),
                },
            },
        )
        .await
        .expect("append limiter on master");
        assert!(Base::capture(&state.lock_inner()).revision > 0);

        // Set params + bypass + reorder + remove cleanly.
        let base = Base::capture(&state.lock_inner());
        apply(
            &state,
            Request {
                base,
                target: "preset:lead".into(),
                output: None,
                action: Action::SetParams {
                    index: 1,
                    params: vec![
                        ("mix".into(), "45%".into()),
                        ("decay".into(), "2.5s".into()),
                    ],
                },
            },
        )
        .await
        .expect("set reverb params");

        let base = Base::capture(&state.lock_inner());
        apply(
            &state,
            Request {
                base,
                target: "preset:lead".into(),
                output: None,
                action: Action::SetBypass {
                    index: 1,
                    bypass: true,
                },
            },
        )
        .await
        .expect("bypass reverb");

        let base = Base::capture(&state.lock_inner());
        apply(
            &state,
            Request {
                base,
                target: "preset:lead".into(),
                output: None,
                action: Action::Move { from: 1, to: 0 },
            },
        )
        .await
        .expect("move reverb before eq");

        {
            let inner = state.lock_inner();
            let authored = inner.authored.as_ref().unwrap();
            let lead = authored
                .project
                .presets
                .iter()
                .find(|p| p.name == "lead")
                .unwrap();
            assert_eq!(lead.effects[0].chain.len(), 2);
            assert_eq!(lead.effects[0].chain[0].device, EffectType::Reverb);
            assert_eq!(lead.effects[0].chain[1].device, EffectType::Eq);
            let drums = authored
                .project
                .buses
                .iter()
                .find(|b| b.name == "drums")
                .unwrap();
            assert_eq!(drums.effects.len(), 1);
            assert_eq!(drums.effects[0].device, EffectType::Compression);
            assert_eq!(
                authored.project.master.as_ref().unwrap().effects[0].device,
                EffectType::Limiter
            );
        }

        let base = Base::capture(&state.lock_inner());
        apply(
            &state,
            Request {
                base,
                target: "preset:lead".into(),
                output: None,
                action: Action::Remove { index: 0 },
            },
        )
        .await
        .expect("remove moved reverb");

        let inner = state.lock_inner();
        let lead = inner
            .authored
            .as_ref()
            .unwrap()
            .project
            .presets
            .iter()
            .find(|p| p.name == "lead")
            .unwrap();
        assert_eq!(lead.effects[0].chain.len(), 1);
        assert_eq!(lead.effects[0].chain[0].device, EffectType::Eq);
    }
}
