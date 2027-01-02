//! Effect-parameter automation lanes: `<effect>.<parameter>` lane names.
//!
//! A lane targets one effect of the owner's own `effects:` list either by
//! effect type (`compression`) or by one-based chain position (`fx2`).

use crate::ast::{
    AutomationLane, BarBeat, Curve, Effect, LaneLfo, LaneMode, LfoSpeed, MAX_LFO_AMOUNT,
    MAX_LFO_MULT, MIN_LFO_SPEED_HZ, ParamValue,
};
use crate::timing::ProjectClock;
mod compact;
pub(crate) use compact::mapped_input_bounds;
pub use compact::{
    PreparedMapping, authored_mapped_bounds, exponential_shape, map_value, segment_shape,
    track_uses_builtin_synth, validate_encoded_parameter_curve, validate_mapped_bounds,
};

impl AutomationLane {
    /// Effect target and parameter name when this is an effect-parameter lane.
    /// Plain instrument lanes return `None`.
    pub fn effect_lane(&self) -> Option<(&str, &str)> {
        effect_lane(&self.param)
    }

    /// True when the point sequence is one cycle of a waveform.
    pub fn is_lfo(&self) -> bool {
        self.mode == LaneMode::Lfo
    }

    pub fn is_recorded(&self) -> bool {
        self.mode == LaneMode::Recorded
    }
}

/// Channel pitch-bend controls share a unit domain across all adapters.
pub fn is_pitch_bend_lane(param: &str) -> bool {
    !param.contains('.') && matches!(normalize_param_name(param).as_str(), "pitchbend" | "bend")
}

/// Lane name → MIDI controller the interpreter sends for an expression control.
pub fn expression_param_to_cc(param: &str) -> Option<u8> {
    match normalize_param_name(param).as_str() {
        "expression" | "dynamics" | "volume" => Some(11),
        "breath" | "breathiness" => Some(2),
        "brightness" | "timbre" => Some(74),
        "vibrato" | "mod" | "modulation" => Some(1),
        "sustain" | "sustainpedal" | "damper" | "damperpedal" | "halfpedal" => Some(64),
        "sostenuto" | "sostenutopedal" => Some(66),
        "unacorda" | "softpedal" => Some(67),
        _ => None,
    }
}

/// Lane name → MIDI controller for a control lane, including the channel set.
pub fn automation_param_to_cc(param: &str) -> Option<u8> {
    match normalize_param_name(param).as_str() {
        "volume" | "vol" => Some(7),
        "pan" => Some(10),
        other => expression_param_to_cc(other),
    }
}

/// Case- and punctuation-insensitive lane name, so `filter.cutoff`, `Filter
/// Cutoff` and `filter_cutoff` name one control.
pub fn normalize_param_name(param: &str) -> String {
    param
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Encode a patch parameter name as the `pluginparam_<hex>` lane name the
/// interpreter reads, so validation can show the written form.
pub fn encode_plugin_automation_param(param: &str) -> String {
    let mut lane = String::from("pluginparam_");
    for byte in param.bytes() {
        lane.push_str(&format!("{byte:02x}"));
    }
    lane
}

/// Decode a `pluginparam_<hex>` lane back to its parameter name.
pub fn decode_plugin_automation_param(lane: &str) -> Option<String> {
    let encoded = lane.strip_prefix("pluginparam_")?;
    decode_hex_text(encoded)
}

fn decode_hex_text(encoded: &str) -> Option<String> {
    if encoded.is_empty() || !encoded.len().is_multiple_of(2) {
        return None;
    }
    let nibble = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    };
    // Decode bytes rather than slicing a UTF-8 string at arbitrary offsets.
    // Each pair must be ASCII hex; malformed Unicode cannot panic admission.
    let bytes = encoded
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| Some((nibble(pair[0])? << 4) | nibble(pair[1])?))
        .collect::<Option<Vec<_>>>()?;
    String::from_utf8(bytes).ok()
}

/// Native parameter keys carry the VST3 class ID and its controller's ParamID.
/// The hexadecimal title is a display label and never participates in lookup.
pub const VST3_AUTOMATION_PREFIX: &str = "native_vst3_";
pub const CLAP_AUTOMATION_PREFIX: &str = "native_clap_";

pub fn vst3_automation_key(class: [i8; 16], parameter: u32, label: &str) -> String {
    native_automation_key(
        VST3_AUTOMATION_PREFIX,
        class.map(|byte| byte as u8),
        parameter,
        label,
    )
}

pub fn clap_automation_key(plugin: &str, parameter: u32, label: &str) -> String {
    native_automation_key(CLAP_AUTOMATION_PREFIX, plugin.bytes(), parameter, label)
}

fn native_automation_key(
    prefix: &str,
    identity: impl IntoIterator<Item = u8>,
    parameter: u32,
    label: &str,
) -> String {
    use std::fmt::Write;
    let mut key = String::from(prefix);
    for byte in identity {
        let _ = write!(key, "{byte:02x}");
    }
    let _ = write!(key, "_{parameter}_");
    for byte in label.bytes() {
        let _ = write!(key, "{byte:02x}");
    }
    key
}

pub fn vst3_automation_id(key: &str, class: [i8; 16]) -> Option<u32> {
    native_automation_id(key, VST3_AUTOMATION_PREFIX, &class.map(|byte| byte as u8))
}

pub fn clap_automation_id(key: &str, plugin: &str) -> Option<u32> {
    native_automation_id(key, CLAP_AUTOMATION_PREFIX, plugin.as_bytes())
}

fn native_automation_id(key: &str, prefix: &str, identity: &[u8]) -> Option<u32> {
    let (encoded, parsed) = native_target(key.strip_prefix(prefix)?)?;
    if encoded.len() / 2 != identity.len() {
        return None;
    }
    for (index, byte) in identity.iter().enumerate() {
        if u8::from_str_radix(&encoded[index * 2..index * 2 + 2], 16).ok()? != *byte {
            return None;
        }
    }
    Some(parsed)
}

// Only keys emitted by the canonical writer participate in label-free identity.
fn native_target(tail: &str) -> Option<(&str, u32)> {
    let (encoded, tail) = tail.split_once('_')?;
    let (id, label) = tail.split_once('_')?;
    let hex = |text: &str| {
        text.len().is_multiple_of(2)
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    };
    if !hex(encoded)
        || !hex(label)
        || !id.bytes().all(|b| b.is_ascii_digit())
        || (id.len() > 1 && id.starts_with('0'))
    {
        return None;
    }
    Some((encoded, id.parse().ok()?))
}

fn native_identity(key: &str) -> Option<&str> {
    let tail = key
        .strip_prefix(VST3_AUTOMATION_PREFIX)
        .or_else(|| key.strip_prefix(CLAP_AUTOMATION_PREFIX))?;
    native_target(tail)?;
    Some(key.rsplit_once('_')?.0)
}

pub fn is_native_automation_key(key: &str) -> bool {
    key.starts_with(VST3_AUTOMATION_PREFIX) || key.starts_with(CLAP_AUTOMATION_PREFIX)
}

/// A format whose host reads parameters by name uses the exact insert selector
/// and an encoded display name. A replacement cannot inherit this binding.
pub const NAMED_INSERT_AUTOMATION_PREFIX: &str = "named_plugin_";

pub fn named_insert_automation_key(plugin: &str, parameter: &str) -> String {
    use std::fmt::Write;
    let mut key = String::from(NAMED_INSERT_AUTOMATION_PREFIX);
    for byte in plugin.bytes() {
        let _ = write!(key, "{byte:02x}");
    }
    key.push('_');
    for byte in parameter.bytes() {
        let _ = write!(key, "{byte:02x}");
    }
    key
}

pub fn named_insert_automation_parameter(key: &str, plugin: &str) -> Option<String> {
    let (identity, parameter) = key
        .strip_prefix(NAMED_INSERT_AUTOMATION_PREFIX)?
        .split_once('_')?;
    (decode_hex_text(identity)?.as_str() == plugin).then_some(())?;
    decode_hex_text(parameter)
}

/// A listed parameter continues to belong to the exact insert selector.
pub(crate) fn named_insert_automation_matches(effect: &crate::ast::EffectType, key: &str) -> bool {
    match effect {
        crate::ast::EffectType::Plugin(selector) => {
            named_insert_automation_parameter(key, selector)
                .is_some_and(|parameter| !parameter.trim().is_empty())
        }
        _ => false,
    }
}

