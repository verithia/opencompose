//! Completions follow the enclosing block, then the slot within the line.
use crate::context::{Cursor, head, is_clip, keyword, split};
use oc_dsl::{
    address::{RouteTap, format_address_name},
    ast::{Articulation, EffectType, LinkFormula},
    authored::{PresetSource, Project},
    units::{MAX_DENOMINATOR, canonical_ordinal},
};
use tower_lsp::lsp_types::*;
mod addresses;
#[cfg(test)]
mod tests;

const BLOCKS: &[&str] = &[
    "@ocp",
    "@project",
    "@clip",
    "@track",
    "@preset",
    "@kit",
    "@section",
    "@marker",
    "@group",
    "@bus",
    "@master",
    "@control_source",
    "@control_link",
];
const MIX: &str = "vol: pan: routes:";
const PLACEMENT: &str = "name: offset: loop: x2 fade_in: fade_out: fade_in_curve: fade_out_curve: crossfade: trim: stereo_offset: take_group: take: mute";
const TUNE: &str =
    "scale: snap: reference: cap: window: max_move: amount: retune: formant: vibrato:";

#[derive(Default)]
struct Items(Vec<CompletionItem>);
impl Items {
    fn add(&mut self, label: impl Into<String>, detail: &str) {
        let label = label.into();
        self.0.push(CompletionItem {
            kind: Some(if label.ends_with(':') {
                CompletionItemKind::PROPERTY
            } else if BLOCKS.contains(&label.as_str()) {
                CompletionItemKind::KEYWORD
            } else {
                CompletionItemKind::VALUE
            }),
            label,
            detail: Some(detail.to_owned()),
            ..Default::default()
        })
    }
    fn list(&mut self, words: &str) {
        for s in words.split_whitespace() {
            self.add(
                s,
                match s {
                    "rate:" => "Positive frequency in Hz instead of a musical period",
                    "period:" => "Musical cycle length instead of a rate in Hz",
                    "seed:" | "random:" => "Supply both a random policy and its seed",
                    "ch:" => "Public MIDI channel",
                    "x2" => "Repeat count, equivalent to loop: x2",
                    "hold" => "Hold the final automation value",
                    "mute" => "Mute this object",
                    _ => "OpenCompose",
                },
            );
        }
    }
    fn durations(&mut self) {
        self.list("w h q q. q.. 3*8th 16/3q w/3");
        for n in 1..=MAX_DENOMINATOR {
            self.add(canonical_ordinal(n as u32), "Fraction of a whole note");
        }
    }
    fn points(&mut self, context: oc_dsl::position::PositionContext, prefix: &str) {
        use oc_dsl::position::PositionContext::*;
        if context != SourceTime {
            self.add(format!("{prefix}0"), "Bare number in quarters");
            self.add(format!("{prefix}5q+3*8th"), "Sum of musical terms");
            if context == Project {
                self.add(format!("{prefix}1:1"), "Bar and beat in the project meter");
                self.add(
                    format!("{prefix}1:1+8th"),
                    "Meter position plus a musical term",
                );
            }
            self.add(
                format!("{prefix}4q+20ms"),
                "Musical position plus elapsed time",
            );
        }
        self.add(format!("{prefix}2.5s"), "Elapsed seconds");
        self.add(format!("{prefix}250ms"), "Elapsed milliseconds");
    }
}

pub fn complete(source: &str, project: &Option<Project>, pos: Position) -> Vec<CompletionItem> {
    let Some(cursor) = Cursor::new(source, pos) else {
        return Vec::new();
    };
    let mut items = Items::default();
    suggest(&mut items, &cursor, source, project.as_ref());
    // Replace the partial token explicitly so accepting @clip after @cl
    // does not duplicate @, and a dotted address keeps its preceding path.
    let prefix = cursor.prefix();
    let token = prefix
        .rsplit([' ', '\t', '|', ',', '[', '{', ':', '=', '.', '('])
        .next()
        .unwrap_or("");
    let mut seen = std::collections::HashSet::new();
    items.0.retain_mut(|item| {
        if !seen.insert(item.label.clone()) {
            return false;
        }
        if !token.is_empty() && item.label.starts_with(token) {
            let start = Position::new(
                pos.line,
                (cursor.line[..cursor.column - token.len()]
                    .encode_utf16()
                    .count()) as u32,
            );
            item.text_edit = Some(CompletionTextEdit::Edit(TextEdit::new(
                Range::new(start, pos),
                item.label.clone(),
            )));
        }
        true
    });
    items.0
}

