use oc_device_schema::midi::{
    BEND_RANGE_MAX_SEMITONES, BEND_RANGE_MIN_SEMITONES, CHANNEL_MAX, CHANNEL_MIN,
    MPE_BEND_RANGE_DEFAULT_SEMITONES,
};
use oc_dsl::ast::ParamValue;
use serde::{Deserialize, Serialize};

use super::param_as_f64;

/// Inclusive MPE member-channel range, in 1-based MIDI channel numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MpeMemberRange {
    pub first: u8,
    pub last: u8,
}

impl MpeMemberRange {
    pub const fn new(first: u8, last: u8) -> Self {
        Self { first, last }
    }

    /// Ordered 0-based channel bounds used by the voice layer.
    pub(super) fn bounds(self) -> (u8, u8) {
        let first = self.first.clamp(CHANNEL_MIN, CHANNEL_MAX) - CHANNEL_MIN;
        let last = self.last.clamp(CHANNEL_MIN, CHANNEL_MAX) - CHANNEL_MIN;
        (first.min(last), first.max(last))
    }

    fn fits(self, minimum: u8, maximum: u8) -> bool {
        [self.first, self.last]
            .into_iter()
            .all(|channel| (minimum..=maximum).contains(&channel))
    }
}

/// MPE zone configuration. A missing zone is disabled.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct MpeConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lower: Option<MpeMemberRange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upper: Option<MpeMemberRange>,
    /// Pitch-bend range in semitones; MPE defaults to +/-48.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bend_range: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MpeConfigError {
    LowerMembers,
    UpperMembers,
    OverlappingZones,
    BendRange,
    ActiveVoices,
}

impl std::fmt::Display for MpeConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::LowerMembers => "MPE lower member channels must be in 2..=16",
            Self::UpperMembers => "MPE upper member channels must be in 1..=15",
            Self::OverlappingZones => "MPE lower and upper zones overlap or share a master channel",
            Self::BendRange => "MPE bend range is outside the supported semitone range",
            Self::ActiveVoices => "MPE zone changes require an idle instrument",
        };
        f.write_str(message)
    }
}

impl std::error::Error for MpeConfigError {}

impl MpeConfig {
    const LOWER_MEMBERS: MpeMemberRange = MpeMemberRange::new(CHANNEL_MIN + 1, CHANNEL_MAX);
    const UPPER_MEMBERS: MpeMemberRange = MpeMemberRange::new(CHANNEL_MIN, CHANNEL_MAX - 1);

    pub fn enabled(&self) -> bool {
        self.lower.is_some() || self.upper.is_some()
    }

    pub fn bend_range_semitones(&self) -> f64 {
        self.bend_range
            .unwrap_or(MPE_BEND_RANGE_DEFAULT_SEMITONES)
            .clamp(BEND_RANGE_MIN_SEMITONES, BEND_RANGE_MAX_SEMITONES)
    }

    pub fn lower_or_default() -> Self {
        Self {
            lower: Some(Self::LOWER_MEMBERS),
            ..Self::default()
        }
    }

    /// Check the effective layout after all overrides have been applied.
    pub fn validate(&self) -> Result<(), MpeConfigError> {
        if self
            .lower
            .is_some_and(|range| !range.fits(Self::LOWER_MEMBERS.first, Self::LOWER_MEMBERS.last))
        {
            return Err(MpeConfigError::LowerMembers);
        }
        if self
            .upper
            .is_some_and(|range| !range.fits(Self::UPPER_MEMBERS.first, Self::UPPER_MEMBERS.last))
        {
            return Err(MpeConfigError::UpperMembers);
        }
        if let (Some(lower), Some(upper)) = (self.lower, self.upper)
            && lower.bounds().1 >= upper.bounds().0
        {
            return Err(MpeConfigError::OverlappingZones);
        }
        if self.bend_range.is_some_and(|range| {
            !(BEND_RANGE_MIN_SEMITONES..=BEND_RANGE_MAX_SEMITONES).contains(&range)
        }) {
            return Err(MpeConfigError::BendRange);
        }
        Ok(())
    }

    pub fn is_parameter(name: &str) -> bool {
        MpeParameter::from_name(name).is_some()
    }

    pub fn with_params(
        mut config: Option<Self>,
        params: &[(String, ParamValue)],
    ) -> Result<Option<Self>, MpeConfigError> {
        for (parameter, value) in MpeParameter::numeric_params(params) {
            parameter.apply(&mut config, value);
        }
        if let Some(config) = config {
            config.validate()?;
        }
        Ok(config)
    }

