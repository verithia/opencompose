//! Level conversion and the soft knee shared by the dynamics processors.

pub(crate) const MIN_LEVEL: f64 = 1e-30;

pub(crate) fn db_to_linear(db: f64) -> f64 {
    10.0_f64.powf(db / 20.0)
}

pub(crate) fn linear_to_db(linear: f64) -> f64 {
    20.0 * linear.max(MIN_LEVEL).log10()
}

/// Distance past the threshold, with a quadratic knee tangent to both
/// straight sections. Reversing the sign of the input gives an upward knee.
#[inline]
pub(crate) fn knee_excess(over_db: f64, width_db: f64) -> f64 {
    let half = width_db * 0.5;
    if width_db <= 1.0e-7 {
        over_db.max(0.0)
    } else if over_db <= -half {
        0.0
    } else if over_db >= half {
        over_db
    } else {
        half * ((over_db + half) / width_db).powi(2)
    }
}
