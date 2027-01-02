//! Small, typed projections of the shared schemas and one captured owner.
use super::Query;
use crate::{
    commands::{Target, parse_target, preset_chain},
    state::{
        AppState, AppStateInner,
        clip_document::selector::{ResolvedRoot, Selector},
    },
};
use oc_device_schema::{
    self as schema, DeviceSchema,
    discovery::{Intent, Requirement, mixer_requirements, synth_requirement},
    synth::{self, SupportStatus, SynthValueKind},
};
use oc_dsl::{
    address::OutputSelector,
    ast::{Effect, ParamValue},
    authored::EffectChain,
};
use oc_synth::synth::{ModSource, mod_source_value};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const PAGE_BYTES: usize = 6_000;
const DEFAULT_ROWS: usize = 8;
const MAX_ROWS: usize = 64;

pub(super) fn mixer_index() -> Value {
    let catalog = schema::catalog();
    let devices: Vec<_> = catalog
        .devices
        .iter()
        .map(|device| {
            let mut row = json!({
                "id": device.id,
                "dsl_id": device.id.replace('-', "_"),
                "name": device.name,
                "category": device.category,
                "parameter_count": device.params.len(),
            });
            if device.id == "exciter" {
                row["routing_note"] = json!(
                    "Wet-only air harmonic generator (amount=0 or drive=0 outputs silence); place on a parallel send return to preserve the dry signal."
                );
            }
            row
        })
        .collect();
    json!({"version":catalog.version, "devices":devices, "assets":catalog.assets})
}

#[derive(Default)]
struct State {
    values: BTreeMap<String, ParamValue>,
    external_state: bool,
    bypass: bool,
    target: Option<String>,
    path: Option<String>,
    revision: Option<u64>,
    content_epoch: Option<u64>,
}

impl State {
    fn effects(effect: Effect, device: &'static DeviceSchema) -> Self {
        let values = effect
            .params
            .into_iter()
            .filter_map(|(key, value)| device.param(&key).map(|spec| (spec.id.to_owned(), value)))
            .collect();
        Self {
            values,
            bypass: effect.bypass,
            ..Default::default()
        }
    }

