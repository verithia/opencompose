//! Ranges of the clip mixer and sample playback controls.
//!
//! A dial spans `min..=max`. Writes follow [`Accepts`], which can be wider
//! than the dial where the document format holds more: an authored stretch of
//! 8 stays 8 even though the dial ends at 4. The GUI reads the generated
//! module; command adapters validate writes with [`ControlRange::accepts`].

use crate::{AUDIO_CLIP_STRETCH_RATIO, PROJECT_TEMPO_BPM};

/// Largest sample transposition either way, in semitones.
pub const MAX_PITCH_SEMITONES: f64 = 24.0;
/// Largest formant displacement either way, in semitones, including the
/// compensation a clip asks for when it preserves formants while its pitch moves.
pub const MAX_FORMANT_SEMITONES: f64 = 12.0;
/// Lowest level an exact mixer entry writes, in dB.
pub const LEVEL_ENTRY_MIN_DB: f64 = -120.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialCurve {
    Linear,
    Log,
}

impl DialCurve {
    fn key(self) -> &'static str {
        match self {
            Self::Linear => "linear",
            Self::Log => "log",
        }
    }
}

/// The values a write may carry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Accepts {
    /// Any finite value within the inclusive bounds.
    Within { min: f64, max: f64 },
    /// Any finite value above zero.
    Positive,
    /// Any finite value.
    Finite,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ControlRange {
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub default: f64,
    pub curve: DialCurve,
    pub accepts: Accepts,
}

impl ControlRange {
    pub fn accepts(&self, value: f64) -> bool {
        value.is_finite()
            && match self.accepts {
                Accepts::Within { min, max } => (min..=max).contains(&value),
                Accepts::Positive => value > 0.0,
                Accepts::Finite => true,
            }
    }
}

/// Level of one authored send.
pub const SEND_LEVEL_DB: ControlRange = ControlRange {
    min: -60.0,
    max: 12.0,
    step: 0.5,
    default: 0.0,
    curve: DialCurve::Linear,
    accepts: Accepts::Within {
        min: LEVEL_ENTRY_MIN_DB,
        max: 12.0,
    },
};

/// Output gain of an instrument output, sample, bus or the master.
pub const OUTPUT_GAIN_DB: ControlRange = ControlRange {
    min: -60.0,
    max: 24.0,
    step: 0.5,
    default: 0.0,
    curve: DialCurve::Linear,
    accepts: Accepts::Within {
        min: LEVEL_ENTRY_MIN_DB,
        max: 24.0,
    },
};

/// Pan of a mixer output or send.
pub const PAN: ControlRange = ControlRange {
    min: -1.0,
    max: 1.0,
    step: 0.01,
    default: 0.0,
    curve: DialCurve::Linear,
    accepts: Accepts::Within {
        min: -1.0,
        max: 1.0,
    },
};

/// Static gain of a sample clip.
pub const SAMPLE_GAIN_DB: ControlRange = ControlRange {
    min: -60.0,
    max: 24.0,
    step: 0.5,
    default: 0.0,
    curve: DialCurve::Linear,
    accepts: Accepts::Finite,
};

/// The dial covers the effective playback ratio; the format holds any
/// positive factor because speed and stretch compose.
pub const SAMPLE_SPEED: ControlRange = ControlRange {
    min: *AUDIO_CLIP_STRETCH_RATIO.start(),
    max: *AUDIO_CLIP_STRETCH_RATIO.end(),
    step: 0.01,
    default: 1.0,
    curve: DialCurve::Log,
    accepts: Accepts::Positive,
};

pub const SAMPLE_STRETCH: ControlRange = SAMPLE_SPEED;

pub const SAMPLE_PITCH_ST: ControlRange = ControlRange {
    min: -MAX_PITCH_SEMITONES,
    max: MAX_PITCH_SEMITONES,
    step: 0.1,
    default: 0.0,
    curve: DialCurve::Linear,
    accepts: Accepts::Within {
        min: -MAX_PITCH_SEMITONES,
        max: MAX_PITCH_SEMITONES,
    },
};

