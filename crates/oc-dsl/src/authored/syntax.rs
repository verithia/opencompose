//! Line ownership and token boundaries. No position or address parsing lives here.
use super::Project;
use crate::source_map::{ByteSpan, SourceLimits, SourceMap};
use std::collections::BTreeMap;

pub(super) const EVENT_POSITION: &str = "an explicit position such as @0 before the event";
pub(super) const EVENT_STEP: &str =
    "an explicit position such as @0 on each event instead of a fixed step";

#[derive(Debug)]
pub struct Document<'a> {
    pub project: Project,
    /// Non-fatal precision and denominator hints in source order.
    pub warnings: Vec<crate::ParseWarning>,
    pub source: SourceTree<'a>,
    /// Indexed by parser-assigned identity, independent of declaration order.
    /// Vacant locations in an owned edit session have an empty span.
    pub lines: Vec<ByteSpan>,
}

#[derive(Debug)]
pub struct SourceTree<'a> {
    pub text: &'a str,
    pub blocks: Vec<Line<'a>>,
    pub comments: Vec<ByteSpan>,
    pub map: SourceMap,
}

#[derive(Debug)]
pub struct Line<'a> {
    pub text: &'a str,
    pub span: ByteSpan,
    pub children: Vec<Line<'a>>,
}

impl Line<'_> {
    pub(super) fn token_range(&self, token: &str) -> std::ops::Range<usize> {
        let relative = span(self.text, token);
        self.span.start() + relative.start()..self.span.start() + relative.end()
    }

    /// Declaration before any unquoted property separator.
    pub fn header_range(&self) -> Option<std::ops::Range<usize>> {
        Some(self.token_range(header(self.text).ok()?.0))
    }

    /// Name and both endpoints of a parsed section. These are source token
    /// boundaries so editing one field preserves the spellings of the others.
    pub fn section_fields(&self) -> Option<[std::ops::Range<usize>; 3]> {
        let parts = split(header(self.text).ok()?.0, ' ');
        let ["@section", name, range] = parts.as_slice() else {
            return None;
        };
        let (start, end) = wrapped(range, '[', ']').ok()?.split_once(" - ")?;
        Some([
            self.token_range(name),
            self.token_range(start),
            self.token_range(end),
        ])
    }

    /// Byte range of a named declaration property, whether written in the
    /// header or on an indented line. Quoted names may contain separators.
    pub fn property_range(&self, key: &str) -> Option<std::ops::Range<usize>> {
        let (_, props) = header(self.text).ok()?;
        if let Some(value) = Fields::new(props).ok()?.take(key).ok()? {
            return Some(self.token_range(value));
        }
        self.children.iter().find_map(|child| {
            let value = Fields::new(Some(child.text)).ok()?.take(key).ok()??;
            Some(child.token_range(value))
        })
    }

    /// Edit a bare declaration flag without rewriting the other properties.
    pub fn flag_edit(&self, key: &str, enabled: bool) -> Option<(std::ops::Range<usize>, String)> {
        fn flag_range(
            line: &Line<'_>,
            fields: &str,
            key: &str,
            start: usize,
        ) -> Option<std::ops::Range<usize>> {
            let mut fields = split_tokens(fields, ',').peekable();
            let mut previous = None;
            while let Some(field) = fields.next() {
                let range = line.token_range(field);
                if field == key {
                    return Some(if let Some(end) = previous {
                        end..range.end
                    } else if let Some(next) = fields.peek() {
                        range.start..line.token_range(next).start
                    } else {
                        start..range.end
                    });
                }
                previous = Some(range.end);
            }
            None
        }

        let (head, props) = header(self.text).ok()?;
        let existing = props
            .and_then(|fields| flag_range(self, fields, key, self.token_range(head).end))
            .or_else(|| {
                self.children
                    .iter()
                    .filter(|child| child.children.is_empty())
                    .find_map(|child| flag_range(child, child.text, key, child.span.start()))
            });
        let end = self.span.end();
        match (existing, enabled) {
            (Some(range), false) => Some((range, String::new())),
            (None, true) => {
                let separator = if props.is_some() { ", " } else { " | " };
                Some((end..end, format!("{separator}{key}")))
            }
            _ => Some((end..end, String::new())),
        }
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error, serde::Serialize)]
#[error("{kind} at {span:?}")]
pub struct Diagnostic {
    pub kind: DiagnosticKind,
    pub subject: Box<SyntaxSubject>,
    pub span: ByteSpan,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error, serde::Serialize)]
