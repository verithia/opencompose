use super::*;
use crate::source_map::ByteSpan;
use contributions::PlacementKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacementProcessingField {
    FadeIn,
    FadeOut,
    Crossfade,
    StereoOffset,
    Trim,
}

impl PlacementProcessingField {
    pub fn key(self) -> &'static str {
        match self {
            Self::FadeIn => "fade_in",
            Self::FadeOut => "fade_out",
            Self::Crossfade => "crossfade",
            Self::StereoOffset => "stereo_offset",
            Self::Trim => "trim",
        }
    }

    /// Resolve against the current placement line, outside the schedule cache.
    pub fn span(self, text: &str, line: ByteSpan) -> Option<ByteSpan> {
        let line = Line {
            text: line.text(text)?,
            span: line,
            children: Vec::new(),
        };
        let range = line.placement_option_range(self.key())?;
        ByteSpan::checked(text, range.start, range.end).ok()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PlacementProcessing {
    pub row_id: TrackId,
    pub row: String,
    pub placement_id: PlacementId,
    pub placement_name: Option<String>,
    pub clip_id: ClipId,
    pub clip: String,
    pub clip_kind: PlacementKind,
    pub fields: Vec<PlacementProcessingField>,
}

impl PlacementProcessing {
    pub(super) fn unsupported_fields(
        placement: &Placement,
        clip: &ClipDefinition,
    ) -> impl Iterator<Item = PlacementProcessingField> {
        use PlacementProcessingField::*;
        let non_sample = !matches!(clip.content, ClipContent::Sample(_));
        [
            (placement.fades.fade_in.is_some(), FadeIn),
            (placement.fades.fade_out.is_some(), FadeOut),
            (placement.fades.crossfade.is_some(), Crossfade),
            (placement.stereo_offset.is_some(), StereoOffset),
            (
                placement.trim.is_some() && matches!(clip.content, ClipContent::Automation(_)),
                Trim,
            ),
        ]
        .into_iter()
        .filter_map(move |(present, field)| (non_sample && present).then_some(field))
    }

    pub(super) fn new(row: &TrackRow, placement: &Placement, clip: &ClipDefinition) -> Self {
        Self {
            row_id: row.id,
            row: row.name.clone(),
            placement_id: placement.id,
            placement_name: placement.name.clone(),
            clip_id: clip.id,
            clip: clip.name.clone(),
            clip_kind: if matches!(clip.content, ClipContent::Automation(_)) {
                PlacementKind::Automation
            } else {
                PlacementKind::Instrument
            },
            fields: Self::unsupported_fields(placement, clip).collect(),
        }
    }

    pub fn hint(&self, field: PlacementProcessingField) -> &'static str {
        use PlacementProcessingField::*;
        match (self.clip_kind, field) {
            (PlacementKind::Instrument, FadeIn | FadeOut) => {
                "Remove the placement fade. For a fade on this use only, give it an independent clip definition and automate that clip's instrument gain."
            }
            (_, Crossfade) => "Remove the placement crossfade.",
            (_, StereoOffset) => {
                "Remove the stereo offset. Stereo offset is available on sample placements."
            }
            (_, Trim) => "Remove placement trim and adjust the automation points.",
            (_, FadeIn | FadeOut) => {
                "Remove the placement fade. Placement fades are available on sample clips."
            }
        }
    }
}

impl std::fmt::Display for PlacementProcessing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self.clip_kind {
            PlacementKind::Instrument => "instrument",
            PlacementKind::Sample => "sample",
            PlacementKind::Automation => "automation",
        };
        write!(f, "Track {:?}, placement ", self.row)?;
        if let Some(name) = &self.placement_name {
            write!(f, "{name:?} ")?;
        }
        write!(
            f,
            "#{}: {kind} clip {:?} cannot play ",
            self.placement_id.0, self.clip
        )?;
        for (index, field) in self.fields.iter().copied().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            write!(f, "`{}`", field.key())?;
        }
        f.write_str(".")?;
        for field in self.fields.iter().copied() {
            write!(f, " {}", self.hint(field))?;
        }
        Ok(())
    }
}

/// A bounded playback diagnostic for the first affected placements in arrangement order.
#[derive(Debug, Default)]
pub struct PlacementProcessingReport {
    pub placements: Vec<PlacementProcessing>,
    pub omitted: usize,
}

impl PlacementProcessingReport {
    pub(super) fn record(&mut self, row: &TrackRow, placement: &Placement, clip: &ClipDefinition) {
        const MAX_REPORTED_PLACEMENTS: usize = 32;
        if self.placements.len() < MAX_REPORTED_PLACEMENTS {
            self.placements
                .push(PlacementProcessing::new(row, placement, clip));
        } else {
            self.omitted += 1;
        }
    }
}

impl std::fmt::Display for PlacementProcessingReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, item) in self.placements.iter().enumerate() {
            if index > 0 {
                writeln!(f)?;
            }
            write!(f, "{item}")?;
        }
        if self.omitted > 0 {
            write!(
                f,
                "\n{} additional placements have unsupported processing.",
                self.omitted
            )?;
        }
        Ok(())
    }
}
