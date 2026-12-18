//! What changed between two lowerings of one document lineage, so playback
//! can prepare only the affected tracks and nodes.
use crate::ast as score;
use std::collections::{BTreeMap, HashSet};

/// Score-level changes, by score track name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScoreDelta {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    /// Tracks whose notes, clips, preset or output changed.
    pub changed: Vec<String>,
    /// A track's level, pan, mute or sends changed, and nothing else in it.
    pub mix: Vec<String>,
    /// A track's insert chain changed, possibly with its mix, and nothing else.
    pub chains: Vec<String>,
    pub buses: bool,
    pub master: bool,
    /// Properties, track order, patterns, sections, markers or groups.
    pub global: bool,
}

impl ScoreDelta {
    pub fn between(old: &score::Project, new: &score::Project) -> Self {
        let score::Project {
            name,
            ocp_version,
            properties,
            presets,
            tracks,
            patterns,
            buses,
            master,
            sections,
            markers,
            groups,
        } = old;
        let mut delta = Self {
            buses: *buses != new.buses,
            master: *master != new.master,
            global: *name != new.name
                || *ocp_version != new.ocp_version
                || *properties != new.properties
                || *patterns != new.patterns
                || *sections != new.sections
                || *markers != new.markers
                || *groups != new.groups,
            ..Self::default()
        };
        if fixed_layout(old, new) {
            for (i, (prior, track)) in tracks.iter().zip(&new.tracks).enumerate() {
                delta.classify(prior, track, presets.get(i) == new.presets.get(i));
            }
        } else {
            delta.compare_by_name(old, new);
        }
        delta
    }

    fn compare_by_name(&mut self, old: &score::Project, new: &score::Project) {
        fn preset_index(list: &[score::PresetDef]) -> BTreeMap<&str, &score::PresetDef> {
            list.iter().map(|p| (p.name.as_str(), p)).collect()
        }

        fn track_index(list: &[score::Track]) -> BTreeMap<&str, &score::Track> {
            list.iter().map(|t| (t.name.as_str(), t)).collect()
        }

        let (old_presets, new_presets) = (preset_index(&old.presets), preset_index(&new.presets));
        let (before, after) = (track_index(&old.tracks), track_index(&new.tracks));
        self.global = self.global
            || !old
                .tracks
                .iter()
                .filter(|t| after.contains_key(t.name.as_str()))
                .map(|t| &t.name)
                .eq(new
                    .tracks
                    .iter()
                    .filter(|t| before.contains_key(t.name.as_str()))
                    .map(|t| &t.name));
        for track in &old.tracks {
            if !after.contains_key(track.name.as_str()) {
                self.removed.push(track.name.clone());
            }
        }
        for track in &new.tracks {
            let name = track.name.as_str();
            let Some(prior) = before.get(name) else {
                self.added.push(track.name.clone());
                continue;
            };
            self.classify(prior, track, old_presets.get(name) == new_presets.get(name));
        }
        // A preset without a same-named track belongs to no performance here.
        let orphan = |presets: &BTreeMap<&str, &score::PresetDef>,
                      other: &BTreeMap<&str, &score::PresetDef>| {
            presets.iter().any(|(name, preset)| {
                !before.contains_key(name)
                    && !after.contains_key(name)
                    && other.get(name) != Some(preset)
            })
        };
        self.global =
            self.global || orphan(&old_presets, &new_presets) || orphan(&new_presets, &old_presets);
    }