/// An insert lane whose recipient has been removed from its chain.
pub fn is_detached_effect_lane(lane: &str) -> bool {
    effect_lane(lane).is_some_and(|(owner, _)| {
        owner
            .strip_prefix("detached_fx")
            .is_some_and(|slot| !slot.is_empty() && slot.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

/// Compare automation targets independently of a native control's saved label.
pub(crate) fn automation_target_identity(lane: &str) -> std::borrow::Cow<'_, str> {
    if let Some(decoded) = decode_plugin_automation_param(lane) {
        if let Some(target) = native_identity(&decoded) {
            return std::borrow::Cow::Owned(encode_plugin_automation_param(target));
        }
    } else if let Some((effect, parameter)) = effect_lane(lane)
        && let Some(parameter) = native_identity(parameter)
    {
        return std::borrow::Cow::Owned(format!("{effect}.{parameter}"));
    }
    std::borrow::Cow::Borrowed(lane)
}

/// Check the cycle controls of a lane: ranges only, so the DSL validator and
/// the editor share one rule set. The default cycle is always valid.
pub fn validate_lane_lfo(lfo: &LaneLfo) -> Result<(), String> {
    match lfo.speed {
        LfoSpeed::Hz { hz } => {
            if !hz.is_finite() || !(MIN_LFO_SPEED_HZ..=1000.0).contains(&hz) {
                return Err(format!(
                    "LFO speed must be within {MIN_LFO_SPEED_HZ}..=1000 Hz"
                ));
            }
        }
        LfoSpeed::Note {
            numerator,
            denominator,
        } => {
            if numerator == 0 || denominator == 0 || numerator > 64 || denominator > 64 {
                return Err("LFO note speed must be a fraction with terms in 1..=64".into());
            }
        }
    }
    if !(0.0..1.0).contains(&lfo.phase_cycles) {
        return Err("LFO phase must be at least zero and less than one cycle".into());
    }
    if !lfo.mult.is_finite() || lfo.mult <= 0.0 || lfo.mult > MAX_LFO_MULT {
        return Err(format!("LFO cycles must be within 0..={MAX_LFO_MULT}"));
    }
    if !(lfo.pulse_width.is_finite() && 0.0 < lfo.pulse_width && lfo.pulse_width < 1.0) {
        return Err("LFO pulse width must be inside 0..1".into());
    }
    if !lfo.skew.is_finite() || !(-1.0..=1.0).contains(&lfo.skew) {
        return Err("LFO skew must be within -1..=1".into());
    }
    if !lfo.tension.is_finite() || !(0.0..=1.0).contains(&lfo.tension) {
        return Err("LFO tension must be within 0..=1".into());
    }
    if !lfo.amount.is_finite() || lfo.amount < 0.0 || lfo.amount > MAX_LFO_AMOUNT {
        return Err(format!("LFO amount must be within 0..={MAX_LFO_AMOUNT}"));
    }
    Ok(())
}

/// Split `<effect>.<parameter>`; plain instrument lanes return `None`.
pub fn effect_lane(param: &str) -> Option<(&str, &str)> {
    param.split_once('.')
}

/// Resolve an address effect selector (position or declared label) against one
/// owner's declared effects.
pub fn resolve_effect_selector(
    effects: &[Effect],
    selector: &crate::address::EffectSelector,
) -> Result<usize, String> {
    use crate::address::EffectSelector;
    match selector {
        EffectSelector::Position(index) => {
            if *index == 0 || *index > effects.len() {
                return Err(format!(
                    "effect index {index} is out of range; the chain has {} effect(s)",
                    effects.len()
                ));
            }
            Ok(*index - 1)
        }
        EffectSelector::Label(label) => {
            let matches: Vec<usize> = effects
                .iter()
                .enumerate()
                .filter(|(_, effect)| effect.label.as_deref() == Some(label.as_str()))
                .map(|(index, _)| index)
                .collect();
            match matches.as_slice() {
                [index] => Ok(*index),
                [] if effects.is_empty() => Err(format!(
                    "unknown effect label `fx({label})`; the chain has no effects"
                )),
                [] => {
                    let labels: Vec<&str> = effects
                        .iter()
                        .filter_map(|effect| effect.label.as_deref())
                        .collect();
                    if labels.is_empty() {
                        Err(format!(
                            "unknown effect label `fx({label})`; the chain has no labelled effects"
                        ))
                    } else {
                        Err(format!(
                            "unknown effect label `fx({label})`; labelled effects: {}",
                            labels.join(", ")
                        ))
                    }
                }
                matches => Err(format!(
                    "effect label `fx({label})` matches {} chain entries; labels must be unique",
                    matches.len()
                )),
            }
        }
    }
}

/// Resolve a lane target against one owner's declared effects.
pub fn resolve_effect(effects: &[Effect], target: &str) -> Result<usize, String> {
    if let Some(label) = target
        .strip_prefix("fx(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return resolve_effect_selector(
            effects,
            &crate::address::EffectSelector::Label(label.to_string()),
        );
    }
    if let Some(rest) = target.strip_prefix("fx")
        && !rest.is_empty()
        && rest.bytes().all(|byte| byte.is_ascii_digit())
    {
        let index = rest
            .parse::<usize>()
            .map_err(|_| format!("effect index {rest} is out of range"))?;
        if index == 0 || index > effects.len() {
            return Err(format!(
                "effect index {index} is out of range; the chain has {} effect(s)",
                effects.len()
            ));
        }
        return Ok(index - 1);
    }

    let matches: Vec<usize> = effects
        .iter()
        .enumerate()
        .filter(|(_, effect)| effect.effect_type.lane_name() == target)
        .map(|(index, _)| index)
        .collect();
    match matches.as_slice() {
        [index] => Ok(*index),
        [] if effects.is_empty() => Err(format!(
            "unknown effect '{target}'; the chain has no effects"
        )),
        [] => Err(format!(
            "unknown effect '{target}'; the chain has: {}",
            target_names(effects)
        )),
        [first, .., last] => Err(format!(
            "effect '{target}' matches {} chain entries; address one by position (fx{}..fx{})",
            matches.len(),
            first + 1,
            last + 1
        )),
    }
}

fn target_names(effects: &[Effect]) -> String {
    effects
        .iter()
        .map(|effect| effect.effect_type.lane_name())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Check that a built-in effect exposes `param`; plugin parameters are the
/// plugin's own contract and are accepted here.
pub fn validate_device_param(effect: &Effect, param: &str) -> Result<(), String> {
    validate_effect_parameter(&effect.effect_type, param)
}

/// A compact continuous segment cannot be applied to a stepped receiver.
pub(crate) fn supports_bezier_effect(effect: &crate::ast::EffectType, param: &str) -> bool {
    use oc_device_schema::{ParamKind, effect_slot::SlotControl};
    match SlotControl::from_id(param) {
        Some(SlotControl::Enabled) => false,
        Some(SlotControl::Wet) => true,
        None => effect
            .device_id()
            .and_then(oc_device_schema::find_device)
            .and_then(|device| device.param(param))
            .is_none_or(|schema| schema.kind == ParamKind::Continuous && schema.steps.is_none()),
    }
}

/// Check the timing contract at both document admission and low-level graph
/// construction. The latter also accepts programmatically constructed projects.
pub fn validate_effect_timing(effect: &crate::ast::EffectType, param: &str) -> Result<(), String> {
    if effect.parameter_changes_latency(param) {
        return Err(format!(
            "{}.{param} can change latency. Set it on the effect so the mixer can prepare compensation.",
            effect.lane_name()
        ));
    }
    Ok(())
}

pub(crate) fn validate_effect_parameter(
    effect: &crate::ast::EffectType,
    param: &str,
) -> Result<(), String> {
    validate_effect_timing(effect, param)?;
    if oc_device_schema::effect_slot::SlotControl::from_id(param).is_some() {
        return Ok(());
    }
    let Some(device) = effect.device_id().and_then(oc_device_schema::find_device) else {
        return Ok(());
    };
    if device
        .params
        .iter()
        .any(|schema| schema.id == param || schema.aliases.contains(&param))
    {
        return Ok(());
    }
    let expected = device
        .params
        .iter()
        .map(|schema| schema.id)
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!(
        "effect '{}' has no parameter '{param}'; expected one of: {expected}",
        device.id
    ))
}

pub(crate) fn dynamic_eq_octaves(value: &ParamValue) -> Option<f64> {
    match value {
        ParamValue::Number(number) => Some(*number),
        ParamValue::String(text) => {
            oc_device_schema::ParamUnit::Octaves.parse_suffixed_number(text)
        }
        _ => None,
    }
}

pub(crate) fn dynamic_eq_kind(value: &ParamValue) -> Option<usize> {
    match value {
        ParamValue::String(label) => oc_device_schema::dynamic_eq_band_code(label),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum DynamicEqLaneError {
    QHiddenByWidth,
    WidthInactive,
}

impl std::fmt::Display for DynamicEqLaneError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::QHiddenByWidth => "positive octave width keeps this band's Q inactive",
            Self::WidthInactive => "octave width never affects this band over the lane's range",
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DynamicEqLaneControl {
    Q,
    Width,
    Shape,
}

pub(crate) fn dynamic_eq_lane_control(parameter: &str) -> Option<(&str, DynamicEqLaneControl)> {
    let (band, field) = parameter.rsplit_once('_')?;
    let index: usize = band.strip_prefix("band")?.parse().ok()?;
    if !(1..=oc_device_schema::DYNAMIC_EQ_CENTER_FREQUENCIES.len()).contains(&index) {
        return None;
    }
    let field = match field {
        "q" => DynamicEqLaneControl::Q,
        "width" => DynamicEqLaneControl::Width,
        "type" => DynamicEqLaneControl::Shape,
        _ => return None,
    };
    Some((band, field))
}

#[derive(Default)]
pub(crate) struct DynamicEqLaneMode {
    width_min: Option<f64>,
    changes_shape: bool,
}

impl DynamicEqLaneMode {
    pub(crate) fn observe(&mut self, control: DynamicEqLaneControl, bounds: Option<(f64, f64)>) {
        match control {
            DynamicEqLaneControl::Q => {}
            DynamicEqLaneControl::Shape => self.changes_shape = true,
            DynamicEqLaneControl::Width => {
                let min = bounds.map_or(0.0, |(min, _)| min);
                self.width_min = Some(self.width_min.map_or(min, |old| old.min(min)));
            }
        }
    }

    pub(crate) fn inactive(
        &self,
        control: DynamicEqLaneControl,
        kind: usize,
        static_width: f64,
        bounds: Option<(f64, f64)>,
    ) -> Option<DynamicEqLaneError> {
        if self.changes_shape {
            return None;
        }
        match control {
            DynamicEqLaneControl::Q => {
                let min = self
                    .width_min
                    .map_or(static_width, |min| min.min(static_width));
                (!oc_device_schema::dynamic_eq_q_audible(kind, min, static_width))
                    .then_some(DynamicEqLaneError::QHiddenByWidth)
            }
            DynamicEqLaneControl::Width => {
                let max = bounds.map_or(
                    oc_device_schema::DYNAMIC_EQ_MAX_WIDTH_OCTAVES,
                    |(_, max)| max,
                );
                (!oc_device_schema::dynamic_eq_width_audible(kind, max))
                    .then_some(DynamicEqLaneError::WidthInactive)
            }
            DynamicEqLaneControl::Shape => None,
        }
    }
}

/// Invalid value or shape for one insert-slot automation control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotLaneError {
    WetRequiresFraction,
    EnabledRequiresBoolOrUnit,
    EnabledRequiresSteppedAnchors,
}

impl std::fmt::Display for SlotLaneError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::WetRequiresFraction => "slot/wet requires 0..1 or 0%..100%",
            Self::EnabledRequiresBoolOrUnit => "slot/enabled requires true, false, 0 or 1",
            Self::EnabledRequiresSteppedAnchors => "slot/enabled accepts stepped anchors only",
        })
    }
}

