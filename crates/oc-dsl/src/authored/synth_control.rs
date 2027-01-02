//! Resolve a declared OpenSynth key without rewriting the authored document.
//! The physical value contract is independent of playback and DSP mapping.
use super::*;
use crate::controller::BendInterval;
use oc_device_schema::synth::{self, SupportStatus, SynthNumericDomain, SynthUnit, SynthValueKind};

pub(super) enum Advisory {
    NoOp(Option<&'static str>),
    MissingSource(&'static str),
}

impl PresetSource {
    pub(super) fn is_open_synth(&self) -> bool {
        matches!(self, Self::Device { kind: DeviceKind::Builtin, plugin, .. }
            if plugin.as_deref().is_none_or(|id| id == synth::SYNTH_PLUGIN_ID))
    }
}

impl PresetDefinition {
    /// Static validation can verify that the preset declares a source patch.
    /// Loading the patch establishes whether its oscillator contains valid media.
    pub fn declares_synth_patch(&self) -> bool {
        self.state
            .as_deref()
            .is_some_and(|path| !path.trim().is_empty())
            || self
                .create_from
                .as_ref()
                .is_some_and(|origin| match origin {
                    CreateFrom::Native(name) | CreateFrom::File(name) => !name.trim().is_empty(),
                })
            || self.params.iter().any(|(key, value)| {
                matches!(value, Value::Text(path) if !path.trim().is_empty())
                    && matches!(
                        key.canonical_text().as_str(),
                        "open_synth_state_file" | "serum_file"
                    )
            })
    }

    /// True when the preset supplies source data for the oscillator waveform
    /// selected by `key = value` (either via an external patch document or via
    /// the slot's own `osc.<slot>.granular.sample` / `osc.<slot>.spectral.sample`).
    pub(super) fn declares_source_for(&self, key: &str, value: &Value) -> bool {
        if self.declares_synth_patch() {
            return true;
        }
        let slot = match key {
            "osc.a.waveform" | "osc.waveform" | "waveform" => "a",
            "osc.b.waveform" => "b",
            "osc.c.waveform" => "c",
            _ => return false,
        };
        let Some(control) = SynthControl::new(key) else {
            return false;
        };
        let Some(id) = control.native(value).map(|v| v.round() as i32) else {
            return false;
        };
        let asset_key = match id {
            5 => format!("osc.{slot}.granular.sample"),
            6 => format!("osc.{slot}.spectral.sample"),
            _ => return false,
        };
        self.params.iter().any(|(param, val)| {
            param.canonical_text() == asset_key
                && matches!(val, Value::Text(path) if !path.trim().is_empty())
        })
    }
}

/// Normalize only identities confirmed by the catalogue. Multiple concrete
/// IDs can share one description (for example env3 and env4).
pub(super) fn bind(key: &mut String) -> bool {
    if let Some(param) = synth::find_param(key) {
        // Oscillator A uses the original global unison controls. The
        // catalogue lists those spellings as IDs on the same descriptor.
        let shared_unison = matches!(
            param.canonical(),
            "osc.a.unison" | "osc.a.detune" | "osc.a.width"
        );
        if shared_unison || param.aliases.contains(&key.as_str()) {
            *key = param.canonical().to_owned();
        }
        return true;
    }
    let Some(family) = synth::find_family(key) else {
        return false;
    };
    let start = family.prefix.len();
    let digits = key[start..].split('.').next().unwrap_or_default();
    if digits.starts_with('0') && digits.len() > 1 {
        // A zero-based family still needs one digit for its first slot.
        let keep = digits.trim_start_matches('0').len().max(1);
        key.replace_range(start..start + digits.len() - keep, "");
    }
    true
}

/// Resolve any explicit `fx.count` cap declared on an OpenSynth preset.
pub(super) fn resolve_fx_count(params: &[(ParameterIdentity, Value)]) -> Option<usize> {
    params
        .iter()
        .rev()
        .find(|(parameter, _)| parameter.canonical_text() == "fx.count")
        .and_then(|(_, value)| {
            let control = SynthControl::new("fx.count")?;
            control.native(value)
        })
        .map(|n| (n.round().max(0.0) as usize).min(16))
}

/// Resolve the active FX module type declared on each rack slot `fx.1..=16.type`.
pub(super) fn resolve_fx_slot_types(
    params: &[(ParameterIdentity, Value)],
) -> [Option<&'static synth::FxTypeSpec>; 16] {
    let mut slots = [None; 16];
    for (parameter, value) in params {
        let key = parameter.canonical_text();
        if let Some((slot, "type")) = synth::parse_fx_key(&key) {
            let spec = match value {
                Value::Text(label) | Value::Symbol(label) => {
                    synth::find_fx_type(label).or_else(|| {
                        SynthControl::new(&key)
                            .and_then(|c| c.native(value))
                            .and_then(|n| synth::synth_catalog().fx_types.get(n.round() as usize))
                    })
                }
                Value::Number(n) if n.is_finite() && *n >= 0.0 => {
                    synth::synth_catalog().fx_types.get(n.round() as usize)
                }
                _ => SynthControl::new(&key)
                    .and_then(|c| c.native(value))
                    .and_then(|n| synth::synth_catalog().fx_types.get(n.round() as usize)),
            };
            slots[slot - 1] = spec;
        }
    }
    slots
}

pub(super) struct SynthControl {
    pub domain: SynthNumericDomain,
    unit: SynthUnit,
    kind: SynthValueKind,
    status: SupportStatus,
    enum_id: Option<&'static str>,
    options: &'static [synth::SynthEnumOption],
}

impl SynthControl {
    pub fn new(name: &str) -> Option<Self> {
        let (unit, kind, min, max, default, status, enum_id) = synth::find_param(name)
            .map(|p| (p.unit, p.kind, p.min, p.max, p.default, p.status, p.enum_id))
            .or_else(|| {
                synth::find_family_field(name)
                    .map(|(_, f)| (f.unit, f.kind, f.min, f.max, f.default, f.status, f.enum_id))
            })?;
        let domain = match synth::numeric_domain(name) {
            Some(domain) => domain,
            None if kind == SynthValueKind::Array => SynthNumericDomain { min, max, default },
            None => return None,
        };
        Some(Self {
            domain,
            unit,
            kind,
            status,
            enum_id,
            options: enum_id
                .and_then(synth::find_enum)
                .map_or(&[], |enumeration| enumeration.options),
        })
    }

    /// Resolve a preset parameter against static synth controls and, for
    /// concrete rack keys `fx.<slot>.<field>`, the slot's declared FX type.
    pub fn for_preset_param(
        name: &str,
        fx_slots: &[Option<&'static synth::FxTypeSpec>; 16],
    ) -> Option<Self> {
        Self::new(name).or_else(|| {
            let (slot, field) = synth::parse_fx_key(name)?;
            let fx_type = fx_slots.get(slot.checked_sub(1)?).copied().flatten()?;
            Self::for_fx_param(fx_type, field)
        })
    }

    /// Build a control for one numeric, boolean, or enum FX module parameter.
    pub fn for_fx_param(fx_type: &'static synth::FxTypeSpec, field: &str) -> Option<Self> {
        let spec = synth::find_fx_param(fx_type.id, field)?;
        if spec.kind == SynthValueKind::String {
            return None;
        }
        Some(Self {
            domain: SynthNumericDomain {
                min: spec.min,
                max: spec.max,
                default: spec.default,
            },
            unit: spec.unit,
            kind: spec.kind,
            status: fx_type.status,
            enum_id: None,
            options: spec.options,
        })
    }

    /// Validate `fx.<slot>.<field>` assignments that `for_preset_param` does
    /// not cover directly (string fields like `ir_file`, unknown fields on an
    /// inline-typed slot, untyped inline slots, or deferred fields on a
    /// state/file-backed preset). Returns `Some(expected)` when invalid.
    pub fn invalid_fx_assignment(
        key: &str,
        value: &Value,
        fx_slots: &[Option<&'static synth::FxTypeSpec>; 16],
        fx_count: Option<usize>,
        declares_synth_patch: bool,
    ) -> Option<String> {
        let (slot, field) = synth::parse_fx_key(key)?;
        if matches!(field, "type" | "enabled") {
            return None;
        }
        if let Some(fx_type) = fx_slots.get(slot.checked_sub(1)?).copied().flatten() {
            if declares_synth_patch && synth::is_raw_imported_fx_field(field) {
                return None;
            }
            let Some(spec) = synth::find_fx_param(fx_type.id, field) else {
                return Some(format!("a parameter defined on FX type '{}'", fx_type.id));
            };
            if spec.kind == SynthValueKind::String {
                return (!matches!(value, Value::Text(_))).then(|| "a quoted file path".to_owned());
            }
            return None;
        }
        if declares_synth_patch {
            if synth::is_raw_imported_fx_field(field) {
                return None;
            }
            match Self::accepts_deferred_fx_assignment(key, value, fx_slots) {
                Some(true) => return None,
                Some(false) => return Some(Self::deferred_fx_expectation(key)),
                None => return Some("a known OpenSynth FX parameter".to_owned()),
            }
        }
        // On inline-only presets (no external patch state), an override within
        // the active rack must have a matching `fx.<slot>.type` declaration.
        if slot <= fx_count.unwrap_or(16) {
            return Some(format!("an active FX module declared via fx.{slot}.type"));
        }
        None
    }

    /// Check a rack slot parameter `fx.<slot>.<field>` when `fx.<slot>.type`
    /// is inherited from an external patch state rather than declared inline.
    /// Returns `None` if the slot is already typed inline or `field` is not a
    /// schema FX parameter, `Some(true)` if at least one FX schema accepts
    /// `value`, or `Some(false)` if no FX schema accepts it.
    pub fn accepts_deferred_fx_assignment(
        key: &str,
        value: &Value,
        fx_slots: &[Option<&'static synth::FxTypeSpec>; 16],
    ) -> Option<bool> {
        let (slot, field) = synth::parse_fx_key(key)?;
        if fx_slots
            .get(slot.checked_sub(1)?)
            .copied()
            .flatten()
            .is_some()
        {
            return None;
        }
        let mut found = false;
        for (fx_type, spec) in synth::fx_param_specs(field) {
            found = true;
            if spec.kind == SynthValueKind::String {
                if matches!(value, Value::Text(_)) {
                    return Some(true);
                }
                continue;
            }
            if let Some(control) = Self::for_fx_param(fx_type, field)
                && control.accepts_assignment(value)
            {
                return Some(true);
            }
        }
        found.then_some(false)
    }

    /// Human-readable expectation for a deferred rack slot parameter.
    pub fn deferred_fx_expectation(key: &str) -> String {
        if let Some((_, field)) = synth::parse_fx_key(key)
            && let Some((fx_type, _)) = synth::fx_param_specs(field).next()
            && let Some(control) = Self::for_fx_param(fx_type, field)
        {
            return control.expectation();
        }
        "a value matching the slot's FX parameter schema".to_owned()
    }

    pub(super) fn requires_patch_for_some_options(&self) -> bool {
        self.options.iter().any(|option| option.requires_source)
    }

    pub(super) fn advisory(&self, value: &Value, declares_patch: bool) -> Option<Advisory> {
        if matches!(self.status, SupportStatus::NoOp | SupportStatus::Unmapped) {
            return Some(Advisory::NoOp(None));
        }
        if self.options.is_empty() {
            return None;
        }
        let id = self.native(value)?;
        // The synth rounds discrete values before looking up their mode.
        let option = self
            .options
            .iter()
            .find(|option| option.id as f64 == id.round())?;
        if matches!(option.status, SupportStatus::NoOp | SupportStatus::Unmapped) {
            return Some(Advisory::NoOp(Some(option.label)));
        }
        (option.requires_source && !declares_patch).then_some(Advisory::MissingSource(option.label))
    }

    pub fn expectation(&self) -> String {
        let SynthNumericDomain { min, max, .. } = self.domain;
        let suffix = self.unit.definition().write_suffix;
        let range = if suffix.is_empty() {
            format!("a bare number from {min} to {max}")
        } else {
            format!("a value from {min}{suffix} to {max}{suffix}")
        };
        if self.kind == SynthValueKind::Array {
            format!("a list of 1 to 256 numbers, each from {min} to {max}")
        } else if self.unit == SynthUnit::Percent {
            range
        } else {
            format!("{range}, or a percentage from 0% to 100%")
        }
    }

    pub fn discrete(&self) -> bool {
        matches!(self.kind, SynthValueKind::Enum | SynthValueKind::Bool)
    }

    pub fn accepts_assignment(&self, value: &Value) -> bool {
        if self.kind == SynthValueKind::Array {
            return matches!(
                value,
                Value::Array(items)
                    if !items.is_empty()
                        && items.len() <= 256
                        && items.iter().all(|n| n.is_finite()
                            && (self.domain.min..=self.domain.max).contains(n))
            );
        }
        // Rack type names belong to the loader. Enumerated schema options
        // must resolve here so playback cannot silently ignore a symbol.
        (self.kind == SynthValueKind::Enum
            && self.options.is_empty()
            && matches!(value, Value::Text(_) | Value::Symbol(_)))
            || self.native(value).is_some()
    }

    // The general score adapter converts both pitch spellings to cents.
    // Keep the authored dimension until we know the patch's storage unit.
    pub fn native(&self, value: &Value) -> Option<f64> {
        if self.kind == SynthValueKind::Array {
            return None;
        }
        let native = match (self.unit, value) {
            (_, Value::Number(n)) => *n,
            (_, Value::Text(label) | Value::Symbol(label)) if !self.options.is_empty() => {
                let label = label.trim();
                label.parse::<f64>().ok().or_else(|| {
                    if self.enum_id == Some("fxType")
                        && let Some(fx) = synth::find_fx_type(label)
                    {
                        return Some(fx.index as f64);
                    }
                    synth::match_enum_label(self.options, label).map(|id| id as f64)
                })?
            }
            (SynthUnit::Percent, Value::Level(Level::Percent(n))) => *n,
            (_, Value::Level(Level::Percent(n))) if (0.0..=100.0).contains(n) => {
                self.domain.denormalize_linear(*n / 100.)?
            }
            (_, Value::Bool(b)) if self.kind == SynthValueKind::Bool => f64::from(u8::from(*b)),
            (SynthUnit::Hz, Value::Hertz(n))
            | (SynthUnit::Db, Value::Level(Level::Db(n)))
            | (SynthUnit::Semitones, Value::Semitones(n))
            | (SynthUnit::Cents, Value::Cents(n)) => *n,
            (SynthUnit::Hz, Value::Kilohertz(n)) => *n * 1000.,
            (SynthUnit::Seconds, Value::Seconds(t)) => t.to_f64(),
            (SynthUnit::Ms, Value::Seconds(t)) => t.to_f64() * 1000.,
            (SynthUnit::Ratio, Value::Ratio(a, b)) if *b > 0.0 => *a / *b,
            (SynthUnit::Cents, Value::Semitones(n)) => {
                BendInterval::from_semitones(*n).point().as_f64()?
            }
            (SynthUnit::Semitones, Value::Cents(n)) => BendInterval::from_cents(*n).semitones(),
            _ => return None,
        };
        (self.domain.min..=self.domain.max)
            .contains(&native)
            .then_some(native)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_no_op_control_and_option_emit_no_op_advisory() {
        static OPTIONS: [synth::SynthEnumOption; 2] = [
            synth::SynthEnumOption {
                id: 0,
                label: "Active",
                status: SupportStatus::Working,
                uses_pitch_range: false,
                requires_source: false,
                note: None,
            },
            synth::SynthEnumOption {
                id: 1,
                label: "Stub",
                status: SupportStatus::NoOp,
                uses_pitch_range: false,
                requires_source: false,
                note: None,
            },
        ];
        let control = SynthControl {
            domain: SynthNumericDomain {
                min: 0.0,
                max: 1.0,
                default: 0.0,
            },
            unit: SynthUnit::None,
            kind: SynthValueKind::Enum,
            enum_id: None,
            status: SupportStatus::Working,
            options: &OPTIONS,
        };
        assert!(control.advisory(&Value::Number(0.0), false).is_none());
        assert!(matches!(
            control.advisory(&Value::Number(1.0), false),
            Some(Advisory::NoOp(Some("Stub")))
        ));
        let whole_no_op = SynthControl {
            status: SupportStatus::NoOp,
            ..control
        };
        assert!(matches!(
            whole_no_op.advisory(&Value::Number(0.0), false),
            Some(Advisory::NoOp(None))
        ));
    }

    #[test]
    fn per_slot_source_samples_and_fxmod_validation_emit_targeted_warnings() {
        let validate_src = |src: &str| {
            let doc = crate::authored::parse_document(src).unwrap();
            crate::authored::validate(&doc)
        };
        // 1. Slot-aware granular sample satisfies authored.synth_missing_source only for that slot.
        let findings = validate_src(
            "@project \"G\"\n  tempo: 120\n@preset g | source: builtin, plugin: \"builtin.open_synth\"\n  params: {osc.a.waveform: 5, osc.a.granular.sample: \"pad.wav\"}\n",
        );
        assert!(
            !findings
                .iter()
                .any(|f| f.code() == "authored.synth_missing_source"),
            "matching slot sample must clear missing-source warning: {findings:?}"
        );

        let findings = validate_src(
            "@project \"G\"\n  tempo: 120\n@preset g | source: builtin, plugin: \"builtin.open_synth\"\n  params: {osc.a.waveform: 5, osc.b.granular.sample: \"pad.wav\"}\n",
        );
        assert!(
            findings
                .iter()
                .any(|f| f.code() == "authored.synth_missing_source"),
            "other slot's sample must not clear osc.a missing-source warning"
        );

        // 2. Out-of-range fxmod.1.fx_index warns with 0-based hint.
        let findings = validate_src(
            "@project \"F\"\n  tempo: 120\n@preset f | source: builtin, plugin: \"builtin.open_synth\"\n  params: {fx.1.type: reverb, fxmod.1.fx_index: 1, fxmod.1.parameter: 0, fxmod.1.amount: 0.4}\n",
        );
        assert!(
            findings
                .iter()
                .any(|f| f.code() == "authored.synth_fxmod_target"
                    && f.to_string().contains("0-based")),
            "out-of-range fx_index must warn: {findings:?}"
        );

        // 3. Incompatible fxmod parameter (Gain1=3 on Reverb) warns; ReverbLow=44 passes.
        let findings = validate_src(
            "@project \"F\"\n  tempo: 120\n@preset f | source: builtin, plugin: \"builtin.open_synth\"\n  params: {fx.1.type: reverb, fxmod.1.fx_index: 0, fxmod.1.parameter: 3, fxmod.1.amount: 0.4}\n",
        );
        assert!(
            findings
                .iter()
                .any(|f| f.code() == "authored.synth_fxmod_target"),
            "incompatible fxmod parameter must warn: {findings:?}"
        );

        let findings = validate_src(
            "@project \"F\"\n  tempo: 120\n@preset f | source: builtin, plugin: \"builtin.open_synth\"\n  params: {fx.1.type: reverb, fxmod.1.fx_index: 0, fxmod.1.parameter: 44, fxmod.1.amount: 0.4}\n",
        );
        assert!(
            !findings
                .iter()
                .any(|f| f.code() == "authored.synth_fxmod_target"),
            "compatible fxmod parameter must not warn: {findings:?}"
        );
    }
}
