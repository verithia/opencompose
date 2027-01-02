//! Task vocabulary and parameter prerequisites used by control discovery.
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    Attack,
    Brightness,
    Decay,
    Ducking,
    Glide,
    Macro,
    Sibilance,
    Time,
    Width,
}

impl Intent {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "attack" => Self::Attack,
            "brightness" => Self::Brightness,
            "decay" => Self::Decay,
            "ducking" => Self::Ducking,
            "glide" | "portamento" => Self::Glide,
            "macro" => Self::Macro,
            "sibilance" => Self::Sibilance,
            "time" => Self::Time,
            "width" => Self::Width,
            _ => return None,
        })
    }

    /// Relative relevance based on named controls. An adapter supplies the
    /// descriptor's canonical key or the external plugin's reported label.
    pub fn relevance(self, key: &str) -> usize {
        let terms: &[&str] = match self {
            Self::Attack => &[
                "amp.attack",
                "attack",
                "filter.env.amount",
                "env_amount",
                "decay",
                "sustain",
                "release",
            ],
            Self::Brightness => &[
                "cutoff",
                "waveform",
                "warp_mode",
                "warp_amount",
                "drive",
                "mode",
                "tone",
                "resonance",
                "mix",
            ],
            Self::Decay => &[
                "amp.decay",
                "amp.release",
                "amp.sustain",
                "filter.env.amount",
                "env_amount",
                "decay",
                "release",
                "sustain",
                "predelay",
            ],
            Self::Ducking => &[
                "sidechain",
                "detector",
                "threshold",
                "ratio",
                "attack",
                "release",
                "mix",
                "blend",
            ],
            Self::Glide => &[
                "voice.glide",
                "voice.mono",
                "voice.legato",
                "glide",
                "portamento",
            ],
            Self::Macro => &["macro", "amount", "source", "destination"],
            Self::Sibilance => &[
                "frequency",
                "freq",
                "band",
                "detector",
                "listen",
                "threshold",
                "range",
                "ratio",
                "attack",
                "release",
            ],
            Self::Time => &[
                "tempo_sync",
                "sync",
                "time",
                "quarters",
                "predelay",
                "delay",
                "routing",
                "feedback",
                "cutoff",
                "mix",
            ],
            Self::Width => &["width", "pan", "stereo", "detune", "routing", "mix"],
        };
        terms
            .iter()
            .copied()
            .position(|term| {
                key == term
                    || key
                        .split(|c: char| !c.is_ascii_alphanumeric())
                        .any(|word| word.eq_ignore_ascii_case(term))
                    || key.rsplit('.').next() == Some(term)
                    || key
                        .strip_prefix(term)
                        .is_some_and(|suffix| suffix.starts_with('_'))
            })
            .map_or(0, |index| terms.len() - index)
    }

    /// Prefer the controls that set the detector and gain law before their
    /// optional filters, compatibility controls, or display settings.
    pub fn mixer_relevance(self, device: &str, key: &str) -> usize {
        let primary: &[&str] = match (self, device) {
            (Self::Ducking, "compression") => &[
                "detector",
                "threshold",
                "ratio",
                "attack",
                "release",
                "range",
                "mix",
                "hold",
            ],
            (Self::Sibilance, "de-esser") => &[
                "sibilance_band",
                "detector",
                "threshold_mode",
                "threshold",
                "relative_threshold",
                "range",
                "attack",
                "release",
                "band_processing",
            ],
            _ => return self.relevance(key),
        };
        primary
            .iter()
            .position(|&control| control == key)
            .map_or(0, |index| primary.len() - index)
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Comparison {
    Equals,
    GreaterThan,
    AtLeast,
    LessThan,
    NonZero,
}

#[derive(Clone, Debug, Serialize)]
pub struct Requirement {
    pub key: String,
    pub comparison: Comparison,
    pub value: f64,
}

impl Requirement {
    pub fn matches(&self, value: f64) -> bool {
        match self.comparison {
            Comparison::Equals => value == self.value,
            Comparison::GreaterThan => value > self.value,
            Comparison::AtLeast => value >= self.value,
            Comparison::LessThan => value < self.value,
            Comparison::NonZero => value != 0.0,
        }
    }
}

/// Controls which describe the mixer delay's active timing and filter path.
pub fn mixer_requirements(device: &str, key: &str) -> Option<Requirement> {
    if device == "compression" {
        let (band, field) = key.strip_prefix("sidechain_eq")?.split_once('_')?;
        if field != "on" {
            return Some(Requirement {
                key: format!("sidechain_eq{band}_on"),
                comparison: Comparison::AtLeast,
                value: 0.5,
            });
        }
        return None;
    }
    if device == "de-esser" {
        let value = match key {
            "threshold" => 0.0,
            "relative_threshold" => 1.0,
            _ => return None,
        };
        return Some(Requirement {
            key: "threshold_mode".into(),
            comparison: Comparison::Equals,
            value,
        });
    }
    if device != "delay" {
        return None;
    }
    let (dependency, comparison, value) = match key {
        "time_l" | "time_r" => (
            "tempo_sync",
            Comparison::LessThan,
            crate::delay::TEMPO_SYNC_THRESHOLD,
        ),
        "quarters_l" | "quarters_r" => (
            "tempo_sync",
            Comparison::AtLeast,
            crate::delay::TEMPO_SYNC_THRESHOLD,
        ),
        "feedback_cutoff" => ("feedback_filter", Comparison::GreaterThan, 0.0),
        _ => return None,
    };
    Some(Requirement {
        key: dependency.into(),
        comparison,
        value,
    })
}

/// Keep state-dependent relevance conservative. A modulated zero-level
/// oscillator can still sound, so callers can mark that condition unknown.
pub fn synth_requirement(key: &str) -> Option<Requirement> {
    let (dependency, comparison, value) = if let Some((oscillator, field)) = key
        .strip_prefix("osc.")
        .and_then(|rest| rest.split_once('.'))
        .filter(|(oscillator, _)| matches!(*oscillator, "a" | "b" | "c"))
    {
        if field == "level" {
            return None;
        }
        (
            format!("osc.{oscillator}.level"),
            Comparison::GreaterThan,
            0.0,
        )
    } else if let Some((slot, field)) = key
        .strip_prefix("mod.")
        .or_else(|| key.strip_prefix("fxmod."))
        .and_then(|rest| rest.split_once('.'))
    {
        if field == "amount" {
            return None;
        }
        let family = if key.starts_with("fxmod.") {
            "fxmod"
        } else {
            "mod"
        };
        (format!("{family}.{slot}.amount"), Comparison::NonZero, 0.0)
    } else if let Some((slot, field)) = key
        .strip_prefix("fx.")
        .and_then(|rest| rest.split_once('.'))
    {
        if matches!(field, "type" | "enabled") {
            return None;
        }
        (format!("fx.{slot}.enabled"), Comparison::Equals, 1.0)
    } else if key.starts_with("filter2.") && key != "filter2.enabled" {
        ("filter2.enabled".into(), Comparison::Equals, 1.0)
    } else if matches!(key, "voice.glide" | "voice.legato") {
        ("voice.mono".into(), Comparison::Equals, 1.0)
    } else if key == "lfo.rate" {
        ("lfo.sync".into(), Comparison::LessThan, 0.5)
    } else if matches!(key, "lfo.division" | "lfo.sync_div") {
        ("lfo.sync".into(), Comparison::AtLeast, 0.5)
    } else if let Some((prefix, field)) = key
        .split_once('.')
        .filter(|(prefix, _)| prefix.starts_with("lfo") && prefix.len() > 3)
        && prefix[3..]
            .parse::<u8>()
            .is_ok_and(|n| (2..=10).contains(&n))
    {
        match field {
            "rate" => (format!("{prefix}.sync"), Comparison::LessThan, 0.5),
            "division" | "sync_div" => (format!("{prefix}.sync"), Comparison::AtLeast, 0.5),
            _ => return None,
        }
    } else if key == "step.rate" {
        ("step.sync".into(), Comparison::LessThan, 0.5)
    } else if key == "step.division" {
        ("step.sync".into(), Comparison::AtLeast, 0.5)
    } else {
        return None;
    };
    Some(Requirement {
        key: dependency,
        comparison,
        value,
    })
}
