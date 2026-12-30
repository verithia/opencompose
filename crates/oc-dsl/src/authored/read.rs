use super::syntax::*;
use super::*;
use crate::{
    address,
    ast::ProjectProperties,
    position::{self, PositionContext},
    source_map::SourceLimits,
    timing::ClockBuilder,
    warning::{self, WarningHit},
};
use DiagnosticKind as D;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

mod clips;
mod edit;
use edit::Owner;
pub use edit::{
    EditSession, FormOwner, IsolationReadback, OwnedEditSession, Owner as DeclarationOwner,
};
mod snapshot;
pub(super) use snapshot::LocalPositions;
mod events;
mod mixer;
mod samples;
mod shorthand;
pub use shorthand::{LoweredShorthand, MaterializedClip, ShorthandScope, lower_shorthand};
mod values;
use values::*;

/// Check the wire size before UTF-8 decoding. A malformed byte sequence
/// points to the end of the valid prefix, including on truncated input.
pub fn parse_bytes(bytes: &[u8], limits: SourceLimits) -> Result<Document<'_>, Diagnostic> {
    let cap = limits.max_source_bytes();
    if bytes.len() > cap {
        // A scalar that starts exactly at the cap needs at most four
        // bytes of lookahead. Never validate the unbounded suffix.
        let peek = &bytes[..bytes.len().min(cap.saturating_add(4))];
        let prefix = std::str::from_utf8(peek).unwrap_or_else(|e| {
            std::str::from_utf8(&peek[..e.valid_up_to()]).expect("valid UTF-8 prefix")
        });
        let token = limits
            .excess_scalar(prefix)
            .unwrap_or(&prefix[prefix.len()..]);
        return Err(Issue(token, D::Limit).locate(prefix, &[]));
    }
    let text = std::str::from_utf8(bytes).map_err(|err| {
        let prefix = std::str::from_utf8(&bytes[..err.valid_up_to()]).expect("valid UTF-8 prefix");
        Issue(&prefix[prefix.len()..], D::InvalidUtf8).locate(prefix, &[])
    })?;
    parse_with_limits(text, limits)
}

pub fn parse(source: &str) -> Result<Project, Diagnostic> {
    Ok(parse_document(source)?.project)
}

/// Parse one authored event with its existing identity. A local replacement
/// owns the musical fields only. The containing source owns its comments.
pub fn parse_event_line(text: &str, id: EventId) -> Result<InstrumentEvent, Diagnostic> {
    let text = text.trim();
    let tree = scan_source(text)?;
    let [line] = tree.blocks.as_slice() else {
        return Err(expected(text, "one event line").locate(text, &tree.blocks));
    };
    if line.text != text {
        return Err(expected(text, "one event without comments").locate(text, &tree.blocks));
    }
    let mut event = Reader::new(text, SourceLimits::default())
        .event(line)
        .map_err(|e| e.locate(text, &tree.blocks))?;
    event.id = id;
    Ok(event)
}

/// Parse one automation value token using the authored numeric and unit rules.
pub fn parse_automation_value(text: &str) -> Result<Value, Diagnostic> {
    if let Some(excess) = SourceLimits::default().excess_scalar(text) {
        return Err(Issue(excess, D::Limit).locate(text, &[]));
    }
    if text.is_empty() || text.chars().any(char::is_whitespace) {
        return Err(expected(text, "one numeric automation value").locate(text, &[]));
    }
    events::numeric_value(&mut LengthSpellings::default(), text)
        .map_err(|error| error.locate(text, &[]))
}

pub fn parse_document(source: &str) -> Result<Document<'_>, Diagnostic> {
    parse_with_limits(source, SourceLimits::default())
}

/// Locate declarations in previously validated source without decoding values.
pub fn scan_source(source: &str) -> Result<SourceTree<'_>, Diagnostic> {
    scan(source, SourceLimits::default()).map_err(|error| error.locate(source, &[]))
}

pub fn parse_with_limits(text: &str, limits: SourceLimits) -> Result<Document<'_>, Diagnostic> {
    read_document(text, limits, &mut Reader::new(text, limits))
}

fn read_document<'a>(
    text: &'a str,
    limits: SourceLimits,
    reader: &mut Reader,
) -> Result<Document<'a>, Diagnostic> {
    crate::probe::record(crate::probe::Stage::Parse);
    crate::probe::add(crate::probe::Stage::ParsedBytes, text.len());
    let source = scan(text, limits).map_err(|e| e.locate(text, &[]))?;
    let project = reader
        .project(&source.blocks)
        .map_err(|e| e.locate(text, &source.blocks))?;
    let warnings = std::mem::take(&mut reader.warnings).finish(text);
    Ok(Document {
        project,
        source,
        warnings,
        lines: std::mem::take(&mut reader.lines),
    })
}