fn suggest(items: &mut Items, c: &Cursor, source: &str, project: Option<&Project>) {
    use oc_dsl::position::PositionContext::*;
    let prefix = c.prefix();
    let parent = c.parent();
    let mut fields = split(prefix, '|');
    let first = fields.next().unwrap_or_default().trim();
    let props = fields.next();
    let header = keyword(first);
    if parent.is_empty() && !first.contains(char::is_whitespace) && props.is_none() {
        for block in BLOCKS {
            items.add(*block, "Definition");
        }
        return;
    }
    if header == "@marker"
        || ((is_clip(first) || matches!(header, "@section" | "clip:"))
            && first.contains('[')
            && !first.contains(']'))
    {
        items.points(Project, if header == "@marker" { "@" } else { "" });
        return;
    }
    if parent == "effects:" || parent.starts_with("out(") {
        if parent == "effects:"
            && !prefix.starts_with('-')
            && c.parents
                .iter()
                .any(|p| matches!(keyword(p), "@preset" | "@kit"))
        {
            items.list("out(main): out(2):");
        }
        if let Some((_, attrs)) = prefix.split_once(':') {
            let key = attrs.rsplit(',').next().unwrap_or("").trim();
            if key.contains('=') {
                items.list("dB dBTP Hz kHz s ms % 2:1");
            }
        } else {
            for effect in EffectType::BUILTINS {
                items.add(format!("{}:", effect.lane_name()), "Built-in effect");
            }
            items.add("plugin(\"id\"):", "Hosted effect");
            if props.is_none() {
                items.add(
                    "label | compression:",
                    "Label this effect for fx(label) references",
                );
            }
        }
        return;
    }
    if matches!(keyword(parent), "tempo:" | "time_signature:" | "key:") {
        items.points(Project, "@");
        return;
    }
    if matches!(keyword(parent), "gain_envelope:" | "tune:")
        && (prefix.starts_with('@') || prefix.is_empty())
    {
        if !prefix.contains(char::is_whitespace) {
            items.points(SourceTime, "@");
        } else if parent == "gain_envelope:" {
            items.list("dB % -inf");
        } else {
            items.list("amount= retune= formant= vibrato= start= length= bypass=");
        }
        if prefix.is_empty() && parent.starts_with("tune:") {
            items.list(TUNE);
        }
        return;
    }
    if parent.starts_with("- ") {
        let property = prefix
            .split_whitespace()
            .next()
            .is_some_and(|key| key.ends_with(':'));
        if !property {
            // A colon inside a tuplet belongs to its duration. Separate
            // output configurations have no performance events.
            if split(head(parent), '.').nth(1).is_none() {
                event(items, prefix, project, parent);
            }
            return;
        }
    }
    let placement = props.is_none() && (header == "clip:" || is_clip(first) && first.contains(']'));
    let owner = if placement {
        "placement"
    } else if props.is_some() || header == "->" {
        header
    } else {
        keyword(parent)
    };
    let row = props.unwrap_or_else(|| prefix.trim_start_matches("->"));
    let current = split(row, ',').last().unwrap_or_default().trim_start();
    if let Some((key, value)) = current.split_once(':') {
        value_items(
            items,
            key.trim(),
            value.trim_start(),
            owner,
            source,
            project,
        );
        return;
    }
    match owner {
        "@project" => items.list("tempo: time_signature: key: swing: swing_subdivision: export:"),
        "@section" => items.list("label:"),
        "@preset" | "@kit" => {
            if owner == "@preset" {
                items.list("source: plugin: program: file: root_note:");
            } else {
                items.list("max_voices:");
                if props.is_none() {
                    items.list("pad layer");
                }
            }
            items.list("create_from: state: bend_range: params:");
            if props.is_none() {
                items.list("effects:");
            }
        }
        "pad" => items.list("note: gain: decay: one_shot: choke:"),
        "layer" => items.list("low: high: sample:"),
        "@track" => {
            items.list("color: mute");
            if props.is_none() {
                items.list("clip: @clip");
            }
        }
        "placement" => {
            let repeated = split(row, ',')
                .any(|s| s.trim_start().starts_with("loop:") || s.trim_start().starts_with('x'));
            for key in PLACEMENT.split_whitespace() {
                if !(repeated && matches!(key, "loop:" | "x2")) {
                    items.list(key);
                }
            }
        }
        "@group" => items.list("members: link:"),
        "@bus" => {
            items.list(MIX);
            items.list("mute");
            if props.is_none() {
                items.list("effects:");
            }
        }
        "@master" => {
            items.list("vol: loudness:");
            if props.is_none() {
                items.list("effects:");
            }
        }
        "@control_source" => items.list("from: attack: release:"),
        "@control_link" => {
            items.list("from:");
            if props.is_none() {
                items.add("-> target:", "Control destination");
            }
        }
        "->" => items.list("target: formula: amount: smoothing:"),
        "tune:" => items.list(TUNE),
        "harmony:" => items.list("interval: vol: pan:"),
        "-" => {
            if split(first, '.').nth(1).is_none() {
                items.list("preset: ch: transpose:");
            }
            items.list(MIX);
        }
        "@clip" | "@pattern" | "@phrase" => {
            let previous = if props.is_some() {
                row
            } else {
                split(parent, '|').nth(1).unwrap_or("")
            };
            let property = |key: &str| {
                split(previous, ',')
                    .chain(c.siblings.iter().copied().filter(|_| props.is_none()))
                    .find_map(|s| {
                        let (k, v) = s.trim().split_once(':')?;
                        (key == k).then(|| v.trim())
                    })
            };
            let automation = property("automation").is_some();
            if automation && props.is_none() && prefix.starts_with('@') {
                if prefix.contains(char::is_whitespace) {
                    items.list("curve= curvature= tension= bezier=");
                } else {
                    items.points(Clip, "@");
                }
                return;
            }
            items.list("length: color:");
            if automation {
                items.list("step: hold mode: smoothing: amount:");
                if property("mode") == Some("lfo") {
                    if property("rate").is_none() && property("period").is_none() {
                        items.list("rate: period:");
                    }
                    items.list("phase: clock: retrigger: random: seed:");
                }
                if props.is_none() {
                    items.points(Clip, "@");
                }
            } else if property("sample").is_some() {
                items.list(MIX);
                items.list("gain: source_range: speed: stretch: reverse: invert: pitch: keep_pitch: tempo_follow: source_tempo: formant: preserve_formants: bypass_processing:");
                if props.is_none() {
                    items.list("gain_envelope: tune: harmony: warp:");
                }
            } else {
                items.list("step: sample: automation:");
                if props.is_none() {
                    items.add("- ", "Instrument or output entry");
                }
            }
        }
        _ => {}
    }
}