pub enum DiagnosticKind {
    #[error(transparent)]
    Version(crate::version::VersionError),
    #[error("use {replacement} instead of {spelling}")]
    Removed {
        spelling: String,
        replacement: &'static str,
    },
    #[error("source limit exceeded")]
    Limit,
    #[error("invalid UTF-8 text")]
    InvalidUtf8,
    #[error("invalid UTF-16 edit range")]
    InvalidUtf16,
    #[error("invalid indentation")]
    Indentation,
    #[error("unbalanced delimiters or quote")]
    Delimiter,
    #[error("expected {0}")]
    Expected(&'static str),
    #[error("unknown property or entry {0}")]
    Unknown(String),
    #[error("duplicate {0}")]
    Duplicate(String),
    #[error("unknown {0}")]
    Unresolved(&'static str),
    #[error("invalid position or duration: {0}")]
    Position(String),
    #[error("invalid address: {0:?}")]
    Address(crate::address::AddressParseErrorKind),
    #[error("invalid public MIDI channel")]
    Channel,
    #[error("expected a clip name and pass range")]
    MissingRange,
    #[error("range end must follow its start")]
    Range,
    #[error("invalid musical step")]
    Step,
    #[error("expected exactly one positive LFO rate or musical period")]
    LfoSpeed,
    #[error("expected phase in degrees or cycles")]
    LfoPhase,
    #[error("expected a random policy with an explicit seed")]
    LfoRandom,
    #[error("invalid controller event")]
    Controller,
    #[error("invalid CC {0}")]
    CcArgument(crate::ast::ControlLinkCcArgument),
    #[error("invalid or unrepresentable loop length")]
    Loop,
    #[error("main mix fields belong on the instrument declaration")]
    MainEntry,
    #[error("an output selects one instrument port and accepts only vol, pan or routes")]
    OutputEntry,
    #[error("an empty clip needs an explicit positive length")]
    MissingExtent,
}

use DiagnosticKind as D;
pub(super) type Read<'a, T> = Result<T, Issue<'a>>;
#[derive(Debug)]
pub(super) struct Issue<'a>(pub &'a str, pub D);
impl Issue<'_> {
    pub fn locate(self, src: &str, blocks: &[Line<'_>]) -> Diagnostic {
        let span = span(src, self.0);
        let mut subject = SyntaxSubject {
            supplied: self.0.to_owned(),
            ..Default::default()
        };
        subject.locate(blocks, span);
        Diagnostic {
            subject: Box::new(subject),
            span,
            kind: self.1,
        }
    }
}
pub(super) fn expected<'a>(at: &'a str, what: &'static str) -> Issue<'a> {
    Issue(at, D::Expected(what))
}
pub(super) fn duplicate(at: &str) -> Issue<'_> {
    Issue(at, D::Duplicate(at.into()))
}

pub(super) fn span(source: &str, token: &str) -> ByteSpan {
    let start = (token.as_ptr() as usize).saturating_sub(source.as_ptr() as usize);
    ByteSpan::checked(source, start, start.saturating_add(token.len()))
        .expect("token is a source slice")
}

pub(super) fn reject(token: &str) -> Issue<'_> {
    let spelling = token
        .split([':', '=', ' ', '\t', '(', '|', '{'])
        .next()
        .unwrap_or(token);
    let replacement = match spelling {
        "@audio_clip" => "@clip with sample:",
        "@vocal_tune" => "tune: under a sample @clip",
        "@vocal_harmony" => "harmony: under a sample @clip",
        "@automation" | "automation" | "@gain_automation" | "gain_automation" => {
            "@clip with automation: and a typed target"
        }
        "playlist_rows" | "playlist_lane" => "@track with clip: placements",
        "preset" | "instrument" | "engine" | "engine_params" => {
            "- instrument | preset: name and @preset"
        }
        "channel" | "ch" => "- instrument | ch: 1",
        "port" | "pair" | "output" => "- instrument.out2 | routes: [master]",
        "effects" => "effects: under @preset, @bus or @master",
        "mix" | "vol" | "volume" | "pan" => "vol: and pan: on an instrument or output",
        "route" | "routes" | "send" => "routes: on an instrument, output or bus",
        "performance" | "events" | "hits" => "event lines under - instrument | preset: name",
        "repeat" => "loop: on a clip: placement",
        "id" => "name: on a clip: placement",
        "extends" | "patch" => "create_from: on @preset",
        "solo" => "preview solo outside the document",
        "muted" => "mute",
        "transpose" => "transpose: on the instrument declaration",
        "offset" | "loop" | "trim" | "fade_in" | "fade_out" | "take" | "take_group"
        | "stereo_offset" | "crossfade" => "clip: placement properties",
        _ => return Issue(token, D::Unknown(spelling.into())),
    };
    Issue(
        spelling,
        D::Removed {
            spelling: spelling.into(),
            replacement,
        },
    )
}

