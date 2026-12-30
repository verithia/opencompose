//! The live solo overlay uses authored row identities and the same route
//! closure as clip audition, including detector-only sources.
use oc_dsl::{
    ast,
    authored::{Project, TrackId, lowering::ResolvedPreview, validation::Capabilities},
    units::Rational,
};
use std::collections::HashSet;
use std::sync::Arc;

#[derive(Clone)]
pub(crate) struct ClipTrackSolo {
    pub(crate) tracks: Vec<TrackId>,
    // A tentative history move can retain the original graph for recovery.
    pub(crate) score: Arc<ast::Project>,
    capabilities: Capabilities,
}

impl ClipTrackSolo {
    pub(crate) fn prepare(
        project: &Project,
        full: &ast::Project,
        mut tracks: Vec<TrackId>,
        capabilities: Capabilities,
    ) -> Result<Option<Self>, String> {
        let current: HashSet<_> = project.tracks.iter().map(|track| track.id).collect();
        tracks.retain(|id| current.contains(id));
        if tracks.is_empty() {
            return Ok(None);
        }
        let mut score = match ResolvedPreview::resolve_with(project, &tracks, &[], &capabilities)
            .map_err(|error| error.to_string())?
        {
            Some(preview) => preview.lower().map_err(|error| error.to_string())?.1,
            None => None,
        }
        .unwrap_or_else(|| ast::Project {
            name: full.name.clone(),
            ocp_version: full.ocp_version.clone(),
            properties: full.properties.clone(),
            presets: Vec::new(),
            tracks: Vec::new(),
            patterns: Vec::new(),
            buses: Vec::new(),
            master: None,
            sections: full.sections.clone(),
            markers: Vec::new(),
            groups: Vec::new(),
        });
        // The transport can still seek and play through an unselected tail.
        if full.sections.is_empty() {
            let end = oc_dsl::arrangement::content_end_quarter(full)?;
            if end > oc_dsl::arrangement::content_end_quarter(&score)? {
                let end = Rational::new((end * 1_000_000_000.0).round() as i128, 1_000_000_000)
                    .map_err(|error| error.to_string())?;
                score.sections.push(ast::Section {
                    name: "Arrangement".into(),
                    time_range: ast::TimeRange {
                        start: ast::BarBeat::new(1, 1, 0),
                        end: ast::BarBeat::from_quarters(end),
                    },
                    repeat: None,
                    label: None,
                    flags: None,
                });
            }
        }
        Ok(Some(Self {
            tracks,
            score: Arc::new(score),
            capabilities,
        }))
    }

    pub(crate) fn refresh(self, project: &Project, full: &ast::Project) -> Option<Self> {
        match Self::prepare(project, full, self.tracks, self.capabilities) {
            Ok(solo) => solo,
            Err(error) => {
                log::warn!("Clip track solo lost its route: {error}");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::clip_document::Candidate;

    #[test]
    fn solo_preserves_detector_routes_without_their_direct_output_and_keeps_transport_extent() {
        let candidate = Candidate::parse(
            r#"@bus glue
  effects:
    - duck | compression: ratio=4:1
@clip lead | sample: "Lead.wav", routes: [glue]

@clip key | sample: "Key.wav", routes: [glue.fx(duck).sidechain1, master]

@clip tail | sample: "Tail.wav"

@track lead
  clip: lead [0 - 1]
@track key
  clip: key [0 - 1]
@track tail
  clip: tail [3 - 5]
"#
            .to_owned(),
        )
        .unwrap();
        let project = &candidate.document.project;
        let full = candidate.prepared_score();
        let solo = ClipTrackSolo::prepare(
            project,
            full,
            vec![project.tracks[0].id],
            Capabilities::default(),
        )
        .unwrap()
        .unwrap();
        let samples = |score: &ast::Project| score.audio_clips().len();
        assert_eq!(samples(full), 3);
        assert_eq!(samples(&solo.score), 2);
        let key = solo
            .score
            .tracks
            .iter()
            .find(|track| {
                solo.score
                    .audio_clips()
                    .iter()
                    .any(|clip| clip.track == track.name && clip.file.ends_with("Key.wav"))
            })
            .unwrap();
        let detector = solo
            .score
            .buses
            .iter()
            .flat_map(|bus| &bus.effects)
            .find_map(|effect| effect.sidechain_source.as_deref())
            .unwrap();
        assert_eq!(key.mix.sends.len(), 1);
        assert_eq!(key.mix.sends[0].target, detector);
        assert_eq!(
            crate::project_extent::arrangement_seconds(full).unwrap(),
            crate::project_extent::arrangement_seconds(&solo.score).unwrap()
        );
        let all = ClipTrackSolo::prepare(
            project,
            full,
            vec![project.tracks[0].id, project.tracks[2].id],
            Capabilities::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(samples(&all.score), 3);
        let mut edited = project.clone();
        edited.tracks.remove(0);
        let full_after = edited.lower().unwrap();
        let retained = all.refresh(&edited, &full_after).unwrap();
        assert_eq!(retained.tracks, [edited.tracks[1].id]);
        assert_eq!(samples(&retained.score), 1);
    }
}