fn value_items(
    items: &mut Items,
    key: &str,
    value: &str,
    owner: &str,
    source: &str,
    project: Option<&Project>,
) {
    match key {
        "source" => items.list("builtin soundfont sample clap vst3 vst2 au lv2"),
        "create_from" => items.list("native(\"name\") file(\"path\")"),
        "mode" => items.list("envelope lfo recorded"),
        "phase" => items.list("deg cycles"),
        "clock" => items.list("free transport"),
        "retrigger" => items.list("off note transport"),
        "random" => items.list("fixed occurrence"),
        "rate" => items.list("Hz"),
        "smoothing" | "attack" | "release" | "decay" | "retune" | "max_move" | "stereo_offset"
        | "source_range" | "warp" => items.list("ms s"),
        "vol" | "gain" | "level" | "trim" => items.list("dB % -inf"),
        "loudness" => items.list("LUFS"),
        "transpose" | "pitch" => items.list("st st+15ct"),
        "swing" | "amount" => items.list("%"),
        "snap" => items.list("auto scale reference off"),
        "scale" => items.list("inherit"),
        "link" => items.list("move duplicate range"),
        "formula" => {
            for formula in LinkFormula::ALL {
                items.add(formula.as_str(), "Control formula");
            }
        }
        "length" | "step" | "period" | "loop" | "offset" | "fade_in" | "fade_out" | "crossfade" => {
            items.durations();
            if key == "step" {
                items.list("follow");
            }
            if key == "loop" {
                items.list("x2");
            }
            if !matches!(key, "length" | "step" | "period") {
                items.list("ms s");
            }
        }
        "routes" => {
            let route = split(value.trim_start_matches('['), ',')
                .last()
                .unwrap_or_default();
            if let Some((_, map)) = route.split_once('{') {
                let field = split(map, ',').last().unwrap_or_default().trim_start();
                if let Some((key, _)) = field.split_once(':') {
                    match key {
                        "tap" => {
                            for tap in [RouteTap::Post, RouteTap::Pre, RouteTap::PreFx] {
                                items.list(tap.keyword());
                            }
                        }
                        "scope" => items.list("all placement(name)"),
                        "level" => items.list("dB % -inf"),
                        _ => {}
                    }
                } else {
                    items.list("level: tap: pan: layout: scope: name:");
                }
            } else if route.contains(':') {
                items.list("dB % -inf {");
            } else {
                addresses::suggest(items, source, project, route.trim(), key);
            }
        }
        "automation" | "target" | "from" | "preset" | "clip" => {
            if key == "from" && owner == "@control_link" {
                items.list("cc(");
                addresses::names(items, source, &["@control_source"]);
            } else {
                addresses::suggest(items, source, project, value, key);
            }
        }
        "reverse" | "invert" | "keep_pitch" | "tempo_follow" | "preserve_formants"
        | "bypass_processing" | "one_shot" => items.list("true false"),
        _ => {}
    }
}