pub(super) fn scan(source: &str, limits: SourceLimits) -> Read<'_, SourceTree<'_>> {
    if let Some(excess) = limits.excess_scalar(source) {
        return Err(Issue(excess, D::Limit));
    }
    let entries = limits.max_map_entries.min(limits.max_parse_nodes);
    let mut comments = vec![];
    let mut lines = vec![];
    // CRLF contributes one empty fragment. Blank fragments have no
    // entries, and the source index owns logical line numbering.
    for raw in source.split(['\r', '\n']) {
        if raw.len() > super::MAX_LINE_BYTES {
            let limit = super::MAX_LINE_BYTES;
            return Err(Issue(
                &raw[raw.floor_char_boundary(limit)..raw.ceil_char_boundary(limit + 1)],
                D::Limit,
            ));
        }
        let mut end = raw.len();
        let mut quote = false;
        let mut escape = false;
        let mut stack = Vec::new();
        for (i, ch) in raw.char_indices() {
            if escape {
                escape = false;
                continue;
            }
            if quote && ch == '\\' {
                escape = true;
                continue;
            }
            if ch == '"' {
                quote = !quote;
                continue;
            }
            if quote {
                continue;
            }
            if raw[i..].starts_with("//") {
                end = i;
                break;
            }
            match ch {
                '(' | '[' | '{' if stack.len() >= limits.max_parse_depth => {
                    return Err(Issue(&raw[i..i + 1], D::Limit));
                }
                '(' => stack.push(')'),
                '[' => stack.push(']'),
                '{' => stack.push('}'),
                ')' | ']' | '}' if stack.pop() != Some(ch) => {
                    return Err(Issue(&raw[i..i + 1], D::Delimiter));
                }
                _ => {}
            }
        }
        let text = raw[..end].trim();
        if quote || !stack.is_empty() {
            return Err(Issue(text, D::Delimiter));
        }
        if !text.is_empty() {
            if lines.len() + comments.len() >= entries {
                return Err(Issue(text, D::Limit));
            }
            lines.push((raw.len() - raw.trim_start().len(), text));
        }
        if end < raw.len() {
            if lines.len() + comments.len() >= entries {
                return Err(Issue(&raw[end..], D::Limit));
            }
            comments.push(span(source, &raw[end..]));
        }
    }
    let map = SourceMap::new_located(source, limits).map_err(|err| Issue(err.token, D::Limit))?;
    let mut input = lines.as_slice();
    let blocks = level(source, &mut input, 0, limits.max_parse_depth.min(64))?;
    Ok(SourceTree {
        text: source,
        blocks,
        comments,
        map,
    })
}

fn level<'s>(
    src: &'s str,
    lines: &mut &[(usize, &'s str)],
    indent: usize,
    budget: usize,
) -> Read<'s, Vec<Line<'s>>> {
    let mut result = vec![];
    while let Some(&(width, text)) = lines.first() {
        if width < indent {
            break;
        }
        if width != indent {
            return Err(Issue(text, D::Indentation));
        }
        if budget == 0 {
            return Err(Issue(text, D::Limit));
        }
        *lines = &lines[1..];
        let children = match lines.first() {
            Some(&(next, _)) if next > indent => level(src, lines, next, budget - 1)?,
            _ => vec![],
        };
        result.push(Line {
            text,
            span: span(src, text),
            children,
        });
    }
    Ok(result)
}

/// The scanner has already checked pairs. Delimiters inside quotes and
/// nested maps, chords and selectors never split an enclosing property list.
pub(super) fn split(s: &str, sep: char) -> Vec<&str> {
    split_tokens(s, sep).collect()
}

pub(super) fn split_tokens(s: &str, sep: char) -> impl Iterator<Item = &str> {
    let mut quoted = false;
    let mut escape = false;
    let mut depth = 0i32;
    s.split(move |c: char| {
        if escape {
            escape = false;
            return false;
        }
        if quoted && c == '\\' {
            escape = true;
            return false;
        }
        if c == '"' {
            quoted = !quoted;
            return false;
        }
        if quoted {
            return false;
        }
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
        depth == 0 && (c == sep || (sep == ' ' && c == '\t'))
    })
    .map(str::trim)
    .filter(move |part| sep != ' ' || !part.is_empty())
}

pub(super) fn header(s: &str) -> Read<'_, (&str, Option<&str>)> {
    match split(s, '|').as_slice() {
        [head] => Ok((head, None)),
        [head, props] if !props.is_empty() => Ok((head, Some(props))),
        _ => Err(expected(s, "one property list after |")),
    }
}

