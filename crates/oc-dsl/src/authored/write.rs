use super::*;
use crate::{serializer, source_map::SourceLimits};
use std::{
    collections::HashMap,
    fmt::{self, Display, Write},
};

mod clips;
mod comments;
mod mixer;
pub use comments::{format_preserving_comments, splice_project_clock};

/// Format a session-checked project and verify that the generated document
/// can be reopened. Failure spans refer to the generated text. Semantic
/// validation remains the caller's responsibility.
pub fn serialize_checked(project: &Project) -> Result<String, Diagnostic> {
    serialize_and_reopen(project, SourceLimits::default()).map(|(text, _)| text)
}

/// Apply source limits as the canonical document is written. Return the
/// reopened project so publishers can also compare identities and spelling.
pub fn serialize_and_reopen(
    project: &Project,
    limits: SourceLimits,
) -> Result<(String, Project), Diagnostic> {
    reopen(project, limits, |text| {
        Ok(parse_with_limits(text, limits)?.project)
    })
}

/// Give a source editor the canonical text and its syntax and identity maps.
/// Writing and reopening use the same limits. The caller owns semantic validation.
pub fn with_serialized_document<T>(
    project: &Project,
    limits: SourceLimits,
    edit: impl FnOnce(Document<'_>) -> T,
) -> Result<T, Diagnostic> {
    reopen(project, limits, |text| {
        Ok(edit(parse_with_limits(text, limits)?))
    })
    .map(|(_, result)| result)
}

/// Reopen the canonical text with the declaration index needed for later edits.
pub fn with_serialized_edit_session<T>(
    project: &Project,
    limits: SourceLimits,
    edit: impl FnOnce(EditSession<'_>) -> T,
) -> Result<T, Diagnostic> {
    reopen(project, limits, |text| {
        Ok(edit(EditSession::open(text, limits)?))
    })
    .map(|(_, result)| result)
}

fn reopen<T>(
    project: &Project,
    limits: SourceLimits,
    read: impl FnOnce(&str) -> Result<T, Diagnostic>,
) -> Result<(String, T), Diagnostic> {
    let mut out = Output::new(limits.max_source_bytes());
    render(project, &mut out).map_err(|_| out.write_error())?;
    let result = read(&out.text)?;
    Ok((out.text, result))
}

struct Output {
    text: String,
    limit: usize,
    line_bytes: usize,
    expected: Option<&'static str>,
}

impl Output {
    fn new(limit: usize) -> Self {
        Self {
            text: String::new(),
            limit,
            line_bytes: 0,
            expected: None,
        }
    }

    fn write_error(&self) -> Diagnostic {
        if let Some(expected) = self.expected {
            return syntax::expected(&self.text[self.text.len()..], expected)
                .locate(&self.text, &[]);
        }
        let (at, _) = self
            .text
            .char_indices()
            .next_back()
            .expect("first excess scalar");
        syntax::Issue(&self.text[at..], DiagnosticKind::Limit).locate(&self.text, &[])
    }
}

impl Write for Output {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if self.limit == usize::MAX {
            self.text.push_str(text);
            return Ok(());
        }
        for part in text.split_inclusive('\n') {
            let remaining = self.limit - self.text.len();
            let body = part.strip_suffix('\n').unwrap_or(part);
            let room = MAX_LINE_BYTES - self.line_bytes;
            let excess = if body.len() > room {
                remaining.min(room)
            } else {
                remaining
            };
            if part.len() > excess {
                // Keep just enough UTF-8 to identify the same scalar as the reader.
                self.text
                    .push_str(&part[..part.ceil_char_boundary(excess + 1)]);
                return Err(fmt::Error);
            }
            self.text.push_str(part);
            self.line_bytes = if body.len() < part.len() {
                0
            } else {
                self.line_bytes + part.len()
            };
        }
        Ok(())
    }
}

/// Canonical text always comes from the authored values, including explicit
/// empty routes and the placement's normalized total playback length.
/// Use [`serialize_checked`] before publication when no other readback runs.
pub fn serialize(p: &Project) -> String {
    let mut out = Output::new(usize::MAX);
    render(p, &mut out).expect("canonical structure on a validated project");
    out.text
}

/// Write only the track metadata. The same wrapping and limits apply to
/// an in-place header edit and a complete document.
pub fn serialize_track_header(track: &TrackRow) -> Result<String, Diagnostic> {
    fragment(|out| track_header(track, out))
}

/// Write one track declaration and its placements, without a leading separator.
pub fn serialize_track(project: &Project, index: usize) -> Result<String, Diagnostic> {
    let track = project
        .tracks
        .get(index)
        .ok_or_else(|| syntax::Issue("", DiagnosticKind::Unresolved("track")).locate("", &[]))?;
    fragment(|out| render_track(&project.length_spellings, out, track, |_| {}))
}

/// Write one top-level clip declaration, without a leading separator.
pub fn serialize_clip(project: &Project, index: usize) -> Result<String, Diagnostic> {
    crate::probe::record(crate::probe::Stage::CanonicalClip);
    let clip = project
        .clips
        .get(index)
        .ok_or_else(|| syntax::Issue("", DiagnosticKind::Unresolved("clip")).locate("", &[]))?;
    fragment(|out| clips::clip(&project.length_spellings, out, clip))
}

/// Write one preset declaration with the source project's length spellings.
pub fn serialize_preset(
    project: &Project,
    preset: &PresetDefinition,
) -> Result<String, Diagnostic> {
    fragment(|out| mixer::preset(&project.length_spellings, out, preset))
}

/// Write just a preset's parameter map, including its braces.
pub fn serialize_preset_params(
    project: &Project,
    params: &[(ParameterIdentity, Value)],
) -> Result<String, Diagnostic> {
    fragment(|out| mixer::preset_params(&project.length_spellings, out, params))
}

/// Compare aligned automation point edits without writing each complete owner.
pub(super) fn canonical_automation_splice(
    previous: &Project,
    next: &Project,
    checked: &Project,
    owner: usize,
) -> Option<(usize, usize, bool)> {
    // A spelling table can affect otherwise identical point fields.
    if !(previous.length_spellings == next.length_spellings
        && next.length_spellings == checked.length_spellings)
    {
        return None;
    }
    let before = previous.clips.get(owner)?;
    let after = next.clips.get(owner)?;
    let candidate = checked.clips.get(owner)?;
    let (
        ClipContent::Automation(old),
        ClipContent::Automation(new),
        ClipContent::Automation(expected),
    ) = (&before.content, &after.content, &candidate.content)
    else {
        return None;
    };
    if old.points.len() != new.points.len() || new.points.len() != expected.points.len() {
        return None;
    }
    let header = |clip| {
        fragment(|out| clips::clip_with_points(&previous.length_spellings, out, clip, false)).ok()
    };
    let before_header = header(before)?;
    if before_header != header(after)? || before_header != header(candidate)? {
        return None;
    }

    // The original bounded owner rendering proves that every reused line fits.
    // Delay it until all differing lines have passed the sparse comparison.
    const MAX_REFINED_POINTS: usize = 64;
    let mut budget = MAX_REFINED_POINTS;
    let mut removed = 0_usize;
    let mut inserted = 0_usize;
    let mut equivalent = true;
    let line = |point| {
        fragment(|out| clips::automation_line(&previous.length_spellings, out, "  ", point)).ok()
    };
    for ((old, new), checked) in old.points.iter().zip(&new.points).zip(&expected.points) {
        let same_source = old.same_canonical_fields(new);
        let same_candidate = new.same_canonical_fields(checked);
        if same_source && same_candidate {
            continue;
        }
        budget = budget.checked_sub(1)?;
        let updated = line(new)?;
        if !same_candidate && updated != line(checked)? {
            return None;
        }
        if !same_source {
            let previous = line(old)?;
            equivalent &= previous == updated;
            removed += previous.len();
            inserted += updated.len();
        }
    }
    let previous_len = serialize_clip(previous, owner).ok()?.len();
    let next_len = previous_len.checked_sub(removed)?.checked_add(inserted)?;
    (next_len <= SourceLimits::default().max_source_bytes()).then_some((
        previous_len,
        next_len,
        equivalent,
    ))
}

/// Write the canonical token range for one automation point.
pub fn serialize_automation_point(
    project: &Project,
    point: &AutomationPoint,
) -> Result<String, Diagnostic> {
    fragment(|out| clips::automation_point(&project.length_spellings, out, point))
}

/// Write one bus declaration, without a leading separator.
pub fn serialize_bus(project: &Project, index: usize) -> Result<String, Diagnostic> {
    let bus = project
        .buses
        .get(index)
        .ok_or_else(|| syntax::Issue("", DiagnosticKind::Unresolved("bus")).locate("", &[]))?;
    fragment(|out| render_bus(&project.length_spellings, out, bus))
}

/// Format a placement offset or boundary fade in this document's units.
pub fn serialize_offset(project: &Project, value: ClipOffset) -> String {
    offset(&project.length_spellings, value)
}

/// Write one track child, including its indentation and trailing newline.
pub fn serialize_placement(project: &Project, placement: &Placement) -> Result<String, Diagnostic> {
    fragment(|out| clips::placement(&project.length_spellings, out, placement))
}

fn fragment(write: impl FnOnce(&mut Output) -> fmt::Result) -> Result<String, Diagnostic> {
    let mut out = Output::new(SourceLimits::default().max_source_bytes());
    write(&mut out).map_err(|_| out.write_error())?;
    Ok(out.text)
}

fn track_header(t: &TrackRow, out: &mut Output) -> fmt::Result {
    let mut f = Props::default();
    f.opt("color", t.color.as_deref().map(quote));
    f.flag("mute", t.muted);
    title(out, "@track", Some(&t.name))?;
    f.finish_header(out)
}

fn render_track(
    lengths: &LengthSpellings,
    out: &mut Output,
    track: &TrackRow,
    mut visit_placement: impl FnMut(&Placement),
) -> fmt::Result {
    track_header(track, out)?;
    for placement in &track.placements {
        visit_placement(placement);
        clips::placement(lengths, out, placement)?;
    }
    Ok(())
}

fn render_bus(lengths: &LengthSpellings, out: &mut Output, bus: &Bus) -> fmt::Result {
    let mut f = Props::default();
    mixer::mix(&mut f, &bus.mix);
    f.flag("mute", bus.muted);
    write!(out, "@bus {}", name(&bus.name))?;
    f.finish_header(out)?;
    mixer::inserts(lengths, out, &bus.effects)
}

fn render(p: &Project, out: &mut Output) -> fmt::Result {
    crate::probe::record(crate::probe::Stage::Render);
    let lengths = &p.length_spellings;
    if let Some(version) = &p.version {
        writeln!(out, "@ocp {}\n", quote(version))?;
    }
    let mut f = Props::default();
    let clock = &p.clock;
    f.opt("swing", clock.swing.map(|n| format!("{n}%")));
    f.opt(
        "swing_subdivision",
        clock.swing_subdivision.map(|s| match s {
            SwingSubdivision::Eighth => "8th",
            SwingSubdivision::Sixteenth => "16th",
        }),
    );
    title(out, "@project", p.name.as_deref())?;
    f.finish_header(out)?;
    if let Some(n) = clock.tempo {
        writeln!(out, "  tempo: {n}")?;
    }
    for row in &clock.tempo_map {
        writeln!(out, "    @{} {}", project_time(&row.position), row.bpm)?;
    }
    if let Some(ts) = clock.time_signature {
        writeln!(out, "  time_signature: {}/{}", ts.numerator, ts.denominator)?;
    }
    for row in &clock.time_sig_map {
        writeln!(
            out,
            "    @{} {}/{}",
            project_time(&row.position),
            row.numerator,
            row.denominator
        )?;
    }
    if let Some(k) = &clock.key {
        writeln!(out, "  key: {}", serializer::format_key(k))?;
    } else if !clock.key_map.is_empty() {
        out.write_str("  key:\n")?;
    }
    for row in &clock.key_map {
        writeln!(
            out,
            "    @{} {}",
            project_time(&row.position),
            serializer::format_key(&row.key)
        )?;
    }
    if let Some(export) = &p.export {
        let mut line = String::new();
        serializer::write_export(export, &mut line);
        out.write_str(&line)?;
    }
    for preset in &p.presets {
        mixer::preset(lengths, out, preset)?;
    }
    for section in &p.sections {
        let mut f = Props::default();
        f.opt("label", section.label.as_deref().map(quote));
        write!(out, "\n{}", serialize_section_header(section))?;
        f.finish_header(out)?;
    }
    for marker in &p.markers {
        writeln!(out, "\n{}", serialize_marker(marker))?;
    }
    for c in p.definitions() {
        out.write_char('\n')?;
        clips::clip(lengths, out, c)?;
    }
    mixer::controls(lengths, out, &p.controls)?;
    let mut names = HashMap::new();
    for t in &p.tracks {
        out.write_char('\n')?;
        render_track(lengths, out, t, |placement| {
            if let Some(n) = &placement.name {
                names.insert(placement.id, name(n));
            }
        })?;
    }
    for group in &p.placement_groups {
        out.write_char('\n')?;
        render_group(out, group, &names)?;
    }
    for bus in &p.buses {
        out.write_char('\n')?;
        render_bus(lengths, out, bus)?;
    }
    if let Some(master) = &p.master {
        let mut f = Props::default();
        f.opt("vol", master.gain.map(level));
        f.opt("loudness", master.loudness.map(|n| format!("{n}LUFS")));
        out.write_str("\n@master")?;
        f.finish_header(out)?;
        mixer::inserts(lengths, out, &master.effects)?;
    }
    Ok(())
}

/// Write a set of newly allocated groups using their checked placement names.
pub fn serialize_placement_groups(
    groups: &[PlacementGroup],
    names: &HashMap<PlacementId, String>,
) -> Result<String, Diagnostic> {
    fragment(|out| {
        let names: HashMap<_, _> = names.iter().map(|(&id, value)| (id, name(value))).collect();
        for group in groups {
            if group.members.iter().any(|id| !names.contains_key(id)) {
                out.expected = Some("a named placement in each group");
                return Err(fmt::Error);
            }
            render_group(out, group, &names)?;
        }
        Ok(())
    })
}

fn render_group(
    out: &mut Output,
    group: &PlacementGroup,
    names: &HashMap<PlacementId, String>,
) -> fmt::Result {
    let ops = group
        .linked_operations
        .iter()
        .filter_map(|op| match op {
            GroupOperation::Selection => None,
            GroupOperation::Move => Some("move"),
            GroupOperation::Duplicate => Some("duplicate"),
            GroupOperation::Range => Some("range"),
        })
        .collect::<Vec<_>>()
        .join(", ");
    // A single placement title can appear across many groups. Write
    // borrowed names in order so no joined list can outrun the sink.
    let header = format!("@group {}", name(&group.name));
    let head = "members: [";
    let tail = format!("link: [{ops}]");
    let mut width = header.len() + " | ".len() + head.len() + "], ".len() + tail.len();
    for id in &group.members {
        width = width.saturating_add(names[id].len());
    }
    width = width.saturating_add(group.members.len().saturating_sub(1) * 2);
    let (sep, end) = if width <= MAX_LINE_BYTES {
        (" | ", ", ")
    } else {
        ("\n  ", "\n  ")
    };
    write!(out, "{header}{sep}{head}")?;
    for (i, id) in group.members.iter().enumerate() {
        if i != 0 {
            out.write_str(", ")?;
        }
        out.write_str(&names[id])?;
    }
    writeln!(out, "]{end}{tail}")
}

#[derive(Default)]
struct Props(Vec<String>);
impl Props {
    fn add(&mut self, key: &str, val: impl Display) {
        self.0.push(format!("{key}: {val}"))
    }
    fn opt(&mut self, key: &str, val: Option<impl Display>) {
        if let Some(v) = val {
            self.add(key, v)
        }
    }
    fn flag(&mut self, key: &str, on: bool) {
        if on {
            self.0.push(key.into())
        }
    }
    fn join(&self) -> String {
        self.0.join(", ")
    }
    /// Keep ordinary headers compact. A legal set of child properties
    /// can exceed the line budget when folded into the declaration.
    fn finish_header(&self, out: &mut Output) -> fmt::Result {
        if !self.0.is_empty() {
            let line = out.text.rsplit('\n').next().unwrap();
            let fields = self.join();
            if line.len() + 3 + fields.len() <= MAX_LINE_BYTES {
                out.write_str(" | ")?;
                out.write_str(&fields)?;
            } else {
                let indent = line.len() - line.trim_start().len() + 2;
                for field in &self.0 {
                    write!(out, "\n{:indent$}{field}", "")?;
                }
            }
        }
        out.write_char('\n')
    }

    fn attributes(&self) -> String {
        self.0
            .iter()
            .map(|item| format!(" {}", item.replacen(": ", "=", 1)))
            .collect()
    }
}

use crate::address::format_address_name as name;
fn title(out: &mut Output, keyword: &str, title: Option<&str>) -> fmt::Result {
    out.write_str(keyword)?;
    if let Some(title) = title {
        out.write_char(' ')?;
        let quoted = quote(title);
        if keyword.len() + 1 + quoted.len() > MAX_LINE_BYTES {
            out.write_str(&name(title))?;
        } else {
            out.write_str(&quoted)?;
        }
    }
    Ok(())
}

fn quote(s: &str) -> String {
    serde_json::to_string(s).expect("string")
}
/// The editable portion before a section's optional label and comments.
pub fn serialize_section_header(section: &Section) -> String {
    format!("@section {} {}", name(&section.name), range(&section.pass))
}

/// A single project marker without surrounding separators.
pub fn serialize_marker(marker: &Marker) -> String {
    format!(
        "@marker {} @{}",
        name(&marker.name),
        project_time(&marker.position)
    )
}

/// Format a project position without changing its anchor.
pub fn project_time(p: &Position) -> String {
    if p.is_anchored() {
        p.canonical_project_text(None)
    } else {
        p.canonical_clip_text()
    }
}
fn range(pass: &ProjectRange) -> String {
    format!(
        "[{} - {}]",
        project_time(&pass.start),
        project_time(&pass.end)
    )
}
fn offset(lengths: &LengthSpellings, t: ClipOffset) -> String {
    match t {
        ClipOffset::Quarters(q) => lengths.musical(q),
        ClipOffset::Seconds(s) => lengths.seconds(s),
    }
}
fn duration(lengths: &LengthSpellings, t: PlaybackLength) -> String {
    match t {
        PlaybackLength::Quarters(q) => lengths.musical(q),
        PlaybackLength::Seconds(s) => lengths.seconds(s),
    }
}
fn interval(v: Interval) -> String {
    let cents = v.cents.map(|c| format!("{c:+}ct")).unwrap_or_default();
    format!("{}st{cents}", v.semitones)
}
fn bezier(Bezier([a, b, c, d]): Bezier) -> String {
    format!("bezier({a}, {b}, {c}, {d})")
}
/// Format an authored gain without converting its unit or negative infinity.
pub fn level(v: Level) -> String {
    match v {
        Level::Db(n) => format!("{n}dB"),
        Level::Percent(n) => format!("{n}%"),
        Level::Silence => "-inf".into(),
    }
}
fn value(lengths: &LengthSpellings, v: &Value) -> String {
    match v {
        Value::Number(n) => n.to_string(),
        Value::Level(v) => level(*v),
        Value::Hertz(n) => format!("{n}Hz"),
        Value::Kilohertz(n) => format!("{n}kHz"),
        Value::Seconds(t) => lengths.signed_seconds(*t),
        Value::Semitones(n) => format!("{n}st"),
        Value::Cents(n) => format!("{n}ct"),
        Value::TruePeak(n) => format!("{n}dBTP"),
        Value::Bool(b) => b.to_string(),
        Value::Symbol(n) => name(n),
        Value::Text(t) => quote(t),
        Value::Ratio(a, b) => format!("{a}:{b}"),
        Value::Band { gain, frequency } => {
            let freq = match frequency {
                BandFrequency::Hertz(hz) => Value::Hertz(*hz),
                BandFrequency::Kilohertz(khz) => Value::Kilohertz(*khz),
            };
            format!("{}@{}", level(*gain), value(lengths, &freq))
        }
        Value::Array(items) => {
            let body = items
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            format!("[{body}]")
        }
    }
}

#[test]
fn scoped_fragments_match_the_full_document() {
    let project = parse(
        r#"@clip c | length: q
@clip b | sample: "b.wav"

@track row
  clip: c [0 - 1], name: p
  clip: b [1 - 2]
@track other
@group g | members: [p]
"#,
    )
    .unwrap();
    let full = serialize(&project);
    let (_, body) = full.split_once("\n\n").unwrap();
    let (clip, body) = body.split_once("\n\n").unwrap();
    let (sample, body) = body.split_once("\n\n").unwrap();
    assert_eq!(serialize_clip(&project, 1).unwrap(), format!("{sample}\n"));
    let (track, body) = body.split_once("\n\n").unwrap();
    let (other, group) = body.split_once("\n\n").unwrap();

    assert_eq!(serialize_clip(&project, 0).unwrap(), format!("{clip}\n"));
    assert_eq!(serialize_track(&project, 0).unwrap(), format!("{track}\n"));
    assert_eq!(serialize_track(&project, 1).unwrap(), format!("{other}\n"));
    let row = &project.tracks[0];
    let mut rebuilt = serialize_track_header(row).unwrap();
    for placement in &row.placements {
        let child = serialize_placement(&project, placement).unwrap();
        assert!(child.starts_with("  "));
        assert!(child.ends_with('\n'));
        rebuilt.push_str(&child);
    }
    assert_eq!(rebuilt, format!("{track}\n"));
    assert!(group.contains("members: [p]"));
}

#[test]
fn scoped_fragments_reject_missing_declarations_and_overlong_lines() {
    let mut project = parse("@clip c | length: q\n@track row\n  clip: c [0 - 1]").unwrap();
    assert_eq!(
        serialize_clip(&project, 1).unwrap_err().kind,
        DiagnosticKind::Unresolved("clip")
    );
    assert_eq!(
        serialize_track(&project, 1).unwrap_err().kind,
        DiagnosticKind::Unresolved("track")
    );

    let long = "🎵".repeat(MAX_LINE_BYTES / '🎵'.len_utf8() + 1);
    project.clips[0].make_mut().name = long.clone();
    project.tracks[0].make_mut().placements[0].name = Some(long);
    assert_eq!(
        serialize_clip(&project, 0).unwrap_err().kind,
        DiagnosticKind::Limit
    );
    assert_eq!(
        serialize_placement(&project, &project.tracks[0].placements[0])
            .unwrap_err()
            .kind,
        DiagnosticKind::Limit
    );
    assert_eq!(
        serialize_track(&project, 0).unwrap_err().kind,
        DiagnosticKind::Limit
    );
}

#[test]
fn scoped_preset_param_fragment_matches_the_full_document() {
    let project = parse(concat!(
        "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
        "  params: {filter.cutoff: 2kHz, amp.attack: 0.015s}\n"
    ))
    .unwrap();
    let params = &project.presets[0].params;
    let text = serialize(&project);
    let canonical = text
        .lines()
        .find_map(|line| line.strip_prefix("  params: "))
        .unwrap();
    assert_eq!(
        serialize_preset_params(&project, params).unwrap(),
        canonical
    );
    assert_eq!(serialize_preset_params(&project, &[]).unwrap(), "{}");
    let oversized = [(params[0].0.clone(), Value::Text("x".repeat(MAX_LINE_BYTES)))];
    assert_eq!(
        serialize_preset_params(&project, &oversized)
            .unwrap_err()
            .kind,
        DiagnosticKind::Limit,
    );
}

#[test]
fn repeated_group_titles_stop_at_the_first_excess_scalar() {
    let mut text = String::from("@clip c | length: q\n@track row\n  clip: c [0 - 1], name: p\n");
    for n in 0..16 {
        writeln!(text, "@group g{n} | members: [p]").unwrap();
    }
    let mut project = parse(&text).unwrap();
    project
        .rename_placement(project.tracks[0].placements[0].id, &"🎵".repeat(32))
        .unwrap();
    let full = serialize(&project);
    let start = full.match_indices("🎵").nth(64).unwrap().0;
    let mut limits = SourceLimits::default();
    for cap in start..start + 4 {
        limits.document.max_encoded_bytes = cap;
        let mut buffer = Output::new(cap);
        assert!(render(&project, &mut buffer).is_err());
        assert_eq!(buffer.text, full[..start + 4]);
        let err = serialize_and_reopen(&project, limits).unwrap_err();
        assert_eq!(err.kind, DiagnosticKind::Limit);
        assert_eq!(err.span.start(), start);
        assert_eq!(err.span.text(&full), Some("🎵"));
        assert_eq!(err, parse_with_limits(&full, limits).unwrap_err());
        assert_eq!(
            with_serialized_document(&project, limits, |_| panic!("excess output was accepted"))
                .unwrap_err(),
            err
        );
    }
    limits.document.max_encoded_bytes = full.len();
    let (rendered, reopened) = serialize_and_reopen(&project, limits).unwrap();
    assert_eq!(rendered, full);
    assert_eq!(serialize(&reopened), full);
    with_serialized_document(&project, limits, |document| {
        let row = &document.project.tracks[0];
        assert_eq!(
            document.lines[row.id.0 as usize - 1].text(&full),
            Some("@track \"row\"")
        );
        assert_eq!(document.source.text, full);
    })
    .unwrap();
}