fn slot_point_value_typed(
    control: oc_device_schema::effect_slot::SlotControl,
    value: &ParamValue,
) -> Result<f64, SlotLaneError> {
    use oc_device_schema::effect_slot::SlotControl;
    match (control, value) {
        (SlotControl::Wet, ParamValue::Number(value))
            if (SlotControl::WET_MIN..=SlotControl::WET_MAX).contains(value) =>
        {
            Ok(*value)
        }
        (SlotControl::Wet, ParamValue::Percentage(value))
            if (100.0 * SlotControl::WET_MIN..=100.0 * SlotControl::WET_MAX).contains(value) =>
        {
            Ok(value / 100.0)
        }
        (SlotControl::Enabled, ParamValue::Bool(value)) => Ok(if *value { 1.0 } else { 0.0 }),
        (SlotControl::Enabled, ParamValue::Number(value @ (0.0 | 1.0))) => Ok(*value),
        (SlotControl::Wet, _) => Err(SlotLaneError::WetRequiresFraction),
        (SlotControl::Enabled, _) => Err(SlotLaneError::EnabledRequiresBoolOrUnit),
    }
}

/// Validate and convert an insert control without consulting its device.
pub fn slot_point_value(
    control: oc_device_schema::effect_slot::SlotControl,
    value: &ParamValue,
) -> Result<f64, String> {
    slot_point_value_typed(control, value).map_err(|error| error.to_string())
}

/// Validate one insert-slot automation lane with typed failures.
pub fn validate_slot_lane_typed(
    lane: &AutomationLane,
    control: oc_device_schema::effect_slot::SlotControl,
) -> Result<(), SlotLaneError> {
    use oc_device_schema::effect_slot::SlotControl;
    if control == SlotControl::Enabled
        && (lane.is_lfo()
            || lane.smoothing_ms != 0.0
            || lane.value_mapping.is_some()
            || lane
                .points
                .iter()
                .any(|p| !matches!(p.curve, Curve::Linear | Curve::Stairs)))
    {
        return Err(SlotLaneError::EnabledRequiresSteppedAnchors);
    }
    if lane.value_mapping.is_none() {
        for point in &lane.points {
            slot_point_value_typed(control, &point.value)?;
        }
    }
    Ok(())
}

/// The enable lane is a sequence of switch writes.
pub fn validate_slot_lane(
    lane: &AutomationLane,
    control: oc_device_schema::effect_slot::SlotControl,
) -> Result<(), String> {
    validate_slot_lane_typed(lane, control).map_err(|error| error.to_string())
}

// ============================================================================
// Compiled lanes and the one evaluator
// ============================================================================

/// One point of a compiled lane, in the lane's own coordinate system.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LanePoint {
    /// Absolute samples for an envelope; cycle phase in 0..1 for an LFO.
    pub position: f64,
    /// The point's value in the caller's parameter domain.
    pub value: f64,
    pub curve: Curve,
    /// Segment tension in 0..1, already defaulted to `1.0`.
    pub tension: f64,
    pub curvature: f64,
    curvature_scale: f64,
}

/// The cycle controls of an LFO lane, with the shape's midpoint and origin.
#[derive(Debug, Clone, Copy, PartialEq)]
struct LfoShape {
    /// Cycle length in quarter notes when the rate follows the tempo.
    cycle_quarters: Option<f64>,
    /// Cycles per second when the rate is absolute.
    hz: Option<f64>,
    phase_cycles: f64,
    mult: f64,
    pulse_width: f64,
    skew: f64,
    tension: f64,
    amount: f64,
    /// Midpoint of the authored values; `amount` scales around it.
    center: f64,
    /// Position from which elapsed cycles are counted.
    origin_sample: u64,
    origin_quarter: f64,
}

/// One lane compiled for evaluation, independent of any parameter domain.
///
/// The caller converts each authored point into the parameter's own unit, so a
/// renderer and an editor read-out interpolate through the same code. Smoothing
/// is declared here and applied by the caller: the per-sample one-pole state
/// belongs to whoever renders, not to this stateless value.
#[derive(Debug, Clone, PartialEq)]
pub struct LaneCurve {
    value_mapping: Option<PreparedMapping>,
    points: Vec<LanePoint>,
    mode: LaneMode,
    lfo: Option<LfoShape>,
    smoothing_ms: f64,
    sample_rate: u32,
    /// Sample span a clip writes in, `[start, end)`. `None` writes from the
    /// first point on; either way the value holds after the last point.
    span: Option<(f64, f64)>,
}

/// One point before the lane chooses its coordinate system.
struct RawLanePoint {
    quarter: f64,
    sample: u64,
    value: f64,
    curve: Curve,
    tension: f64,
    curvature: f64,
}

/// A clip's span: where it starts in both coordinates and where it stops.
///
/// The end is exclusive, so a clip and the next clip may share an edge.
struct ClipSpan {
    start_quarter: f64,
    start_sample: u64,
    end_sample: u64,
}

/// Musical position of one lane point, honouring the lane's own grid.
pub fn lane_quarter(
    clock: &ProjectClock,
    lane: &AutomationLane,
    position: &BarBeat,
) -> Result<f64, String> {
    if lane.ppq == 0 {
        clock.quarter_notes_at(position)
    } else {
        clock.quarter_notes_at_ppq(position, lane.ppq)
    }
}

impl LaneCurve {
    /// Compile `lane` against `clock`; `value_of` converts one authored point
    /// into the unit the parameter receives.
    pub fn new<F>(
        lane: &AutomationLane,
        clock: &ProjectClock,
        sample_rate: u32,
        mut value_of: F,
    ) -> Result<Self, String>
    where
        F: FnMut(&ParamValue) -> Result<f64, String>,
    {
        if sample_rate == 0 {
            return Err("sample rate must be positive".into());
        }
        if lane.is_lfo() {
            validate_lane_lfo(&lane.lfo)?;
        }
        // A clip's span is authoritative: it is the only thing that decides
        // where the lane stops writing.
        let clip = match &lane.time_range {
            Some(range) => {
                let start_quarter = lane_quarter(clock, lane, &range.start)?;
                let start_sample = clock.sample_at_quarter(start_quarter, sample_rate)?;
                let end_sample =
                    clock.sample_at_quarter(lane_quarter(clock, lane, &range.end)?, sample_rate)?;
                if end_sample <= start_sample {
                    return Err(format!(
                        "automation lane '{}' must end after its start",
                        lane.param
                    ));
                }
                Some(ClipSpan {
                    start_quarter,
                    start_sample,
                    end_sample,
                })
            }
            None => None,
        };
        let switch = lane.effect_lane().is_some_and(|(_, parameter)| {
            parameter == oc_device_schema::effect_slot::SlotControl::ENABLED_ID
        });
        let mut raw = Vec::with_capacity(lane.points.len());
        for point in &lane.points {
            if matches!(point.curve, Curve::Bezier(_)) && (switch || point.value.as_f64().is_none())
            {
                return Err("Bézier interpolation requires a continuous numeric receiver".into());
            }
            if !oc_device_schema::automation_curves::valid_curvature(point.curvature.unwrap_or(0.0))
                || (point.curvature.is_some() && point.curve != Curve::Exponential)
            {
                return Err("automation curvature requires curve=exponential and the supported finite range".into());
            }
            if lane.value_mapping.is_some() && !matches!(point.value, ParamValue::Number(_)) {
                return Err("mapped automation currently requires numeric anchors".into());
            }
            let quarter = lane_quarter(clock, lane, &point.position)?;
            raw.push(RawLanePoint {
                quarter,
                sample: clock.sample_at_quarter(quarter, sample_rate)?,
                value: value_of(&point.value)?,
                curve: if switch { Curve::Stairs } else { point.curve },
                tension: point.tension.unwrap_or(1.0),
                curvature: point.curvature.unwrap_or(0.0),
            });
        }
        let (points, lfo) = if lane.is_lfo() {
            // A clip restarts its cycle at its head, not at its first point.
            lfo_parts(
                raw,
                &lane.lfo,
                clip.as_ref()
                    .map(|clip| (clip.start_quarter, clip.start_sample)),
                lane.preserve_discontinuities,
            )
        } else {
            (envelope_points(raw, lane.preserve_discontinuities), None)
        };
        let mut prepared = Self {
            value_mapping: None,
            points,
            mode: lane.mode,
            lfo,
            smoothing_ms: lane.smoothing_ms,
            sample_rate,
            span: clip.map(|clip| (clip.start_sample as f64, clip.end_sample as f64)),
        };
        if let Some(mapping) = lane.value_mapping {
            let (low, high) = prepared
                .value_bounds()
                .ok_or("mapped automation requires finite anchors")?;
            prepared.value_mapping = Some(PreparedMapping::new(mapping, low, high)?);
        }
        Ok(prepared)
    }

    /// Conservative analytic extrema, including LFO depth and post-value transfer.
    /// Monotone segments cannot exceed their anchors; affine maps may reverse order.
    pub fn value_bounds(&self) -> Option<(f64, f64)> {
        if self.points.is_empty() || self.points.iter().any(|point| !point.value.is_finite()) {
            return None;
        }
        let mut low = self
            .points
            .iter()
            .map(|p| p.value)
            .fold(f64::INFINITY, f64::min);
        let mut high = self
            .points
            .iter()
            .map(|p| p.value)
            .fold(f64::NEG_INFINITY, f64::max);
        if let Some(lfo) = self.lfo {
            low = lfo.center + (low - lfo.center) * lfo.amount;
            high = lfo.center + (high - lfo.center) * lfo.amount;
        }
        if let Some(mapping) = self.value_mapping {
            low = mapping.apply(low);
            high = mapping.apply(high);
        }
        (low.is_finite() && high.is_finite()).then_some((low.min(high), low.max(high)))
    }

    /// True when the lane repeats one cycle instead of holding an envelope.
    pub fn is_lfo(&self) -> bool {
        self.mode == LaneMode::Lfo
    }

    /// The lane's automation mode.
    pub fn mode(&self) -> LaneMode {
        self.mode
    }

    /// Exclusive sample limit for a scoped clip.
    pub fn end_sample_exclusive(&self) -> Option<u64> {
        self.span.map(|(_, end)| end as u64)
    }

