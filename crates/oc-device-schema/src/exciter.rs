//! Air Exciter controls in project units.
use crate::{
    AUDIO_IN, DeviceCategory, DeviceSchema, DspBinding,
    ParamCurve::{Linear, Log},
    ParamSchema,
    ParamUnit::{Db, Hz, Percent},
    param, with_description,
};

pub const AMOUNT: ParamSchema = with_description(
    param("amount", "Amount", Percent, 0.0, 100.0, 50.0, Linear)
        .bind(DspBinding::PercentToFraction),
    "Level of the wet-only air band. Use a parallel return to keep the dry signal. Zero gives silence.",
);
pub const DRIVE: ParamSchema = with_description(
    param("drive", "Drive", Db, 0.0, 24.0, 6.0, Linear),
    "Drive into the harmonic law; zero is exact silence.",
);
pub const CHARACTER: ParamSchema = with_description(
    param("character", "Character", Percent, 0.0, 100.0, 0.0, Linear)
        .bind(DspBinding::PercentToFraction),
    "Even-to-odd blend: 0 is the alias-safe square law, 100 the oversampled cubic law.",
);
pub const LOW_FREQ: ParamSchema = with_description(
    param("low_freq", "Low Band", Hz, 9_000.0, 12_000.0, 9_500.0, Log),
    "Fourth-order high-pass on the synthesised band.",
);
pub const HIGH_FREQ: ParamSchema = with_description(
    param(
        "high_freq",
        "High Band",
        Hz,
        14_000.0,
        20_000.0,
        16_000.0,
        Log,
    ),
    "Fourth-order low-pass on the synthesised band.",
);
pub const OUTPUT: ParamSchema = param("output", "Output", Db, -12.0, 12.0, 0.0, Linear);

const PARAMS: &[ParamSchema] = &[AMOUNT, DRIVE, CHARACTER, LOW_FREQ, HIGH_FREQ, OUTPUT];

pub const DEVICE: DeviceSchema = DeviceSchema {
    id: "exciter",
    name: "Air Exciter",
    category: DeviceCategory::Color,
    params: PARAMS,
    ports: AUDIO_IN,
};
