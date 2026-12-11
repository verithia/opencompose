//! Capture subjects from the same pest nodes used to construct their AST owners.
use super::{Pair, Rule};
use crate::source_map::{
    ByteSpan, ProjectField, ReferenceKind, SourceLimits, SourceMap, SourceMapError, SourceOwner,
    SourcePart, SourceSubject,
};

#[derive(Default)]
struct Fields {
    named: bool,
    bus_routes: usize,
    automation_targets: usize,
    control_targets: usize,
}

pub(super) struct Recorder<'a> {
    source: &'a str,
    limits: SourceLimits,
    map: SourceMap,
    error: Option<SourceMapError>,
}
impl<'a> Recorder<'a> {
    pub(super) fn new(source: &'a str, limits: SourceLimits) -> Result<Self, SourceMapError> {
        Ok(Self {
            source,
            limits,
            map: SourceMap::new(source, limits)?,
            error: None,
        })
    }
    fn insert(&mut self, owner: SourceOwner, part: SourcePart, pair: &Pair<'_>) {
        let span = pair.as_span();
        self.insert_span(owner, part, span.start(), span.end());
    }
    fn insert_span(&mut self, owner: SourceOwner, part: SourcePart, start: usize, end: usize) {
        if self.error.is_some() {
            return;
        }
        let result = ByteSpan::checked(self.source, start, end).and_then(|span| {
            self.map.insert(
                SourceSubject { owner, part },
                span,
                self.limits.max_map_entries,
            )
        });
        if let Err(error) = result {
            self.error = Some(error);
        }
    }
    pub(super) fn version(&mut self, pair: &Pair<'_>) {
        if let Some(value) = pair.clone().into_inner().next() {
            self.insert(SourceOwner::Project, SourcePart::Version, &value);
        }
    }
    pub(super) fn project_header(&mut self, pair: &Pair<'_>) {
        self.insert(SourceOwner::Project, SourcePart::Whole, pair);
        let mut properties = Vec::new();
        for child in pair.clone().into_inner() {
            match child.as_rule() {
                Rule::string_literal => self.insert(SourceOwner::Project, SourcePart::Name, &child),
                Rule::project_property_list => {
                    properties.extend(child.into_inner());
                }
                Rule::project_property => {
                    if let Some(property) = child.into_inner().next() {
                        properties.push(property);
                    }
                }
                _ => {}
            }
        }
        let mut map_spans: std::collections::BTreeMap<ProjectField, (usize, usize)> =
            std::collections::BTreeMap::new();
        for property in properties {
            let field = match property.as_rule() {
                Rule::tempo_prop => Some(ProjectField::Tempo),
                Rule::time_sig_prop => Some(ProjectField::TimeSignature),
                Rule::key_prop => Some(ProjectField::Key),
                Rule::swing_prop => Some(ProjectField::Swing),
                Rule::solo_mode_prop => Some(ProjectField::SoloMode),
                Rule::mpe_prop => Some(ProjectField::Mpe),
                Rule::export_prop => Some(ProjectField::Export),
                Rule::live_resample_prop => Some(ProjectField::LiveResample),
                Rule::automation_normalization_prop => Some(ProjectField::AutomationNormalization),
                Rule::picture_clock_prop => Some(ProjectField::PictureClock),
                Rule::project_point_line => {
                    let value = property.clone().into_inner().find(|child| {
                        matches!(
                            child.as_rule(),
                            Rule::time_signature | Rule::key_signature | Rule::tempo_point_value
                        )
                    });
                    let field = match value.map(|value| value.as_rule()) {
                        Some(Rule::time_signature) => ProjectField::TimeSignatureMap,
                        Some(Rule::key_signature) => ProjectField::KeyMap,
                        _ => ProjectField::TempoMap,
                    };
                    let span = property.as_span();
                    map_spans
                        .entry(field)
                        .and_modify(|entry| {
                            entry.0 = entry.0.min(span.start());
                            entry.1 = entry.1.max(span.end());
                        })
                        .or_insert((span.start(), span.end()));
                    None
                }
                _ => None,
            };
            if let Some(field) = field {
                self.insert(
                    SourceOwner::Project,
                    SourcePart::ProjectField(field),
                    &property,
                );
            }
        }
        for (field, (start, end)) in map_spans {
            self.insert_span(
                SourceOwner::Project,
                SourcePart::ProjectField(field),
                start,
                end,
            );
        }
    }
    pub(super) fn block(&mut self, owner: SourceOwner, pair: &Pair<'_>) {
        self.insert(owner, SourcePart::Whole, pair);
        self.fields(owner, pair.clone(), &mut Fields::default());
    }
    fn reference(&mut self, owner: SourceOwner, kind: ReferenceKind, pair: Pair<'_>) {
        if let Some(value) = pair.into_inner().next_back() {
            self.insert(
                owner,
                SourcePart::Reference {
                    kind,
                    occurrence: 0,
                },
                &value,
            );
        }
    }
    fn fields(&mut self, owner: SourceOwner, pair: Pair<'_>, state: &mut Fields) {
        for child in pair.into_inner() {
            match child.as_rule() {
                Rule::identifier | Rule::string_literal if !state.named => {
                    self.insert(owner, SourcePart::Name, &child);
                    state.named = true;
                }
                Rule::track_header
                | Rule::track_prop_list
                | Rule::track_content
                | Rule::master_content
                | Rule::control_link_content
                | Rule::bus_header
                | Rule::bus_prop_list
                | Rule::pattern_inline_props
                | Rule::pattern_inline_prop
                | Rule::preset_content
                | Rule::preset_prop_list
                | Rule::bus_content
                | Rule::audio_clip_prop_list
                | Rule::audio_clip_content
                | Rule::control_source_props
                | Rule::control_source_prop
                | Rule::vocal_tune_prop_list
                | Rule::vocal_tune_body_item
                | Rule::vocal_harmony_prop_list
                | Rule::vocal_harmony_body_item => self.fields(owner, child, state),
                Rule::instrument_prop => {
                    if let Some(value) = child.into_inner().next() {
                        self.insert(owner, SourcePart::Instrument, &value);
                    }
                }
                Rule::preset_ref_prop => self.reference(owner, ReferenceKind::Preset, child),
                Rule::preset_extends_prop => {
                    self.reference(owner, ReferenceKind::ParentPreset, child)
                }
                Rule::audio_clip_track_prop => self.reference(owner, ReferenceKind::Track, child),
                Rule::vocal_tune_reference_prop => {
                    self.reference(owner, ReferenceKind::VocalReference, child)
                }
                Rule::vocal_tune_selector_prop => {
                    let mut fields = child.into_inner();
                    let key = fields.next();
                    let value = fields.next();
                    if let (Some(key), Some(value)) = (key, value) {
                        let kind = match key.as_str() {
                            "clip" => ReferenceKind::Clip,
                            "track" => ReferenceKind::Track,
                            _ => continue,
                        };
                        self.insert(
                            owner,
                            SourcePart::Reference {
                                kind,
                                occurrence: 0,
                            },
                            &value,
                        );
                    }
                }
                Rule::control_from_prop => {
                    if let Some(tap) = child.into_inner().next() {
                        let value = find_control_tap_value(tap);
                        if let Some(value) = value {
                            self.insert(
                                owner,
                                SourcePart::Reference {
                                    kind: ReferenceKind::ControlTap,
                                    occurrence: 0,
                                },
                                &value,
                            );
                        }
                    }
                }
                Rule::automation_line => {
                    if let Some(target) = child
                        .clone()
                        .into_inner()
                        .find(|inner| inner.as_rule() == Rule::automation_target)
                    {
                        let occurrence = state.automation_targets;
                        state.automation_targets += 1;
                        self.insert(
                            owner,
                            SourcePart::Reference {
                                kind: ReferenceKind::AutomationTarget,
                                occurrence,
                            },
                            &target,
                        );
                    }
                }
                Rule::control_link_target => {
                    let occurrence = state.control_targets;
                    state.control_targets += 1;
                    if let Some(address) = child
                        .clone()
                        .into_inner()
                        .flatten()
                        .find(|inner| inner.as_rule() == Rule::address)
                    {
                        self.insert(
                            owner,
                            SourcePart::Reference {
                                kind: ReferenceKind::ControlLinkTarget,
                                occurrence,
                            },
                            &address,
                        );
                    }
                }
                Rule::routes_line | Rule::group_members_prop => {
                    let kind = if child.as_rule() == Rule::routes_line {
                        ReferenceKind::BusRoute
                    } else {
                        ReferenceKind::GroupMember
                    };
                    if let Some(list) = child.into_inner().next() {
                        for (index, value) in list.into_inner().enumerate() {
                            let value = if kind == ReferenceKind::BusRoute
                                && value.as_rule() == Rule::route_item
                            {
                                value
                                    .clone()
                                    .into_inner()
                                    .find(|inner| inner.as_rule() == Rule::route_destination)
                                    .unwrap_or(value)
                            } else {
                                value
                            };
                            let occurrence = if kind == ReferenceKind::BusRoute {
                                let index = state.bus_routes;
                                state.bus_routes += 1;
                                index
                            } else {
                                index
                            };
                            self.insert(owner, SourcePart::Reference { kind, occurrence }, &value);
                        }
                    }
                }
                Rule::time_range => self.insert(owner, SourcePart::TimeRange, &child),
                _ => {}
            }
        }
    }
    pub(super) fn relocate_audio(&mut self, track: usize) {
        if self.error.is_none()
            && let Err(error) = self.map.relocate_audio(track, self.limits.max_map_entries)
        {
            self.error = Some(error);
        }
    }
    pub(super) fn finish(mut self) -> Result<SourceMap, SourceMapError> {
        if let Some(error) = self.error {
            return Err(error);
        }
        self.map.finish();
        Ok(self.map)
    }
}

fn find_control_tap_value(pair: Pair<'_>) -> Option<Pair<'_>> {
    match pair.as_rule() {
        Rule::address => Some(pair),
        Rule::legacy_control_tap => pair
            .into_inner()
            .find(|inner| matches!(inner.as_rule(), Rule::identifier | Rule::string_literal)),
        Rule::control_tap => pair.into_inner().next().and_then(find_control_tap_value),
        _ => pair.into_inner().next().and_then(find_control_tap_value),
    }
}

pub(super) fn check_tree(pair: Pair<'_>, limits: SourceLimits) -> Result<(), SourceMapError> {
    fn visit(
        pair: Pair<'_>,
        depth: usize,
        remaining: &mut usize,
        limits: SourceLimits,
    ) -> Result<(), SourceMapError> {
        if depth > limits.max_parse_depth {
            return Err(SourceMapError::Budget("parse depth"));
        }
        *remaining = remaining
            .checked_sub(1)
            .ok_or(SourceMapError::Budget("parse nodes"))?;
        for child in pair.into_inner() {
            visit(child, depth + 1, remaining, limits)?;
        }
        Ok(())
    }
    let mut remaining = limits.max_parse_nodes;
    visit(pair, 0, &mut remaining, limits)
}
