//! Append a freshly imported performance to the current clip document. Only
//! imported declarations get new names. Existing uses keep their identities.
use super::*;
use crate::state::clip_document::{
    Candidate,
    splice::{append_canonical_block, newline},
};
use oc_dsl::authored::{self, ClipContent, PlacedContent, Shared};
use std::collections::HashSet;

pub(super) enum Destination {
    Score(Project),
    Clips(Base),
}

pub(super) struct Base {
    project: authored::Project,
    source: Shared<String>,
}

impl Destination {
    pub(super) fn capture(inner: &AppStateInner) -> Self {
        match &inner.authored {
            Some(doc) => Self::Clips(Base {
                project: doc.project.clone(),
                source: inner.dsl_source.clone(),
            }),
            None => Self::Score(inner.project.clone()),
        }
    }
}

impl Base {
    pub(super) fn plan(
        &self,
        bytes: &[u8],
        name: Option<String>,
        options: Option<ImportOptions>,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(ImportStage, f64),
    ) -> Result<(authored::Project, ImportSummary, bool), String> {
        let empty = self.project.tracks.is_empty() && self.project.sections.is_empty();
        let (split, import_clock, mappings) = match options {
            Some(options) => {
                if options.expand_sustain || options.drop_empty || !options.split_channels {
                    return Err("Import clip rows with separate channels, physical releases and controller lanes.".into());
                }
                if options.import_clock && !empty {
                    return Err("Importing the MIDI clock requires an empty arrangement.".into());
                }
                (true, options.import_clock, options.mappings)
            }
            None => (false, empty, vec![]),
        };
        let (mut incoming, mut summary) =
            midi_bridge::import_clips(bytes, name, mappings, split, cancel, progress)?;
        if incoming.tracks.is_empty() {
            return Err("The MIDI file contains no importable performance.".into());
        }
        self.project_names(&mut incoming, &mut summary)?;
        Ok((incoming, summary, import_clock))
    }

    // A preview stops after naming the incoming rows. Only an apply needs
    // the destination source and structural validation.
    pub(super) fn apply(
        self,
        incoming: authored::Project,
        import_clock: bool,
    ) -> Result<Candidate, String> {
        let mut source = if import_clock {
            let mut clock = incoming.clock.clone();
            clock.swing = self.project.clock.swing;
            clock.swing_subdivision = self.project.clock.swing_subdivision;
            authored::splice_project_clock(&self.source, clock).map_err(|e| e.to_string())?
        } else {
            self.source.into_inner()
        };

        let nl = newline(&source);
        let text = authored::serialize_checked(&incoming).map_err(|e| e.to_string())?;
        let tree = authored::scan_source(&text).map_err(|e| e.to_string())?;
        let first = tree
            .blocks
            .iter()
            .find(|b| b.text.split_whitespace().next() == Some("@preset"))
            .ok_or("A MIDI import must declare an instrument preset.")?;
        append_canonical_block(&mut source, &text[first.span.start()..], nl)
            .map_err(|e| e.message)?;
        Candidate::parse_edit(source, &self.project).map_err(|e| e.message)
    }
    fn project_names(
        &self,
        incoming: &mut authored::Project,
        summary: &mut ImportSummary,
    ) -> Result<(), String> {
        let mut used: HashSet<_> = self
            .project
            .presets
            .iter()
            .map(|p| p.name.clone())
            .collect();
        let mut names = HashMap::new();
        for preset in &mut incoming.presets {
            let new = commands::unique_name(&preset.name, |n| used.contains(n));
            used.insert(new.clone());
            names.insert(preset.name.clone(), new.clone());
            preset.make_mut().name = new;
        }
        let mut rows: HashSet<_> = self
            .project
            .tracks
            .iter()
            .map(|r| r.name.clone())
            .chain(self.project.clips.iter().map(|c| c.name.clone()))
            .collect();
        if incoming.tracks.len() != incoming.clips.len() {
            return Err("Expected one MIDI clip per imported row.".into());
        }
        for (clip, track) in incoming.clips.iter_mut().zip(&mut incoming.tracks) {
            let new = commands::unique_name(&track.name, |n| rows.contains(n));
            rows.insert(new.clone());
            let clip = clip.make_mut();
            let ClipContent::Instrument(part) = &mut clip.content else {
                return Err("Expected an instrument clip.".into());
            };
            for instrument in &mut part.instruments {
                instrument.preset = names
                    .get(&instrument.preset)
                    .ok_or("Missing MIDI preset.")?
                    .clone();
            }
            let track = track.make_mut();
            let [placement] = track.placements.as_mut_slice() else {
                return Err("Expected one MIDI placement.".into());
            };
            let PlacedContent::Shared(link) = &mut placement.content else {
                return Err("Expected a shared MIDI clip.".into());
            };
            if link.name != clip.name {
                return Err("MIDI placement and definition do not match.".into());
            }
            link.name = new.clone();
            clip.name = new.clone();
            track.name = new;
        }
        for entry in &mut summary.tracks {
            if let Some(index) = entry.target_track {
                let row = incoming.tracks.get(index).ok_or("Missing MIDI row.")?;
                entry.target_track = Some(self.project.tracks.len() + index);
                entry.name = row.name.clone();
                if let Some(preset) = &mut entry.preset {
                    *preset = names.get(preset).ok_or("Missing MIDI preset.")?.clone();
                }
            }
        }
        Ok(())
    }
}
