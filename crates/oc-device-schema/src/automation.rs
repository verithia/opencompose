//! Mixer controls which can change the length of a signal path.
//!
//! For an automated tap or bypass the processor reserves a line before
//! compensation is computed. Ordinary static bypasses keep zero latency.

/// These controls can change between a direct path and a delayed path.
/// Keep the history running for the lifetime of an automated graph.
pub fn reserves_latency(device: &str, parameter: &str) -> bool {
    matches!(
        (device, parameter),
        (
            "compression" | "de-esser" | "limiter" | "multiband",
            "lookahead"
        ) | ("compression", "max_lookahead")
            | ("breath-split", "breath_level" | "voice_level" | "monitor")
            | ("resonance", "mix" | "depth" | "enabled")
            | ("tuner", "amount" | "enabled")
    )
}

/// These settings select a different delay line or processing topology.
/// Unlike a movable tap they need graph preparation and a new compensation plan.
pub fn requires_rebuild(device: &str, parameter: &str) -> bool {
    matches!(
        (device, parameter),
        ("dynamic-eq", "oversample_fir")
            | ("de-esser", "band_processing")
            | ("limiter", "true_peak")
            | ("multiband", "phase_mode")
            | ("tuner", "mode")
    )
}

/// DSP threshold below which Tuner's static amount bypasses resynthesis.
pub const TUNER_BYPASS_AMOUNT: f64 = 1e-6;

/// A live *static* edit normally ramps the existing instance. Rebuild if that
/// ramp could change an unreserved path's length, even for a single frame.
/// Values here have already crossed the DSP unit boundary.
pub fn changes_static_delay(device: &str, parameter: &str, from: Option<f64>, to: f64) -> bool {
    if !reserves_latency(device, parameter) {
        return false;
    }
    let Some(from) = from else { return true };
    match (device, parameter) {
        ("limiter" | "multiband", "lookahead") | ("compression", "max_lookahead") => true,
        ("tuner", "amount") => (from > TUNER_BYPASS_AMOUNT) != (to > TUNER_BYPASS_AMOUNT),
        (_, "enabled" | "monitor") => (from >= 0.5) != (to >= 0.5),
        // Static zero is a bypass. Breath Split gains can cross zero in either direction.
        _ => from.min(to) <= 0.0 && from.max(to) >= 0.0,
    }
}
