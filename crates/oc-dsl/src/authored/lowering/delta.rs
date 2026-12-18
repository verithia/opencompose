//! What changed between two lowerings of one document lineage, so playback
//! can prepare only the affected tracks and nodes.
use crate::ast as score;
use std::collections::BTreeMap;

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
        let preset = |list: &[score::PresetDef]| -> BTreeMap<String, usize> {
            list.iter()
                .enumerate()
                .map(|(i, p)| (p.name.clone(), i))
                .collect()
        };
        let (old_presets, new_presets) = (preset(presets), preset(&new.presets));
        let index = |list: &[score::Track]| -> BTreeMap<String, usize> {
            list.iter()
                .enumerate()
                .map(|(i, t)| (t.name.clone(), i))
                .collect()
        };
        let (before, after) = (index(tracks), index(&new.tracks));
        let shared: Vec<_> = tracks
            .iter()
            .filter(|t| after.contains_key(&t.name))
            .map(|t| &t.name)
            .collect();
        let kept: Vec<_> = new
            .tracks
            .iter()
            .filter(|t| before.contains_key(&t.name))
            .map(|t| &t.name)
            .collect();
        delta.global |= shared != kept;
        for track in tracks {
            if !after.contains_key(&track.name) {
                delta.removed.push(track.name.clone());
            }
        }
        for track in &new.tracks {
            let Some(&i) = before.get(&track.name) else {
                delta.added.push(track.name.clone());
                continue;
            };
            let prior = &tracks[i];
            let same_preset = old_presets.get(&track.name).map(|&i| &presets[i])
                == new_presets.get(&track.name).map(|&i| &new.presets[i]);
            if prior == track && same_preset {
                continue;
            }
            match (
                same_preset && same_content(prior, track),
                prior.effects == track.effects,
            ) {
                (true, true) => delta.mix.push(track.name.clone()),
                (true, false) => delta.chains.push(track.name.clone()),
                (false, _) => delta.changed.push(track.name.clone()),
            }
        }
        // A preset without a same-named track belongs to no performance here.
        let orphan = |names: &BTreeMap<String, usize>,
                      list: &[score::PresetDef],
                      other: &BTreeMap<String, usize>,
                      other_list: &[score::PresetDef]| {
            names.iter().any(|(name, &i)| {
                !before.contains_key(name)
                    && !after.contains_key(name)
                    && other.get(name).map(|&j| &other_list[j]) != Some(&list[i])
            })
        };
        delta.global |= orphan(&old_presets, presets, &new_presets, &new.presets)
            || orphan(&new_presets, &new.presets, &old_presets, presets);
        delta
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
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