    /// The compiled points, in evaluation order.
    pub fn points(&self) -> &[LanePoint] {
        &self.points
    }

    /// The lane's one-pole time constant in milliseconds; 0 keeps raw values.
    pub fn smoothing_ms(&self) -> f64 {
        self.smoothing_ms
    }

    /// Fraction of the remaining distance covered per sample, or `None` when
    /// the lane declares no smoothing.
    pub fn smoothing_alpha(&self) -> Option<f64> {
        (self.smoothing_ms.is_finite() && self.smoothing_ms > 0.0)
            .then(|| one_pole_alpha(self.smoothing_ms, 1.0, f64::from(self.sample_rate)))
    }

    /// True when the LFO's cycle length is in quarter notes.
    pub fn lfo_follows_tempo(&self) -> bool {
        self.lfo
            .as_ref()
            .is_some_and(|lfo| lfo.cycle_quarters.is_some())
    }

    /// Quarter notes a tempo-following LFO advances per sample.
    pub fn lfo_quarter_step(&self, tempo: f64, sample_rate: u32) -> f64 {
        if self.lfo_follows_tempo() {
            tempo / 60.0 / f64::from(sample_rate)
        } else {
            0.0
        }
    }

    /// Leading samples whose envelope target is absent, bounded by `frames`.
    /// Skipping these samples advances only the renderer's cursor: no target
    /// reaches its smoother or parameter writer. LFO clocks remain per-sample.
    pub fn inactive_envelope_prefix(&self, start: u64, frames: u64) -> u64 {
        if self.is_lfo() || frames == 0 {
            return 0;
        }
        // Envelope evaluation compares f64 sample positions. Beyond exact
        // integer precision, retain that evaluator rather than infer a boundary.
        if start
            .checked_add(frames)
            .is_none_or(|end| end > (1_u64 << 53))
        {
            return 0;
        }
        let Some(first) = self.points.first() else {
            return frames;
        };
        let sample = start as f64;
        let head = if let Some((head, end)) = self.span {
            if sample >= end {
                return frames;
            }
            head
        } else {
            first.position
        };
        if sample < head {
            ((head - sample).ceil() as u64).min(frames)
        } else {
            0
        }
    }

    /// Leading samples of a held envelope value, ending at the next knot or
    /// the end of the clip. Moving segments and LFOs use the usual evaluator.
    pub fn constant_envelope_prefix(&self, start: u64, frames: u64, value: f64) -> u64 {
        if self.is_lfo()
            || !value.is_finite()
            || frames == 0
            || start
                .checked_add(frames)
                .is_none_or(|end| end > (1_u64 << 53))
        {
            return 0;
        }
        let sample = start as f64;
        let clip_end = self.span.map_or(f64::INFINITY, |(_, end)| end);
        let next_index = self
            .points
            .partition_point(|point| point.position <= sample);
        let next = self.points.get(next_index);
        if let (Some(index), Some(next)) = (next_index.checked_sub(1), next) {
            let current = &self.points[index];
            if current.curve != Curve::Stairs
                && (current.value.to_bits() != next.value.to_bits()
                    || current.value.to_bits() == (-0.0_f64).to_bits())
            {
                return 0;
            }
        }
        if self.envelope_value(sample).map(f64::to_bits) != Some(value.to_bits()) {
            return 0;
        }
        let boundary = next.map_or(clip_end, |point| clip_end.min(point.position));
        ((boundary - sample).ceil() as u64).min(frames)
    }

    /// Resolve a block inside one straight envelope segment. The positions
    /// are absolute so a seek and any block partition use the same arithmetic
    /// as individual point reads. A jump, bend or clip edge uses the scalar
    /// evaluator instead.
    pub fn linear_envelope_block(
        &self,
        start: u64,
        frames: usize,
    ) -> Option<impl Iterator<Item = f64> + '_> {
        let end = start.checked_add(frames as u64)?;
        if self.is_lfo() || self.value_mapping.is_some() || end > (1 << 53) || frames == 0 {
            return None;
        }
        let first = start as f64;
        if self.span.is_some_and(|(a, b)| first < a || end as f64 > b) {
            return None;
        }
        let right = self.points.partition_point(|point| point.position <= first);
        let left = self.points.get(right.checked_sub(1)?)?;
        let next = self.points.get(right)?;
        if left.curve != Curve::Linear || end as f64 > next.position {
            return None;
        }
        Some((0..frames).map(move |i| linear_value(left, next, first + i as f64)))
    }

    /// Envelope value at an absolute sample.
    ///
    /// `None` means the lane writes nothing: outside a clip's span, or before
    /// the first point of a lane that has no span. Inside a span the first
    /// point is held from the clip's head, so a clip whose points start later
    /// still writes its opening value there.
    pub fn envelope_value(&self, sample: f64) -> Option<f64> {
        let mut hint = usize::MAX;
        self.envelope_value_cached(sample, &mut hint)
    }

    /// Evaluate using the caller's last segment as a hint. Any initial value
    /// is valid. After a seek, curve replacement or simultaneous writes the
    /// same upper-bound search as a random read reestablishes the segment.
    pub fn envelope_value_cached(&self, sample: f64, hint: &mut usize) -> Option<f64> {
        if self.is_lfo() {
            return None;
        }
        if let Some((start, end)) = self.span
            && (sample < start || sample >= end)
        {
            return None;
        }
        let value = match point_value_cached(&self.points, sample, 0.0, hint) {
            Some(value) => Some(value),
            None if self.span.is_some() => self.points.first().map(|point| point.value),
            None => None,
        };
        value.map(|value| {
            self.value_mapping
                .map_or(value, |mapping| mapping.apply(value))
        })
    }

    /// Cycle count of an LFO at `sample`; `None` where the lane writes nothing.
    ///
    /// A clip's cycle starts at its head, so `time_range.start` replaces the
    /// first point as the phase origin and a repeated clip restarts in phase.
    pub fn lfo_cycles(&self, quarter: f64, sample: u64) -> Option<f64> {
        let lfo = self.lfo.as_ref()?;
        match self.span {
            Some((start, end)) if (sample as f64) < start || (sample as f64) >= end => return None,
            Some(_) => {}
            None if sample < lfo.origin_sample => return None,
            None => {}
        }
        Some(match (lfo.cycle_quarters, lfo.hz) {
            (Some(cycle), _) => (quarter - lfo.origin_quarter) / cycle * lfo.mult,
            (_, Some(hz)) => {
                (sample - lfo.origin_sample) as f64 / f64::from(self.sample_rate) * hz * lfo.mult
            }
            _ => 0.0,
        })
    }

    /// LFO value for an elapsed cycle count. The initial phase selects the
    /// starting position in the shape and the amount scales around its midpoint.
    pub fn lfo_value(&self, cycles: f64) -> Option<f64> {
        let lfo = self.lfo.as_ref()?;
        let phase = warped_phase(
            cycles.max(0.0) + lfo.phase_cycles,
            lfo.skew,
            lfo.pulse_width,
        );
        let value = point_value(&self.points, phase, lfo.tension)?;
        let value = lfo.center + (value - lfo.center) * lfo.amount;
        Some(
            self.value_mapping
                .map_or(value, |mapping| mapping.apply(value)),
        )
    }
}

/// One anchor on an elapsed-time automation envelope.
#[derive(Debug, Clone, Copy)]
pub struct TimePoint {
    pub seconds: f64,
    pub value: f64,
    pub curve: Curve,
    pub tension: f64,
    pub curvature: f64,
}

/// Stateless elapsed-time interpolation of an envelope lane's authored anchors.
///
/// Playback, `value_at` readback, lowering ownership checks, and Standard MIDI
/// File export all interpolate continuous lanes along elapsed time from
/// `ProjectClock` so curves crossing tempo changes share one trajectory.
#[derive(Debug, Clone)]
pub struct TimeCurve {
    points: Vec<TimePoint>,
}

impl TimeCurve {
    /// Prepare a time-domain curve from anchors, sorting stably by elapsed time
    /// so later coincident anchors override earlier ones at the exact timestamp.
    pub fn new(mut points: Vec<TimePoint>) -> Self {
        points.sort_by(|a, b| a.seconds.total_cmp(&b.seconds));
        Self { points }
    }

    /// Anchors in non-decreasing elapsed-time order.
    pub fn points(&self) -> &[TimePoint] {
        &self.points
    }

    /// Evaluate the curve at `seconds`.
    ///
    /// When `open_right` is true, returns the left-hand limit just before any
    /// discontinuity at `seconds` (matching half-open interval bounds).
    pub fn value_at_seconds(&self, seconds: f64, open_right: bool) -> Option<f64> {
        let first = self.points.first()?;
        let index = if open_right {
            self.points.partition_point(|p| p.seconds < seconds)
        } else {
            self.points.partition_point(|p| p.seconds <= seconds)
        };
        if index == 0 {
            return Some(first.value);
        }
        let from = &self.points[index - 1];
        let Some(to) = self.points.get(index) else {
            return Some(from.value);
        };
        Some(Self::eval_segment(from, to, seconds))
    }

    /// Evaluate one segment `(from, to)` directly at elapsed `seconds`.
    #[inline]
    pub fn eval_segment(from: &TimePoint, to: &TimePoint, seconds: f64) -> f64 {
        if from.curve == Curve::Stairs || to.seconds <= from.seconds {
            return from.value;
        }
        let span = to.seconds - from.seconds;
        let progress = ((seconds - from.seconds) / span).clamp(0.0, 1.0);
        from.value
            + (to.value - from.value)
                * segment_shape(from.curve, from.tension, from.curvature, progress)
    }
}