fn event(items: &mut Items, prefix: &str, project: Option<&Project>, parent: &str) {
    let mut parts = split(prefix, ' ').filter(|s| !s.is_empty()).peekable();
    if parts.peek().is_some_and(|s| s.starts_with('@')) {
        parts.next();
    }
    let target = parts.next();
    if target.is_none() || (!prefix.contains(' ') && !prefix.starts_with('@')) {
        if !prefix.contains(' ') {
            items.points(oc_dsl::position::PositionContext::Clip, "@");
        }
        if !prefix.starts_with('@') || prefix.contains(' ') {
            items.list("rest cc64 bend pressure poly");
            if let Some(PresetSource::Kit { pads, .. }) = project.and_then(|p| {
                let key = split(parent, '|')
                    .nth(1)?
                    .split(',')
                    .find_map(|s| s.trim().strip_prefix("preset:"))?
                    .trim();
                Some(
                    &p.presets
                        .iter()
                        .find(|preset| format_address_name(&preset.name) == key)?
                        .source,
                )
            }) {
                for pad in pads {
                    items.add(format_address_name(&pad.name), "Kit pad");
                }
            }
        }
        return;
    }
    let target = target.unwrap();
    let tail: Vec<_> = parts.collect();
    if target.starts_with("cc") || matches!(target, "bend" | "pressure" | "poly") {
        match (target, tail.len()) {
            ("bend", 0) => items.list("1st -50ct raw="),
            ("poly", 0) => items.add("60", "MIDI note"),
            ("poly", 1) | (_, 0) => items.list("127 50%"),
            _ => items.list("ch="),
        }
        return;
    }
    if tail.last().is_some_and(|s| s.starts_with("articulation=")) {
        for a in Articulation::ALL {
            items.add(a.as_token(), "Articulation");
        }
        return;
    }
    if tail.is_empty() {
        items.durations();
        items.list("1/4 q3:2 q~8th");
    }
    if target != "rest" {
        if !tail
            .iter()
            .any(|s| s.contains('=') || oc_dsl::ast::Dynamics::from_token(s).is_some())
        {
            items.list("ppp pp p mp mf f ff fff");
        }
        items.list("v= ch= articulation= bend= expression=");
    }
}
