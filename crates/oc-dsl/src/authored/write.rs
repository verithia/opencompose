use super::*;
use crate::serializer;
use std::{
    collections::HashMap,
    fmt::{Display, Write},
};

mod clips;
mod mixer;

/// Format a session-checked project and verify that the generated document
/// can be reopened. Failure spans refer to the generated text. Semantic
/// validation remains the caller's responsibility.
pub fn serialize_checked(project: &Project) -> Result<String, Diagnostic> {
    let text = serialize(project);
    parse(&text)?;
    Ok(text)
}

/// Canonical text always comes from the authored values, including explicit
/// empty routes and the placement's normalized total playback length.
/// Use [`serialize_checked`] before publication when no other readback runs.
pub fn serialize(p: &Project) -> String {
    let mut out = String::new();
    let lengths = &p.length_spellings;
    if let Some(version) = &p.version {
        writeln!(out, "@ocp {}\n", quote(version)).unwrap()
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
    title(&mut out, "@project", p.name.as_deref());
    f.finish_header(&mut out);
    if let Some(n) = clock.tempo {
        writeln!(out, "  tempo: {n}").unwrap()
    }
    for row in &clock.tempo_map {
        writeln!(out, "    @{} {}", project_time(&row.position), row.bpm).unwrap()
    }
    if let Some(ts) = clock.time_signature {
        writeln!(out, "  time_signature: {}/{}", ts.numerator, ts.denominator).unwrap()
    }
    for row in &clock.time_sig_map {
        writeln!(
            out,
            "    @{} {}/{}",
            project_time(&row.position),
            row.numerator,
            row.denominator
        )
        .unwrap()
    }
    if let Some(k) = &clock.key {
        writeln!(out, "  key: {}", serializer::format_key(k)).unwrap()
    } else if !clock.key_map.is_empty() {
        out.push_str("  key:\n")
    }
    for row in &clock.key_map {
        writeln!(
            out,
            "    @{} {}",
            project_time(&row.position),
            serializer::format_key(&row.key)
        )
        .unwrap()
    }
    if let Some(export) = &p.export {
        serializer::write_export(export, &mut out)
    }
    for preset in &p.presets {
        mixer::preset(lengths, &mut out, preset)
    }
    for section in &p.sections {
        let mut f = Props::default();
        f.opt("label", section.label.as_deref().map(quote));
        write!(
            out,
            "\n@section {} {}",
            name(&section.name),
            range(&section.pass)
        )
        .unwrap();
        f.finish_header(&mut out);
    }
    for marker in &p.markers {
        writeln!(
            out,
            "\n@marker {} @{}",
            name(&marker.name),
            project_time(&marker.position)
        )
        .unwrap()
    }
    for c in &p.clips {
        out.push('\n');
        clips::clip(lengths, &mut out, c, None)
    }
    mixer::controls(lengths, &mut out, &p.controls);
    let mut names = HashMap::new();
    for t in &p.tracks {
        let mut f = Props::default();
        f.opt("color", t.color.as_deref().map(quote));
        f.flag("mute", t.muted);
        out.push('\n');
        title(&mut out, "@track", Some(&t.name));
        f.finish_header(&mut out);
        for placement in &t.placements {
            if let Some(n) = &placement.name {
                names.insert(placement.id, name(n));
            }
            clips::placement(lengths, &mut out, placement);
        }
    }
    for group in &p.placement_groups {
        let members = group
            .members
            .iter()
            .map(|id| names[id].as_str())
            .collect::<Vec<_>>()
            .join(", ");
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
        write!(out, "\n@group {}", name(&group.name)).unwrap();
        let mut f = Props::default();
        f.add("members", format!("[{members}]"));
        f.add("link", format!("[{ops}]"));
        f.finish_header(&mut out);
    }
    for bus in &p.buses {
        let mut f = Props::default();
        mixer::mix(&mut f, &bus.mix);
        f.flag("mute", bus.muted);
        write!(out, "\n@bus {}", name(&bus.name)).unwrap();
        f.finish_header(&mut out);
        mixer::inserts(lengths, &mut out, &bus.effects)
    }
    if let Some(master) = &p.master {
        let mut f = Props::default();
        f.opt("vol", master.gain.map(level));
        f.opt("loudness", master.loudness.map(|n| format!("{n}LUFS")));
        out.push_str("\n@master");
        f.finish_header(&mut out);
        mixer::inserts(lengths, &mut out, &master.effects)
    }
    out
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
    fn finish_header(&self, out: &mut String) {
        if !self.0.is_empty() {
            let line = out.rsplit('\n').next().unwrap();
            let fields = self.join();
            if line.len() + 3 + fields.len() <= MAX_LINE_BYTES {
                out.push_str(" | ");
                out.push_str(&fields);
            } else {
                let indent = line.len() - line.trim_start().len() + 2;
                for field in &self.0 {
                    write!(out, "\n{:indent$}{field}", "").unwrap();
                }
            }
        }
        out.push('\n');
    }

    fn attributes(&self) -> String {
        self.0
            .iter()
            .map(|item| format!(" {}", item.replacen(": ", "=", 1)))
            .collect()
    }
}

use crate::address::format_address_name as name;
fn title(out: &mut String, keyword: &str, title: Option<&str>) {
    out.push_str(keyword);
    if let Some(title) = title {
        out.push(' ');
        let quoted = quote(title);
        if keyword.len() + 1 + quoted.len() > MAX_LINE_BYTES {
            out.push_str(&name(title));
        } else {
            out.push_str(&quoted);
        }
    }
}

fn quote(s: &str) -> String {
    serde_json::to_string(s).expect("string")
}
pub(super) fn project_time(p: &Position) -> String {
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
fn level(v: Level) -> String {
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
    }
}