/// Interior normalized phases in `(0, 1)` where a segment shape can reverse
/// direction. Monotone curves (`Linear`, `Exponential`, `HalfSine`, `Stairs`,
/// and standard `Smooth` with `tension` in `0..=1`) return `[None, None]`.
pub fn stationary_phases(curve: Curve, tension: f64) -> [Option<f64>; 2] {
    let mut out = [None, None];
    let mut count = 0usize;
    let mut push = |phase: f64| {
        if phase.is_finite() && phase > 1e-9 && phase < 1.0 - 1e-9 && count < 2 {
            out[count] = Some(phase);
            count += 1;
        }
    };
    match curve {
        Curve::Linear | Curve::Exponential | Curve::Stairs | Curve::HalfSine => {}
        Curve::Smooth => {
            if tension.is_finite() && tension.abs() > 1e-12 {
                // Derivative of u + (3u^2 - 2u^3 - u)*t is -6tu^2 + 6tu + (1 - t).
                let disc = 12.0 * tension * (tension + 2.0);
                if disc > 0.0 {
                    let root = disc.sqrt();
                    let denom = 12.0 * tension;
                    push((6.0 * tension - root) / denom);
                    push((6.0 * tension + root) / denom);
                }
            }
        }
        Curve::Bezier(controls) => {
            let [x1, y1, x2, y2] = controls.coordinates();
            // y'(u)/3 = (1 - 3*y2 + 3*y1)*u^2 + 2*(y2 - 2*y1)*u + y1
            let a = 1.0 - 3.0 * y2 + 3.0 * y1;
            let b = 2.0 * (y2 - 2.0 * y1);
            let c = y1;
            if a.abs() <= 1e-12 {
                if b.abs() > 1e-12 {
                    let u = -c / b;
                    if u > 0.0 && u < 1.0 {
                        push(unit_cubic(u, x1, x2));
                    }
                }
            } else {
                let disc = b * b - 4.0 * a * c;
                if disc > 0.0 {
                    let root = disc.sqrt();
                    for u in [(-b - root) / (2.0 * a), (-b + root) / (2.0 * a)] {
                        if u > 0.0 && u < 1.0 {
                            push(unit_cubic(u, x1, x2));
                        }
                    }
                }
            }
        }
    }
    if let (Some(a), Some(b)) = (out[0], out[1])
        && a > b
    {
        out.swap(0, 1);
    }
    out
}

/// Stateless value of `lane` at `quarter`, before the renderer's smoothing.
///
/// `value_of` converts one authored point into the parameter's own unit, so a
/// renderer and a read-only caller agree at the same position. Returns `None`
/// wherever the lane writes nothing: a muted lane, before the first point of a
/// lane without a range, or outside a clip's span.
pub fn value_at<F>(
    lane: &AutomationLane,
    clock: &ProjectClock,
    sample_rate: u32,
    quarter: f64,
    value_of: F,
) -> Result<Option<f64>, String>
where
    F: FnMut(&ParamValue) -> Result<f64, String>,
{
    if lane.muted {
        return Ok(None);
    }
    let curve = LaneCurve::new(lane, clock, sample_rate, value_of)?;
    let sample = clock.sample_at_quarter(quarter, sample_rate)?;
    Ok(match curve.mode() {
        LaneMode::Envelope | LaneMode::Recorded => curve.envelope_value(sample as f64),
        LaneMode::Lfo => curve
            .lfo_cycles(quarter, sample)
            .and_then(|cycles| curve.lfo_value(cycles)),
    })
}

/// Value of a sorted point table at `position`; `ease` warps the segment
/// progress towards a smoothstep before the segment's own curve applies.
fn point_value(points: &[LanePoint], position: f64, ease: f64) -> Option<f64> {
    let mut hint = usize::MAX;
    point_value_cached(points, position, ease, &mut hint)
}

#[inline]
fn linear_value(left: &LanePoint, next: &LanePoint, sample: f64) -> f64 {
    let progress = (sample - left.position) / (next.position - left.position);
    left.value + (next.value - left.value) * progress
}

fn point_value_cached(
    points: &[LanePoint],
    position: f64,
    ease: f64,
    hint: &mut usize,
) -> Option<f64> {
    let first = points.first()?;
    if first.position > position {
        return None;
    }
    let index = if points.get(*hint).is_some_and(|p| p.position <= position)
        && points
            .get(*hint + 1)
            .is_none_or(|next| next.position > position)
    {
        *hint
    } else {
        let found = points
            .partition_point(|point| point.position <= position)
            .saturating_sub(1);
        *hint = found;
        found
    };
    let point = &points[index];
    let Some(next) = points.get(index + 1) else {
        return Some(point.value);
    };
    if ease == 0.0 && point.curve == Curve::Linear {
        return Some(linear_value(point, next, position));
    }
    let span = next.position - point.position;
    let progress = (position - point.position) / span;
    let progress = if ease == 0.0 {
        progress
    } else {
        progress + (progress * progress * (3.0 - 2.0 * progress) - progress) * ease
    };
    Some(
        point.value
            + (next.value - point.value)
                * if point.curve == Curve::Exponential
                    && point.curvature != 0.0
                    && progress != 0.0
                    && progress != 1.0
                {
                    if point.curvature_scale.is_finite() {
                        (point.curvature * progress).exp_m1() * point.curvature_scale
                    } else {
                        exponential_shape(point.curvature, progress)
                    }
                } else {
                    segment_shape(point.curve, point.tension, point.curvature, progress)
                },
    )
}

/// Envelope points: absolute samples, one value per sample position.
fn envelope_points(mut raw: Vec<RawLanePoint>, preserve_discontinuities: bool) -> Vec<LanePoint> {
    raw.sort_by_key(|point| point.sample);
    let mut unique: Vec<LanePoint> = Vec::with_capacity(raw.len());
    for point in raw {
        let point = LanePoint {
            position: point.sample as f64,
            value: point.value,
            curve: point.curve,
            tension: point.tension,
            curvature: point.curvature,
            curvature_scale: if point.curvature == 0.0 {
                1.0
            } else {
                1.0 / point.curvature.exp_m1()
            },
        };
        match unique.last_mut() {
            Some(last) if !preserve_discontinuities && last.position == point.position => {
                *last = point
            }
            _ => unique.push(point),
        }
    }
    unique
}

/// LFO points and cycle controls: each point's musical distance from the first
/// is its phase, and the shape scales around the authored values' midpoint.
///
/// Coincident knots retain their order when the lane opts into discontinuities.
///
/// `cycle_origin` moves the phase origin without moving the shape: a clip
/// passes its head, so the cycle restarts there while the authored points still
/// span one cycle.
fn lfo_parts(
    mut raw: Vec<RawLanePoint>,
    lfo: &LaneLfo,
    cycle_origin: Option<(f64, u64)>,
    preserve_discontinuities: bool,
) -> (Vec<LanePoint>, Option<LfoShape>) {
    raw.sort_by(|a, b| a.quarter.total_cmp(&b.quarter));
    let mut ordered: Vec<RawLanePoint> = Vec::with_capacity(raw.len());
    for point in raw {
        match ordered.last_mut() {
            Some(last) if !preserve_discontinuities && last.quarter == point.quarter => {
                *last = point
            }
            _ => ordered.push(point),
        }
    }
    let first_quarter = ordered.first().map_or(0.0, |point| point.quarter);
    let first_sample = ordered.first().map_or(0, |point| point.sample);
    let span = ordered.last().map_or(0.0, |point| point.quarter) - first_quarter;
    let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
    for point in &ordered {
        low = low.min(point.value);
        high = high.max(point.value);
    }
    let center = if ordered.is_empty() {
        0.0
    } else {
        0.5 * (low + high)
    };
    let points = ordered
        .into_iter()
        .map(|point| LanePoint {
            position: if span > 0.0 {
                (point.quarter - first_quarter) / span
            } else {
                0.0
            },
            value: point.value,
            curve: point.curve,
            tension: point.tension,
            curvature: point.curvature,
            curvature_scale: if point.curvature == 0.0 {
                1.0
            } else {
                1.0 / point.curvature.exp_m1()
            },
        })
        .collect();
    let (cycle_quarters, hz) = match lfo.speed {
        LfoSpeed::Hz { hz } => (None, Some(hz)),
        LfoSpeed::Note { .. } => (lfo.speed.cycle_quarters(), None),
    };
    // The origin is musical, but a Hz cycle is measured in samples, so a clip
    // passes both of its head's coordinates.
    let (origin_quarter, origin_sample) = cycle_origin.unwrap_or((first_quarter, first_sample));
    (
        points,
        Some(LfoShape {
            cycle_quarters,
            hz,
            phase_cycles: lfo.phase_cycles,
            mult: lfo.mult,
            pulse_width: lfo.pulse_width,
            skew: lfo.skew,
            tension: lfo.tension,
            amount: lfo.amount,
            center,
            origin_sample,
            origin_quarter,
        }),
    )
}

#[cfg(test)]
#[test]
fn a_repeating_lane_keeps_the_left_limit_and_the_jump() {
    let project = crate::parse(
        "@project\n  tempo: 120\n@bus drums\n  effects:\n    - gain: factor=1\n  automation: fx1.factor [1:1 - 2:1] mode=lfo speed=1/2 discontinuities {1:1=1, 1:2=0, 1:2=0.75, 1:3=1}\n",
    )
    .unwrap();
    crate::validate(&project).unwrap();
    assert_eq!(crate::parse(&crate::serialize(&project)).unwrap(), project);
    let lane = &project.buses[0].automation[0];
    let clock = ProjectClock::new(&project.properties).unwrap();
    let compile = |lane: &AutomationLane| {
        LaneCurve::new(lane, &clock, 8_000, |value| Ok(value.as_f64().unwrap())).unwrap()
    };
    let curve = compile(lane);
    assert_eq!(curve.lfo_value(0.25), Some(0.5));
    assert_eq!(curve.lfo_value(0.5), Some(0.75));
    assert_eq!(curve.lfo_value(1.25), Some(0.5));
    let mut legacy = lane.clone();
    legacy.preserve_discontinuities = false;
    assert_eq!(compile(&legacy).lfo_value(0.25), Some(0.875));
}

/// Segment shape at `position` in 0..1, from this point to the next.
pub fn shape(curve: Curve, tension: f64, position: f64) -> f64 {
    match curve {
        Curve::Linear | Curve::Exponential => position,
        Curve::Stairs => 0.0,
        Curve::HalfSine => 0.5 - 0.5 * (std::f64::consts::PI * position).cos(),
        Curve::Smooth => {
            let smoothstep = position * position * (3.0 - 2.0 * position);
            position + (smoothstep - position) * tension
        }
        Curve::Bezier(controls) => bezier_progress(position, controls.coordinates()),
    }
}