const CACHED_POSITIONS: usize = 256;

#[derive(Default)]
struct Reader {
    index: Option<edit::Index>,
    expand_shorthand: bool,
    local: HashMap<String, Position>,
    clock: ProjectProperties,
    timeline: ClockBuilder,
    lengths: LengthSpellings,
    base: usize,
    budget: bounds::Budget,
    warnings: warning::AuthoringWarnings,
    id_base: usize,
    lines: Vec<crate::source_map::ByteSpan>,
    clips: Arc<HashMap<String, ClipId>>,
    placements: HashMap<String, PlacementId>,
    clip_names: HashSet<String>,
}

impl Reader {
    fn new(text: &str, limits: SourceLimits) -> Self {
        Self {
            base: text.as_ptr() as usize,
            budget: bounds::Budget::new(limits.max_parse_nodes),
            ..Self::default()
        }
    }

    fn id(&mut self, line: &Line) -> u64 {
        self.lines.push(line.span);
        (self.id_base + self.lines.len()) as u64
    }

    fn project<'s>(&mut self, blocks: &[Line<'s>]) -> Read<'s, Project> {
        let mut p = Project::default();
        let mut groups = vec![];
        let mut tracks = vec![];
        let mut clips = vec![];
        let mut presets = vec![];
        let mut buses = vec![];
        let mut master = None;
        let mut sections = vec![];
        let mut names = HashSet::new();
        let mut project = false;
        for (index, line) in blocks.iter().enumerate() {
            let s = line.text;
            let keyword = s.split_whitespace().next().unwrap();
            match keyword {
                "@ocp" if index == 0 => {
                    let raw = leaf(line)?[4..].trim();
                    p.version = Some(quoted(raw).map_err(|_| {
                        Issue(s, D::Version(crate::version::VersionError::Declaration))
                    })?);
                    self.record(line, Owner::Version);
                }
                "@project" if !project => {
                    self.clock(line, &mut p)?;
                    self.record(line, Owner::Header);
                    project = true;
                }
                "@section" | "@marker" => sections.push(line),
                "@clip" | "@pattern" | "@phrase" => clips.push(line),
                "@track" => tracks.push(line),
                "@group" => {
                    if groups.len() >= MAX_GROUPS {
                        return Err(Issue(keyword, D::Limit));
                    }
                    groups.push(line);
                }
                "@preset" | "@kit" => presets.push(line),
                "@bus" => buses.push(line),
                "@master" if master.is_none() => master = Some(line),
                "@control_source" => {
                    p.controls
                        .sources
                        .push(mixer::source(&mut self.lengths, line)?);
                    self.record(line, Owner::Source(p.controls.sources.len() - 1));
                }
                "@control_link" => {
                    p.controls
                        .links
                        .push(mixer::link(&mut self.lengths, &mut self.budget, line)?);
                    self.record(line, Owner::Link(p.controls.links.len() - 1));
                }
                "@ocp" => {
                    return Err(Issue(
                        s,
                        D::Version(crate::version::VersionError::Declaration),
                    ));
                }
                "@project" | "@master" => return Err(duplicate(keyword)),
                _ => return Err(reject(s)),
            }
        }
        for line in sections {
            let (head, props) = header(line.text)?;
            let parts = split(head, ' ');
            match parts.as_slice() {
                ["@section", n, range] => {
                    let mut fields = Fields::new(props)?;
                    for child in &line.children {
                        fields.add(leaf(child)?)?
                    }
                    p.sections.push(Section {
                        name: name(n)?,
                        pass: self.range(range)?,
                        label: fields.get("label", quoted)?,
                    });
                    fields.finish()?;
                    self.record(line, Owner::Section(p.sections.len() - 1));
                }
                ["@marker", n, pos] if props.is_none() => {
                    leaf(line)?;
                    p.markers.push(Marker {
                        name: name(n)?,
                        position: self.at(pos, PositionContext::Project)?,
                    });
                    self.record(line, Owner::Marker(p.markers.len() - 1));
                }
                _ => return Err(expected(head, "a section range or marker position")),
            }
        }
        // Allocate in canonical object order. Source interleaving and aliases
        // cannot affect reference binding or equality on a fresh reopen.
        for line in presets {
            let preset = self.preset(line)?;
            if !names.insert(preset.name.clone()) {
                return Err(duplicate(line.text));
            }
            p.presets.push(preset.into());
            self.record(line, Owner::Preset(p.presets.len() - 1));
        }
        for line in clips {
            let (head, props) = header(line.text)?;
            let (_, n) = head
                .split_once(char::is_whitespace)
                .ok_or_else(|| expected(head, "a clip name"))?;
            let clip = self.clip(n.trim(), props, line)?;
            Arc::make_mut(&mut self.clips).insert(clip.name.clone(), clip.id);
            p.clips.push(clip.into());
            self.record(line, Owner::Clip(p.clips.len() - 1));
        }
        for line in tracks {
            p.tracks.push(self.track(line)?.into());
            self.record(line, Owner::Track(p.tracks.len() - 1));
        }
        names.clear();
        for line in groups {
            let (n, mut fields) = named_fields(line)?;
            if !names.insert(n.clone()) {
                return Err(duplicate(line.text));
            }
            let mut members = vec![];
            let mut seen = HashSet::new();
            for symbol in list(fields.required("members", line.text)?)? {
                self.budget.edge(symbol)?;
                let id = *self
                    .placements
                    .get(&name(symbol)?)
                    .ok_or(Issue(symbol, D::Unresolved("placement")))?;
                if !seen.insert(id) {
                    return Err(duplicate(symbol));
                }
                members.push(id);
            }
            let mut linked_operations = BTreeSet::from([GroupOperation::Selection]);
            if let Some(ops) = fields.get("link", list)? {
                for op in ops {
                    if !linked_operations.insert(match op {
                        "move" => GroupOperation::Move,
                        "duplicate" => GroupOperation::Duplicate,
                        "range" => GroupOperation::Range,
                        _ => return Err(reject(op)),
                    }) {
                        return Err(duplicate(op));
                    }
                }
            } else {
                linked_operations.extend([GroupOperation::Move, GroupOperation::Duplicate]);
            }
            fields.finish()?;
            p.placement_groups.push(PlacementGroup {
                id: GroupId(self.id(line)),
                name: n,
                members,
                linked_operations,
            });
            self.record(line, Owner::Group(p.placement_groups.len() - 1));
        }
        for line in buses {
            p.buses.push(self.bus(line)?.into());
            self.record(line, Owner::Bus(p.buses.len() - 1));
        }
        if let Some(line) = master {
            p.master = Some(self.master(line)?);
            self.record(line, Owner::Master);
        }
        p.length_spellings = match &mut self.index {
            Some(index) => {
                let trailing = std::mem::take(&mut self.lengths);
                if !trailing.is_empty() {
                    index.all_lengths.merge(&trailing);
                }
                std::mem::take(&mut index.all_lengths)
            }
            None => std::mem::take(&mut self.lengths),
        };
        Ok(p)
    }

    fn clock<'s>(&mut self, line: &Line<'s>, p: &mut Project) -> Read<'s, ()> {
        let (head, props) = header(line.text)?;
        if !head[8..].trim().is_empty() {
            p.name = Some(name(head[8..].trim())?)
        }
        let mut f = Fields::new(props)?;
        let mut changes = HashMap::new();
        for child in &line.children {
            let (k, v) = child
                .text
                .split_once(':')
                .ok_or_else(|| reject(child.text))?;
            if !child.children.is_empty() {
                if !matches!(k, "key" | "tempo" | "time_signature") {
                    return Err(reject(k));
                }
                if changes.insert(k, &child.children).is_some() {
                    return Err(duplicate(k));
                }
            }
            if !(k == "key" && v.is_empty() && !child.children.is_empty()) {
                f.add(child.text)?
            }
        }
        let clock = &mut p.clock;
        clock.swing = f.get("swing", percent)?;
        clock.swing_subdivision = f.get("swing_subdivision", |v| match v {
            "8th" => Ok(SwingSubdivision::Eighth),
            "16th" => Ok(SwingSubdivision::Sixteenth),
            _ => Err(reject(v)),
        })?;
        clock.key = f.get("key", key)?;
        clock.tempo = f.get("tempo", positive)?;
        clock.time_signature = f.get("time_signature", meter)?;
        if let Some(value) = f.take("export")? {
            p.export = Some(
                crate::parser::leaf::export(&format!("export: {value}"))
                    .ok_or_else(|| expected(value, "export settings"))?,
            );
        }
        f.finish()?;
        if let Some(tempo) = clock.tempo {
            self.clock.tempo = tempo
        }
        if let Some(signature) = clock.time_signature {
            self.clock.time_signature = signature
        }
        self.timeline =
            ClockBuilder::base(&self.clock).map_err(|msg| Issue(line.text, D::Position(msg)))?;
        for k in ["time_signature", "tempo", "key"] {
            if let Some(rows) = changes.remove(k) {
                for row in rows {
                    let (pos, v) = leaf(row)?
                        .split_once(char::is_whitespace)
                        .ok_or_else(|| reject(row.text))?;
                    let position = self.at(pos, PositionContext::Project)?;
                    let value = v.trim();
                    match k {
                        "time_signature" => {
                            let TimeSignature {
                                numerator,
                                denominator,
                            } = meter(value)?;
                            let point = TimeSigPoint {
                                position,
                                numerator,
                                denominator,
                            };
                            self.timeline
                                .meter(&point)
                                .map_err(|msg| Issue(pos, D::Position(msg)))?;
                            self.clock.time_sig_map.push(point);
                        }
                        "tempo" => {
                            let point = TempoPoint {
                                position,
                                bpm: positive(value)?,
                                offset_quarters: 0.0,
                            };
                            self.timeline
                                .tempo(&point)
                                .map_err(|msg| Issue(pos, D::Position(msg)))?;
                            self.clock.tempo_map.push(point);
                        }
                        _ => clock.key_map.push(KeyPoint {
                            position,
                            key: key(value)?,
                        }),
                    }
                }
            }
        }
        clock.time_sig_map.clone_from(&self.clock.time_sig_map);
        clock.tempo_map.clone_from(&self.clock.tempo_map);
        Ok(())
    }
    fn range<'s>(&mut self, s: &'s str) -> Read<'s, ProjectRange> {
        let body = wrapped(s, '[', ']')?;
        let (start, end) = self.timed(body, |reader, hits| {
            position::parse_position_range_cached(
                body,
                Some(&reader.clock),
                Some(&reader.timeline.clock),
                hits,
            )
        })?;
        let range = ProjectRange { start, end };
        if !self.pass_length(&range, s)?.is_positive() {
            return Err(Issue(s, D::Range));
        }
        Ok(range)
    }
    fn pass_length<'s>(&self, range: &ProjectRange, token: &'s str) -> Read<'s, Rational> {
        if range.start.time_terms().is_none() && range.end.time_terms().is_none() {
            let q = |pos: &Position| {
                pos.resolve_with_map(self.timeline.clock.exact_meters())
                    .map_err(|e| Issue(token, D::Position(e)))
            };
            return q(&range.end)?
                .checked_sub(q(&range.start)?)
                .map_err(|_| Issue(token, D::Loop));
        }
        let clock = &self.timeline.clock;
        let q = |pos: &Position| {
            clock
                .quarter_notes_at(pos)
                .map_err(|e| Issue(token, D::Position(e)))
        };
        Rational::from_f64_bounded(
            q(&range.end)? - q(&range.start)?,
            crate::units::MAX_PARSE_DENOMINATOR,
        )
        .ok_or(Issue(token, D::Loop))
    }
}

