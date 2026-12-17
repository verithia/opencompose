//! Bind original-file vocal decisions only when the score analysis window
//! preserves the authored anchor clock.
use super::*;

impl SampleClip {
    /// Whether playback samples the original, unprocessed source clock.
    /// A caller must also establish that the placement is untrimmed.
    pub fn supports_vocal_window(&self) -> bool {
        self.stretch.unwrap_or(1.0) == 1.0
            && self.pitch.is_none()
            && self.formant.is_none()
            && self.invert != Some(true)
            && self.bypass_processing != Some(true)
            && self.source_range.is_none()
            && self.speed.is_none()
            && self.reverse != Some(true)
            && self.tempo_follow != Some(true)
            && self.warp.is_empty()
    }
}

impl Tune {
    /// Convert original-file tuning decisions for a score clip with a matching clock.
    pub fn to_score_clip(&self, name: &str) -> score::VocalTune {
        let defaults = score::VocalTune::default();
        score::VocalTune {
            name: format!("{name}_tune"),
            clip: Some(name.to_owned()),
            track: None,
            scale: match self.scale {
                Some(Scale::Key(key)) => Some(key),
                _ => None,
            },
            snap: self.snap.unwrap_or(defaults.snap),
            reference: self.reference.clone(),
            snap_cap_cents: self.cap.unwrap_or(defaults.snap_cap_cents),
            snap_window_cents: self.window.unwrap_or(defaults.snap_window_cents),
            max_move_seconds: self
                .max_move
                .map_or(defaults.max_move_seconds, ExactDecimal::to_f64),
            amount: self.settings.amount.unwrap_or(defaults.amount),
            retune_seconds: self
                .settings
                .retune
                .map_or(defaults.retune_seconds, ExactDecimal::to_f64),
            formant_cents: self.settings.formant.unwrap_or(defaults.formant_cents),
            vibrato: self.settings.vibrato.unwrap_or(defaults.vibrato),
            notes: self
                .notes
                .iter()
                .map(|n| score::VocalTuneNote {
                    at: n.at.to_f64(),
                    authored_position: Some(Box::new(Position::from_seconds(n.at))),
                    target: n.target,
                    amount: n.settings.amount,
                    retune_seconds: n.settings.retune.map(ExactDecimal::to_f64),
                    formant_cents: n.settings.formant,
                    start_seconds: n.start.map(ExactDecimal::to_f64),
                    length: n.length,
                    vibrato: n.settings.vibrato,
                    bypass: n.bypass.unwrap_or_default(),
                })
                .collect(),
        }
    }
}

struct VocalWindow<'a> {
    sample: &'a SampleClip,
    score_clip: String,
    untrimmed: bool,
    repeated: bool,
}

pub(super) struct Windows<'a> {
    enabled: bool,
    by_name: BTreeMap<&'a str, VocalWindow<'a>>,
}

fn has_vocals(sample: &SampleClip) -> bool {
    sample.bypass_processing != Some(true)
        && (sample.tune.is_some() || !sample.harmonies.is_empty())
}

fn unsupported(name: &str) -> LowerError {
    gap(name, PlaybackGap::VocalSourceWindow)
}

impl<'a> Windows<'a> {
    pub(super) fn new(plan: &Schedule<'a>) -> Self {
        Self {
            enabled: plan.occurrences.iter().any(|occurrence| {
                matches!(&occurrence.clip.content, ClipContent::Sample(sample) if has_vocals(sample))
            }),
            by_name: BTreeMap::new(),
        }
    }

    pub(super) fn record(
        &mut self,
        occurrence: &Occurrence<'a>,
        sample: &'a SampleClip,
        score_clip: &str,
        budget: &mut Budget,
    ) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        let p = occurrence.placement;
        match self.by_name.entry(&occurrence.clip.name) {
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                entry.get_mut().repeated = true
            }
            std::collections::btree_map::Entry::Vacant(entry) => {
                budget.charge(1)?;
                budget.payload(score_clip.len())?;
                let w = occurrence.window;
                entry.insert(VocalWindow {
                    sample,
                    score_clip: score_clip.to_owned(),
                    untrimmed: p.offset.is_none()
                        && p.stereo_offset.is_none()
                        && p.loop_length.is_none()
                        && w.start == w.origin
                        && sample.supports_vocal_window(),
                    repeated: false,
                });
            }
        }
        Ok(())
    }

    pub(super) fn project(self, budget: &mut Budget, output: &mut score::Project) -> Result<()> {
        for (&name, window) in &self.by_name {
            let s = window.sample;
            if !has_vocals(s) {
                continue;
            }
            if !window.untrimmed || window.repeated || s.harmonies.len() > 1 {
                return Err(unsupported(name));
            }
            let clip = &window.score_clip;
            if let Some(t) = &s.tune {
                let reference = t
                    .reference
                    .as_deref()
                    .map(|reference| {
                        self.by_name
                            .get(reference)
                            .filter(|target| {
                                reference != name && target.untrimmed && !target.repeated
                            })
                            .map(|target| &target.score_clip)
                            .ok_or_else(|| unsupported(reference))
                    })
                    .transpose()?;
                budget.charge(t.notes.len() + 1)?;
                budget.payload(2 * clip.len() + reference.map_or(0, String::len))?;
                let mut tune = t.to_score_clip(clip);
                tune.reference = reference.cloned();
                output.properties.vocal_tunes.push(tune);
            }
            if let Some(h) = s.harmonies.first() {
                budget.charge(1)?;
                budget.payload(2 * clip.len())?;
                let defaults = score::VocalHarmony::default();
                output.properties.vocal_harmonies.push(score::VocalHarmony {
                    name: format!("{clip}_harmony"),
                    clip: Some(clip.clone()),
                    track: None,
                    interval: h.interval,
                    level_db: h
                        .vol
                        .map_or(Ok(defaults.level_db), |level| mixer::db(Some(level)))?,
                    pan: h.pan.unwrap_or(defaults.pan),
                });
            }
        }
        Ok(())
    }
}