pub(super) fn wrapped(s: &str, open: char, close: char) -> Read<'_, &str> {
    s.strip_prefix(open)
        .and_then(|s| s.strip_suffix(close))
        .map(str::trim)
        .ok_or_else(|| expected(s, "a delimited list"))
}
pub(super) fn list(s: &str) -> Read<'_, impl Iterator<Item = &str>> {
    let body = wrapped(s, '[', ']')?;
    Ok(split_tokens(body, ',').filter(move |_| !body.is_empty()))
}

pub(super) fn name(s: &str) -> Read<'_, String> {
    if s.starts_with('"') {
        return quoted(s);
    }
    if !s.is_empty() && crate::address::format_address_name(s) == s {
        Ok(s.to_owned())
    } else {
        Err(expected(s, "a name"))
    }
}

pub(super) fn quoted(s: &str) -> Read<'_, String> {
    serde_json::from_str::<String>(s)
        .ok()
        .filter(|v| !v.is_empty() && !v.chars().any(char::is_control))
        .ok_or_else(|| expected(s, "nonempty quoted text"))
}

pub(super) fn leaf<'s>(line: &Line<'s>) -> Read<'s, &'s str> {
    if let Some(child) = line.children.first() {
        return Err(reject(child.text));
    }
    Ok(line.text)
}

// Fixed vocabulary per owner. Even sample declarations have fewer than
// 32 properties. Parameter and expression maps use separate item budgets.
const MAX_FIELDS: usize = 32;