    fn synth_number(&self, key: &str) -> Option<f64> {
        self.values.get(key).map_or_else(
            || {
                (!self.external_state)
                    .then(|| synth::numeric_domain(key).map(|d| d.default))
                    .flatten()
            },
            |value| {
                if key.starts_with("fx.") && key.ends_with(".type") {
                    effect_type(value).map(|effect| effect.index as f64)
                } else {
                    number(value)
                }
            },
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Activity {
    Active,
    Inactive,
    Unknown,
    Unsupported,
}

#[derive(Serialize)]
struct Control {
    key: String,
    label: &'static str,
    group: &'static str,
    unit: &'static str,
    min: f64,
    max: f64,
    default: f64,
    kind: &'static str,
    activity: Activity,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<f64>,
    value_source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<SupportStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    selected_option: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    options: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    omitted_no_op_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    requires: Option<Requirement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<&'static str>,
    #[serde(skip)]
    relevance: usize,
    #[serde(skip)]
    primary: bool,
}

pub(super) fn query(q: &Query, state: Option<&AppState>) -> Result<Value, String> {
    if q.device.is_some() && (q.instrument.is_some() || q.preset.is_some())
        || q.target.is_some() && (q.preset.is_some() || q.instrument.is_some())
        || q.effect_index.is_some() != q.target.is_some()
        || q.output.is_some() && q.target.is_none()
    {
        return Err(
            "Choose an instrument, a preset, or a mixer device or insert target with effect_index."
                .into(),
        );
    }
    let limit = page_limit(q.limit)?;
    validate_text([&q.intent, &q.key, &q.prefix, &q.group, &q.query])?;
    let intent = q.intent.as_deref().map(parse_intent).transpose()?;
    let show_options = q.options.unwrap_or(q.key.is_some());
    let (device_id, meta, mut rows) = if q.device.is_some() || q.target.is_some() {
        let (device, state) = mixer_state(q, state)?;
        let rows = mixer_rows(device, &state, intent, show_options);
        (device.id, state, rows)
    } else {
        if q.instrument
            .as_deref()
            .is_some_and(|instrument| instrument != synth::SYNTH_PLUGIN_ID)
            || (q.instrument.is_none() && q.preset.is_none())
        {
            return Err(
                "Rank OpenSynth controls by specifying builtin.open_synth or an OpenSynth preset."
                    .into(),
            );
        }
        let state = synth_state(q, state)?;
        let rows = synth_rows(q.key.as_deref(), &state, intent, show_options);
        (synth::SYNTH_PLUGIN_ID, state, rows)
    };
    if let Some(key) = q.key.as_deref() {
        let canonical = if device_id == synth::SYNTH_PLUGIN_ID {
            synth_key(key)
        } else {
            schema::find_device(device_id)
                .and_then(|device| device.param(key))
                .map_or(key, |p| p.id)
        };
        rows.retain(|row| row.key == canonical);
        if rows.is_empty() {
            if device_id == synth::SYNTH_PLUGIN_ID
                && q.preset.is_none()
                && let Some((_, field)) = synth::parse_fx_key(key)
                && synth::is_known_fx_field(field)
            {
                return Err(format!(
                    "Parameter '{key}' belongs to an FX rack slot whose module type is only known on a preset. Pass preset, or query {{\"instrument\": \"builtin.open_synth\", \"group\": \"fx\", \"query\": \"<fx_type>\"}}."
                ));
            }
            return Err(format!("Unknown parameter '{key}' for '{device_id}'"));
        }
    } else {
        let text = q.query.as_deref().unwrap_or("").to_lowercase();
        rows.retain(|row| {
            q.group.as_deref().is_none_or(|group| group == row.group)
                && q.prefix
                    .as_deref()
                    .is_none_or(|prefix| row.key.starts_with(prefix))
                && (text.is_empty()
                    || row.key.contains(&text)
                    || row.label.to_lowercase().contains(&text))
        });
        let prioritize_relevance = device_id == synth::SYNTH_PLUGIN_ID && intent.is_some();
        rows.sort_unstable_by(|a, b| {
            rank(a, prioritize_relevance)
                .cmp(&rank(b, prioritize_relevance))
                .then_with(|| a.key.cmp(&b.key))
        });
    }
    let mut result = bounded_page(&rows, q.offset.unwrap_or_default(), limit)?;
    result["device"] = json!(device_id);
    if let Some(target) = meta.target {
        result["target"] = json!(target);
        result["revision"] = json!(meta.revision);
        result["content_epoch"] = json!(meta.content_epoch);
    }
    if let Some(path) = meta.path {
        result["path"] = json!(path);
    }
    if meta.external_state {
        result["external_state_unread"] = json!(true);
    }
    Ok(result)
}

fn rank(
    control: &Control,
    prioritize_relevance: bool,
) -> (bool, u8, std::cmp::Reverse<usize>, bool, bool) {
    let activity = match control.activity {
        Activity::Active => 0,
        Activity::Unknown => 1,
        Activity::Inactive => 2,
        Activity::Unsupported => 3,
    };
    (
        prioritize_relevance
            && (control.relevance == 0 || control.activity == Activity::Unsupported),
        activity,
        std::cmp::Reverse(control.relevance),
        control.value_source != "authored",
        !control.primary,
    )
}

pub(crate) fn page_limit(limit: Option<usize>) -> Result<usize, String> {
    let limit = limit.unwrap_or(DEFAULT_ROWS);
    if !(1..=MAX_ROWS).contains(&limit) {
        return Err(format!("limit must be between 1 and {MAX_ROWS}"));
    }
    Ok(limit)
}

pub(crate) fn validate_text<'a>(
    values: impl IntoIterator<Item = &'a Option<String>>,
) -> Result<(), String> {
    if values.into_iter().flatten().any(|value| value.len() > 128) {
        return Err("Discovery filters must be at most 128 bytes".into());
    }
    Ok(())
}

pub(crate) fn parse_intent(value: &str) -> Result<Intent, String> {
    Intent::parse(value).ok_or_else(|| format!("Unknown intent '{value}'. Use attack, brightness, decay, ducking, glide, macro, sibilance, time or width."))
}

pub(crate) fn bounded_page<T: Serialize>(
    rows: &[T],
    offset: usize,
    limit: usize,
) -> Result<Value, String> {
    let total = rows.len();
    let offset = offset.min(total);
    let mut controls = Vec::new();
    let mut remaining = PAGE_BYTES;
    for row in rows[offset..].iter().take(limit) {
        let row = serde_json::to_value(row).map_err(|error| error.to_string())?;
        let bytes = row.to_string().len().saturating_add(1);
        if bytes > remaining {
            if controls.is_empty() {
                return Err("This control metadata exceeds the page budget. Request metadata without options.".into());
            }
            break;
        }
        remaining -= bytes;
        controls.push(row);
    }
    let end = offset + controls.len();
    Ok(json!({"controls":controls, "total":total, "offset":offset,
        "next_offset":(end < total).then_some(end)}))
}

fn authored_selection(
    document: &crate::state::clip_document::ClipDocument,
    target: &str,
) -> Result<ResolvedRoot, String> {
    let selector = Selector::parse(target).map_err(|issue| issue.message)?;
    let resolved = selector.resolve(document).map_err(|issue| issue.message)?;
    if resolved.range.is_some() || resolved.instrument_id().is_some() {
        return Err("Use a declaration selector without a time window.".into());
    }
    Ok(resolved.root)
}

fn synth_state(q: &Query, state: Option<&AppState>) -> Result<State, String> {
    let Some(name) = q.preset.as_deref() else {
        return Ok(State::default());
    };
    let inner = state
        .ok_or("Preset discovery needs a project")?
        .lock_inner();
    inner.check_revision(q.expected_revision)?;
    check_content_epoch(&inner, q.expected_content_epoch)?;
    let (params, external_state, path) = if let Some(document) = &inner.authored {
        let slot = if name.starts_with("preset(") {
            let ResolvedRoot::Preset(slot) = authored_selection(document, name)? else {
                return Err("Select one OpenSynth preset.".into());
            };
            slot
        } else {
            document
                .named_preset_slot(name)
                .map_err(|issue| issue.message)?
        };
        let preset = &document.project.presets[slot];
        if !matches!(&preset.source, oc_dsl::authored::PresetSource::Device { plugin, .. }
            if plugin.as_deref() == Some(synth::SYNTH_PLUGIN_ID))
        {
            return Err("This preset is not OpenSynth.".into());
        }
        (
            preset
                .playback_parameters()
                .map_err(|error| error.to_string())?,
            preset.declares_synth_patch(),
            crate::state::clip_document::inspection::declaration_path("preset", preset.id.0),
        )
    } else {
        let preset = oc_dsl::preset::resolve_preset(&inner.project.presets, name)?;
        if preset.plugin.as_deref() != Some(synth::SYNTH_PLUGIN_ID) {
            return Err("This preset is not OpenSynth.".into());
        }
        let external = preset.create_from.is_some() || preset.state.is_some();
        (preset.params, external, format!("preset:{name}"))
    };
    let external_state = external_state
        || oc_synth::synth::project_patch_asset_paths(&params)[..2]
            .iter()
            .any(Option::is_some);
    let values = params
        .into_iter()
        .map(|(key, value)| (synth_key(&key).into(), value))
        .collect();
    Ok(State {
        values,
        external_state,
        target: Some(name.to_owned()),
        path: Some(path),
        revision: Some(inner.revision),
        content_epoch: Some(inner.content_epoch),
        ..Default::default()
    })
}

pub(crate) fn check_content_epoch(
    inner: &AppStateInner,
    expected: Option<u64>,
) -> Result<(), String> {
    if expected.is_some_and(|expected| expected != inner.content_epoch) {
        return Err("The project content changed. Read the first page again.".into());
    }
    Ok(())
}

fn selected_effect(
    inner: &AppStateInner,
    target: &str,
    output: Option<&str>,
    index: usize,
) -> Result<Effect, String> {
    let absent = || format!("No insert {index} on '{target}'");
    if let Some(document) = &inner.authored {
        let target = ["bus", "preset"]
            .into_iter()
            .find_map(|kind| {
                target
                    .strip_prefix(kind)
                    .and_then(|name| name.strip_prefix(':'))
                    .map(|name| format!("{kind}({})", oc_dsl::address::format_address_name(name)))
            })
            .unwrap_or_else(|| target.to_owned());
        let output = output
            .map(OutputSelector::parse_argument)
            .transpose()
            .map_err(|_| "Expected an output selector such as main or out2.")?;
        let chain = if target == "master" && output.is_none() {
            EffectChain::Master
        } else {
            match authored_selection(document, &target)? {
                ResolvedRoot::Bus(slot) if output.is_none() => EffectChain::Bus(slot),
                ResolvedRoot::Preset(slot) => {
                    preset_chain(&document.project, slot, output.as_ref())
                        .map_err(|issue| issue.message)?
                }
                _ => return Err("Select a bus, preset, or master insert.".into()),
            }
        };
        return chain
            .effects(&document.project)
            .and_then(|effects| effects.get(index))
            .ok_or_else(absent)?
            .playback_definition()
            .map_err(|error| error.to_string());
    }
    if output.is_some() {
        return Err("Output selection is available in clip projects.".into());
    }
    let project = &inner.project;
    let chain = if let Some(name) = target.strip_prefix("preset:") {
        project
            .presets
            .iter()
            .find(|preset| preset.name == name)
            .map(|preset| &preset.effects)
    } else {
        match parse_target(target)? {
            Target::Track(index) => project.tracks.get(index).map(|track| &track.effects),
            Target::Bus(name) => project
                .buses
                .iter()
                .find(|bus| bus.name == name)
                .map(|bus| &bus.effects),
            Target::Master => project.master.as_ref().map(|master| &master.effects),
        }
    };
    chain
        .and_then(|effects| effects.get(index))
        .cloned()
        .ok_or_else(absent)
}

fn mixer_state(
    q: &Query,
    state: Option<&AppState>,
) -> Result<(&'static DeviceSchema, State), String> {
    let schema = q
        .device
        .as_deref()
        .map(|name| {
            schema::find_device(&name.replace('_', "-"))
                .ok_or_else(|| format!("Unknown mixer device '{name}'"))
        })
        .transpose()?;
    let Some(target) = q.target.as_deref() else {
        return Ok((schema.ok_or("Select a mixer device")?, State::default()));
    };
    let inner = state
        .ok_or("Insert discovery needs a project")?
        .lock_inner();
    inner.check_revision(q.expected_revision)?;
    check_content_epoch(&inner, q.expected_content_epoch)?;
    let effect = selected_effect(
        &inner,
        target,
        q.output.as_deref(),
        q.effect_index.expect("validated selection"),
    )?;
    let device = oc_engine::dsp::device_for_effect(&effect.effect_type)
        .ok_or("The insert has no built-in device schema.")?;
    if schema.is_some_and(|expected| expected.id != device.id) {
        return Err(format!(
            "Target insert is '{}', not the requested device.",
            device.id
        ));
    }
    let mut captured = State::effects(effect, device);
    captured.target = Some(target.to_owned());
    captured.revision = Some(inner.revision);
    captured.content_epoch = Some(inner.content_epoch);
    Ok((device, captured))
}

fn mixer_rows(
    device: &DeviceSchema,
    state: &State,
    intent: Option<Intent>,
    options: bool,
) -> Vec<Control> {
    let read = |key: &str| {
        state.values.get(key).map_or_else(
            || device.param(key).map(|param| param.default),
            |value| oc_engine::dsp::validate_param(device, key, value).ok(),
        )
    };
    device
        .params
        .iter()
        .map(|param| {
            let requires = mixer_requirements(device.id, param.id);
            let value = read(param.id);
            let source = if state.values.contains_key(param.id) {
                "authored"
            } else {
                "default"
            };
            Control {
                key: param.id.into(),
                label: param.name,
                group: device.category.as_str(),
                unit: if device.id == "delay" && param.id.starts_with("quarters_") {
                    "quarter_notes"
                } else {
                    param.unit.as_str()
                },
                min: param.min,
                max: param.max,
                default: param.default,
                value,
                value_source: source,
                kind: match param.kind {
                    schema::ParamKind::Bool => "bool",
                    schema::ParamKind::Enum => "enum",
                    schema::ParamKind::Continuous => "continuous",
                },
                activity: activity(state, requires.as_ref(), read),
                requires,
                status: None,
                selected_option: value.and_then(|value| param.options.get(value as usize).copied()),
                options: (options && !param.options.is_empty()).then(|| json!(param.options)),
                omitted_no_op_count: None,
                note: state.bypass.then_some("The insert is bypassed."),
                relevance: intent.map_or(0, |intent| intent.mixer_relevance(device.id, param.id)),
                primary: schema::primary_params(device.id).contains(&param.id),
            }
        })
        .collect()
}

fn activity(
    state: &State,
    requires: Option<&Requirement>,
    read: impl Fn(&str) -> Option<f64>,
) -> Activity {
    if state.bypass {
        return Activity::Inactive;
    }
    match requires {
        Some(rule) => match read(&rule.key) {
            Some(value) if rule.matches(value) => Activity::Active,
            Some(_) => Activity::Inactive,
            None => Activity::Unknown,
        },
        None if state.external_state => Activity::Unknown,
        None => Activity::Active,
    }
}

fn number(value: &ParamValue) -> Option<f64> {
    match value {
        ParamValue::Bool(value) => Some(f64::from(u8::from(*value))),
        ParamValue::String(value) => value.parse::<f64>().ok(),
        _ => value.as_f64(),
    }
    .filter(|number| number.is_finite())
}

fn number_for_unit(value: &ParamValue, unit: schema::ParamUnit) -> Option<f64> {
    match (unit, value) {
        (schema::ParamUnit::Ms, ParamValue::Time(seconds)) if seconds.is_finite() => {
            Some(*seconds * 1000.0)
        }
        _ => number(value),
    }
}

fn effect_type(value: &ParamValue) -> Option<&'static synth::FxTypeSpec> {
    let index = number(value);
    synth::synth_catalog().fx_types.iter().find(|effect| {
        matches!(value, ParamValue::String(text) if effect.id.eq_ignore_ascii_case(text))
            || index.is_some_and(|value| value == effect.index as f64)
    })
}

fn synth_key(key: &str) -> &str {
    synth::find_param(key).map_or(key, |param| {
        if param.aliases.contains(&key)
            || matches!(
                param.canonical(),
                "osc.a.unison" | "osc.a.detune" | "osc.a.width"
            )
        {
            param.canonical()
        } else {
            key
        }
    })
}

#[derive(Clone, Copy)]
struct SynthControl {
    label: &'static str,
    group: &'static str,
    unit: schema::ParamUnit,
    min: f64,
    max: f64,
    default: f64,
    kind: SynthValueKind,
    status: SupportStatus,
    options: &'static [synth::SynthEnumOption],
    note: Option<&'static str>,
}

fn modulation_source(key: &str) -> Option<ModSource> {
    Some(match key.split_once('.')?.0 {
        "filter_env" => ModSource::FilterEnvelope,
        "env3" => ModSource::Env3,
        "env4" => ModSource::Env4,
        "lfo" => ModSource::Lfo,
        "lfo2" => ModSource::Lfo2,
        "lfo3" => ModSource::Lfo3,
        "lfo4" => ModSource::Lfo4,
        "lfo5" => ModSource::Lfo5,
        "lfo6" => ModSource::Lfo6,
        "lfo7" => ModSource::Lfo7,
        "lfo8" => ModSource::Lfo8,
        "lfo9" => ModSource::Lfo9,
        "lfo10" => ModSource::Lfo10,
        "step" => ModSource::Step,
        _ => return None,
    })
}

fn active_sources(state: &State) -> BTreeSet<u8> {
    let mut sources = BTreeSet::new();
    if state
        .synth_number("filter.env.amount")
        .is_some_and(|amount| amount != 0.0)
    {
        sources.insert(mod_source_value(ModSource::FilterEnvelope));
    }
    for (key, amount) in &state.values {
        let Some(route) = key
            .strip_suffix(".amount")
            .filter(|route| route.starts_with("mod.") || route.starts_with("fxmod."))
        else {
            continue;
        };
        if !number(amount).is_some_and(|amount| amount != 0.0) {
            continue;
        }
        if let Some(source) = state.synth_number(&format!("{route}.source")) {
            sources.insert(source.round() as u8);
        }
        if let Some(aux) = state.synth_number(&format!("{route}.aux"))
            && aux >= 1.0
        {
            sources.insert(aux.round() as u8 - 1);
        }
    }
    sources
}

fn synth_rows(
    exact: Option<&str>,
    state: &State,
    intent: Option<Intent>,
    options: bool,
) -> Vec<Control> {
    let catalog = synth::synth_catalog();
    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    let selection = exact.map(synth_key);
    let active_sources = active_sources(state);
    let active_fx_rack: Vec<&'static synth::FxTypeSpec> = {
        let count = state
            .values
            .get("fx.count")
            .and_then(number)
            .map_or(16, |n| (n.round().max(0.0) as usize).min(16));
        (1..=count)
            .filter_map(|slot| {
                state
                    .values
                    .get(&format!("fx.{slot}.type"))
                    .and_then(effect_type)
            })
            .collect()
    };
    let active_destinations: BTreeSet<_> = state
        .values
        .iter()
        .filter_map(|(key, amount)| {
            let slot = key.strip_prefix("mod.")?.strip_suffix(".amount")?;
            if number(amount)? == 0.0 {
                return None;
            }
            state
                .synth_number(&format!("mod.{slot}.destination"))
                .map(|n| n as usize)
        })
        .collect();
    let mut add = |key: &str, spec: SynthControl| {
        if selection.is_some_and(|selection| selection != key) || !seen.insert(key.to_owned()) {
            return;
        }
        let mut requires = synth_requirement(key);
        let mut relevance = intent.map_or(0, |intent| intent.relevance(key));
        let slot = key.strip_prefix("mod.").and_then(|key| key.split_once('.'));
        let mod_amount = key
            .strip_prefix("mod.")
            .or_else(|| key.strip_prefix("fxmod."))
            .and_then(|key| key.strip_suffix(".amount"));
        let destination =
            slot.and_then(|(slot, _)| state.synth_number(&format!("mod.{slot}.destination")));
        if let Some((slot, _)) = slot
            && state
                .synth_number(&format!("mod.{slot}.amount"))
                .is_some_and(|amount| amount != 0.0)
            && let Some(destination) = destination
        {
            let related = catalog
                .mod_learn_targets
                .iter()
                .filter(|target| target.destination == destination as usize)
                .map(|target| intent.map_or(0, |intent| intent.relevance(target.control)))
                .max()
                .unwrap_or_default();
            relevance = relevance.max(related.saturating_sub(1));
        }
        let stored = state.values.get(key);
        let value = stored
            .and_then(|value| {
                if key.starts_with("fx.") && key.ends_with(".type") {
                    effect_type(value).map(|effect| effect.index as f64)
                } else {
                    number_for_unit(value, spec.unit)
                }
            })
            .or_else(|| {
                stored
                    .is_none()
                    .then_some(spec.default)
                    .filter(|_| !state.external_state)
            });
        let selected =
            value.and_then(|value| spec.options.iter().find(|choice| value == choice.id as f64));
        let mut activity = if matches!(spec.status, SupportStatus::NoOp | SupportStatus::Unmapped) {
            Activity::Unsupported
        } else {
            activity(state, requires.as_ref(), |key| {
                if synth::learn_destination(key)
                    .is_some_and(|destination| active_destinations.contains(&destination))
                {
                    return None;
                }
                state.synth_number(key)
            })
        };
        let mut note = selected.and_then(|choice| choice.note).or(spec.note);
        if activity == Activity::Active
            && !state.external_state
            && let Some(source) = modulation_source(key)
            && !active_sources.contains(&mod_source_value(source))
        {
            activity = Activity::Inactive;
            note = Some("This modulation source is unused by the current patch.");
        }
        if activity == Activity::Active && mod_amount.is_some() && value == Some(0.0) {
            activity = Activity::Inactive;
        }
        if matches!(activity, Activity::Active | Activity::Unknown)
            && !state.external_state
            && state.target.is_some()
            && let Some((fxmod_slot, fxmod_field)) = key
                .strip_prefix("fxmod.")
                .and_then(|rest| rest.split_once('.'))
            && matches!(fxmod_field, "fx_index" | "parameter")
            && (state
                .values
                .contains_key(&format!("fxmod.{fxmod_slot}.fx_index"))
                || state
                    .values
                    .contains_key(&format!("fxmod.{fxmod_slot}.parameter"))
                || state
                    .values
                    .contains_key(&format!("fxmod.{fxmod_slot}.amount")))
        {
            let target_idx = state
                .synth_number(&format!("fxmod.{fxmod_slot}.fx_index"))
                .unwrap_or(0.0)
                .round()
                .max(0.0) as usize;
            if let Some(target_fx) = active_fx_rack.get(target_idx) {
                if fxmod_field == "parameter" {
                    let param_id = state
                        .synth_number(&format!("fxmod.{fxmod_slot}.parameter"))
                        .unwrap_or(0.0)
                        .round()
                        .max(0.0) as usize;
                    if !synth::fx_param_supports_type(param_id, target_fx.index) {
                        activity = Activity::Inactive;
                        note = Some(
                            "Selected FX modulation parameter is not supported by the target FX module type.",
                        );
                    }
                }
            } else {
                activity = Activity::Inactive;
                note = Some(
                    "Target fx_index is past the active FX rack; fx_index is 0-based (0 targets fx.1).",
                );
            }
        }
        if matches!(activity, Activity::Active | Activity::Unknown)
            && matches!(slot, Some((_, "pitch_range")))
            && let Some(destination) = destination
            && catalog
                .mod_destinations
                .options
                .iter()
                .find(|option| option.id == destination.round() as usize)
                .is_some_and(|option| !option.uses_pitch_range)
        {
            activity = Activity::Inactive;
            note = Some("Pitch range applies to global, oscillator and sub pitch destinations.");
        }
        let detune = key.strip_suffix(".detune").or_else(|| {
            let destination = destination?;
            catalog
                .mod_learn_targets
                .iter()
                .filter(|target| target.destination == destination as usize)
                .find_map(|target| target.control.strip_suffix(".detune"))
        });
        if matches!(activity, Activity::Active | Activity::Unknown)
            && let Some(oscillator) = detune
        {
            let unison = format!("{oscillator}.unison");
            let supports_unison = state
                .synth_number(&format!("{oscillator}.waveform"))
                .and_then(|id| synth::waveform_supports_unison(id.round() as usize));
            if supports_unison == Some(false) {
                activity = Activity::Inactive;
                note = Some(
                    "The selected waveform uses a separate synthesis engine without tonal unison detune.",
                );
            } else if state
                .synth_number(&unison)
                .is_some_and(|voices| voices.round() < 2.0)
            {
                activity = Activity::Inactive;
                requires = Some(Requirement {
                    key: unison,
                    comparison: schema::discovery::Comparison::AtLeast,
                    value: 2.0,
                });
                note = Some("Use at least two unison voices to space their pitches.");
            }
        }
        if activity == Activity::Active
            && let Some(oscillator) = key.strip_suffix(".warp_amount")
        {
            let rule = Requirement {
                key: format!("{oscillator}.warp_mode"),
                comparison: schema::discovery::Comparison::NonZero,
                value: 0.0,
            };
            if let Some(mode) = state.synth_number(&rule.key) {
                let no_op = catalog
                    .warp_modes
                    .options
                    .iter()
                    .find(|choice| choice.id as f64 == mode)
                    .is_some_and(|choice| choice.status == SupportStatus::NoOp);
                if !rule.matches(mode) || no_op {
                    activity = Activity::Inactive;
                    note = Some("Select an audible warp mode to use this amount.");
                    requires = Some(rule);
                }
            } else {
                activity = Activity::Unknown;
            }
        }
        let (filtered_options, omitted_no_op_count) = if options && !spec.options.is_empty() {
            let visible: Vec<_> = spec
                .options
                .iter()
                .filter(|choice| choice.status != SupportStatus::NoOp)
                .collect();
            let omitted = spec.options.len().saturating_sub(visible.len());
            (Some(json!(visible)), (omitted > 0).then_some(omitted))
        } else {
            (None, None)
        };
        rows.push(Control {
            key: key.into(),
            label: spec.label,
            group: spec.group,
            unit: spec.unit.as_str(),
            min: spec.min,
            max: spec.max,
            default: spec.default,
            value,
            requires,
            value_source: if stored.is_some() {
                "authored"
            } else if state.external_state {
                "unknown"
            } else {
                "default"
            },
            kind: match spec.kind {
                SynthValueKind::Bool => "bool",
                SynthValueKind::Enum => "enum",
                SynthValueKind::Continuous => "continuous",
                SynthValueKind::String => "string",
                SynthValueKind::Array => "array",
            },
            activity,
            status: Some(spec.status),
            selected_option: selected.map(|choice| choice.label),
            options: filtered_options,
            omitted_no_op_count,
            note,
            relevance,
            primary: catalog.primary.contains(&key),
        });
    };
    let choices = |id: Option<&str>| {
        id.and_then(synth::find_enum)
            .map_or(&[][..], |items| items.options)
    };
    for param in catalog.params {
        for &key in param.ids {
            add(
                synth_key(key),
                SynthControl {
                    label: param.label,
                    group: param.group,
                    unit: param.unit,
                    min: param.min,
                    max: param.max,
                    default: param.default,
                    kind: param.kind,
                    status: param.status,
                    options: choices(param.enum_id),
                    note: param.note,
                },
            );
        }
    }
    for family in catalog.families {
        for slot in family.first..=family.last {
            let prefix = format!("{}{slot}", family.prefix);
            for field in family.fields {
                let key = if field.suffix.is_empty() {
                    prefix.clone()
                } else {
                    format!("{prefix}.{}", field.suffix)
                };
                add(
                    &key,
                    SynthControl {
                        label: field.label,
                        group: family.group,
                        unit: field.unit,
                        min: field.min,
                        max: field.max,
                        default: field.default,
                        kind: field.kind,
                        status: field.status,
                        options: choices(field.enum_id),
                        note: field.note,
                    },
                );
            }
            if family.id == "fx"
                && let Some(kind) = state.values.get(&format!("{prefix}.type"))
                && let Some(effect) = effect_type(kind)
            {
                for param in effect.params {
                    add(
                        &format!("{prefix}.{}", param.key),
                        SynthControl {
                            label: param.label,
                            group: family.group,
                            unit: param.unit,
                            min: param.min,
                            max: param.max,
                            default: param.default,
                            kind: param.kind,
                            status: effect.status,
                            options: param.options,
                            note: param.note.or(effect.note),
                        },
                    );
                }
            }
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool_registry::arguments::ToolArguments;

    fn ask(state: &AppState, arguments: Value) -> Value {
        let request = Query::decode(&arguments).unwrap();
        super::super::catalog_request(&request, Some(state)).unwrap()
    }

    fn authored_state() -> (AppState, tempfile::TempDir) {
        let state = AppState::new();
        let dir = tempfile::tempdir().unwrap();
        let source = r#"@project "Controls"
  tempo: 120
@preset Pluck | source: builtin, plugin: "builtin.open_synth"
  params: {osc.a.level: 0, osc.b.level: 0.8, osc.b.waveform: 1, amp.decay: 0.18s, mod.3.source: 3, mod.3.destination: 0, mod.3.amount: 0.4}
@bus Echo
  effects:
    - echo | delay: tempo_sync=true, quarters_l=0.75, quarters_r=0.5
"#;
        {
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            inner.eager.configure(false);
            crate::commands::install_clip_project(
                &mut inner,
                dir.path().join("controls.ocp"),
                crate::state::clip_document::Candidate::parse(source.into()).unwrap(),
                true,
            )
            .unwrap();
        }
        (state, dir)
    }

    #[test]
    fn control_discovery_ranks_real_sources_and_reports_exact_inactive_controls() {
        let (state, _dir) = authored_state();
        let pluck = ask(&state, json!({"preset":"preset(Pluck)", "intent":"decay"}));
        let rows = pluck["controls"].as_array().unwrap();
        assert_eq!(rows[0]["key"], "amp.decay");
        assert_eq!(rows[0]["value"], 0.18);
        assert_eq!(rows[0]["value_source"], "authored");
        assert!(rows.iter().any(|row| row["key"] == "amp.release"));
        assert!(rows.iter().any(|row| row["key"] == "filter.env.amount"));
        for row in rows.iter().filter(|row| {
            let key = row["key"].as_str().unwrap();
            key.starts_with("env3.") || key.starts_with("env4.")
        }) {
            assert_eq!(row["activity"], "inactive");
        }
        let preset = state
            .lock_inner()
            .authored
            .as_ref()
            .unwrap()
            .project
            .presets[0]
            .id
            .0;
        assert_eq!(pluck["path"], format!("preset:{preset}"));
        assert!(pluck.to_string().len() < 3_500);
        let edge = ask(&state, json!({"preset":"Pluck", "intent":"brightness"}));
        let controls = edge["controls"].as_array().unwrap();
        assert!(controls.iter().any(|row| row["key"] == "osc.b.waveform"));
        assert!(controls.iter().any(|row| row["key"] == "mod.3.amount"));
        assert!(
            controls
                .iter()
                .find(|row| row["key"] == "osc.a.waveform")
                .is_none_or(|row| row["activity"] == "inactive")
        );
        assert!(
            !controls
                .iter()
                .any(|row| row["key"].as_str().unwrap().starts_with("lfo"))
        );

        let exact = ask(&state, json!({"preset":"Pluck", "key":"osc.a.waveform"}));
        assert_eq!(exact["controls"][0]["activity"], "inactive");
        assert_eq!(exact["controls"][0]["requires"]["key"], "osc.a.level");
        let unused = ask(&state, json!({"preset":"Pluck", "key":"env3.decay"}));
        assert_eq!(unused["controls"][0]["activity"], "inactive");
        let second = ask(
            &state,
            json!({"preset":"Pluck","intent":"brightness",
            "offset":edge["next_offset"],"expected_revision":edge["revision"],
            "expected_content_epoch":edge["content_epoch"]}),
        );
        assert!(
            second["controls"]
                .as_array()
                .unwrap()
                .iter()
                .all(|next| !controls.iter().any(|first| first["key"] == next["key"]))
        );
        let stale =
            Query::decode(&json!({"preset":"Pluck","expected_content_epoch":99_999})).unwrap();
        assert!(super::super::catalog_request(&stale, Some(&state)).is_err());
    }

    #[test]
    fn control_discovery_finds_glide_and_its_mono_prerequisite() {
        let (state, _dir) = authored_state();
        let result = ask(
            &state,
            json!({"preset":"Pluck", "intent":"portamento", "limit":3}),
        );
        let rows = result["controls"].as_array().unwrap();
        assert_eq!(rows[0]["key"], "voice.mono");
        assert_eq!(rows[1]["key"], "voice.glide");
        assert_eq!(rows[1]["unit"], synth::SynthUnit::Seconds.as_str());
        assert_eq!(rows[1]["activity"], "inactive");
        assert_eq!(rows[1]["requires"]["key"], "voice.mono");
        assert_eq!(rows[1]["requires"]["value"], 1.0);
        assert_eq!(rows[2]["key"], "voice.legato");

        let mut mono = State::default();
        mono.values
            .insert("voice.mono".into(), ParamValue::Number(1.0));
        let control = &synth_rows(Some("voice.glide"), &mono, None, false)[0];
        assert!(control.activity == Activity::Active);
    }

    #[test]
    fn control_discovery_ranks_the_delay_timing_path_in_shared_units() {
        let (state, _dir) = authored_state();
        let synced = ask(
            &state,
            json!({"target":"bus:Echo","effect_index":0,"intent":"time","limit":3}),
        );
        let rows = synced["controls"].as_array().unwrap();
        assert_eq!(rows[0]["key"], "tempo_sync");
        assert_eq!(rows[1]["key"], "quarters_l");
        assert_eq!(rows[1]["unit"], "quarter_notes");
        assert_eq!(rows[1]["value"], 0.75);
        let inactive = ask(
            &state,
            json!({"target":"bus:Echo","effect_index":0,"key":"time"}),
        );
        assert_eq!(inactive["controls"][0]["key"], "time_l");
        assert_eq!(inactive["controls"][0]["activity"], "inactive");
        let free = ask(&state, json!({"device":"delay","intent":"time","limit":3}));
        assert_eq!(free["controls"][1]["key"], "time_l");
        assert_eq!(free["controls"][1]["unit"], "ms");
        assert!(synced.to_string().len() < 1_300);
    }

    #[test]
    fn control_discovery_reports_unison_detune_dependencies_and_destination() {
        let mut state = State::default();
        for (key, value) in [
            ("osc.b.level", 0.8),
            ("osc.c.level", 0.8),
            ("osc.c.unison", 3.0),
            ("osc.c.waveform", 5.0),
            ("mod.1.amount", 0.5),
            ("mod.1.destination", 66.0),
        ] {
            state.values.insert(key.into(), ParamValue::Number(value));
        }
        let inactive = &synth_rows(Some("osc.b.detune"), &state, None, false)[0];
        assert_eq!(
            serde_json::to_value(inactive).unwrap()["activity"],
            "inactive"
        );
        assert_eq!(inactive.requires.as_ref().unwrap().key, "osc.b.unison");
        let spectral_or_granular = &synth_rows(Some("osc.c.detune"), &state, None, false)[0];
        assert_eq!(
            serde_json::to_value(spectral_or_granular).unwrap()["activity"],
            "inactive"
        );
        assert!(
            spectral_or_granular
                .note
                .unwrap()
                .contains("separate synthesis")
        );
        let route =
            serde_json::to_value(&synth_rows(Some("mod.1.destination"), &state, None, true)[0])
                .unwrap();
        assert_eq!(route["value"], 66.0);
        assert_eq!(route["selected_option"], "Oscillator B Detune");
        assert_eq!(route["activity"], "inactive");
        assert_eq!(
            route["max"],
            (oc_device_schema::synth::synth_catalog()
                .mod_destinations
                .options
                .len()
                - 1) as f64
        );
        state
            .values
            .insert("osc.b.unison".into(), ParamValue::Number(2.0));
        let route =
            serde_json::to_value(&synth_rows(Some("mod.1.destination"), &state, None, false)[0])
                .unwrap();
        assert_eq!(route["activity"], "active");
        let range =
            serde_json::to_value(&synth_rows(Some("mod.1.pitch_range"), &state, None, false)[0])
                .unwrap();
        assert_eq!(range["activity"], "inactive");
    }

    #[test]
    fn control_discovery_puts_detector_and_gain_before_optional_filters() {
        let state = AppState::new();
        let ducking = ask(&state, json!({"device":"compression","intent":"ducking"}));
        let keys = ducking["controls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["key"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            keys,
            [
                "detector",
                "threshold",
                "ratio",
                "attack",
                "release",
                "range",
                "mix",
                "hold"
            ]
        );
        let exact = ask(
            &state,
            json!({"device":"compression","key":"sidechain_eq1_gain"}),
        );
        assert_eq!(exact["controls"][0]["activity"], "inactive");
        assert_eq!(exact["controls"][0]["requires"]["key"], "sidechain_eq1_on");
        let sibilance = ask(&state, json!({"device":"de_esser","intent":"sibilance"}));
        let keys = sibilance["controls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["key"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert!(keys.contains(&"sibilance_band"));
        assert!(keys.contains(&"threshold"));
        assert!(keys.contains(&"range"));
        assert!(keys.contains(&"detector"));
        assert!(!keys.contains(&"relative_threshold"));
    }

    #[test]
    fn control_discovery_exposes_family_notes_and_flags_misconfigured_fxmod() {
        let state = AppState::new();
        let fx_idx = ask(
            &state,
            json!({"instrument":"builtin.open_synth","key":"fxmod.1.fx_index"}),
        );
        assert!(
            fx_idx["controls"][0]["note"]
                .as_str()
                .is_some_and(|n| n.contains("Zero-based")),
            "fxmod.1.fx_index must expose zero-based note: {fx_idx}"
        );
        let aux = ask(
            &state,
            json!({"instrument":"builtin.open_synth","key":"mod.1.aux"}),
        );
        assert!(
            aux["controls"][0]["note"]
                .as_str()
                .is_some_and(|n| n.contains("Offset by +1")),
            "mod.1.aux must expose +1 offset note: {aux}"
        );

        let mut live = State {
            target: Some("Pluck".into()),
            ..Default::default()
        };
        live.values
            .insert("fx.1.type".into(), ParamValue::String("reverb".into()));
        live.values
            .insert("fxmod.1.amount".into(), ParamValue::Number(0.5));
        live.values
            .insert("fxmod.1.fx_index".into(), ParamValue::Number(1.0));
        live.values
            .insert("fxmod.1.parameter".into(), ParamValue::Number(0.0));
        let oob = &synth_rows(Some("fxmod.1.fx_index"), &live, None, false)[0];
        assert_eq!(serde_json::to_value(oob).unwrap()["activity"], "inactive");
        assert!(oob.note.unwrap().contains("0-based"));

        live.values
            .insert("fxmod.1.fx_index".into(), ParamValue::Number(0.0));
        live.values
            .insert("fxmod.1.parameter".into(), ParamValue::Number(3.0));
        let mismatch = &synth_rows(Some("fxmod.1.parameter"), &live, None, false)[0];
        assert_eq!(
            serde_json::to_value(mismatch).unwrap()["activity"],
            "inactive"
        );
        assert!(mismatch.note.unwrap().contains("not supported"));
    }
}