#[inline]
fn unit_cubic(u: f64, a: f64, b: f64) -> f64 {
    let v = 1.0 - u;
    ((3.0 * a * v + 3.0 * b * u) * v + u * u) * u
}

/// Evaluate a unit cubic by inverting its monotone time axis. Used with
/// validated controls and progress in 0..=1 on the render path.
#[inline]
pub fn bezier_progress(phase: f64, [x1, y1, x2, y2]: [f64; 4]) -> f64 {
    if phase == 0.0 || phase == 1.0 || (x1 == y1 && x2 == y2) {
        return phase;
    }
    unit_cubic(bezier_parameter(phase, x1, x2), y1, y2).clamp(0.0, 1.0)
}

#[inline(never)]
fn bezier_parameter(phase: f64, x1: f64, x2: f64) -> f64 {
    // The flat points of these time cubics have closed-form inverses.
    if x1 == 1.0 && x2 == 0.0 {
        return 0.5 + ((phase - 0.5) * 0.25).cbrt();
    }
    if x1 == 0.0 && x2 == 0.0 {
        return phase.cbrt();
    }
    if x1 == 1.0 && x2 == 1.0 {
        let root = (1.0 - phase).cbrt();
        // Rationalize 1 - root to avoid cancellation near the start.
        return phase / (1.0 + root + root * root);
    }
    // Near a flat interior, subtracting two values around 0.5 would
    // round away the time error. Evaluate that part around the midpoint.
    let near_flat = x1 > 0.99 && x2 < 0.01;
    let residual = |u: f64| {
        let t = u - 0.5;
        if near_flat && t.abs() <= 0.25 {
            let gap = 1.0 - x1;
            let bias = x2 - gap;
            let cubic_term = 1.0 + 3.0 * (x1 - x2);
            (0.5 - phase)
                + 0.375 * bias
                + t * (0.75 * (gap + x2) + t * (-1.5 * bias + t * cubic_term))
        } else {
            unit_cubic(u, x1, x2) - phase
        }
    };
    let mut lo = 0.0;
    let mut hi = 1.0;
    let mut u = phase;
    // A Newton step that leaves the bracket or approaches a flat point
    // falls back to bisection. Neither loop depends on input accuracy.
    for _ in 0..8 {
        let error = residual(u);
        if error == 0.0 {
            return u;
        }
        if error < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        let v = 1.0 - u;
        let slope = 3.0 * (x1 * v * v + 2.0 * (x2 - x1) * v * u + (1.0 - x2) * u * u);
        if slope > 1e-5 {
            let step = error / slope;
            let next = u - step;
            if next >= lo && next <= hi {
                if step.abs() < 1e-12 {
                    return next;
                }
                u = next;
                continue;
            }
        }
        u = (lo + hi) * 0.5;
    }
    for _ in 0..40 {
        let error = residual(u);
        if error == 0.0 {
            return u;
        }
        if error < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        u = (lo + hi) * 0.5;
    }
    u
}

#[test]
fn bezier_preserves_flat_axes_and_exact_reference_points() {
    let flat = [1.0, 0.0, 0.0, 1.0];
    assert_eq!(bezier_progress(0.0, flat), 0.0);
    assert_eq!(bezier_progress(0.5, flat), 0.5);
    assert_eq!(bezier_progress(1.0, flat), 1.0);
    let just_above_midpoint = f64::from_bits(0.5_f64.to_bits() + 1);
    assert!((bezier_progress(just_above_midpoint, flat) - 0.500_004_541_590_839_3).abs() < 1e-12);
    assert!((bezier_progress(0.125, [0.0, 1.0, 0.0, 1.0]) - 0.875).abs() < 1e-12);
    assert!((bezier_progress(0.875, [1.0, 0.0, 1.0, 0.0]) - 0.125).abs() < 1e-12);
    assert_eq!(bezier_progress(0.5, [0.25, 0.0, 0.75, 0.0]), 0.125);
}

/// Cycle phase after the skew bend and the pulse-width split, in 0..1.
///
/// `skew` raises the phase to `2^skew`, which moves the shape's motion earlier
/// (negative) or later (positive) without moving its endpoints. `pulse_width`
/// then maps the shape's first half into the first `pulse_width` of the cycle.
pub fn warped_phase(total: f64, skew: f64, pulse_width: f64) -> f64 {
    let phase = total - total.floor();
    let phase = if skew == 0.0 {
        phase
    } else {
        phase.powf(2f64.powf(skew))
    };
    if pulse_width == 0.5 {
        phase
    } else if phase < pulse_width {
        phase * 0.5 / pulse_width
    } else {
        0.5 + (phase - pulse_width) * 0.5 / (1.0 - pulse_width)
    }
}

/// Fraction of the remaining distance to the goal covered by `frames` samples
/// with a one-pole time constant of `smoothing_ms`.
///
/// `1 - exp(-frames / (tau * sample_rate))` with `tau = smoothing_ms / 1000`.
/// A non-positive `smoothing_ms` returns `1.0`: the goal is taken in one step,
/// which is the hard over a disabled smoother means. `frames == 0` or a
/// non-positive sample rate returns `0.0`: no time passed, no movement.
pub fn one_pole_alpha(smoothing_ms: f64, frames: f64, sample_rate: f64) -> f64 {
    if smoothing_ms.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
        return 1.0;
    }
    if frames.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater)
        || sample_rate.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater)
    {
        return 0.0;
    }
    let seconds = smoothing_ms / 1000.0;
    1.0 - (-frames / (seconds * sample_rate)).exp()
}

/// Relative gap below which a lane smoother snaps onto its target.
const SETTLE_EPSILON: f64 = 1e-9;