pub const SAMPLE_FORMANT_ST: ControlRange = ControlRange {
    min: -MAX_FORMANT_SEMITONES,
    max: MAX_FORMANT_SEMITONES,
    step: 0.1,
    default: 0.0,
    curve: DialCurve::Linear,
    accepts: Accepts::Within {
        min: -MAX_FORMANT_SEMITONES,
        max: MAX_FORMANT_SEMITONES,
    },
};

pub const SAMPLE_SOURCE_TEMPO_BPM: ControlRange = ControlRange {
    min: *PROJECT_TEMPO_BPM.start(),
    max: *PROJECT_TEMPO_BPM.end(),
    step: 1.0,
    default: 120.0,
    curve: DialCurve::Log,
    accepts: Accepts::Positive,
};

/// Every range in generation order, with its frontend key.
pub const CONTROLS: [(&str, ControlRange); 9] = [
    ("sendLevelDb", SEND_LEVEL_DB),
    ("outputGainDb", OUTPUT_GAIN_DB),
    ("pan", PAN),
    ("sampleGainDb", SAMPLE_GAIN_DB),
    ("sampleSpeed", SAMPLE_SPEED),
    ("sampleStretch", SAMPLE_STRETCH),
    ("samplePitchSt", SAMPLE_PITCH_ST),
    ("sampleFormantSt", SAMPLE_FORMANT_ST),
    ("sampleSourceTempoBpm", SAMPLE_SOURCE_TEMPO_BPM),
];

fn number(value: f64) -> String {
    let text = format!("{value:?}");
    text.strip_suffix(".0").unwrap_or(&text).to_owned()
}

fn accepts(accepts: Accepts) -> String {
    match accepts {
        Accepts::Within { min, max } => format!(
            "{{ kind: \"within\", min: {}, max: {} }}",
            number(min),
            number(max)
        ),
        Accepts::Positive => "{ kind: \"positive\" }".into(),
        Accepts::Finite => "{ kind: \"finite\" }".into(),
    }
}

pub fn render_typescript() -> String {
    let mut out = String::from(
        "// @generated from oc-device-schema::clip_controls. Do not edit by hand.\n\
         export type ClipControlAccepts =\n  \
         | { kind: \"within\"; min: number; max: number }\n  \
         | { kind: \"positive\" }\n  \
         | { kind: \"finite\" };\n\
         export interface ClipControlRange {\n  \
         min: number;\n  max: number;\n  step: number;\n  default: number;\n  \
         curve: \"linear\" | \"log\";\n  accepts: ClipControlAccepts;\n}\n\
         export const CLIP_CONTROLS = {\n",
    );
    for (key, range) in CONTROLS {
        out.push_str(&format!(
            "  {key}: {{ min: {}, max: {}, step: {}, default: {}, curve: \"{}\", accepts: {} }},\n",
            number(range.min),
            number(range.max),
            number(range.step),
            number(range.default),
            range.curve.key(),
            accepts(range.accepts),
        ));
    }
    out.push_str("} as const satisfies Record<string, ClipControlRange>;\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_clip_controls_are_current() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../oc-gui/frontend/src/data/clipControls.gen.ts");
        assert_eq!(
            std::fs::read_to_string(path).unwrap_or_default(),
            render_typescript(),
            "run cargo run -p oc-device-schema --bin gen-device-catalog"
        );
    }

    #[test]
    fn every_dial_default_is_inside_its_dial_and_accepted() {
        for (key, range) in CONTROLS {
            assert!(range.min < range.max, "{key}");
            assert!((range.min..=range.max).contains(&range.default), "{key}");
            assert!(range.accepts(range.default), "{key}");
            assert!(range.step > 0.0, "{key}");
        }
    }

    #[test]
    fn writes_follow_the_accepted_domain_not_the_dial() {
        assert!(SAMPLE_STRETCH.accepts(8.0));
        assert!(!SAMPLE_STRETCH.accepts(0.0));
        assert!(!SAMPLE_STRETCH.accepts(f64::NAN));
        assert!(SEND_LEVEL_DB.accepts(-120.0));
        assert!(!SEND_LEVEL_DB.accepts(12.5));
        assert!(OUTPUT_GAIN_DB.accepts(24.0));
        assert!(!OUTPUT_GAIN_DB.accepts(f64::INFINITY));
        assert!(!SAMPLE_PITCH_ST.accepts(24.1));
        assert!(SAMPLE_GAIN_DB.accepts(40.0));
    }
}