    /// Reject conflicts proved by explicit overrides when the base state is
    /// unknown. An inherited endpoint takes part only once the file is loaded.
    pub fn validate_params_over_external_state(
        params: &[(String, ParamValue)],
    ) -> Result<(), MpeConfigError> {
        let mut config = None;
        let mut lower_written = [false; 2];
        let mut upper_written = [false; 2];
        for (parameter, value) in MpeParameter::numeric_params(params) {
            match parameter {
                MpeParameter::Enabled if value < 0.5 => {
                    // Disabling drops the entire external configuration.
                    return Self::with_params(None, params).map(|_| ());
                }
                MpeParameter::LowerFirst => lower_written[0] = true,
                MpeParameter::LowerLast => lower_written[1] = true,
                MpeParameter::UpperFirst => upper_written[0] = true,
                MpeParameter::UpperLast => upper_written[1] = true,
                _ => {}
            }
            parameter.apply(&mut config, value);
        }
        let Some(config) = config else { return Ok(()) };
        let explicit = |range: MpeMemberRange, written: [bool; 2]| {
            [range.first, range.last]
                .into_iter()
                .zip(written)
                .filter_map(|(channel, written)| written.then_some(channel))
        };
        Self {
            lower: config
                .lower
                .and_then(|range| explicit(range, lower_written).max())
                .map(|channel| MpeMemberRange::new(channel, channel)),
            upper: config
                .upper
                .and_then(|range| explicit(range, upper_written).min())
                .map(|channel| MpeMemberRange::new(channel, channel)),
            bend_range: config.bend_range,
        }
        .validate()
    }

    pub(super) fn layout(config: Option<Self>) -> [Option<(u8, u8)>; 2] {
        let config = config.unwrap_or_default();
        [
            config.lower.map(MpeMemberRange::bounds),
            config.upper.map(MpeMemberRange::bounds),
        ]
    }
}

#[derive(Clone, Copy)]
pub(super) enum MpeParameter {
    Enabled,
    BendRange,
    LowerFirst,
    LowerLast,
    UpperFirst,
    UpperLast,
}

impl MpeParameter {
    fn numeric_params(params: &[(String, ParamValue)]) -> impl Iterator<Item = (Self, f64)> {
        params.iter().filter_map(|(name, value)| {
            let parameter = Self::from_name(name)?;
            let value = param_as_f64(value).filter(|value| value.is_finite())?;
            Some((parameter, value))
        })
    }

    pub(super) fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "mpe.enabled" => Self::Enabled,
            "mpe.bend_range" => Self::BendRange,
            "mpe_first_channel" | "mpe.lower_first" => Self::LowerFirst,
            "mpe_last_channel" | "mpe.lower_last" => Self::LowerLast,
            "mpe.upper_first" => Self::UpperFirst,
            "mpe.upper_last" => Self::UpperLast,
            _ => return None,
        })
    }

    pub(super) fn apply(self, config: &mut Option<MpeConfig>, value: f64) {
        if !value.is_finite() {
            return;
        }
        if matches!(self, Self::Enabled) && value < 0.5 {
            *config = None;
            return;
        }
        let config = config.get_or_insert_with(MpeConfig::default);
        let lower_default = MpeConfig::LOWER_MEMBERS;
        let upper_default = MpeMemberRange::new(CHANNEL_MIN + 1, CHANNEL_MAX - 1);
        let channel = |limits: MpeMemberRange| {
            value
                .round()
                .clamp(f64::from(limits.first), f64::from(limits.last)) as u8
        };
        match self {
            Self::Enabled => {
                if !config.enabled() {
                    config.lower = Some(lower_default);
                }
            }
            Self::BendRange => {
                config.bend_range =
                    Some(value.clamp(BEND_RANGE_MIN_SEMITONES, BEND_RANGE_MAX_SEMITONES));
            }
            Self::LowerFirst => {
                config.lower.get_or_insert(lower_default).first = channel(lower_default)
            }
            Self::LowerLast => {
                config.lower.get_or_insert(lower_default).last = channel(lower_default)
            }
            Self::UpperFirst => {
                config.upper.get_or_insert(upper_default).first = channel(MpeConfig::UPPER_MEMBERS);
            }
            Self::UpperLast => {
                config.upper.get_or_insert(upper_default).last = channel(MpeConfig::UPPER_MEMBERS);
            }
        }
    }
}
