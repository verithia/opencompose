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
        Self::between_with_preset_changes(old, new, |_, _| {})
    }

    /// Compare lowerings and visit each added or changed instrument preset.
    /// Lowering gives an instrument's score track and preset the same name.
    pub fn between_with_preset_changes(
        old: &score::Project,
        new: &score::Project,
        mut visit: impl FnMut(&score::Track, &score::PresetDef),
    ) -> Self {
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
                || !crate::version::same_rules(ocp_version.as_deref(), new.ocp_version.as_deref())
                || *properties != new.properties
                || *patterns != new.patterns
                || *sections != new.sections
                || *markers != new.markers
                || *groups != new.groups,
            ..Self::default()
        };
        if fixed_layout(old, new) {
            for (i, (prior, track)) in tracks.iter().zip(&new.tracks).enumerate() {
                let preset = new.presets.get(i);
                let same_preset = presets.get(i) == preset;
                if !same_preset && let Some(preset) = preset {
                    visit(track, preset);
                }
                delta.classify(prior, track, same_preset);
            }
        } else {
            delta.compare_by_name(old, new, visit);
        }
        delta
    }

    fn compare_by_name(
        &mut self,
        old: &score::Project,
        new: &score::Project,
        mut visit: impl FnMut(&score::Track, &score::PresetDef),
    ) {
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
            let prior = before.get(name);
            let preset = new_presets.get(name).copied();
            let same_preset = old_presets.get(name).copied() == preset;
            if (prior.is_none() || !same_preset)
                && let Some(preset) = preset
            {
                visit(track, preset);
            }
            if let Some(prior) = prior {
                self.classify(prior, track, same_preset);
            } else {
                self.added.push(track.name.clone());
            }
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
    fn preset_changes_skip_notes_and_mix_and_include_new_tracks() {
        let source = "@project\n\
            @preset lead | source: builtin, plugin: \"builtin.open_synth\"\n\
            @preset pad | source: builtin, plugin: \"builtin.open_synth\"\n\
            @track lead | instrument: synth/lead, preset: lead\n  \
            @phrase a [1:1 - 2:1]\n    C4 q\n\
            @track pad | instrument: synth/pad, preset: pad\n";
        let old = crate::parse(source).unwrap();
        let mut edited = crate::parse(&source.replace("C4 q", "D4 q")).unwrap();
        edited.tracks[1].mix.pan = 0.5;

        let changes = |new: &score::Project| {
            let mut visited = Vec::new();
            let delta = ScoreDelta::between_with_preset_changes(&old, new, |track, preset| {
                assert_eq!(track.preset.as_deref(), Some(preset.name.as_str()));
                visited.push(preset.name.clone());
            });
            assert_eq!(delta, ScoreDelta::between(&old, new));
            visited
        };
        assert!(changes(&edited).is_empty());

        edited.presets[1]
            .params
            .push(("osc.a.level".into(), score::ParamValue::Number(0.75)));
        assert_eq!(changes(&edited), ["pad"]);

        let mut bass_preset = old.presets[0].clone();
        bass_preset.name = "bass".into();
        let mut bass_track = old.tracks[0].clone();
        bass_track.name = "bass".into();
        bass_track.preset = Some("bass".into());
        edited.tracks.push(bass_track);
        edited.presets.push(bass_preset);
        assert_eq!(changes(&edited), ["pad", "bass"]);
    }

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
        named.compare_by_name(&old, &edited, |_, _| {});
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
