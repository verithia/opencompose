//! Compact authored clock evidence. Resolve it through the project clock that
//! owns the bar, meter, and tempo semantics.

use oc_dsl::{
    ast::{ProjectProperties, TempoPoint, TimeSigPoint, TimeSignature},
    timecode::PictureClock,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAX_CLOCK_CHANGES: usize = 2048;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct MusicalGrid {
    tempo: f64,
    tempos: Vec<TempoPoint>,
    meter: TimeSignature,
    meters: Vec<TimeSigPoint>,
    picture: Option<PictureClock>,
}

impl MusicalGrid {
    pub(crate) fn from_properties(properties: &ProjectProperties) -> Option<Self> {
        (properties.tempo_map.len() + properties.time_sig_map.len() <= MAX_CLOCK_CHANGES).then(
            || Self {
                tempo: properties.tempo,
                tempos: properties.tempo_map.clone(),
                meter: properties.time_signature,
                meters: properties.time_sig_map.clone(),
                picture: properties.picture_clock.clone(),
            },
        )
    }

    pub(crate) fn properties(&self) -> ProjectProperties {
        ProjectProperties {
            tempo: self.tempo,
            tempo_map: self.tempos.clone(),
            time_signature: self.meter,
            time_sig_map: self.meters.clone(),
            picture_clock: self.picture.clone(),
            ..ProjectProperties::default()
        }
    }

    pub(super) fn agrees_with(&self, digest: Option<&str>) -> bool {
        self.tempos.len() + self.meters.len() <= MAX_CLOCK_CHANGES
            && digest.is_some_and(|digest| {
                musical_clock_id(&self.properties()).is_ok_and(|id| id == digest)
            })
    }
}

pub(crate) fn musical_clock_id(properties: &ProjectProperties) -> Result<String, String> {
    let mut digest = Sha256::new();
    serde_json::to_writer(
        &mut digest,
        &(
            properties.tempo,
            &properties.tempo_map,
            &properties.time_signature,
            &properties.time_sig_map,
            &properties.picture_clock,
        ),
    )
    .map_err(|error| error.to_string())?;
    Ok(format!("{:x}", digest.finalize()))
}