/// One step of a lane's one-pole smoother towards `target`.
pub fn smooth_step(previous: f64, target: f64, alpha: f64) -> f64 {
    if (target - previous).abs() > SETTLE_EPSILON * target.abs().max(1.0) {
        previous + (target - previous) * alpha
    } else {
        target
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_control_identity_excludes_the_title_and_preserves_the_receiver() {
        let class = [-1; 16];
        let one = vst3_automation_key(class, u32::MAX, "Cutoff");
        let two = vst3_automation_key(class, u32::MAX, "Tone");
        assert_eq!(vst3_automation_id(&one, class), Some(u32::MAX));
        assert_eq!(vst3_automation_id(&one, [0; 16]), None);
        assert_eq!(vst3_automation_id(&format!("{one}_"), class), None);
        let instrument = encode_plugin_automation_param;
        assert_eq!(
            automation_target_identity(&instrument(&one)),
            automation_target_identity(&instrument(&two))
        );
        let knob = clap_automation_key("org.test.filter", 5, "Gain");
        assert_eq!(clap_automation_id(&knob, "org.test.filter"), Some(5));
        assert_eq!(clap_automation_id(&knob, "org.test.other"), None);
        let named = named_insert_automation_key("unit", "Mix [L/R]");
        assert_eq!(
            named_insert_automation_parameter(&named, "unit").as_deref(),
            Some("Mix [L/R]")
        );
        assert!(named_insert_automation_parameter(&named, "other").is_none());
    }

    #[test]
    fn encoded_parameter_names_reject_malformed_bytes_without_utf8_slicing() {
        for suffix in [
            "",
            "0",
            "0g",
            "aéx",
            "\u{feff}0",
            "ff",
            "c0af",
            "ed a0 80",
            "eda080",
            "f4908080",
        ] {
            assert_eq!(
                decode_plugin_automation_param(&format!("pluginparam_{suffix}")),
                None,
                "{suffix:?}"
            );
        }
        assert_eq!(
            decode_plugin_automation_param("\u{feff}pluginparam_41"),
            None
        );
        for name in ["filter.cutoff", "Gain", "音量", "\u{feff}Gain"] {
            assert_eq!(
                decode_plugin_automation_param(&encode_plugin_automation_param(name)).as_deref(),
                Some(name)
            );
        }
        assert_eq!(
            decode_plugin_automation_param("pluginparam_4A"),
            Some("J".into())
        );
    }

    #[test]
    fn segment_hint_tracks_discontinuities_seeks_and_replacement() {
        let make = |position, value| LanePoint {
            position,
            value,
            curve: Curve::Linear,
            tension: 1.0,
            curvature: 0.0,
            curvature_scale: 1.0,
        };
        let mut curve = LaneCurve {
            value_mapping: None,
            points: vec![
                make(2.0, 0.5),
                make(6.0, 0.0),
                make(6.0, 1.0),
                make(9.0, 0.75),
            ],
            mode: LaneMode::Envelope,
            lfo: None,
            smoothing_ms: 0.0,
            sample_rate: 48_000,
            span: Some((1.0, 12.0)),
        };
        let mut hint = usize::MAX;
        for at in [0., 2., 3., 6., 7., 11., 12., 1., 4., 6., 9.] {
            assert_eq!(
                curve.envelope_value_cached(at, &mut hint),
                curve.envelope_value(at)
            );
        }
        assert_eq!(hint, 3);
        for (start, frames) in [(6, 3), (2, 4), (3, 2)] {
            let values = curve.linear_envelope_block(start, frames).unwrap();
            for (i, value) in values.enumerate() {
                assert_eq!(
                    value.to_bits(),
                    curve
                        .envelope_value((start + i as u64) as f64)
                        .unwrap()
                        .to_bits()
                );
            }
        }
        // A jump after a full block is valid. A block straddling it must
        // re-evaluate the pair of simultaneous knots.
        assert!(curve.linear_envelope_block(2, 5).is_none());
        assert!(curve.linear_envelope_block(1, 1).is_none());
        assert!(curve.linear_envelope_block(u64::MAX, 2).is_none());
        curve.points[0].curve = Curve::Smooth;
        assert!(curve.linear_envelope_block(2, 2).is_none());
        curve.points.truncate(2);
        assert_eq!(curve.envelope_value_cached(6., &mut hint), Some(0.));
        assert_eq!(hint, 1);
    }

    #[test]
    fn inactive_envelope_prefix_agrees_with_every_skipped_sample() {
        let curve = |span, points, mode| LaneCurve {
            value_mapping: None,
            points,
            mode,
            lfo: None,
            smoothing_ms: 5.0,
            sample_rate: 48_000,
            span,
        };
        let point = LanePoint {
            position: 20.0,
            value: 0.7,
            curve: Curve::Linear,
            tension: 1.0,
            curvature: 0.0,
            curvature_scale: 1.0,
        };
        let curves = [
            curve(Some((10.0, 30.0)), vec![point], LaneMode::Envelope),
            curve(None, vec![point], LaneMode::Envelope),
            curve(None, Vec::new(), LaneMode::Envelope),
        ];
        for curve in &curves {
            for start in 0..50 {
                for frames in [1, 7, 60] {
                    let skipped = curve.inactive_envelope_prefix(start, frames);
                    assert!(skipped <= frames);
                    for sample in start..start + skipped {
                        assert_eq!(curve.envelope_value(sample as f64), None);
                    }
                    if skipped < frames {
                        assert!(curve.envelope_value((start + skipped) as f64).is_some());
                    }
                }
            }
            assert_eq!(curve.inactive_envelope_prefix(1_u64 << 53, 1), 0);
            assert_eq!(curve.inactive_envelope_prefix(u64::MAX, 1), 0);
        }
        let lfo = curve(Some((10.0, 30.0)), vec![point], LaneMode::Lfo);
        assert_eq!(lfo.inactive_envelope_prefix(0, 100), 0);
    }

    #[test]
    fn constant_envelope_prefix_stops_at_jumps_curves_and_clip_edges() {
        let point = |position, value, curve| LanePoint {
            position,
            value,
            curve,
            tension: 1.0,
            curvature: 0.0,
            curvature_scale: 1.0,
        };
        let curve = LaneCurve {
            value_mapping: None,
            points: vec![
                point(12.0, 0.2, Curve::Stairs),
                point(20.0, 0.2, Curve::Linear),
                point(20.0, 0.9, Curve::Linear),
                point(29.0, 0.9, Curve::Exponential),
                point(40.0, 0.1, Curve::Linear),
            ],
            mode: LaneMode::Envelope,
            lfo: None,
            smoothing_ms: 0.0,
            sample_rate: 48_000,
            span: Some((8.0, 43.0)),
        };
        for (start, value, length) in [
            (7, 0.2, 0),
            (8, 0.2, 4),
            (12, 0.2, 8),
            (20, 0.9, 9),
            (29, 0.9, 0),
            (40, 0.1, 3),
            (43, 0.1, 0),
            (1_u64 << 53, 0.1, 0),
        ] {
            assert_eq!(curve.constant_envelope_prefix(start, 50, value), length);
            for sample in start..start + length {
                assert_eq!(curve.envelope_value(sample as f64), Some(value));
            }
        }
    }
    #[test]
    fn cursor_matches_random_access_across_seek_clip_edges_and_double_knots() {
        let lane = |span| LaneCurve {
            value_mapping: None,
            points: [
                (12.0, 0.2, Curve::Stairs, 0.0),
                (20.0, 0.2, Curve::Linear, 0.0),
                (20.0, 0.9, Curve::Exponential, 3.0_f64),
                (30.0, 0.3, Curve::Smooth, 0.0),
                (40.0, 0.5, Curve::Linear, 0.0),
            ]
            .into_iter()
            .map(|(position, value, curve, curvature)| LanePoint {
                position,
                value,
                curve,
                tension: 0.75,
                curvature,
                curvature_scale: 1.0 / curvature.exp_m1(),
            })
            .collect(),
            mode: LaneMode::Envelope,
            lfo: None,
            smoothing_ms: 0.0,
            sample_rate: 48_000,
            span,
        };
        let mut cursor = usize::MAX;
        for curve in [lane(Some((8.0, 43.0))), lane(None)] {
            for sample in (0..47).chain([21, 20, 39, 12, 19, 35, 11, 23, u64::MAX]) {
                assert_eq!(
                    curve
                        .envelope_value_cached(sample as f64, &mut cursor)
                        .map(f64::to_bits),
                    curve.envelope_value(sample as f64).map(f64::to_bits),
                    "sample {sample}"
                );
            }
        }
    }

    use crate::ast::{EffectType, ParamValue};

    fn effect(effect_type: EffectType) -> Effect {
        Effect {
            label: None,
            effect_type,
            params: Vec::new(),
            bypass: false,
            sidechain_source: None,
        }
    }

    #[test]
    fn chain_positions_are_one_based_and_bounded() {
        let effects = [effect(EffectType::Gain), effect(EffectType::Eq)];
        assert_eq!(resolve_effect(&effects, "fx1"), Ok(0));
        assert_eq!(resolve_effect(&effects, "fx2"), Ok(1));
        assert!(
            resolve_effect(&effects, "fx0")
                .unwrap_err()
                .contains("out of range")
        );
        assert!(
            resolve_effect(&effects, "fx3")
                .unwrap_err()
                .contains("out of range")
        );
        assert!(
            resolve_effect(&effects, "fx")
                .unwrap_err()
                .contains("unknown effect")
        );
    }

    #[test]
    fn type_names_resolve_only_when_unique() {
        let effects = [
            effect(EffectType::Gain),
            effect(EffectType::Compression),
            effect(EffectType::Compression),
        ];
        assert_eq!(resolve_effect(&effects, "gain"), Ok(0));
        let ambiguous = resolve_effect(&effects, "compression").unwrap_err();
        assert!(ambiguous.contains("matches 2"), "{ambiguous}");
        assert!(ambiguous.contains("fx2..fx3"), "{ambiguous}");
        let unknown = resolve_effect(&effects, "verb").unwrap_err();
        assert!(
            unknown.contains("chain has: gain, compression, compression"),
            "{unknown}"
        );
    }

    #[test]
    fn built_in_parameters_come_from_the_device_schema() {
        let gain = effect(EffectType::Gain);
        assert!(validate_device_param(&gain, "factor").is_ok());
        assert!(validate_device_param(&gain, "mix").is_ok());
        let error = validate_device_param(&gain, "cutoff").unwrap_err();
        assert!(error.contains("has no parameter 'cutoff'"), "{error}");
        assert!(error.contains("factor"), "{error}");
    }

    #[test]
    fn plugin_parameters_are_not_checked_here() {
        let plugin = effect(EffectType::Plugin("vst3.example".into()));
        assert!(validate_device_param(&plugin, "Whatever").is_ok());
    }

    #[test]
    fn lane_names_round_trip_through_the_effect_lane_splitter() {
        let lane = AutomationLane {
            param: "compression.threshold".into(),
            ppq: 0,
            smoothing_ms: 0.0,
            points: vec![crate::ast::AutomationPoint {
                curvature: None,
                position: crate::ast::BarBeat::new(1, 1, 0),
                value: ParamValue::Db(-24.0),
                curve: crate::ast::Curve::Linear,
                tension: None,
            }],
            ..Default::default()
        };
        assert_eq!(lane.effect_lane(), Some(("compression", "threshold")));
        let plain = AutomationLane {
            param: "brightness".into(),
            ppq: 0,
            smoothing_ms: 0.0,
            points: Vec::new(),
            ..Default::default()
        };
        assert_eq!(plain.effect_lane(), None);
    }

    // ============================================================================
    // Evaluator
    // ============================================================================

    /// A 120 bpm 4/4 clock: one beat is one quarter note and 24 000 samples.
    fn evaluator_clock() -> ProjectClock {
        let project = crate::parse("@project \"eval\"\n  tempo: 120\n  time_signature: 4/4\n")
            .expect("test project parses");
        ProjectClock::new(&project.properties).expect("test clock")
    }

    /// A lane whose points sit on consecutive beats of bar 1.
    fn beat_lane(points: &[(u32, f64)]) -> AutomationLane {
        AutomationLane {
            param: "filter.cutoff".into(),
            ppq: 0,
            smoothing_ms: 0.0,
            points: points
                .iter()
                .map(|(beat, value)| crate::ast::AutomationPoint {
                    curvature: None,
                    position: BarBeat::new(1, *beat, 0),
                    value: ParamValue::Number(*value),
                    curve: Curve::Linear,
                    tension: None,
                })
                .collect(),
            ..Default::default()
        }
    }

    fn convert(value: &ParamValue) -> Result<f64, String> {
        value
            .as_f64()
            .ok_or_else(|| format!("{value:?} is not numeric"))
    }

    /// Value of `lane` at a quarter-note position, in the lane's own units.
    fn read(lane: &AutomationLane, quarter: f64) -> Option<f64> {
        value_at(lane, &evaluator_clock(), 48_000, quarter, convert).expect("lane evaluates")
    }

    #[test]
    fn every_curve_shape_has_its_closed_form_at_the_same_position() {
        // 0 -> 1 over one beat; a quarter of the segment is 6 000 samples.
        let cases = [
            (Curve::Linear, 0.25),
            (Curve::Stairs, 0.0),
            (
                Curve::HalfSine,
                0.5 - 0.5 * (std::f64::consts::PI * 0.25).cos(),
            ),
            (Curve::Smooth, 0.15625),
        ];
        for (curve, expected) in cases {
            let mut lane = beat_lane(&[(1, 0.0), (2, 1.0)]);
            lane.points[0].curve = curve;
            let value = read(&lane, 0.25).expect("inside the lane");
            assert!(
                (value - expected).abs() < 1e-12,
                "{curve:?}: {value} != {expected}"
            );
        }
    }

    #[test]
    fn per_point_tension_blends_only_the_smooth_curve() {
        let mut smooth = beat_lane(&[(1, 0.0), (2, 1.0)]);
        smooth.points[0].curve = Curve::Smooth;
        smooth.points[0].tension = Some(0.5);
        let value = read(&smooth, 0.25).expect("inside the lane");
        assert!((value - 0.203125).abs() < 1e-12, "{value}");

        // A tension on a linear point does not bend it.
        let mut linear = beat_lane(&[(1, 0.0), (2, 1.0)]);
        linear.points[0].tension = Some(0.5);
        let value = read(&linear, 0.25).expect("inside the lane");
        assert!((value - 0.25).abs() < 1e-12, "{value}");
    }

    #[test]
    fn one_pole_alpha_keeps_unordered_and_disabled_clock_semantics() {
        assert_eq!(one_pole_alpha(f64::NAN, 1.0, 48_000.0), 1.0);
        assert_eq!(one_pole_alpha(0.0, 0.0, 0.0), 1.0);
        assert_eq!(one_pole_alpha(10.0, f64::NAN, 48_000.0), 0.0);
        assert_eq!(one_pole_alpha(10.0, 1.0, f64::NAN), 0.0);
        assert_eq!(one_pole_alpha(f64::INFINITY, 1.0, 48_000.0), 0.0);
        assert_eq!(one_pole_alpha(10.0, f64::INFINITY, 48_000.0), 1.0);
    }

    #[test]
    fn the_lane_declares_the_smoothing_the_renderer_applies() {
        let mut lane = beat_lane(&[(1, 0.0), (2, 1.0)]);
        lane.smoothing_ms = 10.0;
        let curve = LaneCurve::new(&lane, &evaluator_clock(), 48_000, convert).expect("compiles");
        assert_eq!(curve.smoothing_ms(), 10.0);
        let alpha = curve.smoothing_alpha().expect("smoothed lane");
        let expected = 1.0 - (-1.0f64 / (0.01 * 48_000.0)).exp();
        assert!((alpha - expected).abs() < 1e-15, "{alpha} != {expected}");

        // One time constant is 63.2 % of the distance, stepped with the shared law.
        let mut value = 0.0;
        for _ in 0..480 {
            value = smooth_step(value, 1.0, alpha);
        }
        assert!((value - (1.0 - (-1.0f64).exp())).abs() < 1e-12, "{value}");

        // A gap below the settle epsilon snaps exactly onto the target.
        let settled = 1.0 + 1e-12;
        assert_eq!(smooth_step(1.0, settled, alpha), settled);

        // No declared smoothing means the renderer takes the value in one step.
        let raw = beat_lane(&[(1, 0.0), (2, 1.0)]);
        let curve = LaneCurve::new(&raw, &evaluator_clock(), 48_000, convert).expect("compiles");
        assert_eq!(curve.smoothing_alpha(), None);
    }

    #[test]
    fn an_lfo_cycle_reads_the_same_shape_at_a_phase() {
        let mut lane = beat_lane(&[(1, 0.0), (2, 1.0), (3, 0.0), (4, -1.0)]);
        lane.mode = LaneMode::Lfo;
        lane.lfo.speed = LfoSpeed::Hz { hz: 1.0 };
        // 1 Hz at 120 bpm: one cycle is 48 000 samples, so a quarter beat is 1/8.
        let value = read(&lane, 0.25).expect("inside the lane");
        assert!((value - 0.375).abs() < 1e-12, "{value}");
    }

    #[test]
    fn an_lfo_note_speed_follows_the_clock() {
        let mut lane = beat_lane(&[(1, 0.0), (2, 1.0), (3, 0.0), (4, -1.0)]);
        lane.mode = LaneMode::Lfo;
        lane.lfo.speed = LfoSpeed::Note {
            numerator: 1,
            denominator: 4,
        };
        // One cycle per quarter note: a quarter beat is phase 0.25.
        let value = read(&lane, 0.25).expect("inside the lane");
        assert!((value - 0.75).abs() < 1e-12, "{value}");

        let curve = LaneCurve::new(&lane, &evaluator_clock(), 48_000, convert).expect("compiles");
        assert!(curve.lfo_follows_tempo());
        assert!((curve.lfo_quarter_step(120.0, 48_000) - 1.0 / 24_000.0).abs() < 1e-15);
    }

    #[test]
    fn lfo_controls_warp_the_same_cycle_without_moving_the_origin() {
        let mut lane = beat_lane(&[(1, 0.0), (2, 1.0), (3, 0.0), (4, -1.0)]);
        lane.mode = LaneMode::Lfo;
        lane.lfo.speed = LfoSpeed::Hz { hz: 1.0 };
        let plain = read(&lane, 0.25).expect("inside the lane");

        // Tension eases the phase towards a smoothstep: 0.375 -> 0.31640625.
        lane.lfo.tension = 1.0;
        let tense = read(&lane, 0.25).expect("inside the lane");
        assert!((tense - 0.31640625).abs() < 1e-12, "{tense}");
        lane.lfo.tension = 0.0;

        // Amount scales around the authored midpoint, which is 0 here.
        lane.lfo.amount = 0.5;
        let quiet = read(&lane, 0.25).expect("inside the lane");
        assert!((quiet - plain * 0.5).abs() < 1e-12, "{quiet}");
        lane.lfo.amount = 1.0;

        // Pulse width maps the shape's first half into the first quarter of the
        // cycle: phase 0.125 becomes 0.25, and the segment progress 0.75.
        lane.lfo.pulse_width = 0.25;
        let narrow = read(&lane, 0.25).expect("inside the lane");
        assert!((narrow - 0.75).abs() < 1e-12, "{narrow}");
        lane.lfo.pulse_width = 0.5;

        // Skew raises the phase to a power: 0.125^2, so progress 0.046875.
        lane.lfo.skew = 1.0;
        let bent = read(&lane, 0.25).expect("inside the lane");
        assert!((bent - 0.046875).abs() < 1e-12, "{bent}");
    }

    #[test]
    fn the_lane_holds_its_endpoints_and_writes_nothing_before_them() {
        let lane = beat_lane(&[(2, 0.25), (3, 0.75)]);
        // Before the first point the renderer writes nothing.
        assert_eq!(read(&lane, 0.5), None);
        assert_eq!(read(&lane, 1.0), Some(0.25));
        assert_eq!(read(&lane, 1.5), Some(0.5));
        assert_eq!(read(&lane, 2.0), Some(0.75));
        // After the last point the last value holds.
        assert_eq!(read(&lane, 9.0), Some(0.75));
    }

    #[test]
    fn an_lfo_holds_nothing_before_its_first_point() {
        let mut lane = beat_lane(&[(2, 0.0), (3, 1.0), (4, 0.0)]);
        lane.mode = LaneMode::Lfo;
        lane.lfo.speed = LfoSpeed::Hz { hz: 1.0 };
        assert_eq!(read(&lane, 0.5), None);
        assert_eq!(read(&lane, 1.0), Some(0.0));
    }

    #[test]
    fn a_lane_whose_values_do_not_convert_is_refused() {
        let mut lane = beat_lane(&[(1, 0.0), (2, 1.0)]);
        lane.points[0].value = ParamValue::String("wide".into());
        let error = value_at(&lane, &evaluator_clock(), 48_000, 0.5, convert).unwrap_err();
        assert!(error.contains("wide"), "{error}");
    }

    /// A clip writes only inside its span: nothing before its head, the first
    /// point held from the head on, the last value held to the exclusive end,
    /// and nothing after it.
    #[test]
    fn a_ranged_lane_writes_only_inside_its_span() {
        let mut lane = AutomationLane {
            param: "filter.cutoff".into(),
            time_range: Some(crate::ast::TimeRange {
                // Bar 1 beat 3 to bar 3 beat 1: quarters 2 to 8.
                start: BarBeat::new(1, 3, 0),
                end: BarBeat::new(3, 1, 0),
            }),
            points: [(BarBeat::new(2, 2, 0), 0.2), (BarBeat::new(2, 4, 0), 0.8)]
                .into_iter()
                .map(|(position, value)| crate::ast::AutomationPoint {
                    curvature: None,
                    position,
                    value: ParamValue::Number(value),
                    curve: Curve::Linear,
                    tension: None,
                })
                .collect(),
            ..Default::default()
        };
        // 1:2 and 2:1 are before the span, where nothing is written.
        assert_eq!(read(&lane, 1.0), None);
        assert_eq!(read(&lane, 1.5), None);
        // 1:3 is the head: the first point is later, so it is held here.
        assert_eq!(read(&lane, 2.0), Some(0.2));
        // 2:2 and 2:3 lie between the two points: 0.2 then halfway to 0.8.
        assert_eq!(read(&lane, 5.0), Some(0.2));
        let halfway = read(&lane, 6.0).expect("inside the span");
        assert!((halfway - 0.5).abs() < 1e-12, "{halfway}");
        // 2:4 is the last point, and the value holds to the end of the span.
        assert_eq!(read(&lane, 7.0), Some(0.8));
        assert_eq!(read(&lane, 7.9), Some(0.8));
        // 3:1 is the exclusive end; the renderer stops writing there, so a
        // read-out reports no lane value even though the last value stays.
        assert_eq!(read(&lane, 8.0), None);
        assert_eq!(read(&lane, 20.0), None);

        lane.muted = true;
        assert_eq!(read(&lane, 5.0), None);
    }

    /// A clip's LFO cycle starts at the clip head, not at the first point.
    #[test]
    fn an_lfo_clip_starts_its_cycle_at_its_head() {
        let points = [(BarBeat::new(1, 1, 0), 0.0), (BarBeat::new(2, 1, 0), 1.0)]
            .into_iter()
            .map(|(position, value)| crate::ast::AutomationPoint {
                curvature: None,
                position,
                value: ParamValue::Number(value),
                curve: Curve::Linear,
                tension: None,
            })
            .collect();
        let mut lane = AutomationLane {
            param: "filter.cutoff".into(),
            mode: LaneMode::Lfo,
            points,
            ..Default::default()
        };
        lane.lfo.speed = LfoSpeed::Hz { hz: 1.0 };
        // One cycle is 2 quarters at 120 bpm, so quarter 5 is 2.5 cycles from
        // the first point: phase 0.5 without a span.
        assert_eq!(read(&lane, 5.0), Some(0.5));

        // The same lane as a clip starting at 2:2 restarts its phase there.
        lane.time_range = Some(crate::ast::TimeRange {
            start: BarBeat::new(2, 2, 0),
            end: BarBeat::new(4, 1, 0),
        });
        assert_eq!(read(&lane, 5.0), Some(0.0));
        assert_eq!(read(&lane, 5.25), Some(0.125));
        // Nothing is written before the head, and the cycle keeps running after
        // the shape's own points: 2:4 is one cycle after the head.
        assert_eq!(read(&lane, 4.9), None);
        assert_eq!(read(&lane, 7.0), Some(0.0));
    }
}