fn named_fields<'s>(line: &Line<'s>) -> Read<'s, (String, Fields<'s>)> {
    let (n, props) = named(line.text)?;
    let mut f = Fields::new(props)?;
    for child in &line.children {
        f.add(leaf(child)?)?
    }
    Ok((n, f))
}

fn named(text: &str) -> Read<'_, (String, Option<&str>)> {
    let (head, props) = header(text)?;
    let (_, n) = head
        .split_once(char::is_whitespace)
        .ok_or_else(|| expected(head, "a name"))?;
    Ok((name(n.trim())?, props))
}

#[test]
fn automation_value_requires_one_complete_literal() {
    assert_eq!(
        parse_automation_value("-6dB").unwrap(),
        Value::Level(Level::Db(-6.0))
    );
    let time = ExactDecimal::parse_decimal("1.123456789012345678").unwrap();
    assert_eq!(
        parse_automation_value("1.123456789012345678s").unwrap(),
        Value::Seconds(time)
    );
    assert_eq!(
        parse_automation_value("126ms").unwrap(),
        Value::Seconds(ExactDecimal::new(126, 3).unwrap())
    );
    for invalid in [
        "",
        "NaN",
        "0.2 unknown",
        "0.2//comment",
        "1s\n@2 0.4",
        "1sjunk",
        "1dB=2dB",
    ] {
        assert!(parse_automation_value(invalid).is_err(), "{invalid:?}");
    }
}
