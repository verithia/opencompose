//! Shared sampler preset keys and sample-region controls.

pub const SAMPLER_PLUGIN_ID: &str = "builtin.sampler";

/// Source keys in the precedence order used by the sampler.
pub const SOURCE_KEYS: [&str; 3] = [SFZ_TEXT, SFZ_FILE, SAMPLE_FILE];
pub const SFZ_TEXT: &str = "sampler.sfz_text";
pub const SFZ_FILE: &str = "sampler.sfz_file";
pub const SAMPLE_FILE: &str = "sampler.sample_file";

use crate::{ParamCurve, ParamKind, ParamSchema, ParamUnit};

/// Zero preserves a linear release; negative shapes fade faster at the start.
pub const RELEASE_SHAPE: ParamSchema = ParamSchema {
    id: "ampeg_release_shape",
    name: "Release shape",
    unit: ParamUnit::None,
    min: -20.0,
    max: 20.0,
    default: 0.0,
    curve: ParamCurve::Linear,
    steps: None,
    kind: ParamKind::Continuous,
    options: &[],
    description: "Zero is linear; negative fades faster, positive fades slower.",
    aliases: &[],
    binding: crate::DspBinding::Direct,
    static_only: false,
};

/// Bound the exponent used by the region's prepared release recurrence.
pub fn valid_release_shape(value: f64) -> bool {
    value.is_finite() && (RELEASE_SHAPE.min..=RELEASE_SHAPE.max).contains(&value)
}