#[derive(Default)]
pub(super) struct Fields<'a>(BTreeMap<&'a str, Option<&'a str>>);
impl<'a> Fields<'a> {
    pub fn new(props: Option<&'a str>) -> Read<'a, Self> {
        let mut fields = Self::default();
        if let Some(props) = props {
            fields.add(props)?
        }
        Ok(fields)
    }
    pub fn add(&mut self, props: &'a str) -> Read<'a, ()> {
        for item in split_tokens(props, ',') {
            if let Some((k, v)) = item.split_once(':') {
                self.insert(k.trim(), Some(v.trim()))?;
            } else {
                self.insert(item, None)?;
            }
        }
        Ok(())
    }
    pub fn attributes(parts: &[&'a str]) -> Read<'a, Self> {
        let mut fields = Self::default();
        for &item in parts {
            let (k, v) = item.split_once('=').ok_or_else(|| reject(item))?;
            fields.insert(k, Some(v))?;
        }
        Ok(fields)
    }
    fn insert(&mut self, k: &'a str, v: Option<&'a str>) -> Read<'a, ()> {
        if k.is_empty() || v == Some("") {
            return Err(reject(k));
        }
        use std::collections::btree_map::Entry;
        let full = self.0.len() >= MAX_FIELDS;
        match self.0.entry(k) {
            Entry::Occupied(_) => Err(duplicate(k)),
            Entry::Vacant(_) if full => Err(Issue(k, D::Limit)),
            Entry::Vacant(slot) => {
                slot.insert(v);
                Ok(())
            }
        }
    }
    pub fn take(&mut self, k: &str) -> Read<'a, Option<&'a str>> {
        if let Some((token, _)) = self.0.get_key_value(k)
            && self.0[k].is_none()
        {
            return Err(expected(token, "a property value"));
        }
        Ok(self.0.remove(k).flatten())
    }
    pub fn required(&mut self, k: &'static str, at: &'a str) -> Read<'a, &'a str> {
        self.take(k)?.ok_or_else(|| expected(at, k))
    }
    pub fn get<T>(
        &mut self,
        k: &str,
        parse: impl FnOnce(&'a str) -> Read<'a, T>,
    ) -> Read<'a, Option<T>> {
        self.take(k)?.map(parse).transpose()
    }
    pub fn aliases<T>(
        &mut self,
        keys: &[&str],
        parse: impl Fn(&'a str) -> Read<'a, T>,
    ) -> Read<'a, Option<T>> {
        let mut result = None;
        for k in keys {
            if let Some(v) = self.take(k)? {
                if result.is_some() {
                    return Err(duplicate(v));
                }
                result = Some(parse(v)?);
            }
        }
        Ok(result)
    }
    pub fn flag(&mut self, k: &str) -> Read<'a, bool> {
        match self.0.remove(k) {
            Some(None) => Ok(true),
            Some(Some(v)) => Err(expected(v, "a bare flag")),
            None => Ok(false),
        }
    }
    pub fn reject_key(&self, key: &str) -> Read<'a, ()> {
        if let Some((token, _)) = self.0.get_key_value(key) {
            return Err(reject(token));
        }
        Ok(())
    }
    pub fn mapping(&mut self) -> Read<'a, Option<crate::ast::AutomationValueMapping>> {
        let Some(key) = self.0.keys().find(|s| s.starts_with("mapping(")).copied() else {
            return Ok(None);
        };
        self.flag(key)?;
        crate::parser::leaf::automation_mapping(key)
            .map(Some)
            .ok_or_else(|| expected(key, "a numeric automation mapping"))
    }
    pub fn count(&mut self) -> Read<'a, Option<&'a str>> {
        let key = self.0.keys().find(|s| s.starts_with('x')).copied();
        if let Some(key) = key {
            self.flag(key)?;
        }
        Ok(key)
    }
    pub fn finish(self) -> Read<'a, ()> {
        if let Some((key, _)) = self.0.first_key_value() {
            return Err(reject(key));
        }
        Ok(())
    }
}
impl SourceTree<'_> {
    /// Relocate OpenSynth state on a validated project. Match the preset
    /// parameter token and the typed owner together, so a comment or another
    /// parameter containing the same string is never an edit target.
    pub fn relocate_synth_states(
        &self,
        project: &Project,
        paths: &BTreeMap<String, String>,
    ) -> Result<(Project, String), String> {
        let mut next = project.clone();
        let mut text = String::with_capacity(self.text.len());
        let mut cursor = 0;
        let mut owners = next.presets.iter_mut();
        for block in &self.blocks {
            if block.text.split_whitespace().next() != Some("@preset") {
                continue;
            }
            let preset = owners.next().ok_or("Missing preset declaration")?;
            let Some(range) = block.property_range("params") else {
                continue;
            };
            let body =
                wrapped(&self.text[range], '{', '}').map_err(|_| "Invalid preset parameters")?;
            for (index, item) in split_tokens(body, ',').enumerate() {
                let Some((key, super::Value::Text(path))) = preset.params.get(index) else {
                    continue;
                };
                if key.canonical_text() != "open_synth_state_file" {
                    continue;
                }
                let Some(relative) = paths.get(path) else {
                    continue;
                };
                let token = split_tokens(item, ':')
                    .nth(1)
                    .filter(|v| quoted(v).is_ok_and(|original| &original == path))
                    .ok_or("OpenSynth state does not match the preset source")?;
                let value = span(self.text, token);
                text.push_str(&self.text[cursor..value.start()]);
                text.push_str(&serde_json::to_string(relative).map_err(|e| e.to_string())?);
                cursor = value.end();
                preset.make_mut().params[index].1 = super::Value::Text(relative.clone());
            }
        }
        if cursor == 0 || owners.next().is_some() {
            return Err("Cannot locate collected OpenSynth states in the clip source".into());
        }
        text.push_str(&self.text[cursor..]);
        Ok((next, text))
    }

    pub fn utf16_range(
        &self,
        span: ByteSpan,
    ) -> Result<crate::source_map::Utf16Range, crate::source_map::SourceMapError> {
        Ok(crate::source_map::Utf16Range {
            start: self.map.position(self.text, span.start())?,
            end: self.map.position(self.text, span.end())?,
        })
    }
}

/// Lexical owners are available even if the invalid field prevents the
/// containing definition from receiving a project identity.
#[derive(Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct SyntaxSubject {
    pub supplied: String,
    pub clip: Option<String>,
    pub entry: Option<String>,
    pub owner: Option<String>,
}

impl SyntaxSubject {
    fn locate(&mut self, blocks: &[Line], at: ByteSpan) {
        let i = blocks.partition_point(|line| line.span.start() <= at.start());
        let Some(line) = i.checked_sub(1).and_then(|i| blocks.get(i)) else {
            return;
        };
        let parts = split(line.text, ' ');
        if let [keyword, token, ..] = parts.as_slice() {
            match *keyword {
                "@clip" | "@pattern" | "@phrase" => self.clip = name(token).ok(),
                "-" => self.entry = name(split(token, '.')[0]).ok(),
                "clip:" => self.clip = name(token).ok(),
                key if key.starts_with('@')
                    && !key[1..].starts_with(|c: char| c.is_ascii_digit()) =>
                {
                    self.owner = name(token).ok()
                }
                _ => {}
            }
        }
        self.locate(&line.children, at);
    }
}
