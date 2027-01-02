//! Filter-class mapping for imported filter IDs.

use super::{FilterMode, FilterModel};

/// Map an imported filter ID to the engine's response mode.
///
/// Dedicated morph, dual-band, vocal-tract formant, DJ crossover and
/// band-reject responses map directly; simple prefixed IDs (`L*`, `H*`, `B*`,
/// `N*`, `P*`) select the corresponding standard SVF response.
pub fn mode(id: &str) -> FilterMode {
    let upper = id.to_ascii_uppercase();
    if upper == "BYPASS"
        || upper.contains("COMB")
        || upper.contains("PHASE")
        || upper.contains("FLANGE")
    {
        FilterMode::LowPass
    } else if upper.starts_with("FORMANT") {
        FilterMode::Formant
    } else if upper == "DJMIXER" {
        FilterMode::DjMixer
    } else if upper == "BANDREJECT" {
        FilterMode::BandReject
    } else if matches!(upper.as_str(), "LH6" | "LH12") {
        FilterMode::MorphLpHp
    } else if matches!(upper.as_str(), "LBH12" | "LBH24" | "LB12" | "HB12") {
        FilterMode::MorphLpBpHp
    } else if matches!(upper.as_str(), "LNH12" | "LNH24" | "LN12" | "HN12") {
        FilterMode::MorphLpNotchHp
    } else if matches!(upper.as_str(), "LPH12" | "LPH24" | "LP12") {
        FilterMode::MorphLpPeakHp
    } else if matches!(upper.as_str(), "BPN12" | "BPN24" | "BP12" | "BN12" | "PN12") {
        FilterMode::MorphBpPeakNotch
    } else if upper == "HP12" {
        FilterMode::HighPassPeak
    } else if upper == "SCREAM3BP" {
        FilterMode::BandPass
    } else if upper.starts_with("SCREAM") || upper == "WSP" {
        FilterMode::LowPass
    } else if upper.contains("NOTCH") {
        FilterMode::Notch
    } else if upper.starts_with("LEQ") {
        // `LEQ6`/`LEQ12` are low-shelf cuts: measured as a ~6 dB/oct rise
        // towards the highs, so a high-pass is the closest response.
        FilterMode::HighPass
    } else if upper.contains("EQ") {
        // `HEQ12`/`HEQ6`/`BEQ12` are EQ bands, not highpass/bandpass. Keep
        // the low-pass fallback rather than removing the entire low end.
        FilterMode::LowPass
    } else if matches!(upper.as_str(), "P12" | "P24" | "PP12") {
        FilterMode::Peak
    } else if upper.starts_with('B') {
        FilterMode::BandPass
    } else if upper.starts_with('H') {
        FilterMode::HighPass
    } else if upper.starts_with('N') {
        FilterMode::Notch
    } else {
        FilterMode::LowPass
    }
}

/// Every id in the state-variable family: the plain slopes, the 13 two-way
/// morphs and the 8 three-way morphs. The suffix picks the slope, not a class.
const SVF_FILTER_IDS: [&str; 35] = [
    "L6", "L12", "L18", "L24", "H6", "H12", "H18", "H24", "B12", "B24", "P12", "P24", "N12", "N24",
    "LH6", "LH12", "LB12", "LP12", "LN12", "HB12", "HP12", "HN12", "BP12", "BN12", "PP12", "PN12",
    "NN12", "LBH12", "LBH24", "LPH12", "LPH24", "LNH12", "LNH24", "BPN12", "BPN24",
];

/// The Moog class: four taps of one four-pole model, in slope order.
const MOOG_FILTER_IDS: [(&str, FilterModel); 4] = [
    ("MGL6", FilterModel::Moog6),
    ("MGL12", FilterModel::Moog12),
    ("MGL18", FilterModel::Moog18),
    ("MGL24", FilterModel::Moog24),
];

/// The phaser family has three stage counts and two polarities.
const PHASE_FILTER_IDS: [(&str, FilterModel); 6] = [
    ("PHASE24P", FilterModel::Phase24P),
    ("PHASE24N", FilterModel::Phase24N),
    ("PHASE36P", FilterModel::Phase36P),
    ("PHASE36N", FilterModel::Phase36N),
    ("PHASE48P", FilterModel::Phase48P),
    ("PHASE48N", FilterModel::Phase48N),
];

/// The three one-off ladder ids; `DirtyMg` is the same loop with saturating
/// stages. No other filter id uses a ladder topology.
const LADDER_FILTER_IDS: [&str; 3] = ["LADDERMG", "LADDERACID", "LADDEREMS"];

/// Map a filter id to its engine class and slope, by explicit class table.
pub fn model(id: &str) -> FilterModel {
    let upper = id.to_ascii_uppercase();
    if let Some((_, model)) = MOOG_FILTER_IDS
        .iter()
        .chain(&PHASE_FILTER_IDS)
        .find(|(name, _)| *name == upper)
    {
        return *model;
    }
    match upper.as_str() {
        "ALLPASSES" | "REVERB1" | "DIFFUSER" => return FilterModel::AllPass,
        "COMBP" | "FLANGEP" => return FilterModel::CombPositive,
        "COMBN" | "FLANGEN" => return FilterModel::CombNegative,
        "COMBHL6P" | "FLANGEHL6P" | "COMB2" | "COMBS" => return FilterModel::DampedCombPositive,
        "COMBHL6N" | "FLANGEHL6N" => return FilterModel::DampedCombNegative,
        "COMBH6P" | "FLANGEH6P" => return FilterModel::HighpassCombPositive,
        "COMBH6N" | "FLANGEH6N" => return FilterModel::HighpassCombNegative,
        "COMBL6P" | "FLANGEL6P" => return FilterModel::LowpassCombPositive,
        "COMBL6N" | "FLANGEL6N" => return FilterModel::LowpassCombNegative,
        "BANDREJECT" => return FilterModel::Svf4,
        "SCREAM" | "SCREAM3LP" | "SCREAM3BP" => return FilterModel::Scream,
        "WSP" => return FilterModel::Wasp,
        _ => {}
    }
    if upper.starts_with("DISTCOMB") || upper.starts_with("FLANGE") {
        return if upper.ends_with('N') {
            FilterModel::DampedCombNegative
        } else {
            FilterModel::DampedCombPositive
        };
    }
    if LADDER_FILTER_IDS.contains(&upper.as_str()) {
        return FilterModel::Ladder;
    }
    if upper == "DIRTYMG" {
        return FilterModel::DirtyLadder;
    }
    if SVF_FILTER_IDS.contains(&upper.as_str()) {
        return svf_slope_model(&upper);
    }
    // Classes without a dedicated topology use the state-variable response.
    svf_slope_model(&upper)
}

/// Slope variant of the state-variable response; also the fallback for the
/// classes the engine approximates with an SVF (such as EQ shelves).
fn svf_slope_model(id: &str) -> FilterModel {
    if id.ends_with('6')
        && matches!(
            mode(id),
            FilterMode::LowPass | FilterMode::HighPass | FilterMode::MorphLpHp
        )
    {
        FilterModel::Svf1
    } else if id.ends_with("18") {
        FilterModel::Svf3
    } else if id.ends_with("24") {
        FilterModel::Svf4
    } else {
        FilterModel::Svf
    }
}