    fn classify(&mut self, prior: &score::Track, track: &score::Track, same_preset: bool) {
        if !same_preset || !same_content(prior, track) {
            self.changed.push(track.name.clone());
        } else if prior.effects != track.effects {
            self.chains.push(track.name.clone());
        } else if prior.mix != track.mix {
            self.mix.push(track.name.clone());
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

// Lowering emits each instrument's preset alongside its track, followed
// by sample tracks alone. Duplicate names require the name index's last match.
fn fixed_layout(old: &score::Project, new: &score::Project) -> bool {
    if old.tracks.len() != new.tracks.len()
        || old.presets.len() != new.presets.len()
        || old.presets.len() > old.tracks.len()
    {
        return false;
    }

    let mut names = HashSet::with_capacity(old.tracks.len());
    old.tracks
        .iter()
        .zip(&new.tracks)
        .enumerate()
        .all(|(i, (prior, track))| {
            let name = track.name.as_str();
            prior.name == name
                && names.insert(name)
                && old.presets.get(i).is_none_or(|preset| preset.name == name)
                && new.presets.get(i).is_none_or(|preset| preset.name == name)
        })
}

/// Every field except the mix and the insert chain.
fn same_content(a: &score::Track, b: &score::Track) -> bool {
    let score::Track {
        name,
        instrument,
        preset,
        engine,
        mix: _,
        effects: _,
        phrases,
        patterns,
        inline_patterns,
        clips,
        gain_automation,
        engine_params,
        performance,
        channel,
        output_port,
        output_pair,
        input_routes,
    } = a;
    *name == b.name
        && *instrument == b.instrument
        && *preset == b.preset
        && *engine == b.engine
        && *phrases == b.phrases
        && *patterns == b.patterns
        && *inline_patterns == b.inline_patterns
        && *clips == b.clips
        && *gain_automation == b.gain_automation
        && *engine_params == b.engine_params
        && *performance == b.performance
        && *channel == b.channel
        && *output_port == b.output_port
        && *output_pair == b.output_pair
        && *input_routes == b.input_routes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positional_delta_matches_named_delta_and_preserves_structural_fallbacks() {
        let old = crate::parse(
            "@project\n@preset lead | source: builtin\n@preset pad | source: builtin\n\
             @track lead | instrument: synth/lead\n@track pad | instrument: synth/pad\n\
             @track sample | instrument: audio/clip\n@track chain | instrument: audio/clip\n",
        )
        .unwrap();
        let mut edited = old.clone();
        edited.tracks[0].mix.pan = 0.5;
        edited.presets[1].patch = Some("changed".into());
        edited.tracks[2].output_port = Some(1);
        edited.tracks[3].effects.push(score::Effect {
            label: None,
            effect_type: score::EffectType::Gain,
            params: Vec::new(),
            bypass: false,
            sidechain_source: None,
        });
        edited.tracks[3].mix.pan = -0.5;
        assert!(fixed_layout(&old, &edited));

        let mut named = ScoreDelta::default();
        named.compare_by_name(&old, &edited);
        assert_eq!(
            ScoreDelta::between(&old, &edited),
            ScoreDelta {
                mix: vec!["lead".into()],
                changed: vec!["pad".into(), "sample".into()],
                chains: vec!["chain".into()],
                ..ScoreDelta::default()
            }
        );
        assert_eq!(ScoreDelta::between(&old, &edited), named);

        let mut reordered_presets = edited.clone();
        reordered_presets.presets.swap(0, 1);
        assert!(!fixed_layout(&old, &reordered_presets));
        assert_eq!(ScoreDelta::between(&old, &reordered_presets), named);

        let mut orphan = old.clone();
        let mut preset = old.presets[0].clone();
        preset.name = "orphan".into();
        orphan.presets.push(preset);
        for (before, after) in [(&old, &orphan), (&orphan, &old)] {
            assert_eq!(
                ScoreDelta::between(before, after),
                ScoreDelta {
                    global: true,
                    ..ScoreDelta::default()
                }
            );
        }

        let mut newly_named = old.clone();
        newly_named.tracks[0].name = "replacement".into();
        assert_eq!(
            ScoreDelta::between(&old, &newly_named),
            ScoreDelta {
                added: vec!["replacement".into()],
                removed: vec!["lead".into()],
                ..ScoreDelta::default()
            }
        );

        let mut reordered = old.clone();
        reordered.tracks.swap(0, 1);
        assert_eq!(
            ScoreDelta::between(&old, &reordered),
            ScoreDelta {
                global: true,
                ..ScoreDelta::default()
            }
        );

        let mut duplicate = old.clone();
        duplicate.tracks[1].name = "lead".into();
        duplicate.presets[1].name = "lead".into();
        assert!(!fixed_layout(&duplicate, &duplicate));
        assert_eq!(
            ScoreDelta::between(&duplicate, &duplicate).changed,
            ["lead"]
        );
    }
}
