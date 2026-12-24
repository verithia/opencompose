//! Parser: OpenCompose DSL text → AST
//!
//! Uses pest PEG grammar. Each grammar rule has a corresponding `parse_xxx` function.
//!
//! ## Adding a new grammar construct
//! 1. Add rule to grammar.pest
//! 2. Add AST type in ast.rs
//! 3. Add `parse_xxx` function here
//! 4. Wire it into the parent parse function

use std::collections::HashSet;

use pest::Parser;
use pest_derive::Parser;

use crate::address::{
    ControlTapAddress, RouteDestination, RouteEntry, RouteLevel, RouteScope, RouteTap,
};
use crate::ast::*;
use crate::error::ParseError;
use crate::position::{Position, PositionContext, parse_position_inner};
use crate::warning::{
    ParseWarning, WarningSink, finish_strict_warnings, finish_warnings, record_relative,
    take_warnings,
};

#[derive(Parser)]
#[grammar = "grammar.pest"]
struct OcpParser;

pub(crate) mod leaf;
mod source_map;

type Pair<'a> = pest::iterators::Pair<'a, Rule>;

/// Immutable project context shared while parsing position expressions.
#[derive(Clone, Default)]
struct ParseEnv {
    properties: ProjectProperties,
    warnings: WarningSink,
}

impl ParseEnv {
    fn with_warnings(properties: &ProjectProperties, warnings: WarningSink) -> Self {
        Self {
            properties: properties.clone(),
            warnings,
        }
    }

    fn properties(&self) -> Option<&ProjectProperties> {
        Some(&self.properties)
    }

    fn record(&self, base: usize, hits: Vec<crate::warning::WarningHit>) {
        record_relative(&self.warnings, base, hits);
    }

    fn tempo_at_quarter(&self, quarter: f64) -> crate::units::Rational {
        let bpm = crate::timing::ProjectClock::new(&self.properties)
            .and_then(|clock| clock.tempo_at_quarter(quarter))
            .unwrap_or(self.properties.tempo);
        crate::units::Rational::parse_decimal(&format!("{bpm}"))
            .unwrap_or_else(|_| crate::units::Rational::from_i128(120))
    }

    fn base_tempo(&self) -> crate::units::Rational {
        self.tempo_at_quarter(0.0)
    }
}

fn mark_once(
    seen: &mut HashSet<&'static str>,
    pair: &Pair,
    key: &'static str,
) -> Result<(), ParseError> {
    if !seen.insert(key) {
        let (line, col) = pair.line_col();
        return Err(ParseError::Syntax {
            line,
            col,
            message: format!("duplicate property `{key}`; write each key once"),
        });
    }
    Ok(())
}

fn source_line_col(source: &str, offset: usize) -> (usize, usize) {
    let offset = offset.min(source.len());
    let before = &source[..offset];
    let line = before.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    let col = source[line_start..offset].chars().count() + 1;
    (line, col)
}

fn pair_token_end(source: &str, pair: &Pair) -> usize {
    let span = pair.as_span();
    let text = source
        .get(span.start()..span.end())
        .unwrap_or(span.as_str());
    let trimmed = text.trim_end_matches(char::is_whitespace);
    span.start() + trimmed.len()
}

fn ensure_line_after(source: &str, end: usize, message: &str) -> Result<(), ParseError> {
    let end = end.min(source.len());
    let rest = &source[end..];
    let trimmed = rest.trim_start_matches([' ', '\t']);
    if trimmed.is_empty()
        || trimmed.starts_with('\n')
        || trimmed.starts_with('\r')
        || trimmed.starts_with("//")
    {
        return Ok(());
    }
    let offset = end + (rest.len() - trimmed.len());
    let (line, col) = source_line_col(source, offset);
    Err(ParseError::Syntax {
        line,
        col,
        message: message.to_string(),
    })
}

fn ensure_gap_newline(
    source: &str,
    left_end: usize,
    right_start: usize,
    message: &str,
) -> Result<(), ParseError> {
    let gap = source.get(left_end..right_start).unwrap_or("");
    if gap.contains('\n') || gap.contains('\r') {
        return Ok(());
    }
    let (line, col) = source_line_col(source, right_start);
    Err(ParseError::Syntax {
        line,
        col,
        message: message.to_string(),
    })
}

fn is_line_end_property_list(rule: Rule) -> bool {
    matches!(
        rule,
        Rule::project_property_list
            | Rule::track_prop_list
            | Rule::pattern_inline_props
            | Rule::preset_prop_list
            | Rule::kit_prop_list
            | Rule::bus_prop_list
            | Rule::master_prop_list
            | Rule::section_prop_list
            | Rule::audio_clip_prop_list
            | Rule::vocal_tune_prop_list
            | Rule::vocal_harmony_prop_list
            | Rule::control_source_props
            | Rule::phrase_prop_list
            | Rule::group_members_prop
            | Rule::control_link_target_body
            | Rule::mix_property_list
    )
}

fn validate_line_layout(pair: &Pair, source: &str) -> Result<(), ParseError> {
    let rule = pair.as_rule();
    if is_line_end_property_list(rule) || rule == Rule::control_link_source {
        ensure_line_after(
            source,
            pair_token_end(source, pair),
            "properties on one line must be separated by commas; write the next item on a new line",
        )?;
    }
    let children: Vec<Pair> = pair
        .clone()
        .into_inner()
        .filter(|child| child.as_rule() != Rule::EOI)
        .collect();
    match rule {
        Rule::project | Rule::project_clock => {
            for pair in children.windows(2) {
                ensure_gap_newline(
                    source,
                    pair_token_end(source, &pair[0]),
                    pair[1].as_span().start(),
                    "top-level blocks start on their own line",
                )?;
            }
        }
        Rule::project_header | Rule::project_clock_header => {
            let mut header_end = pair.as_span().start() + "@project".len();
            for child in &children {
                match child.as_rule() {
                    Rule::string_literal | Rule::project_clock_declaration => {
                        header_end = pair_token_end(source, child)
                    }
                    Rule::project_property_list => header_end = pair_token_end(source, child),
                    Rule::project_property => {
                        ensure_gap_newline(
                            source,
                            header_end,
                            child.as_span().start(),
                            "project properties start on their own line",
                        )?;
                        header_end = pair_token_end(source, child);
                    }
                    _ => {}
                }
            }
        }
        Rule::track_block => {
            let mut previous_end = None;
            for child in &children {
                match child.as_rule() {
                    Rule::track_header => previous_end = Some(pair_token_end(source, child)),
                    Rule::track_content => {
                        if let Some(end) = previous_end {
                            ensure_gap_newline(
                                source,
                                end,
                                child.as_span().start(),
                                "track content starts on its own line",
                            )?;
                        }
                        previous_end = Some(pair_token_end(source, child));
                    }
                    _ => {}
                }
            }
        }
        Rule::bus_block => {
            let mut previous_end = None;
            for child in &children {
                match child.as_rule() {
                    Rule::bus_header => previous_end = Some(pair_token_end(source, child)),
                    Rule::bus_content => {
                        if let Some(end) = previous_end {
                            ensure_gap_newline(
                                source,
                                end,
                                child.as_span().start(),
                                "bus content starts on its own line",
                            )?;
                        }
                        previous_end = Some(pair_token_end(source, child));
                    }
                    _ => {}
                }
            }
        }
        Rule::master_block => {
            let mut previous_end = pair.as_span().start() + "@master".len();
            for child in &children {
                match child.as_rule() {
                    Rule::master_prop_list => previous_end = pair_token_end(source, child),
                    Rule::master_content => {
                        ensure_gap_newline(
                            source,
                            previous_end,
                            child.as_span().start(),
                            "master content starts on its own line",
                        )?;
                        previous_end = pair_token_end(source, child);
                    }
                    _ => {}
                }
            }
        }
        Rule::preset_block => check_block_body_lines(
            source,
            &children,
            pair.as_span().start() + "@preset".len(),
            |rule| rule == Rule::preset_content,
            "preset content starts on its own line",
        )?,
        Rule::kit_block => check_block_body_lines(
            source,
            &children,
            pair.as_span().start() + "@kit".len(),
            |rule| rule == Rule::kit_content,
            "kit content starts on its own line",
        )?,
        Rule::audio_clip_block => check_block_body_lines(
            source,
            &children,
            pair.as_span().start() + "@audio_clip".len(),
            |rule| rule == Rule::audio_clip_content,
            "audio clip content starts on its own line",
        )?,
        Rule::vocal_tune_block => check_block_body_lines(
            source,
            &children,
            pair.as_span().start() + "@vocal_tune".len(),
            |rule| rule == Rule::vocal_tune_body_item,
            "vocal tune content starts on its own line",
        )?,
        Rule::vocal_harmony_block => check_block_body_lines(
            source,
            &children,
            pair.as_span().start() + "@vocal_harmony".len(),
            |rule| rule == Rule::vocal_harmony_body_item,
            "vocal harmony content starts on its own line",
        )?,
        Rule::section_block => check_block_body_lines(
            source,
            &children,
            pair.as_span().start() + "@section".len(),
            |rule| {
                matches!(
                    rule,
                    Rule::repeat_line | Rule::label_line | Rule::flags_line
                )
            },
            "section content starts on its own line",
        )?,
        Rule::control_source_block => check_block_body_lines(
            source,
            &children,
            pair.as_span().start() + "@control_source".len(),
            |rule| rule == Rule::control_source_prop,
            "control source properties start on their own line",
        )?,
        Rule::control_link_block => check_block_body_lines(
            source,
            &children,
            pair.as_span().start() + "@control_link".len(),
            |rule| rule == Rule::control_link_content,
            "control link rows start on their own line",
        )?,
        Rule::pattern_def_block => check_block_body_lines(
            source,
            &children,
            pair.as_span().start() + "@pattern".len(),
            |rule| rule == Rule::pattern_def_content,
            "pattern content starts on its own line",
        )?,
        Rule::phrase_block => {
            let mut previous_end = None;
            let mut previous_body = None;
            for child in &children {
                match child.as_rule() {
                    Rule::phrase_header => previous_end = Some(pair_token_end(source, child)),
                    Rule::phrase_prop | Rule::phrase_event => {
                        if let Some(end) = previous_end {
                            let allow_same_line = child.as_rule() == Rule::phrase_event
                                && previous_body == Some(Rule::phrase_event);
                            if !allow_same_line {
                                ensure_gap_newline(
                                    source,
                                    end,
                                    child.as_span().start(),
                                    "phrase content starts on its own line",
                                )?;
                            }
                        }
                        previous_body = Some(child.as_rule());
                        previous_end = Some(pair_token_end(source, child));
                    }
                    _ => {}
                }
            }
        }
        Rule::pattern_block => {
            let mut previous_end = None;
            for child in &children {
                match child.as_rule() {
                    Rule::pattern_header => previous_end = Some(pair_token_end(source, child)),
                    Rule::pattern_event => {
                        if let Some(end) = previous_end {
                            ensure_gap_newline(
                                source,
                                end,
                                child.as_span().start(),
                                "pattern hits start on their own line",
                            )?;
                        }
                        previous_end = Some(pair_token_end(source, child));
                    }
                    _ => {}
                }
            }
        }
        Rule::audio_clip_gain_envelope_prop => {
            let mut previous_end = pair.as_span().start() + "gain_envelope:".len();
            for child in &children {
                if child.as_rule() == Rule::gain_envelope_point_line {
                    ensure_gap_newline(
                        source,
                        previous_end,
                        child.as_span().start(),
                        "envelope points start on their own line",
                    )?;
                    previous_end = pair_token_end(source, child);
                }
            }
        }
        _ => {}
    }
    for child in &children {
        validate_line_layout(child, source)?;
    }
    Ok(())
}

fn check_block_body_lines(
    source: &str,
    children: &[Pair],
    mut header_end: usize,
    is_body: impl Fn(Rule) -> bool,
    message: &str,
) -> Result<(), ParseError> {
    for child in children {
        if is_body(child.as_rule()) {
            ensure_gap_newline(source, header_end, child.as_span().start(), message)?;
        }
        header_end = pair_token_end(source, child);
    }
    Ok(())
}

fn located_position_error(
    line: usize,
    col: usize,
    text: &str,
    error: crate::position::PositionError,
) -> ParseError {
    let limit = error.offset.min(text.len());
    let offset_chars = text[..limit].chars().count();
    ParseError::Syntax {
        line,
        col: col + offset_chars,
        message: error.message,
    }
}

fn parse_position_expr_pair(
    pair: &Pair,
    context: PositionContext,
    env: Option<&ParseEnv>,
) -> Result<Position, ParseError> {
    let (line, col) = pair.line_col();
    let text = pair.as_str();
    let mut hits = Vec::new();
    let position =
        parse_position_inner(text, context, env.and_then(ParseEnv::properties), &mut hits)
            .map_err(|error| located_position_error(line, col, text, error))?;
    if let Some(env) = env {
        env.record(pair.as_span().start(), hits);
    }
    Ok(position)
}

fn parse_note_position_pair(pair: &Pair, env: &ParseEnv) -> Result<Position, ParseError> {
    let (line, col) = pair.line_col();
    let text = pair.as_str();
    let expr = text.strip_prefix('@').unwrap_or(text);
    let mut hits = Vec::new();
    let position = parse_position_inner(expr, PositionContext::Clip, env.properties(), &mut hits)
        .map_err(|error| located_position_error(line, col + 1, expr, error))?;
    let base = pair.as_span().start() + usize::from(text.starts_with('@'));
    env.record(base, hits);
    Ok(position)
}

fn parse_time_range(pair: &Pair, env: &ParseEnv) -> Result<TimeRange, ParseError> {
    let (line, col) = pair.line_col();
    let raw = pair.as_str();
    let body = raw
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(raw);
    let bracket = usize::from(raw.starts_with('['));
    let body_col = col + bracket;
    let mut hits = Vec::new();
    let (start, end) =
        crate::position::parse_position_range_inner(body, env.properties(), &mut hits)
            .map_err(|error| located_position_error(line, body_col, body, error))?;
    env.record(pair.as_span().start() + bracket, hits);
    Ok(TimeRange { start, end })
}

fn parse_time_range_pair(pair: Pair, env: &ParseEnv) -> Result<TimeRange, ParseError> {
    parse_time_range(&pair, env)
}

/// Locate an address parse failure inside one compound-atomic token. Address
/// tokens cannot contain a newline, so only the column advances.
fn located_address_error(pair: &Pair, error: crate::address::AddressParseError) -> ParseError {
    let (line, col) = pair.line_col();
    let raw = pair.as_str();
    let offset = error.byte_offset.min(raw.len());
    let offset = if raw.is_char_boundary(offset) {
        offset
    } else {
        let mut next = offset;
        while next < raw.len() && !raw.is_char_boundary(next) {
            next += 1;
        }
        next
    };
    let col = col + raw[..offset].chars().count();
    ParseError::Syntax {
        line,
        col,
        message: error.message,
    }
}

fn child_address_pair<'a>(pair: &Pair<'a>) -> Option<Pair<'a>> {
    if pair.as_rule() == Rule::address {
        return Some(pair.clone());
    }
    pair.clone()
        .into_inner()
        .find(|child| child.as_rule() == Rule::address)
}

fn parse_address_from(pair: &Pair) -> Result<crate::address::Address, ParseError> {
    let address = child_address_pair(pair).unwrap_or_else(|| pair.clone());
    crate::address::parse_address(address.as_str())
        .map_err(|error| located_address_error(&address, error))
}

fn parse_route_destination_from(
    pair: &Pair,
) -> Result<crate::address::RouteDestination, ParseError> {
    let destination = if pair.as_rule() == Rule::route_destination {
        pair.clone()
    } else {
        pair.clone()
            .into_inner()
            .find(|child| child.as_rule() == Rule::route_destination)
            .unwrap_or_else(|| pair.clone())
    };
    crate::address::parse_route_destination(destination.as_str())
        .map_err(|error| located_address_error(&destination, error))
}

/// Whether a complete parameter key can be written without escaping in DSL.
pub fn is_parameter_key(key: &str) -> bool {
    OcpParser::parse(Rule::param_key, key)
        .ok()
        .and_then(|mut pairs| pairs.next())
        .is_some_and(|pair| pair.as_str() == key)
}

/// Parse an OpenCompose DSL source string into a Project AST.
pub fn parse(source: &str) -> Result<Project, ParseError> {
    let pairs = OcpParser::parse(Rule::project, source).map_err(|error| refuse(source, &error))?;

    let project_pair = pairs.into_iter().next().unwrap();
    parse_project_with_map(project_pair, None, None, source)
}

/// Read the opening properties and clock changes from a score or clip document.
/// The body is not parsed, so track and media references do not need to resolve.
pub fn parse_project_clock(
    source: &str,
    limits: crate::source_map::SourceLimits,
) -> Result<ProjectProperties, crate::source_map::DocumentParseError> {
    use crate::source_map::SourceMapError;

    if source.len() > limits.max_source_bytes() {
        return Err(SourceMapError::SourceLimit.into());
    }
    // An authored clip document can place its header after another declaration.
    let mut offset = 0;
    let mut header = None;
    for line in source.split_inclusive(['\r', '\n']) {
        if line
            .trim_start()
            .strip_prefix("@project")
            .is_some_and(|rest| {
                rest.is_empty()
                    || rest.starts_with(|ch: char| ch.is_whitespace() || matches!(ch, '|' | '"'))
                    || rest.starts_with("//")
            })
            && header.replace(offset).is_some()
        {
            let (line, col) = source_line_col(source, offset);
            return Err(ParseError::Syntax {
                line,
                col,
                message: "duplicate project header".into(),
            }
            .into());
        }
        offset += line.len();
    }
    let source = &source[header.unwrap_or(0)..];
    let mut pairs =
        OcpParser::parse(Rule::project_clock, source).map_err(|error| refuse(source, &error))?;
    let pair = pairs.next().unwrap();
    source_map::check_tree(pair.clone(), limits)?;
    if let Some(header) = pair
        .clone()
        .into_inner()
        .find(|part| part.as_rule() == Rule::project_clock_header)
    {
        ensure_line_after(
            source,
            pair_token_end(source, &header),
            "top-level blocks start on their own line",
        )?;
        for meter in header
            .into_inner()
            .flatten()
            .filter(|part| part.as_rule() == Rule::time_signature)
        {
            if meter
                .clone()
                .into_inner()
                .any(|part| part.as_str().parse::<u8>().is_err())
            {
                return Err(unsupported(meter, "invalid time signature".into()).into());
            }
        }
    }
    let properties = parse_project_with_map(pair.clone(), None, None, source)?.properties;
    crate::timing::ProjectClock::new(&properties).map_err(|error| unsupported(pair, error))?;
    Ok(properties)
}

/// Parse a project and return its non-fatal authoring warnings alongside it.
pub fn parse_with_warnings(source: &str) -> Result<(Project, Vec<ParseWarning>), ParseError> {
    let pairs = OcpParser::parse(Rule::project, source).map_err(|error| refuse(source, &error))?;
    let project_pair = pairs.into_iter().next().unwrap();
    let sink = WarningSink::default();
    let project = parse_project_with_map(project_pair, None, Some(sink.clone()), source)?;
    Ok((project, finish_warnings(source, take_warnings(&sink))))
}

/// Parse a project with the full handwritten authoring-limit warning set.
pub fn parse_with_authoring_warnings(
    source: &str,
) -> Result<(Project, Vec<ParseWarning>), ParseError> {
    let pairs = OcpParser::parse(Rule::project, source).map_err(|error| refuse(source, &error))?;
    let project_pair = pairs.into_iter().next().unwrap();
    let sink = WarningSink::default();
    let project = parse_project_with_map(project_pair, None, Some(sink.clone()), source)?;
    Ok((
        project,
        finish_strict_warnings(source, take_warnings(&sink)),
    ))
}

/// Parse an immutable source snapshot with bounded, occurrence-specific locations.
pub fn parse_document(
    source: &str,
    limits: crate::source_map::SourceLimits,
) -> Result<crate::source_map::ParsedDocument, crate::source_map::DocumentParseError> {
    let mut recorder = source_map::Recorder::new(source, limits)?;
    let pairs = OcpParser::parse(Rule::project, source).map_err(|error| refuse(source, &error))?;
    let pair = pairs.into_iter().next().unwrap();
    source_map::check_tree(pair.clone(), limits)?;
    let sink = WarningSink::default();
    let project = parse_project_with_map(pair, Some(&mut recorder), Some(sink.clone()), source)?;
    Ok(crate::source_map::ParsedDocument::new(
        project,
        source,
        recorder.finish()?,
        take_warnings(&sink),
    )?)
}

/// Rewrite native state paths without touching comments or other strings.
pub fn rewrite_synth_state_paths(
    source: &str,
    paths: &std::collections::BTreeMap<String, String>,
) -> Result<String, ParseError> {
    let pairs = OcpParser::parse(Rule::project, source).map_err(|error| refuse(source, &error))?;
    let mut changes = Vec::new();
    let parameters = pairs
        .flatten()
        .filter(|pair| {
            matches!(
                pair.as_rule(),
                Rule::preset_params_line | Rule::engine_params_line
            )
        })
        .flat_map(|pair| pair.into_inner().flatten())
        .filter(|pair| pair.as_rule() == Rule::key_value_pair);
    for pair in parameters {
        let mut parts = pair.into_inner();
        let key = parts.next().unwrap();
        let value = parts.next().unwrap();
        if key.as_str() == "open_synth_state_file"
            && let ParamValue::String(path) = parse_param_value(value.clone())
            && let Some(new) = paths.get(&path)
        {
            let span = value.as_span();
            changes.push((span.start()..span.end(), new));
        }
    }
    let mut result = source.to_string();
    for (range, path) in changes.into_iter().rev() {
        result.replace_range(range, &format!("\"{path}\""));
    }
    Ok(result)
}

/// Update only the authored picture clock field, retaining the rest of the source.
pub fn rewrite_picture_clock(
    source: &str,
    clock: Option<&crate::timecode::PictureClock>,
) -> Result<String, ParseError> {
    let mut parsed =
        OcpParser::parse(Rule::project, source).map_err(|error| refuse(source, &error))?;
    let mut blocks = parsed.next().unwrap().into_inner();
    let header = blocks
        .find(|pair| pair.as_rule() == Rule::project_header)
        .unwrap();
    let existing = header
        .into_inner()
        .flatten()
        .find(|pair| pair.as_rule() == Rule::picture_clock_prop);
    let mut next = source.to_owned();
    if let Some(property) = existing {
        let span = property.as_span();
        let text = clock
            .map(crate::serializer::picture_clock_property)
            .unwrap_or_default();
        next.replace_range(span.start()..span.end(), &text);
    } else if let Some(clock) = clock {
        // Insert after the header's trailing trivia so an inline comment stays
        // next to the property it describes.
        let at = blocks
            .next()
            .map_or(source.len(), |pair| pair.as_span().start());
        let newline = if source.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let separator = if source[..at].ends_with(['\r', '\n']) {
            ""
        } else {
            newline
        };
        let property = crate::serializer::picture_clock_property(clock);
        next.insert_str(at, &format!("{separator}  {property}{newline}"));
    }
    Ok(next)
}

/// Turn a pest failure into a parse error. A line of block content cannot start
/// a top-level block, so pest reports the keyword it wanted instead; the refusal
/// names the block that has to hold the line.
fn refuse(source: &str, error: &pest::error::Error<Rule>) -> ParseError {
    let (line, col) = match error.line_col {
        pest::error::LineColLocation::Pos((line, col)) => (line, col),
        pest::error::LineColLocation::Span((line, col), _) => (line, col),
    };
    if let Some((space_col, message)) = point_position_space_diagnostic(source, line) {
        return ParseError::Syntax {
            line,
            col: space_col,
            message,
        };
    }
    if let Some((near_col, message)) = near_miss_unit_diagnostic(source, line, col) {
        return ParseError::Syntax {
            line,
            col: near_col,
            message,
        };
    }
    if let Some(text) = source.split(['\n', '\r']).nth(line.saturating_sub(1))
        && text.trim_start().starts_with("- plugin:")
    {
        return ParseError::Syntax {
            line,
            col,
            message: "hosted effects are written `plugin(\"id\")`, not `plugin:\"id\"`".into(),
        };
    }
    let message = misplaced_block_content(source, line, col)
        .unwrap_or_else(|| error.variant.message().to_string());
    ParseError::Syntax { line, col, message }
}

fn refused_loudness_error(prop: &Pair) -> ParseError {
    let (line, start_col) = prop.line_col();
    let text = prop.as_str();
    let rest = text.strip_prefix("loudness:").unwrap_or(text);
    let trimmed = rest.trim_start();
    let value_offset = text.find(trimmed).unwrap_or(text.len());
    let col = start_col + text[..value_offset].chars().count();
    let value = trimmed.trim_end();
    let reversed: Vec<char> = value.chars().rev().take(4).collect();
    let suffix: String = reversed.into_iter().rev().collect();
    let message = if let Some(number) = value.strip_suffix("dB") {
        format!(
            "loudness uses `LUFS`, not dB; write `{}LUFS`",
            number.trim()
        )
    } else if value.chars().count() >= 4 && suffix.eq_ignore_ascii_case("lufs") {
        let number: String = value.chars().take(value.chars().count() - 4).collect();
        format!(
            "loudness unit is `LUFS` (case-sensitive); write `{}LUFS`",
            number.trim()
        )
    } else {
        "loudness uses `LUFS`, for example `-14LUFS`".to_string()
    };
    ParseError::Syntax { line, col, message }
}

fn refused_audio_clip_muted_error(prop: &Pair) -> ParseError {
    let (line, col) = prop.line_col();
    ParseError::Syntax {
        line,
        col,
        message: "audio clips use the `mute` flag, not `muted:`".into(),
    }
}

/// A point position split by spaces cannot be re-read as one token; give the
/// same no-spaces refusal the range parser uses.
fn point_position_space_diagnostic(source: &str, line: usize) -> Option<(usize, String)> {
    let text = source.split(['\n', '\r']).nth(line.checked_sub(1)?)?;
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut in_string = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            if byte == b'\\' {
                index += 2;
                continue;
            }
            if byte == b'"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        if byte == b'"' {
            in_string = true;
            index += 1;
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'/') {
            break;
        }
        if byte == b'@'
            && bytes
                .get(index + 1)
                .is_some_and(|next| next.is_ascii_digit() || *next == b'(')
        {
            let group_start = index;
            let mut cursor = index + 1;
            let mut first_end = cursor;
            while first_end < bytes.len()
                && !bytes[first_end].is_ascii_whitespace()
                && !matches!(bytes[first_end], b',' | b']' | b'|' | b'=')
            {
                first_end += 1;
            }
            let mut parts = vec![&text[group_start..first_end]];
            cursor = first_end;
            let mut first_gap = None;
            loop {
                let whitespace_start = cursor;
                while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t') {
                    cursor += 1;
                }
                if cursor == whitespace_start || cursor >= bytes.len() {
                    break;
                }
                let previous = parts.last().copied().unwrap_or("");
                let previous_ends_operator = previous
                    .chars()
                    .last()
                    .is_some_and(|ch| matches!(ch, '+' | '-' | '*' | '/'));
                let next = text[cursor..].chars().next()?;
                let next_starts_operator = matches!(next, '+' | '-' | '*' | '/');
                if !previous_ends_operator && !next_starts_operator {
                    break;
                }
                if first_gap.is_none() {
                    first_gap = Some(whitespace_start);
                }
                let token_start = cursor;
                while cursor < bytes.len()
                    && !bytes[cursor].is_ascii_whitespace()
                    && !matches!(bytes[cursor], b',' | b']' | b'|' | b'=')
                {
                    cursor += 1;
                }
                parts.push(&text[token_start..cursor]);
            }
            if parts.len() > 1 {
                let suggestion = parts.join("");
                let col = text[..first_gap.unwrap_or(group_start)].chars().count() + 1;
                return Some((
                    col,
                    format!("a position expression contains no spaces; write `{suggestion}`"),
                ));
            }
            index = first_end;
            continue;
        }
        index += 1;
    }
    None
}

/// Turn common unit-spelling near misses into the quoted rewrite hint from the
/// unit vocabulary instead of a generic PEG expectation.
fn near_miss_unit_diagnostic(
    source: &str,
    line: usize,
    error_col: usize,
) -> Option<(usize, String)> {
    let text = source.split(['\n', '\r']).nth(line.checked_sub(1)?)?;
    let bytes = text.as_bytes();
    let mut candidates: Vec<(usize, usize, String)> = Vec::new();
    let mut index = 0;
    let mut in_string = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            if byte == b'\\' {
                index += 2;
                continue;
            }
            if byte == b'"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        if byte == b'"' {
            in_string = true;
            index += 1;
            continue;
        }
        if byte == b'/' && bytes.get(index + 1) == Some(&b'/') {
            break;
        }
        let number_start = index;
        if matches!(byte, b'+' | b'-') {
            index += 1;
        }
        let digits_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == digits_start {
            // Standalone near-miss word token.
            if byte.is_ascii_alphabetic() {
                let word_start = index;
                while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
                    index += 1;
                }
                let word = &text[word_start..index];
                if let Some(suggestion) = crate::units::near_miss_suggestion(word)
                    && suggestion != word
                {
                    let col = text[..word_start].chars().count() + 1;
                    candidates.push((
                        col,
                        index,
                        format!("unknown unit `{word}`; write `{suggestion}`"),
                    ));
                }
                continue;
            }
            index += 1;
            continue;
        }
        if bytes.get(index) == Some(&b'.') {
            index += 1;
            while index < bytes.len() && bytes[index].is_ascii_digit() {
                index += 1;
            }
        }
        let number = &text[number_start..index];
        if index < bytes.len() && bytes[index].is_ascii_alphabetic() {
            let unit_start = index;
            while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
                index += 1;
            }
            let unit = &text[unit_start..index];
            let col = text[..unit_start].chars().count() + 1;
            if unit.eq_ignore_ascii_case("bpm") {
                let bare = number.trim_start_matches(['+', '-']);
                let sign = if number.starts_with('-') { "-" } else { "" };
                let _ = bare;
                candidates.push((
                    col,
                    index,
                    format!(
                        "tempo is a bare number; write `{sign}{}`",
                        number.trim_start_matches(['+', '-'])
                    ),
                ));
                continue;
            }
            if let Some(suggestion) = crate::units::near_miss_suggestion(unit)
                && suggestion != unit
            {
                candidates.push((
                    col,
                    index,
                    format!("unknown unit `{unit}`; write `{number}{suggestion}`"),
                ));
            }
        }
    }
    candidates
        .into_iter()
        .min_by_key(|(col, end, _)| {
            if error_col < *col {
                col - error_col
            } else if error_col > *end {
                error_col - end
            } else {
                0
            }
        })
        .map(|(col, _, message)| (col, message))
}

/// Rules that only appear inside a block, so a line writing one at the project
/// level cannot start a block.
const BLOCK_CONTENT_TOKENS: [&str; 9] = [
    "@phrase",
    "mix:",
    "effects:",
    "automation:",
    "gain_automation:",
    "clip:",
    "performance:",
    "engine_params:",
    "route:",
];

/// Sentence for block content written at the project level, or `None` when the
/// failure is a different one and pest's own message is the accurate one.
fn misplaced_block_content(source: &str, line: usize, col: usize) -> Option<String> {
    let text = source.lines().nth(line.checked_sub(1)?)?;
    let trimmed = text.trim_start();
    let token = trimmed.split_whitespace().next()?;
    let subject = if token == "@pattern" {
        // A definition carries neither a time range nor a repeat count, so a
        // failure on `[` or `xN` is the inline drum form, which needs a track.
        if !is_inline_drum_pattern(text, col) {
            return None;
        }
        "an inline drum pattern".to_string()
    } else if BLOCK_CONTENT_TOKENS.contains(&token) {
        // The failure has to sit on the first token of the line, where `@`
        // counts as one character.
        if col.saturating_sub(1) > text.len() - trimmed.len() + 1 {
            return None;
        }
        format!("`{token}`")
    } else {
        return None;
    };

    // A block header is `@` plus a keyword; a note position is `@` plus a digit.
    let is_header = |text: &str| {
        text.trim_start()
            .chars()
            .nth(1)
            .is_some_and(|c| c.is_alphanumeric())
    };
    let last_header = source
        .lines()
        .take(line - 1)
        .filter(|text| text.trim_start().starts_with('@') && is_header(text))
        .last();
    if last_header.is_some_and(|text| text.trim_start().starts_with("@track")) {
        // The track is still open, so pest already reported the real problem.
        return None;
    }
    Some(format!(
        "{subject} is track content, not a block: write it inside its `@track` \
         block, above the next `@` keyword; line {line} is outside every open block"
    ))
}

/// `@pattern name [range]` or `@pattern name xN` at the failure position is the
/// inline drum form, which only a track accepts.
fn is_inline_drum_pattern(text: &str, col: usize) -> bool {
    text.trim_start().starts_with("@pattern")
        && matches!(
            text.chars().nth(col.saturating_sub(1)),
            Some('[') | Some('x')
        )
}

// ============================================================================
// Top-level
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProjectAnchor {
    Tempo,
    TimeSignature,
    Key,
}

fn unwrap_project_property(pair: Pair) -> Pair {
    let mut current = pair;
    while current.as_rule() == Rule::project_property {
        current = current
            .into_inner()
            .next()
            .expect("project property wraps one rule");
    }
    current
}

fn project_point_parts(pair: Pair) -> (Pair, Pair) {
    let mut position = None;
    let mut value = None;
    for child in pair.into_inner() {
        match child.as_rule() {
            Rule::at_sign => {}
            Rule::position_expr => position = Some(child),
            _ => value = Some(child),
        }
    }
    (
        position.expect("point position"),
        value.expect("point value"),
    )
}

fn explain_point_value_mismatch(anchor: ProjectAnchor, value: &Pair) -> String {
    let expected = match anchor {
        ProjectAnchor::Tempo => "a bare number",
        ProjectAnchor::TimeSignature => "a meter like 7/8",
        ProjectAnchor::Key => "a key like F major",
    };
    format!(
        "this position line expects {expected}, found `{}`",
        value.as_str()
    )
}

fn parse_project_point_position(
    position: &Pair,
    props: &ProjectProperties,
    warnings: &WarningSink,
) -> Result<Position, ParseError> {
    let snapshot = ParseEnv::with_warnings(props, warnings.clone());
    parse_position_expr_pair(position, PositionContext::Project, Some(&snapshot))
}

fn parse_project_with_map(
    pair: Pair,
    mut recorder: Option<&mut source_map::Recorder<'_>>,
    sink: Option<WarningSink>,
    source: &str,
) -> Result<Project, ParseError> {
    validate_line_layout(&pair, source)?;
    let mut name = None;
    let mut ocp_version = None;
    let mut properties = ProjectProperties::default();
    let warning_sink = sink.unwrap_or_default();
    let mut env = ParseEnv::with_warnings(&properties, warning_sink.clone());
    let mut tracks = Vec::new();
    let mut buses = Vec::new();
    let mut master = None;
    let mut sections = Vec::new();
    let mut markers = Vec::new();
    let mut groups = Vec::new();

    let mut presets = Vec::new();
    let mut named_patterns = Vec::new();
    let mut audio_clips = Vec::new();
    let mut vocal_tunes = Vec::new();
    let mut vocal_harmonies = Vec::new();
    let mut control_sources = Vec::new();
    let mut control_links = Vec::new();

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::version_line => {
                if let Some(map) = recorder.as_deref_mut() {
                    map.version(&inner);
                }
                if let Some(sl) = inner.into_inner().next() {
                    ocp_version = Some(parse_string_literal(sl));
                }
            }
            Rule::project_header | Rule::project_clock_header => {
                if let Some(map) = recorder.as_deref_mut() {
                    map.project_header(&inner);
                }
                let mut property_pairs = Vec::new();
                for h in inner.into_inner() {
                    match h.as_rule() {
                        Rule::string_literal => {
                            name = Some(parse_string_literal(h));
                        }
                        Rule::project_property_list => {
                            for item in h.into_inner() {
                                property_pairs.push(unwrap_project_property(item));
                            }
                        }
                        Rule::project_property => {
                            if let Some(item) = h.into_inner().next() {
                                property_pairs.push(unwrap_project_property(item));
                            }
                        }
                        _ => {}
                    }
                }
                for property in &property_pairs {
                    if property.as_rule() == Rule::refused_bare_key_prop {
                        let (line, start_col) = property.line_col();
                        let raw = property.as_str();
                        let value = raw.strip_prefix("key:").unwrap_or(raw).trim();
                        if value.is_empty() {
                            return Err(ParseError::Syntax {
                                line,
                                col: start_col,
                                message: "a bare `key:` needs key change lines".into(),
                            });
                        }
                        let value_offset = raw.find(value).unwrap_or(0);
                        return Err(ParseError::Syntax {
                            line,
                            col: start_col + raw[..value_offset].chars().count(),
                            message: format!(
                                "invalid key signature `{value}`; write a note name, accidental and mode, for example `C major`"
                            ),
                        });
                    }
                }
                let mut project_seen = HashSet::new();
                for property in &property_pairs {
                    let key = match property.as_rule() {
                        Rule::tempo_prop => Some("tempo"),
                        Rule::time_sig_prop => Some("time_signature"),
                        Rule::key_prop | Rule::key_map_header => Some("key"),
                        Rule::swing_prop => Some("swing"),
                        Rule::swing_subdivision_prop => Some("swing_subdivision"),
                        Rule::solo_mode_prop => Some("solo_mode"),
                        Rule::mpe_prop => Some("mpe"),
                        Rule::export_prop => Some("export"),
                        Rule::live_resample_prop => Some("live_resample"),
                        Rule::automation_normalization_prop => Some("automation_normalization"),
                        Rule::picture_clock_prop => Some("picture_clock"),
                        Rule::playlist_rows_prop => Some("playlist_rows"),
                        Rule::project_point_line => None,
                        _ => None,
                    };
                    if let Some(key) = key {
                        mark_once(&mut project_seen, property, key)?;
                    }
                }
                // Meter properties feed every other position expression, so
                // resolve the base meter and meter change lines first.
                let mut meter_anchor = None;
                for property in &property_pairs {
                    match property.as_rule() {
                        Rule::time_sig_prop => {
                            parse_project_property(
                                property.clone(),
                                &mut properties,
                                &warning_sink,
                            )?;
                            meter_anchor = Some(ProjectAnchor::TimeSignature);
                        }
                        Rule::tempo_prop => meter_anchor = Some(ProjectAnchor::Tempo),
                        Rule::key_prop | Rule::key_map_header => {
                            meter_anchor = Some(ProjectAnchor::Key)
                        }
                        Rule::project_point_line => {
                            let (line, col) = property.line_col();
                            let Some(anchor) = meter_anchor else {
                                return Err(ParseError::Syntax {
                                    line,
                                    col,
                                    message: "a position line must directly follow its tempo:, time_signature: or key: start value or siblings"
                                        .into(),
                                });
                            };
                            if anchor != ProjectAnchor::TimeSignature {
                                continue;
                            }
                            let (position, value) = project_point_parts(property.clone());
                            if value.as_rule() != Rule::time_signature {
                                return Err(ParseError::Syntax {
                                    line,
                                    col,
                                    message: explain_point_value_mismatch(anchor, &value),
                                });
                            }
                            let pos = parse_project_point_position(
                                &position,
                                &properties,
                                &warning_sink,
                            )?;
                            let ts = parse_time_signature(value);
                            properties.time_sig_map.push(TimeSigPoint {
                                position: pos,
                                numerator: ts.numerator,
                                denominator: ts.denominator,
                            });
                        }
                        _ => meter_anchor = None,
                    }
                }
                let mut anchor = None;
                for property in &property_pairs {
                    match property.as_rule() {
                        Rule::tempo_prop => {
                            anchor = Some(ProjectAnchor::Tempo);
                            parse_project_property(
                                property.clone(),
                                &mut properties,
                                &warning_sink,
                            )?;
                        }
                        Rule::time_sig_prop => {
                            anchor = Some(ProjectAnchor::TimeSignature);
                        }
                        Rule::key_map_header => {
                            anchor = Some(ProjectAnchor::Key);
                        }
                        Rule::key_prop => {
                            anchor = Some(ProjectAnchor::Key);
                            parse_project_property(
                                property.clone(),
                                &mut properties,
                                &warning_sink,
                            )?;
                        }
                        Rule::project_point_line => {
                            let (line, col) = property.line_col();
                            let Some(anchor) = anchor else {
                                return Err(ParseError::Syntax {
                                    line,
                                    col,
                                    message: "a position line must directly follow its tempo:, time_signature: or key: start value or siblings"
                                        .into(),
                                });
                            };
                            let (position, value) = project_point_parts(property.clone());
                            match anchor {
                                ProjectAnchor::TimeSignature => {
                                    if value.as_rule() != Rule::time_signature {
                                        return Err(ParseError::Syntax {
                                            line,
                                            col,
                                            message: explain_point_value_mismatch(anchor, &value),
                                        });
                                    }
                                }
                                ProjectAnchor::Tempo => {
                                    if value.as_rule() != Rule::tempo_point_value {
                                        return Err(ParseError::Syntax {
                                            line,
                                            col,
                                            message: explain_point_value_mismatch(anchor, &value),
                                        });
                                    }
                                    let pos = parse_project_point_position(
                                        &position,
                                        &properties,
                                        &warning_sink,
                                    )?;
                                    let raw = value.as_str().trim();
                                    if raw.contains("bpm") {
                                        return Err(ParseError::Syntax {
                                            line,
                                            col,
                                            message: format!(
                                                "tempo changes take a bare number; write `{}` without `bpm`",
                                                raw.trim_end_matches("bpm").trim()
                                            ),
                                        });
                                    }
                                    let bpm =
                                        raw.parse::<f64>().map_err(|_| ParseError::Syntax {
                                            line,
                                            col,
                                            message: "tempo change expects a number".into(),
                                        })?;
                                    properties.tempo_map.push(TempoPoint {
                                        position: pos,
                                        offset_quarters: 0.0,
                                        bpm,
                                    });
                                }
                                ProjectAnchor::Key => {
                                    if value.as_rule() != Rule::key_signature {
                                        return Err(ParseError::Syntax {
                                            line,
                                            col,
                                            message: explain_point_value_mismatch(anchor, &value),
                                        });
                                    }
                                    let pos = parse_project_point_position(
                                        &position,
                                        &properties,
                                        &warning_sink,
                                    )?;
                                    let key = parse_key_signature(value);
                                    properties.key_map.push(KeyPoint { position: pos, key });
                                }
                            }
                        }
                        _ => {
                            anchor = None;
                            parse_project_property(
                                property.clone(),
                                &mut properties,
                                &warning_sink,
                            )?;
                        }
                    }
                }
                env = ParseEnv::with_warnings(&properties, warning_sink.clone());
            }
            Rule::top_level_block => {
                let block = inner.into_inner().next().unwrap();
                if let Some(map) = recorder.as_deref_mut() {
                    use crate::source_map::SourceOwner;
                    let owner = match block.as_rule() {
                        Rule::control_link_block => {
                            Some(SourceOwner::ControlLink(control_links.len()))
                        }
                        Rule::control_source_block => {
                            Some(SourceOwner::ControlSource(control_sources.len()))
                        }
                        Rule::audio_clip_block => Some(SourceOwner::AudioClip(audio_clips.len())),
                        Rule::vocal_tune_block => Some(SourceOwner::VocalTune(vocal_tunes.len())),
                        Rule::vocal_harmony_block => {
                            Some(SourceOwner::VocalHarmony(vocal_harmonies.len()))
                        }
                        Rule::kit_block | Rule::preset_block => {
                            Some(SourceOwner::Preset(presets.len()))
                        }
                        Rule::pattern_def_block => Some(SourceOwner::Pattern(named_patterns.len())),
                        Rule::track_block => Some(SourceOwner::Track(tracks.len())),
                        Rule::bus_block => Some(SourceOwner::Bus(buses.len())),
                        Rule::master_block => Some(SourceOwner::Master),
                        Rule::section_block => Some(SourceOwner::Section(sections.len())),
                        Rule::marker_block => Some(SourceOwner::Marker(markers.len())),
                        Rule::group_block => Some(SourceOwner::Group(groups.len())),
                        _ => None,
                    };
                    if let Some(owner) = owner {
                        map.block(owner, &block);
                    }
                }
                match block.as_rule() {
                    Rule::control_link_block => control_links.push(parse_control_link(block)?),
                    Rule::control_source_block => {
                        control_sources.push(parse_control_source(block)?)
                    }
                    Rule::audio_clip_block => {
                        let (line, col) = block.line_col();
                        audio_clips.push((parse_audio_clip(block, &env)?, line, col));
                    }
                    Rule::vocal_tune_block => vocal_tunes.push(parse_vocal_tune(block, &env)?),
                    Rule::vocal_harmony_block => vocal_harmonies.push(parse_vocal_harmony(block)?),
                    Rule::kit_block => presets.push(parse_kit_def(block)?),
                    Rule::preset_block => presets.push(parse_preset_def(block)?),
                    Rule::pattern_def_block => named_patterns.push(parse_pattern_def(block, &env)?),
                    Rule::track_block => tracks.push(parse_track(block, &env)?),
                    Rule::bus_block => buses.push(parse_bus(block, &env)?),
                    Rule::master_block => master = Some(parse_master(block, &env)?),
                    Rule::section_block => sections.push(parse_section(block, &env)?),
                    Rule::marker_block => markers.push(parse_marker(block, &env)?),
                    Rule::group_block => groups.push(parse_group(block)),
                    Rule::stray_pedal_line => return Err(pedal_outside_phrase(block)),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    properties.vocal_tunes = vocal_tunes;
    properties.vocal_harmonies = vocal_harmonies;
    properties.control_sources = control_sources;
    properties.control_links = control_links;

    let mut project = Project {
        name,
        ocp_version,
        properties,
        presets,
        tracks,
        patterns: named_patterns,
        buses,
        master,
        sections,
        markers,
        groups,
    };
    // Audio clips name a track that may be declared after them, so they move
    // into their track pools once the whole document is known.
    for (order, (clip, line, col)) in audio_clips.into_iter().enumerate() {
        let Some((track_index, track)) = project
            .tracks
            .iter_mut()
            .enumerate()
            .find(|(_, track)| track.name == clip.track)
        else {
            return Err(ParseError::Syntax {
                line,
                col,
                message: format!(
                    "Unknown audio clip track reference: '{}' (in audio clip '{}')",
                    clip.track, clip.name
                ),
            });
        };
        track.clips.push_audio_at(order, clip);
        if let Some(map) = recorder.as_deref_mut() {
            map.relocate_audio(track_index);
        }
    }
    Ok(project)
}

fn parse_project_property(
    property: Pair,
    props: &mut ProjectProperties,
    _warnings: &WarningSink,
) -> Result<(), ParseError> {
    let inner = if property.as_rule() == Rule::project_property {
        property.into_inner().next().unwrap()
    } else {
        property
    };
    match inner.as_rule() {
        Rule::picture_clock_prop => {
            if props.picture_clock.is_some() {
                return Err(unsupported(
                    inner,
                    "the project already has a picture clock".into(),
                ));
            }
            let mut values = inner.clone().into_inner();
            let rate = parse_string_literal(values.next().unwrap());
            let origin = parse_string_literal(values.next().unwrap());
            let rate = serde_json::from_value(serde_json::Value::String(rate))
                .map_err(|_| unsupported(inner.clone(), "unsupported picture frame rate".into()))?;
            let settings = crate::timecode::PictureClock { rate, origin };
            crate::timecode::TimecodeClock::from_settings(&settings)
                .map_err(|error| unsupported(inner, error))?;
            props.picture_clock = Some(settings);
        }
        Rule::tempo_prop => {
            let token = inner.into_inner().next().unwrap();
            let raw = token.as_str().trim();
            if raw.contains("bpm") {
                let (line, col) = token.line_col();
                return Err(ParseError::Syntax {
                    line,
                    col,
                    message: format!(
                        "tempo takes a bare number; write `{}` without `bpm`",
                        raw.trim_end_matches("bpm").trim()
                    ),
                });
            }
            let (line, col) = token.line_col();
            props.tempo = raw.parse::<f64>().map_err(|_| ParseError::Syntax {
                line,
                col,
                message: format!("invalid tempo `{raw}`"),
            })?;
        }
        Rule::time_sig_prop => {
            let ts = inner.into_inner().next().unwrap();
            props.time_signature = parse_time_signature(ts);
        }
        Rule::key_prop => {
            if let Some(ks) = inner.into_inner().next() {
                props.key = Some(parse_key_signature(ks));
            }
        }
        Rule::swing_subdivision_prop => {
            let value = inner
                .into_inner()
                .next()
                .map(|value| value.as_str().to_owned());
            props.swing_subdivision = if value.as_deref() == Some("16th") {
                crate::ast::SwingSubdivision::Sixteenth
            } else {
                crate::ast::SwingSubdivision::Eighth
            };
        }
        Rule::swing_prop => {
            let pct = inner.into_inner().next().unwrap();
            props.swing = Some(parse_percentage(pct));
        }
        Rule::solo_mode_prop => {
            let value = inner.into_inner().next().unwrap();
            props.solo_mode = value
                .as_str()
                .parse()
                .expect("grammar restricts the solo mode");
        }
        Rule::mpe_prop => {
            let mut config = MpeConfig::default();
            for setting in inner.into_inner() {
                match setting.as_rule() {
                    Rule::mpe_zone_prop => {
                        let mut parts = setting.into_inner();
                        let zone = parts.next().unwrap().as_str();
                        let range = parse_channel_range(parts.next().unwrap());
                        if zone == "lower" {
                            config.lower = Some(range);
                        } else {
                            config.upper = Some(range);
                        }
                    }
                    Rule::mpe_bend_range_prop => {
                        let value = setting.into_inner().next().unwrap();
                        config.bend_range = Some(parse_number(value));
                    }
                    _ => {}
                }
            }
            props.mpe = Some(config);
        }
        Rule::export_prop => {
            let mut settings = ExportSettings::default();
            for setting in inner.into_inner() {
                match setting.as_rule() {
                    Rule::export_container_prop => {
                        let value = setting.into_inner().next().unwrap();
                        settings.container = value
                            .as_str()
                            .parse()
                            .expect("grammar restricts the export container");
                    }
                    Rule::export_wav_prop => {
                        for option in setting.into_inner() {
                            match option.as_rule() {
                                Rule::export_depth_prop => {
                                    let value = option.into_inner().next().unwrap();
                                    settings.wav.depth = value
                                        .as_str()
                                        .parse()
                                        .expect("grammar restricts the export format");
                                }
                                Rule::export_dither_prop => {
                                    let value = option.into_inner().next().unwrap();
                                    settings.wav.dither = value.as_str() == "true";
                                }
                                _ => {}
                            }
                        }
                    }
                    Rule::export_flac_prop => {
                        for option in setting.into_inner() {
                            match option.as_rule() {
                                Rule::export_depth_prop => {
                                    let value = option.into_inner().next().unwrap();
                                    settings.flac.depth = value
                                        .as_str()
                                        .parse()
                                        .expect("grammar restricts the export format");
                                }
                                Rule::export_flac_level_prop => {
                                    let value = option.into_inner().next().unwrap();
                                    // An unreadable level becomes one past the
                                    // range, so the validator names it instead
                                    // of silently substituting the default.
                                    settings.flac.level = value
                                        .as_str()
                                        .parse()
                                        .unwrap_or(crate::ast::MAX_FLAC_LEVEL + 1);
                                }
                                _ => {}
                            }
                        }
                    }
                    Rule::export_mp3_prop => {
                        for option in setting.into_inner() {
                            match option.as_rule() {
                                Rule::export_mp3_bitrate_prop => {
                                    let value = option.into_inner().next().unwrap();
                                    // Out-of-range numbers become one past the
                                    // range, so the validator names them.
                                    settings.mp3.bitrate = value
                                        .as_str()
                                        .parse()
                                        .unwrap_or(crate::ast::MAX_MP3_BITRATE_KBPS + 1);
                                }
                                Rule::export_mp3_vbr_quality_prop => {
                                    let value = option.into_inner().next().unwrap();
                                    settings.mp3.vbr_quality = Some(
                                        value
                                            .as_str()
                                            .parse()
                                            .unwrap_or(crate::ast::MAX_MP3_VBR_QUALITY + 1),
                                    );
                                }
                                _ => {}
                            }
                        }
                    }
                    // The historical flat pair, still accepted on load.
                    Rule::export_format_prop => {
                        let value = setting.into_inner().next().unwrap();
                        settings.wav.depth = value
                            .as_str()
                            .parse()
                            .expect("grammar restricts the export format");
                    }
                    Rule::export_dither_prop => {
                        let value = setting.into_inner().next().unwrap();
                        settings.wav.dither = value.as_str() == "true";
                    }
                    Rule::export_sample_rate_prop => {
                        let value = setting.into_inner().next().unwrap();
                        settings.sample_rate = value.as_str().parse().ok();
                    }
                    Rule::export_resample_prop => {
                        let value = setting.into_inner().next().unwrap();
                        settings.resample = value.as_str().parse().ok();
                    }
                    _ => {}
                }
            }
            props.export = Some(settings);
        }
        Rule::live_resample_prop => {
            let value = inner.into_inner().next().unwrap();
            props.live_resample = value.as_str().parse().ok();
        }
        Rule::automation_normalization_prop => {
            let value = inner.into_inner().next().unwrap();
            let (line, col) = value.line_col();
            let version = value
                .as_str()
                .parse::<crate::automation_normalization::AutomationNormalization>()
                .map_err(|error| ParseError::Syntax {
                    line,
                    col,
                    message: error.to_string(),
                })?;
            props.automation_normalization = Some(version.number());
        }
        Rule::playlist_rows_prop => {
            for row in inner.into_inner() {
                let mut fields = row.into_inner();
                let id = fields.next().unwrap();
                let number = id.as_str().parse::<std::num::NonZeroU16>().map_err(|_| {
                    unsupported(id.clone(), "Playlist row must be from 1 to 65535".into())
                })?;
                let name = parse_string_literal(fields.next().unwrap());
                if name.trim().is_empty() || props.playlist_rows.insert(number, name).is_some() {
                    return Err(unsupported(
                        id,
                        "Blank or duplicate Playlist row name".into(),
                    ));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

// ============================================================================
// Track
// ============================================================================

struct TrackDraft {
    name: String,
    instrument: InstrumentPath,
    preset: Option<String>,
    engine: Option<String>,
    mix: MixState,
    channel: Option<u8>,
    output_port: Option<u16>,
    output_pair: Option<u16>,
}

fn apply_track_prop(
    prop: Pair,
    draft: &mut TrackDraft,
    seen: &mut HashSet<&'static str>,
) -> Result<(), ParseError> {
    let key = match prop.as_rule() {
        Rule::instrument_prop => Some("instrument"),
        Rule::preset_ref_prop => Some("preset"),
        Rule::engine_prop => Some("engine"),
        Rule::ch_prop | Rule::channel_prop => Some("channel"),
        Rule::output_port_prop => Some("port"),
        Rule::output_pair_prop => Some("pair"),
        Rule::color_prop => Some("color"),
        Rule::track_mute_flag => Some("mute"),
        _ => None,
    };
    if let Some(key) = key {
        mark_once(seen, &prop, key)?;
    }
    match prop.as_rule() {
        Rule::instrument_prop => {
            let path = prop.into_inner().next().unwrap();
            draft.instrument = parse_instrument_path(path);
            Ok(())
        }
        Rule::preset_ref_prop => {
            let id = prop.into_inner().next().unwrap();
            draft.preset = Some(name_of(id));
            Ok(())
        }
        Rule::engine_prop => Err(unsupported(
            prop,
            format!(
                "track '{}': `engine:` is not supported; the instrument and preset select the engine",
                draft.name
            ),
        )),
        Rule::ch_prop | Rule::channel_prop => {
            let value = prop.into_inner().next().unwrap();
            let (line, col) = value.line_col();
            draft.channel = Some(parse_midi_channel_text(value.as_str(), line, col)?);
            Ok(())
        }
        Rule::output_port_prop => {
            draft.output_port = Some(parse_output_port(prop)?);
            Ok(())
        }
        Rule::output_pair_prop => {
            draft.output_pair = Some(parse_output_pair(prop)?);
            Ok(())
        }
        Rule::color_prop => {
            let value = prop.into_inner().next().unwrap();
            draft.mix.overrides.color = Some(parse_string_literal(value));
            Ok(())
        }
        Rule::track_mute_flag => {
            draft.mix.mute = true;
            Ok(())
        }
        _ => Ok(()),
    }
}

fn parse_track(pair: Pair, env: &ParseEnv) -> Result<Track, ParseError> {
    let mut draft = TrackDraft {
        name: String::new(),
        instrument: InstrumentPath::new("unknown", "unknown"),
        preset: None,
        engine: None,
        mix: MixState::default(),
        channel: None,
        output_port: None,
        output_pair: None,
    };
    let mut seen = HashSet::new();
    let mut effects = Vec::new();
    let mut phrases = Vec::new();
    let mut patterns = Vec::new();
    let mut automation = Vec::new();
    let mut engine_params = None;
    let mut performance = None;
    let mut inline_patterns = Vec::new();
    let mut clips = Vec::new();
    let mut input_routes = Vec::new();
    let mut gain_automation = Vec::new();

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::track_header => {
                for h in inner.into_inner() {
                    match h.as_rule() {
                        Rule::identifier | Rule::string_literal => draft.name = name_of(h),
                        Rule::track_prop_list => {
                            for prop in h.into_inner() {
                                apply_track_prop(prop, &mut draft, &mut seen)?;
                            }
                        }
                        Rule::track_prop => apply_track_prop(h, &mut draft, &mut seen)?,
                        _ => {}
                    }
                }
            }
            Rule::track_content => {
                let content = inner.into_inner().next().unwrap();
                match content.as_rule() {
                    Rule::performance_block => {
                        let (line, col) = content.line_col();
                        let failure = |message| ParseError::Syntax { line, col, message };
                        if performance.is_some() {
                            return Err(failure("duplicate performance block".into()));
                        }
                        let mut events = Vec::new();
                        for event in content.into_inner() {
                            let fields: Vec<_> = event
                                .into_inner()
                                .filter(|p| p.as_rule() != Rule::at_sign)
                                .map(|p| p.as_str().to_string())
                                .collect();
                            events.push(
                                crate::performance::parse_event_fields(&fields).map_err(failure)?,
                            );
                        }
                        let timeline = crate::performance::PerformanceTimeline { events };
                        timeline.validate().map_err(failure)?;
                        performance = Some(timeline);
                    }
                    Rule::mix_line => {
                        mark_once(&mut seen, &content, "mix")?;
                        parse_mix_line(content, &mut draft.mix, &mut seen)?;
                    }
                    Rule::effects_block => {
                        mark_once(&mut seen, &content, "effects")?;
                        effects = parse_effects_block(content)?;
                    }
                    Rule::route_line => input_routes.push(parse_route_line(content)?),
                    Rule::phrase_block => phrases.push(parse_phrase(content, env)?),
                    Rule::pattern_block => patterns.push(parse_pattern(content, env)?),
                    Rule::pattern_def_block => {
                        inline_patterns.push(parse_pattern_def(content, env)?)
                    }
                    Rule::clip_line => clips.push(parse_clip(content, env)?),
                    Rule::automation_line => automation.push(parse_automation(content, env)?),
                    Rule::gain_automation_line => {
                        gain_automation.push(parse_gain_automation(content, env)?)
                    }
                    Rule::engine_params_line => {
                        mark_once(&mut seen, &content, "engine_params")?;
                        engine_params = Some(parse_key_value_list(content)?);
                    }
                    Rule::stray_pedal_line => return Err(pedal_outside_phrase(content)),
                    Rule::instrument_prop
                    | Rule::preset_ref_prop
                    | Rule::engine_prop
                    | Rule::ch_prop
                    | Rule::channel_prop
                    | Rule::output_port_prop
                    | Rule::output_pair_prop
                    | Rule::color_prop
                    | Rule::track_mute_flag => {
                        apply_track_prop(content, &mut draft, &mut seen)?;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Ok(Track {
        name: draft.name,
        instrument: draft.instrument,
        preset: draft.preset,
        engine: draft.engine,
        mix: draft.mix,
        effects,
        phrases,
        patterns,
        inline_patterns,
        clips: {
            let mut pool = ClipPool::new();
            pool.set_pattern_clips(clips);
            pool.set_automation_lanes(automation);
            pool
        },
        gain_automation,
        engine_params,
        performance,
        channel: draft.channel,
        output_port: draft.output_port,
        output_pair: draft.output_pair,
        input_routes,
    })
}

fn parse_output_port(pair: Pair) -> Result<u16, ParseError> {
    let (line, col) = pair.line_col();
    pair.into_inner()
        .next()
        .unwrap()
        .as_str()
        .parse::<u16>()
        .map_err(|_| ParseError::Syntax {
            line,
            col,
            message: "output port must be 0-65535".into(),
        })
}

fn parse_output_pair(pair: Pair) -> Result<u16, ParseError> {
    let (line, col) = pair.line_col();
    pair.into_inner()
        .next()
        .unwrap()
        .as_str()
        .parse::<u16>()
        .map_err(|_| ParseError::Syntax {
            line,
            col,
            message: "output pair must be 0-65535".into(),
        })
}

struct PresetDraft {
    name: String,
    source: Option<String>,
    plugin: Option<String>,
    program: Option<u8>,
    patch: Option<String>,
    file: Option<String>,
    root_note: Option<Pitch>,
    params: Vec<(String, ParamValue)>,
    effects: Vec<Effect>,
    extends: Option<String>,
    create_from: Option<CreateFrom>,
    state: Option<String>,
    bend_range: Option<f64>,
}

fn apply_preset_prop(
    prop: Pair,
    draft: &mut PresetDraft,
    seen: &mut HashSet<&'static str>,
) -> Result<(), ParseError> {
    let key = match prop.as_rule() {
        Rule::preset_source_prop => Some("source"),
        Rule::preset_plugin_prop => Some("plugin"),
        Rule::preset_program_prop => Some("program"),
        Rule::preset_patch_prop => Some("patch"),
        Rule::preset_file_prop => Some("file"),
        Rule::preset_root_note_prop => Some("root_note"),
        Rule::preset_extends_prop => Some("extends"),
        Rule::preset_params_line => Some("params"),
        Rule::preset_create_from_prop => Some("create_from"),
        Rule::preset_state_prop => Some("state"),
        Rule::preset_bend_range_prop => Some("bend_range"),
        Rule::effects_block => Some("effects"),
        _ => None,
    };
    if let Some(key) = key {
        mark_once(seen, &prop, key)?;
    }
    match prop.as_rule() {
        Rule::preset_source_prop => {
            draft.source = Some(prop.into_inner().next().unwrap().as_str().to_string());
        }
        Rule::preset_plugin_prop => {
            draft.plugin = Some(parse_string_literal(prop.into_inner().next().unwrap()));
        }
        Rule::preset_program_prop => {
            let n = prop.into_inner().next().unwrap();
            let (line, col) = n.line_col();
            let written = n.as_str();
            draft.program = Some(written.parse::<u8>().map_err(|_| ParseError::Syntax {
                line,
                col,
                message: format!("program: {written} is outside 0..=255"),
            })?);
        }
        Rule::preset_patch_prop => {
            draft.patch = Some(parse_string_literal(prop.into_inner().next().unwrap()));
        }
        Rule::preset_file_prop => {
            draft.file = Some(parse_string_literal(prop.into_inner().next().unwrap()));
        }
        Rule::preset_root_note_prop => {
            let pitch_pair = prop.into_inner().next().unwrap();
            draft.root_note = Some(parse_pitch(pitch_pair)?);
        }
        Rule::preset_extends_prop => {
            let id = prop.into_inner().next().unwrap();
            draft.extends = Some(name_of(id));
        }
        Rule::preset_params_line => {
            draft.params = parse_key_value_list(prop)?;
        }
        Rule::preset_create_from_prop => {
            let value = prop.into_inner().next().expect("create_from value");
            let choice = value.into_inner().next().expect("create_from selector");
            let kind = choice.as_rule();
            let path_pair = choice.into_inner().next().expect("create_from path");
            let path = parse_string_literal(path_pair);
            draft.create_from = Some(match kind {
                Rule::create_from_native => CreateFrom::Native(path),
                Rule::create_from_file => CreateFrom::File(path),
                _ => unreachable!("grammar restricts create_from selector"),
            });
        }
        Rule::preset_state_prop => {
            draft.state = Some(parse_string_literal(prop.into_inner().next().unwrap()));
        }
        Rule::preset_bend_range_prop => {
            let value = prop.into_inner().next().unwrap();
            draft.bend_range = Some(parse_number(value));
        }
        Rule::effects_block => {
            draft.effects = parse_effects_block(prop)?;
        }
        _ => {}
    }
    Ok(())
}

fn parse_preset_def(pair: Pair) -> Result<PresetDef, ParseError> {
    let mut draft = PresetDraft {
        name: String::new(),
        source: None,
        plugin: None,
        program: None,
        patch: None,
        file: None,
        root_note: None,
        params: Vec::new(),
        effects: Vec::new(),
        extends: None,
        create_from: None,
        state: None,
        bend_range: None,
    };

    let mut seen = HashSet::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::identifier | Rule::string_literal => draft.name = name_of(inner),
            Rule::preset_prop_list => {
                for prop in inner.into_inner() {
                    apply_preset_prop(prop, &mut draft, &mut seen)?;
                }
            }
            Rule::preset_content => {
                let content = inner.into_inner().next().unwrap();
                apply_preset_prop(content, &mut draft, &mut seen)?;
            }
            _ => {}
        }
    }

    Ok(PresetDef {
        name: draft.name,
        source: draft.source,
        plugin: draft.plugin,
        program: draft.program,
        patch: draft.patch,
        file: draft.file,
        root_note: draft.root_note,
        params: draft.params,
        effects: draft.effects,
        extends: draft.extends,
        create_from: draft.create_from,
        state: draft.state,
        bend_range: draft.bend_range,
    })
}

/// Lower an `@kit` block into a builtin preset. Pad and layer fields become
/// canonical `pad.<name>.*` / `layer.<name>.<index>.*` params so the renderer
/// and the GUI share one document format.
fn parse_kit_def(pair: Pair) -> Result<PresetDef, ParseError> {
    let mut name = String::new();
    let mut max_voices = None;
    let mut pads: Vec<(String, Vec<(String, ParamValue)>)> = Vec::new();
    let mut layers: Vec<(String, Vec<(String, ParamValue)>)> = Vec::new();

    let mut seen = HashSet::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::identifier | Rule::string_literal => name = name_of(inner),
            Rule::kit_prop_list => {
                for prop in inner.into_inner() {
                    if prop.as_rule() == Rule::kit_max_voices_prop {
                        mark_once(&mut seen, &prop, "max_voices")?;
                        let value = prop.into_inner().next().unwrap();
                        max_voices = value.as_str().parse::<u32>().ok();
                    }
                }
            }
            Rule::kit_content => {
                let content = inner.into_inner().next().unwrap();
                match content.as_rule() {
                    Rule::kit_max_voices_prop => {
                        mark_once(&mut seen, &content, "max_voices")?;
                        let value = content.into_inner().next().unwrap();
                        max_voices = value.as_str().parse::<u32>().ok();
                    }
                    Rule::kit_pad_line => {
                        let mut parts = content.into_inner();
                        let pad = parts.next().unwrap().as_str().to_string();
                        let props = parts
                            .next()
                            .map(parse_key_value_pairs)
                            .transpose()?
                            .unwrap_or_default();
                        pads.push((pad, props));
                    }
                    Rule::kit_layer_line => {
                        let mut parts = content.into_inner();
                        let pad = parts.next().unwrap().as_str().to_string();
                        let props = parts
                            .next()
                            .map(parse_key_value_pairs)
                            .transpose()?
                            .unwrap_or_default();
                        layers.push((pad, props));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    let mut params = Vec::new();
    if let Some(voices) = max_voices {
        params.push((
            "kit.max_voices".to_string(),
            ParamValue::Number(voices as f64),
        ));
    }
    for (index, (pad, props)) in pads.iter().enumerate() {
        let note = match kit_prop(props, "note") {
            Some(ParamValue::String(text)) => parse_note_text(text).unwrap_or(36 + index as u8),
            Some(value) => value
                .as_f64()
                .map(|n| n.round().clamp(0.0, 127.0) as u8)
                .unwrap_or(36),
            None => 36 + index.min(91) as u8,
        };
        let numeric = |key: &str, default: f64| -> f64 {
            kit_prop(props, key)
                .and_then(ParamValue::as_f64)
                .unwrap_or(default)
        };
        let boolean = |key: &str, default: bool| -> bool {
            match kit_prop(props, key) {
                Some(ParamValue::Bool(value)) => *value,
                Some(ParamValue::String(text)) => text.eq_ignore_ascii_case("true"),
                _ => default,
            }
        };
        let seconds = |key: &str, default: f64| -> f64 {
            kit_prop(props, key)
                .and_then(ParamValue::as_f64)
                .unwrap_or(default)
                .max(0.0)
        };
        let prefix = format!("pad.{pad}.");
        params.push((format!("{prefix}note"), ParamValue::Number(f64::from(note))));
        params.push((
            format!("{prefix}gain"),
            ParamValue::Db(numeric("gain", 0.0)),
        ));
        params.push((
            format!("{prefix}pan"),
            ParamValue::Number(numeric("pan", 0.0).clamp(-1.0, 1.0)),
        ));
        params.push((
            format!("{prefix}tune"),
            ParamValue::Number(numeric("tune", 0.0).round()),
        ));
        params.push((
            format!("{prefix}cents"),
            ParamValue::Number(numeric("cents", 0.0)),
        ));
        params.push((
            format!("{prefix}decay"),
            ParamValue::Time(seconds("decay", 0.0)),
        ));
        params.push((
            format!("{prefix}release"),
            ParamValue::Time(seconds("release", 0.005)),
        ));
        params.push((
            format!("{prefix}reverse"),
            ParamValue::Bool(boolean("reverse", false)),
        ));
        params.push((
            format!("{prefix}one_shot"),
            ParamValue::Bool(boolean("one_shot", true)),
        ));
        let choke = numeric("choke", 0.0).round().clamp(0.0, 127.0);
        params.push((format!("{prefix}choke"), ParamValue::Number(choke)));
        if let Some(value) = kit_prop(props, "voice") {
            let voice = value_to_text(value);
            if !voice.trim().is_empty() {
                params.push((format!("{prefix}voice"), ParamValue::String(voice)));
            }
        }
    }
    // Keep layers for undeclared pads so validation can report the mismatch.
    let mut layer_pads: Vec<&String> = Vec::new();
    for (pad, _) in &layers {
        if !layer_pads.contains(&pad) {
            layer_pads.push(pad);
        }
    }
    for pad in layer_pads {
        let mut index = 0u32;
        for (layer_pad, props) in &layers {
            if layer_pad != pad {
                continue;
            }
            let low = kit_prop(props, "low")
                .and_then(ParamValue::as_f64)
                .unwrap_or(1.0)
                .round()
                .clamp(0.0, 127.0) as u8;
            let high = kit_prop(props, "high")
                .and_then(ParamValue::as_f64)
                .unwrap_or(127.0)
                .round()
                .clamp(0.0, 127.0) as u8;
            let sample = match kit_prop(props, "sample") {
                Some(ParamValue::String(text)) => text.clone(),
                Some(value) => value_to_text(value),
                None => String::new(),
            };
            let gain = kit_prop(props, "gain")
                .and_then(ParamValue::as_f64)
                .unwrap_or(0.0);
            let prefix = format!("layer.{pad}.{index}.");
            params.push((format!("{prefix}low"), ParamValue::Number(f64::from(low))));
            params.push((format!("{prefix}high"), ParamValue::Number(f64::from(high))));
            params.push((format!("{prefix}sample"), ParamValue::String(sample)));
            params.push((format!("{prefix}gain"), ParamValue::Db(gain)));
            index += 1;
        }
    }

    Ok(PresetDef {
        name,
        source: Some("builtin".to_string()),
        plugin: Some(crate::DRUMKIT_PLUGIN_ID.to_string()),
        program: None,
        patch: None,
        file: None,
        root_note: None,
        params,
        effects: Vec::new(),
        extends: None,
        create_from: None,
        state: None,
        bend_range: None,
    })
}

fn kit_prop<'a>(props: &'a [(String, ParamValue)], key: &str) -> Option<&'a ParamValue> {
    props
        .iter()
        .rev()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn value_to_text(value: &ParamValue) -> String {
    match value {
        ParamValue::String(text) => text.clone(),
        ParamValue::Number(n) | ParamValue::Db(n) | ParamValue::Percentage(n) => n.to_string(),
        ParamValue::Frequency(n) | ParamValue::Cents(n) | ParamValue::Time(n) => n.to_string(),
        ParamValue::Bool(value) => value.to_string(),
        ParamValue::Array(values) => format!(
            "[{}]",
            values
                .iter()
                .map(f64::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Parse a MIDI number or a scientific note name (`C2`, `A#1`, `Bb0`).
fn parse_note_text(text: &str) -> Option<u8> {
    let text = text.trim();
    if let Ok(number) = text.parse::<f64>() {
        return (f64::from(oc_device_schema::midi::SEVEN_BIT_MIN)
            ..=f64::from(oc_device_schema::midi::SEVEN_BIT_MAX))
            .contains(&number)
            .then_some(number.round() as u8);
    }
    let bytes = text.as_bytes();
    let semitone = match bytes.first()?.to_ascii_uppercase() {
        b'C' => 0,
        b'D' => 2,
        b'E' => 4,
        b'F' => 5,
        b'G' => 7,
        b'A' => 9,
        b'B' => 11,
        _ => return None,
    };
    let mut index = 1usize;
    let mut accidental = 0i32;
    match bytes.get(index) {
        Some(b'#') => {
            accidental = 1;
            index += 1;
        }
        Some(b'b') => {
            accidental = -1;
            index += 1;
        }
        _ => {}
    }
    let octave = text.get(index..)?.parse::<i32>().ok()?;
    let midi = (octave + 1) * 12 + semitone + accidental;
    (i32::from(oc_device_schema::midi::SEVEN_BIT_MIN)
        ..=i32::from(oc_device_schema::midi::SEVEN_BIT_MAX))
        .contains(&midi)
        .then_some(midi as u8)
}

fn source_position_seconds(position: &Position, pair: &Pair) -> Result<f64, ParseError> {
    position
        .time_terms()
        .map(|time| time.to_f64())
        .filter(|value| value.is_finite())
        .ok_or_else(|| {
            let (line, col) = pair.line_col();
            ParseError::Syntax {
                line,
                col,
                message: "source-time positions take seconds or milliseconds only".into(),
            }
        })
}

fn parse_pitch_offset_token(pair: Pair) -> Result<f64, ParseError> {
    let (line, col) = pair.line_col();
    let raw = pair.as_str().trim();
    let split = raw
        .char_indices()
        .skip(1)
        .find(|(_, ch)| *ch == '+' || *ch == '-')
        .map(|(index, _)| index);
    let (primary, rest) = match split {
        Some(index) => raw.split_at(index),
        None => (raw, ""),
    };
    let Some(st_text) = primary.strip_suffix("st") else {
        let suggestion = if let Some(cents) = raw
            .strip_suffix("ct")
            .and_then(|value| value.trim().parse::<f64>().ok())
            .filter(|value| value.is_finite())
        {
            format!("{}st", format_pitch_number(cents / 100.0))
        } else {
            format!("{}st", raw.trim_end_matches("ct"))
        };
        return Err(ParseError::Syntax {
            line,
            col,
            message: format!("pitch offset `{raw}` requires the `st` unit; write `{suggestion}`"),
        });
    };
    let mut semitones = st_text
        .trim()
        .parse::<f64>()
        .map_err(|_| ParseError::Syntax {
            line,
            col,
            message: format!(
                "invalid pitch offset `{raw}`: expected semitones like `-2st` or `-2st+15ct`"
            ),
        })?;
    if !semitones.is_finite() {
        return Err(ParseError::Syntax {
            line,
            col,
            message: format!("pitch offset `{raw}` must be finite"),
        });
    }
    if !rest.is_empty() {
        let Some(ct_text) = rest.strip_suffix("ct") else {
            return Err(ParseError::Syntax {
                line,
                col,
                message: format!(
                    "invalid pitch offset `{raw}`: only a `st` term and an optional `ct` term combine"
                ),
            });
        };
        let cents = ct_text
            .trim()
            .parse::<f64>()
            .map_err(|_| ParseError::Syntax {
                line,
                col,
                message: format!("invalid cents term `{rest}` in pitch offset `{raw}`"),
            })?;
        if !cents.is_finite() {
            return Err(ParseError::Syntax {
                line,
                col,
                message: format!("pitch offset `{raw}` must be finite"),
            });
        }
        semitones += cents / 100.0;
    }
    if !semitones.is_finite() {
        return Err(ParseError::Syntax {
            line,
            col,
            message: format!("pitch offset `{raw}` must be finite"),
        });
    }
    Ok(semitones)
}

fn format_pitch_number(value: f64) -> String {
    let mut text = format!("{value:.6}");
    while text.contains('.') && text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    if text == "-0" { "0".into() } else { text }
}

struct AudioClipDraft {
    name: String,
    track: String,
    playlist_lane: Option<std::num::NonZeroU16>,
    file: String,
    placement: AudioClipPlacement,
    offset_seconds: f64,
    stereo_offset_seconds: f64,
    gain_db: f64,
    fade_in_seconds: f64,
    fade_out_seconds: f64,
    fade_curves: AudioFadeCurves,
    invert: bool,
    reverse: bool,
    crossfade_seconds: f64,
    stretch: f64,
    stretch_mode: StretchMode,
    bypass_processing: bool,
    tempo_follow: bool,
    pitch: f64,
    formant: f64,
    preserve_formants: bool,
    warp_markers: Vec<AudioWarpMarker>,
    loop_seconds: f64,
    take_group: Option<String>,
    take: Option<u32>,
    muted: bool,
    gain_envelope: Vec<GainEnvelopePoint>,
    gain_envelope_interpolation: ClipGainInterpolation,
}

fn apply_audio_clip_prop(
    prop: Pair,
    draft: &mut AudioClipDraft,
    env: &ParseEnv,
    seen: &mut HashSet<&'static str>,
) -> Result<(), ParseError> {
    if prop.as_rule() == Rule::refused_audio_clip_muted_prop {
        return Err(refused_audio_clip_muted_error(&prop));
    }
    let key = match prop.as_rule() {
        Rule::audio_clip_track_prop => Some("track"),
        Rule::audio_clip_file_prop => Some("file"),
        Rule::playlist_lane_prop => Some("playlist_lane"),
        Rule::audio_clip_placement_start_prop => Some("placement_start"),
        Rule::audio_clip_placement_start_quantization_prop => Some("placement_start_quantization"),
        Rule::audio_clip_placement_end_prop => Some("placement_end"),
        Rule::audio_clip_offset_prop => Some("offset"),
        Rule::audio_clip_stereo_offset_prop => Some("stereo_offset"),
        Rule::audio_clip_loop_prop => Some("loop"),
        Rule::audio_clip_gain_prop => Some("gain"),
        Rule::audio_clip_gain_interpolation_prop => Some("gain_envelope_interpolation"),
        Rule::audio_clip_fade_in_prop => Some("fade_in"),
        Rule::audio_clip_fade_out_prop => Some("fade_out"),
        Rule::audio_clip_fade_in_curve_prop => Some("fade_in_curve"),
        Rule::audio_clip_fade_out_curve_prop => Some("fade_out_curve"),
        Rule::audio_clip_invert_prop => Some("invert"),
        Rule::audio_clip_reverse_prop => Some("reverse"),
        Rule::audio_clip_crossfade_prop => Some("crossfade"),
        Rule::audio_clip_stretch_prop => Some("stretch"),
        Rule::audio_clip_stretch_mode_prop => Some("mode"),
        Rule::audio_clip_bypass_processing_prop => Some("bypass_processing"),
        Rule::audio_clip_tempo_follow_prop => Some("tempo_follow"),
        Rule::audio_clip_pitch_prop => Some("pitch"),
        Rule::audio_clip_formant_prop => Some("formant"),
        Rule::audio_clip_preserve_formants_prop => Some("preserve_formants"),
        Rule::audio_clip_take_group_prop => Some("take_group"),
        Rule::audio_clip_take_prop => Some("take"),
        Rule::audio_clip_mute_flag => Some("mute"),
        Rule::audio_clip_gain_envelope_prop => Some("gain_envelope"),
        Rule::audio_clip_warp_prop => None,
        _ => None,
    };
    if let Some(key) = key {
        mark_once(seen, &prop, key)?;
    }
    match prop.as_rule() {
        Rule::audio_clip_track_prop => {
            draft.track = prop.into_inner().next().map(name_of).unwrap_or_default();
        }
        Rule::audio_clip_file_prop => {
            draft.file = parse_string_literal(prop.into_inner().next().unwrap());
        }
        Rule::playlist_lane_prop => parse_playlist_lane(prop, &mut draft.playlist_lane)?,
        Rule::audio_clip_placement_start_prop => {
            draft.placement.start_offset_seconds =
                parse_time_value(prop.into_inner().next().unwrap());
        }
        Rule::audio_clip_placement_start_quantization_prop => {
            let mode = prop.into_inner().next().unwrap();
            draft.placement.start_quantization = match mode.as_str() {
                "nearest" => AudioClipStartQuantization::Nearest,
                "offset_aware" => AudioClipStartQuantization::OffsetAware,
                _ => unreachable!("validated start quantization"),
            };
        }
        Rule::audio_clip_placement_end_prop => {
            draft.placement.end_offset_seconds =
                parse_time_value(prop.into_inner().next().unwrap());
        }
        Rule::audio_clip_offset_prop => {
            draft.offset_seconds = parse_time_value(prop.into_inner().next().unwrap());
        }
        Rule::audio_clip_stereo_offset_prop => {
            draft.stereo_offset_seconds = parse_time_value(prop.into_inner().next().unwrap());
        }
        Rule::audio_clip_loop_prop => {
            draft.loop_seconds = parse_time_value(prop.into_inner().next().unwrap());
        }
        Rule::audio_clip_gain_prop => {
            draft.gain_db = parse_db_value(prop.into_inner().next().unwrap());
        }
        Rule::audio_clip_gain_interpolation_prop => {
            draft.gain_envelope_interpolation =
                if prop.into_inner().next().unwrap().as_str() == "linear_amplitude" {
                    ClipGainInterpolation::LinearAmplitude
                } else {
                    ClipGainInterpolation::Decibels
                };
        }
        Rule::audio_clip_fade_in_prop => {
            draft.fade_in_seconds = parse_time_value(prop.into_inner().next().unwrap());
        }
        Rule::audio_clip_fade_out_prop => {
            draft.fade_out_seconds = parse_time_value(prop.into_inner().next().unwrap());
        }
        Rule::audio_clip_fade_in_curve_prop | Rule::audio_clip_fade_out_curve_prop => {
            let destination = if prop.as_rule() == Rule::audio_clip_fade_in_curve_prop {
                &mut draft.fade_curves.fade_in
            } else {
                &mut draft.fade_curves.fade_out
            };
            let bezier = prop.into_inner().next().unwrap();
            let mut args = bezier.into_inner();
            *destination = Some(std::array::from_fn(|_| parse_number(args.next().unwrap())));
        }
        Rule::audio_clip_reverse_prop => {
            draft.reverse = prop.into_inner().next().unwrap().as_str() == "true";
        }
        Rule::audio_clip_invert_prop => {
            draft.invert = prop.into_inner().next().unwrap().as_str() == "true";
        }
        Rule::audio_clip_crossfade_prop => {
            draft.crossfade_seconds = parse_time_value(prop.into_inner().next().unwrap());
        }
        Rule::audio_clip_stretch_prop => {
            draft.stretch = parse_number(prop.into_inner().next().unwrap());
        }
        Rule::audio_clip_stretch_mode_prop => {
            draft.stretch_mode = match prop.into_inner().next().unwrap().as_str() {
                "off" => StretchMode::Off,
                "percussive" => StretchMode::Percussive,
                "varispeed" => StretchMode::Varispeed,
                _ => StretchMode::Musical,
            };
        }
        Rule::audio_clip_bypass_processing_prop => {
            draft.bypass_processing = prop.into_inner().next().unwrap().as_str() == "true";
        }
        Rule::audio_clip_tempo_follow_prop => {
            draft.tempo_follow = prop.into_inner().next().unwrap().as_str() == "true";
        }
        Rule::audio_clip_pitch_prop => {
            let token = prop.into_inner().next().unwrap();
            draft.pitch = parse_pitch_offset_token(token)?;
        }
        Rule::audio_clip_formant_prop => {
            draft.formant = parse_number(prop.into_inner().next().unwrap());
        }
        Rule::audio_clip_preserve_formants_prop => {
            draft.preserve_formants = prop.into_inner().next().unwrap().as_str() == "true";
        }
        Rule::audio_clip_take_group_prop => {
            draft.take_group = Some(parse_string_literal(prop.into_inner().next().unwrap()));
        }
        Rule::audio_clip_take_prop => {
            draft.take = prop.into_inner().next().unwrap().as_str().parse().ok();
        }
        Rule::audio_clip_mute_flag => {
            draft.muted = true;
        }
        Rule::audio_clip_gain_envelope_prop => {
            draft.gain_envelope.clear();
            for point in prop.into_inner() {
                if point.as_rule() != Rule::gain_envelope_point_line {
                    continue;
                }
                let mut position_pair = None;
                let mut gain_pair = None;
                for child in point.into_inner() {
                    match child.as_rule() {
                        Rule::source_time_expr => position_pair = Some(child),
                        Rule::db_value => gain_pair = Some(child),
                        _ => {}
                    }
                }
                let position_pair = position_pair.expect("envelope point position");
                let gain_pair = gain_pair.expect("envelope point gain");
                let position = parse_position_expr_pair(
                    &position_pair,
                    PositionContext::SourceTime,
                    Some(env),
                )?;
                let seconds = source_position_seconds(&position, &position_pair)?;
                draft.gain_envelope.push(GainEnvelopePoint {
                    position: seconds,
                    gain_db: parse_db_value(gain_pair),
                    authored_position: Some(Box::new(position)),
                });
            }
        }
        Rule::audio_clip_warp_prop => {
            let mut times = prop.into_inner();
            draft.warp_markers.push(AudioWarpMarker {
                source_seconds: parse_time_value(times.next().unwrap()),
                target_seconds: parse_time_value(times.next().unwrap()),
            });
        }
        _ => {}
    }
    Ok(())
}

fn parse_audio_clip(pair: Pair, env: &ParseEnv) -> Result<AudioClip, ParseError> {
    let mut time_range = TimeRange {
        start: Position::new(1, 1, 0),
        end: Position::new(1, 1, 0),
    };
    let mut draft = AudioClipDraft {
        name: String::new(),
        track: String::new(),
        playlist_lane: None,
        file: String::new(),
        placement: AudioClipPlacement::default(),
        offset_seconds: 0.0,
        stereo_offset_seconds: 0.0,
        gain_db: 0.0,
        fade_in_seconds: 0.0,
        fade_out_seconds: 0.0,
        fade_curves: AudioFadeCurves::default(),
        invert: false,
        reverse: false,
        crossfade_seconds: 0.0,
        stretch: 1.0,
        stretch_mode: StretchMode::Musical,
        bypass_processing: false,
        tempo_follow: false,
        pitch: 0.0,
        formant: 0.0,
        preserve_formants: false,
        warp_markers: Vec::new(),
        loop_seconds: 0.0,
        take_group: None,
        take: None,
        muted: false,
        gain_envelope: Vec::new(),
        gain_envelope_interpolation: ClipGainInterpolation::Decibels,
    };

    let mut seen = HashSet::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::identifier | Rule::string_literal => draft.name = name_of(inner),
            Rule::time_range => time_range = parse_time_range_pair(inner, env)?,
            Rule::audio_clip_prop_list => {
                for prop in inner.into_inner() {
                    apply_audio_clip_prop(prop, &mut draft, env, &mut seen)?;
                }
            }
            Rule::audio_clip_content => {
                let content = inner.into_inner().next().unwrap();
                apply_audio_clip_prop(content, &mut draft, env, &mut seen)?;
            }
            _ => {}
        }
    }

    Ok(AudioClip {
        source_slice: None,
        name: draft.name,
        track: draft.track,
        playlist_lane: draft.playlist_lane,
        file: draft.file,
        time_range,
        placement: draft.placement,
        offset_seconds: draft.offset_seconds,
        stereo_offset_seconds: draft.stereo_offset_seconds,
        gain_db: draft.gain_db,
        fade_in_seconds: draft.fade_in_seconds,
        fade_out_seconds: draft.fade_out_seconds,
        fade_curves: draft.fade_curves,
        invert: draft.invert,
        reverse: draft.reverse,
        crossfade_seconds: draft.crossfade_seconds,
        stretch: draft.stretch,
        stretch_mode: draft.stretch_mode,
        bypass_processing: draft.bypass_processing,
        tempo_follow: draft.tempo_follow,
        pitch: draft.pitch,
        formant: draft.formant,
        preserve_formants: draft.preserve_formants,
        warp_markers: draft.warp_markers,
        loop_seconds: draft.loop_seconds,
        take_group: draft.take_group,
        take: draft.take,
        muted: draft.muted,
        gain_envelope: draft.gain_envelope,
        gain_envelope_interpolation: draft.gain_envelope_interpolation,
    })
}

const CONTROL_SOURCE_FIELDS: &str =
    "from, attack, release, lfo, lfo_depth, formula, scale, offset or curve";

struct ControlSourceDraft {
    source_track: Option<String>,
    tap: Option<ControlTapAddress>,
    attack: Option<f64>,
    release: Option<f64>,
    lfo: Option<ControlLfo>,
    lfo_depth: Option<f64>,
    formula: Option<String>,
    scale: Option<f64>,
    offset: Option<f64>,
    curve: Option<ControlCurve>,
}

fn parse_control_source(pair: Pair) -> Result<ControlSource, ParseError> {
    let (line, col) = pair.line_col();
    let mut name = String::new();
    let mut draft = ControlSourceDraft {
        source_track: None,
        tap: None,
        attack: None,
        release: None,
        lfo: None,
        lfo_depth: None,
        formula: None,
        scale: None,
        offset: None,
        curve: None,
    };

    let mut seen = HashSet::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::identifier | Rule::string_literal => name = name_of(inner),
            Rule::control_source_props => {
                for prop in inner.into_inner() {
                    apply_control_source_prop(prop, &mut draft, &mut seen)?;
                }
            }
            Rule::control_source_prop => {
                apply_control_source_prop(inner, &mut draft, &mut seen)?;
            }
            _ => {}
        }
    }

    let missing = |field: &str| ParseError::Syntax {
        line,
        col,
        message: format!("@control_source '{name}' needs `{field}:`"),
    };
    let source_track = draft
        .source_track
        .ok_or_else(|| missing("from: track(<name>)"))?;
    let attack = draft.attack.ok_or_else(|| missing("attack"))?;
    let release = draft.release.ok_or_else(|| missing("release"))?;

    Ok(ControlSource {
        name,
        source_track,
        tap: draft.tap,
        attack,
        release,
        lfo: draft.lfo,
        lfo_depth: draft.lfo_depth.unwrap_or(1.0),
        formula: draft.formula,
        scale: draft.scale.unwrap_or(1.0),
        offset: draft.offset.unwrap_or(0.0),
        curve: draft.curve.unwrap_or_default(),
    })
}

fn apply_control_source_prop(
    prop: Pair,
    draft: &mut ControlSourceDraft,
    seen: &mut HashSet<&'static str>,
) -> Result<(), ParseError> {
    let field = prop.into_inner().next().expect("control source prop");
    let key = match field.as_rule() {
        Rule::control_from_prop => Some("from"),
        Rule::control_attack_prop => Some("attack"),
        Rule::control_release_prop => Some("release"),
        Rule::control_lfo_prop => Some("lfo"),
        Rule::control_lfo_depth_prop => Some("lfo_depth"),
        Rule::control_formula_prop => Some("formula"),
        Rule::control_scale_prop => Some("scale"),
        Rule::control_offset_prop => Some("offset"),
        Rule::control_curve_prop => Some("curve"),
        _ => None,
    };
    if let Some(key) = key {
        mark_once(seen, &field, key)?;
    }
    match field.as_rule() {
        Rule::control_from_prop => {
            let tap = field.clone().into_inner().next().expect("control tap");
            match parse_control_tap(tap) {
                Ok((track, address)) => {
                    draft.source_track = Some(track);
                    draft.tap = address;
                }
                Err(error) => return Err(error),
            }
        }
        Rule::control_attack_prop => {
            draft.attack = Some(parse_time_value(field.into_inner().next().unwrap()));
        }
        Rule::control_release_prop => {
            draft.release = Some(parse_time_value(field.into_inner().next().unwrap()));
        }
        Rule::control_lfo_prop => {
            draft.lfo = parse_control_lfo(field.into_inner().next().unwrap())?;
        }
        Rule::control_lfo_depth_prop => {
            draft.lfo_depth = Some(parse_number(field.into_inner().next().unwrap()));
        }
        Rule::control_formula_prop => {
            draft.formula = parse_control_formula(field)?;
        }
        Rule::control_scale_prop => {
            let value = field.into_inner().next().unwrap();
            draft.scale = Some(value.as_str().parse::<f64>().unwrap_or(1.0));
        }
        Rule::control_offset_prop => {
            let value = field.into_inner().next().unwrap();
            draft.offset = Some(value.as_str().parse::<f64>().unwrap_or(0.0));
        }
        Rule::control_curve_prop => {
            draft.curve = Some(match field.into_inner().next().unwrap().as_str() {
                "squared" => ControlCurve::Squared,
                "sqrt" => ControlCurve::Sqrt,
                "log" => ControlCurve::Log,
                _ => ControlCurve::Linear,
            });
        }
        Rule::control_source_unknown_prop => {
            let key = field
                .clone()
                .into_inner()
                .next()
                .map(|pair| pair.as_str().to_string())
                .unwrap_or_default();
            return Err(unsupported(
                field,
                format!("unknown @control_source field '{key}'; expected {CONTROL_SOURCE_FIELDS}"),
            ));
        }
        _ => {}
    }
    Ok(())
}

fn parse_control_tap(pair: Pair) -> Result<(String, Option<ControlTapAddress>), ParseError> {
    let (line, col) = pair.line_col();
    let inner = pair.into_inner().next().expect("control tap");
    match inner.as_rule() {
        Rule::address => {
            let tap = crate::address::parse_tap_address(inner.as_str())
                .map_err(|error| located_address_error(&inner, error))?;
            Ok((String::new(), Some(tap)))
        }
        Rule::legacy_control_tap => {
            let name = inner
                .into_inner()
                .find(|value| matches!(value.as_rule(), Rule::identifier | Rule::string_literal))
                .map(name_of)
                .ok_or_else(|| ParseError::Syntax {
                    line,
                    col,
                    message: "`from:` needs a track name".into(),
                })?;
            Ok((name, None))
        }
        _ => Err(ParseError::Syntax {
            line,
            col,
            message: "`from:` needs a track name or a clip output tap".into(),
        }),
    }
}

fn parse_control_lfo(pair: Pair) -> Result<Option<ControlLfo>, ParseError> {
    let mut shape = None;
    let mut rate_hz = 1.0;
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::control_lfo_shape => {
                shape = Some(match inner.as_str() {
                    "triangle" => ControlLfoShape::Triangle,
                    "square" => ControlLfoShape::Square,
                    "saw" => ControlLfoShape::Saw,
                    _ => ControlLfoShape::Sine,
                });
            }
            Rule::control_lfo_rate => {
                let freq = inner
                    .into_inner()
                    .find(|pair| pair.as_rule() != Rule::at_sign)
                    .expect("lfo rate frequency");
                rate_hz = parse_freq_value(freq);
            }
            _ => {}
        }
    }
    Ok(shape.map(|shape| ControlLfo { shape, rate_hz }))
}

fn parse_control_formula(pair: Pair) -> Result<Option<String>, ParseError> {
    let field = pair.into_inner().next().unwrap();
    let text = field.as_str().trim();
    if text.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    if let Err(error) = crate::formula::Formula::parse(text) {
        return Err(unsupported(
            field,
            format!("invalid control formula: {error}"),
        ));
    }
    Ok(Some(text.to_string()))
}

const VOCAL_TUNE_FIELDS: &str = "clip, track, scale, snap, reference, cap, window, max_move, amount, retune, formant or vibrato";
const VOCAL_NOTE_FIELDS: &str = "amount, retune, formant, start, length, vibrato or bypass";
const VOCAL_HARMONY_FIELDS: &str = "clip, track, interval, vol, pan (or level)";

fn apply_vocal_tune_prop(
    prop: Pair,
    tune: &mut VocalTune,
    seen: &mut HashSet<&'static str>,
) -> Result<(), ParseError> {
    let selector_key = if prop.as_rule() == Rule::vocal_tune_selector_prop {
        prop.clone()
            .into_inner()
            .next()
            .and_then(|key| match key.as_str() {
                "clip" => Some("clip"),
                "track" => Some("track"),
                _ => None,
            })
    } else {
        None
    };
    let key = selector_key.or(match prop.as_rule() {
        Rule::vocal_tune_scale_prop => Some("scale"),
        Rule::vocal_tune_snap_prop => Some("snap"),
        Rule::vocal_tune_reference_prop => Some("reference"),
        Rule::vocal_tune_cap_prop => Some("cap"),
        Rule::vocal_tune_window_prop => Some("window"),
        Rule::vocal_tune_max_move_prop => Some("max_move"),
        Rule::vocal_tune_amount_prop => Some("amount"),
        Rule::vocal_tune_retune_prop => Some("retune"),
        Rule::vocal_tune_formant_prop => Some("formant"),
        Rule::vocal_tune_vibrato_prop => Some("vibrato"),
        _ => None,
    });
    if let Some(key) = key {
        mark_once(seen, &prop, key)?;
    }
    match prop.as_rule() {
        Rule::vocal_tune_selector_prop => {
            let mut fields = prop.into_inner();
            let key = fields
                .next()
                .map(|pair| pair.as_str().to_string())
                .unwrap_or_default();
            let value = fields.next().map(name_of).unwrap_or_default();
            match key.as_str() {
                "clip" => tune.clip = Some(value),
                "track" => tune.track = Some(value),
                _ => {}
            }
        }
        Rule::vocal_tune_scale_prop => {
            let value = prop.into_inner().next().unwrap();
            let inner = value.into_inner().next().unwrap();
            tune.scale = if inner.as_rule() == Rule::vocal_tune_inherit {
                None
            } else {
                Some(parse_key_signature(inner))
            };
        }
        Rule::vocal_tune_snap_prop => {
            tune.snap = match prop.into_inner().next().unwrap().as_str() {
                "scale" => VocalSnapPolicy::Scale,
                "reference" => VocalSnapPolicy::Reference,
                "off" => VocalSnapPolicy::Off,
                _ => VocalSnapPolicy::Auto,
            };
        }
        Rule::vocal_tune_reference_prop => {
            tune.reference = Some(name_of(prop.into_inner().next().unwrap()));
        }
        Rule::vocal_tune_cap_prop => {
            tune.snap_cap_cents = parse_signed_cents(prop.into_inner().next().unwrap());
        }
        Rule::vocal_tune_window_prop => {
            tune.snap_window_cents = parse_signed_cents(prop.into_inner().next().unwrap());
        }
        Rule::vocal_tune_max_move_prop => {
            tune.max_move_seconds = parse_time_value(prop.into_inner().next().unwrap());
        }
        Rule::vocal_tune_amount_prop => {
            tune.amount = parse_percentage(prop.into_inner().next().unwrap());
        }
        Rule::vocal_tune_retune_prop => {
            tune.retune_seconds = parse_time_value(prop.into_inner().next().unwrap());
        }
        Rule::vocal_tune_formant_prop => {
            tune.formant_cents = parse_signed_cents(prop.into_inner().next().unwrap());
        }
        Rule::vocal_tune_vibrato_prop => {
            tune.vibrato = match prop.into_inner().next().unwrap().as_str() {
                "flatten" => VocalVibratoMode::Flatten,
                "scale" => VocalVibratoMode::Scale,
                _ => VocalVibratoMode::Preserve,
            };
        }
        Rule::vocal_tune_unknown_prop => {
            let field = prop
                .clone()
                .into_inner()
                .next()
                .map(|pair| pair.as_str().to_string())
                .unwrap_or_default();
            return Err(unsupported(
                prop,
                format!("unknown @vocal_tune field '{field}'; expected {VOCAL_TUNE_FIELDS}"),
            ));
        }
        _ => {}
    }
    Ok(())
}

fn parse_vocal_tune(pair: Pair, env: &ParseEnv) -> Result<VocalTune, ParseError> {
    let mut tune = VocalTune::default();
    let mut seen = HashSet::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::identifier | Rule::string_literal => tune.name = name_of(inner),
            Rule::vocal_tune_prop_list => {
                for prop in inner.into_inner() {
                    apply_vocal_tune_prop(prop, &mut tune, &mut seen)?;
                }
            }
            Rule::vocal_tune_body_item => {
                let item = inner.into_inner().next().unwrap();
                if item.as_rule() == Rule::vocal_tune_point_line {
                    tune.notes.push(parse_vocal_tune_point_line(item, env)?);
                } else {
                    apply_vocal_tune_prop(item, &mut tune, &mut seen)?;
                }
            }
            _ => {}
        }
    }
    Ok(tune)
}

fn parse_vocal_tune_point_line(point: Pair, env: &ParseEnv) -> Result<VocalTuneNote, ParseError> {
    let (point_line, point_col) = point.line_col();
    let mut parts = point.into_inner();
    let position_pair = loop {
        match parts.next() {
            Some(pair) if pair.as_rule() == Rule::at_sign => continue,
            Some(pair) => break pair,
            None => {
                return Err(ParseError::Syntax {
                    line: point_line,
                    col: point_col,
                    message: "tune point needs a source-time position".into(),
                });
            }
        }
    };
    let position =
        parse_position_expr_pair(&position_pair, PositionContext::SourceTime, Some(env))?;
    let at = source_position_seconds(&position, &position_pair)?;
    let mut note = VocalTuneNote {
        at,
        authored_position: Some(Box::new(position)),
        target: None,
        amount: None,
        retune_seconds: None,
        formant_cents: None,
        start_seconds: None,
        length: None,
        vibrato: None,
        bypass: false,
    };
    for item in parts {
        match item.as_rule() {
            Rule::vocal_note_target => {
                let (line, col) = item.line_col();
                note.target = Some(parse_vocal_target(item.as_str()).map_err(|expected| {
                    ParseError::Syntax {
                        line,
                        col,
                        message: format!(
                            "invalid tune target `{}`: expected {expected}",
                            item.as_str()
                        ),
                    }
                })?);
            }
            Rule::vocal_note_attr => {
                let mut fields = item.clone().into_inner();
                let key = fields
                    .next()
                    .map(|pair| pair.as_str().to_string())
                    .unwrap_or_default();
                let token = fields
                    .next()
                    .map(|pair| pair.as_str().to_string())
                    .unwrap_or_default();
                let expected = |what: &str| {
                    unsupported(
                        item.clone(),
                        format!("invalid note field '{key}={token}': expected {what}"),
                    )
                };
                match key.as_str() {
                    "amount" => {
                        note.amount =
                            Some(parse_percent_token(&token).ok_or_else(|| expected("0%..100%"))?);
                    }
                    "retune" => {
                        note.retune_seconds = Some(
                            parse_seconds_token(&token)
                                .ok_or_else(|| expected("a time like 25ms"))?,
                        );
                    }
                    "formant" => {
                        note.formant_cents = Some(
                            parse_cents_token(&token)
                                .ok_or_else(|| expected("cents like -150ct"))?,
                        );
                    }
                    "start" => {
                        note.start_seconds = Some(
                            parse_seconds_token(&token)
                                .ok_or_else(|| expected("a relative time like +30ms or -12ms"))?,
                        );
                    }
                    "length" => {
                        let value = token
                            .parse::<f64>()
                            .ok()
                            .filter(|value| value.is_finite())
                            .ok_or_else(|| expected("a length multiplier like 1.08"))?;
                        note.length = Some(value);
                    }
                    "vibrato" => {
                        note.vibrato = Some(match token.as_str() {
                            "preserve" => VocalVibratoMode::Preserve,
                            "flatten" => VocalVibratoMode::Flatten,
                            "scale" => VocalVibratoMode::Scale,
                            _ => return Err(expected("preserve, flatten or scale")),
                        });
                    }
                    "bypass" => {
                        note.bypass =
                            parse_bool_token(&token).ok_or_else(|| expected("true or false"))?;
                    }
                    "at" | "tgt" => {
                        return Err(unsupported(
                            item,
                            format!(
                                "tune note positions and targets are written bare, not `{key}=`"
                            ),
                        ));
                    }
                    _ => {
                        return Err(unsupported(
                            item,
                            format!("unknown note field '{key}'; expected {VOCAL_NOTE_FIELDS}"),
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(note)
}

/// Parse one `@vocal_harmony` block: a selector plus interval, vol and pan.
fn parse_vocal_harmony(pair: Pair) -> Result<VocalHarmony, ParseError> {
    let mut harmony = VocalHarmony::default();
    let mut seen = HashSet::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::identifier | Rule::string_literal => harmony.name = name_of(inner),
            Rule::vocal_harmony_prop_list => {
                for prop in inner.into_inner() {
                    apply_vocal_harmony_prop(prop, &mut harmony, &mut seen)?;
                }
            }
            Rule::vocal_harmony_body_item => {
                let item = inner.into_inner().next().unwrap();
                apply_vocal_harmony_prop(item, &mut harmony, &mut seen)?;
            }
            _ => {}
        }
    }
    Ok(harmony)
}

fn apply_vocal_harmony_prop(
    prop: Pair,
    harmony: &mut VocalHarmony,
    seen: &mut HashSet<&'static str>,
) -> Result<(), ParseError> {
    let selector_key = if prop.as_rule() == Rule::vocal_tune_selector_prop {
        prop.clone()
            .into_inner()
            .next()
            .and_then(|key| match key.as_str() {
                "clip" => Some("clip"),
                "track" => Some("track"),
                _ => None,
            })
    } else {
        None
    };
    let key = selector_key.or(match prop.as_rule() {
        Rule::vocal_harmony_interval_prop => Some("interval"),
        Rule::vocal_harmony_vol_prop | Rule::vocal_harmony_level_prop => Some("volume"),
        Rule::vocal_harmony_pan_prop => Some("pan"),
        _ => None,
    });
    if let Some(key) = key {
        mark_once(seen, &prop, key)?;
    }
    match prop.as_rule() {
        Rule::vocal_tune_selector_prop => {
            let mut fields = prop.into_inner();
            let key = fields
                .next()
                .map(|pair| pair.as_str().to_string())
                .unwrap_or_default();
            let value = fields.next().map(name_of).unwrap_or_default();
            match key.as_str() {
                "clip" => harmony.clip = Some(value),
                "track" => harmony.track = Some(value),
                _ => {}
            }
        }
        Rule::vocal_harmony_interval_prop => {
            let value = prop.into_inner().next().unwrap();
            harmony.interval = value.as_str().parse().map_err(|_| {
                unsupported(
                    value,
                    "invalid interval: expected whole diatonic steps like 2 or -3".to_string(),
                )
            })?;
        }
        Rule::vocal_harmony_vol_prop | Rule::vocal_harmony_level_prop => {
            harmony.level_db = parse_db_value(prop.into_inner().next().unwrap());
        }
        Rule::vocal_harmony_pan_prop => {
            harmony.pan = parse_number(prop.into_inner().next().unwrap());
        }
        Rule::vocal_harmony_unknown_prop => {
            let field = prop
                .clone()
                .into_inner()
                .next()
                .map(|pair| pair.as_str().to_string())
                .unwrap_or_default();
            return Err(unsupported(
                prop,
                format!("unknown @vocal_harmony field '{field}'; expected {VOCAL_HARMONY_FIELDS}"),
            ));
        }
        _ => {}
    }
    Ok(())
}

fn parse_seconds_token(text: &str) -> Option<f64> {
    let value = if let Some(ms) = text.strip_suffix("ms") {
        ms.parse::<f64>().ok()? / 1000.0
    } else {
        text.strip_suffix('s')?.parse::<f64>().ok()?
    };
    value.is_finite().then_some(value)
}

fn parse_percent_token(text: &str) -> Option<f64> {
    let value = text.strip_suffix('%')?.parse::<f64>().ok()?;
    value.is_finite().then_some(value)
}

fn parse_cents_token(text: &str) -> Option<f64> {
    let value = text.strip_suffix("ct")?.parse::<f64>().ok()?;
    value.is_finite().then_some(value)
}

fn parse_bool_token(text: &str) -> Option<bool> {
    match text {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// Decode one tune-target token. The token's shape selects the target kind, so a
/// signed cents value is a relative offset and an unsigned one is absolute.
pub(crate) fn parse_vocal_target(text: &str) -> Result<VocalTarget, &'static str> {
    const EXPECTED: &str = "a pitch like A3, an offset like +2st, a cents target like 5700ct or +25ct, or a degree like 5@4";
    if let Some((degree, octave)) = text.split_once('@') {
        let degree: u8 = degree.parse().map_err(|_| EXPECTED)?;
        let octave: i32 = octave.parse().map_err(|_| EXPECTED)?;
        if !(1..=7).contains(&degree) {
            return Err("a one-based scale degree 1..7");
        }
        return Ok(VocalTarget::Degree { degree, octave });
    }
    if let Some(value) = text.strip_suffix("st") {
        let value: f64 = value.parse().map_err(|_| EXPECTED)?;
        return value
            .is_finite()
            .then_some(VocalTarget::Semitones(value))
            .ok_or(EXPECTED);
    }
    if let Some(value) = text.strip_suffix("ct") {
        let value: f64 = value.parse().map_err(|_| EXPECTED)?;
        if !value.is_finite() {
            return Err(EXPECTED);
        }
        return if text.starts_with('+') || text.starts_with('-') {
            Ok(VocalTarget::OffsetCents(value))
        } else {
            Ok(VocalTarget::Cents(value))
        };
    }
    parse_note_text(text)
        .map(VocalTarget::Pitch)
        .ok_or(EXPECTED)
}

fn parse_signed_cents(pair: Pair) -> f64 {
    pair.as_str()
        .strip_suffix("ct")
        .and_then(|text| text.trim().parse::<f64>().ok())
        .unwrap_or(0.0)
}

fn parse_instrument_path(pair: Pair) -> InstrumentPath {
    let s = pair.as_str();
    match s.split_once('/') {
        Some((category, name)) => InstrumentPath::new(category, name),
        // Bare names denote the drum-kit instrument: the pad grid is the patch.
        None => InstrumentPath::new("drums", s),
    }
}

// ============================================================================
// Mix
// ============================================================================

/// One `route:` line: an optional kind (audio is the default), a source and an
/// effect address in the owner's chain.
fn parse_route_line(pair: Pair) -> Result<InputRoute, ParseError> {
    let (line, col) = pair.line_col();
    let mut kind = RouteKind::Audio;
    let mut source = String::new();
    let mut target = String::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::route_kind => {
                kind = match inner.as_str() {
                    "control" => RouteKind::Control,
                    "midi" => RouteKind::Midi,
                    _ => RouteKind::Audio,
                };
            }
            Rule::route_target => target = inner.as_str().to_string(),
            Rule::identifier | Rule::string_literal => source = name_of(inner),
            _ => {}
        }
    }
    if source.is_empty() || target.is_empty() {
        return Err(ParseError::Syntax {
            line,
            col,
            message: "route needs a source and an effect target (`route: control kick_env -> compression`)"
                .into(),
        });
    }
    Ok(InputRoute {
        kind,
        source,
        target,
    })
}

#[derive(Default)]
struct RouteMapValues {
    level: Option<RouteLevel>,
    tap: Option<RouteTap>,
    pan: Option<f64>,
    layout: Option<String>,
    scope: Option<RouteScope>,
    name: Option<String>,
}

fn parse_route_level_value(pair: Pair) -> RouteLevel {
    let value = if pair.as_rule() == Rule::route_level_value || pair.as_rule() == Rule::send_level {
        pair.into_inner().next().expect("route level value")
    } else {
        pair
    };
    match value.as_rule() {
        Rule::db_value => RouteLevel {
            amount: 10.0_f64.powf(parse_db_value(value) / 20.0),
            percent: None,
        },
        Rule::percentage => {
            let percent = parse_percentage(value);
            RouteLevel {
                amount: percent / 100.0,
                percent: Some(percent),
            }
        }
        _ => RouteLevel {
            amount: value.as_str().parse::<f64>().unwrap_or(0.0),
            percent: None,
        },
    }
}

fn parse_route_scope_value(pair: Pair) -> Result<RouteScope, ParseError> {
    let fallback = pair.clone();
    let inner = pair.into_inner().next().unwrap_or(fallback);
    match inner.as_rule() {
        Rule::route_scope_placement => {
            let name = inner
                .into_inner()
                .find(|value| matches!(value.as_rule(), Rule::identifier | Rule::string_literal))
                .map(name_of)
                .unwrap_or_default();
            Ok(RouteScope::Placement(name))
        }
        Rule::route_scope_word | Rule::identifier => {
            let (line, col) = inner.line_col();
            if inner.as_str() == "all" {
                Ok(RouteScope::All)
            } else {
                Err(ParseError::Syntax {
                    line,
                    col,
                    message: format!(
                        "unknown route scope `{}`; write `all` or `placement(<name>)`",
                        inner.as_str()
                    ),
                })
            }
        }
        _ => Ok(RouteScope::All),
    }
}

fn parse_route_map(pair: Pair) -> Result<RouteMapValues, ParseError> {
    let mut values = RouteMapValues::default();
    let mut seen = HashSet::new();
    let entries: Vec<Pair> = pair
        .into_inner()
        .flat_map(|child| {
            if child.as_rule() == Rule::route_map_entry {
                child.into_inner().collect::<Vec<_>>()
            } else {
                vec![child]
            }
        })
        .collect();
    for entry in entries {
        let key = match entry.as_rule() {
            Rule::route_level_prop => "level",
            Rule::route_tap_prop => "tap",
            Rule::route_pan_prop => "pan",
            Rule::route_layout_prop => "layout",
            Rule::route_scope_prop => "scope",
            Rule::route_name_prop => "name",
            _ => continue,
        };
        mark_once(&mut seen, &entry, key)?;
        let (line, col) = entry.line_col();
        let value = entry.into_inner().next();
        match key {
            "level" => {
                values.level = Some(parse_route_level_value(value.expect("route level")));
            }
            "tap" => {
                let raw = value.expect("route tap");
                let keyword = raw.as_str();
                values.tap =
                    Some(
                        RouteTap::from_keyword(keyword).ok_or_else(|| ParseError::Syntax {
                            line,
                            col,
                            message: format!(
                                "unknown route tap `{keyword}`; write `post`, `pre` or `pre_fx`"
                            ),
                        })?,
                    );
            }
            "pan" => {
                let value = value.expect("route pan");
                let raw_owned = value.as_str().to_string();
                let raw = value
                    .into_inner()
                    .next()
                    .map(|n| n.as_str().to_string())
                    .unwrap_or(raw_owned);
                values.pan = Some(raw.parse::<f64>().unwrap_or(0.0));
            }
            "layout" => {
                values.layout = value.map(name_of);
            }
            "scope" => {
                values.scope = Some(parse_route_scope_value(value.expect("route scope"))?);
            }
            "name" => {
                values.name = value.map(name_of);
            }
            _ => {}
        }
    }
    Ok(values)
}

fn apply_route_map(values: RouteMapValues, entry: &mut RouteEntry) {
    if let Some(level) = values.level {
        entry.level = level;
    }
    if let Some(tap) = values.tap {
        entry.tap = tap;
    }
    if let Some(pan) = values.pan {
        entry.pan = pan;
    }
    if let Some(layout) = values.layout {
        entry.layout = Some(layout);
    }
    if let Some(scope) = values.scope {
        entry.scope = scope;
    }
    if let Some(name) = values.name {
        entry.name = Some(name);
    }
}

fn parse_route_item(pair: Pair) -> Result<RouteEntry, ParseError> {
    let mut parts = pair.into_inner();
    let destination_pair = parts.next().expect("route destination");
    let destination = parse_route_destination_from(&destination_pair)?;
    let mut entry = RouteEntry::plain(destination);
    if let Some(value) = parts.next() {
        match value.as_rule() {
            Rule::route_level_value => entry.level = parse_route_level_value(value),
            Rule::route_map => {
                let values = parse_route_map(value)?;
                apply_route_map(values, &mut entry);
            }
            _ => {}
        }
    }
    Ok(entry)
}

fn parse_routes_line(pair: Pair) -> Result<Vec<RouteEntry>, ParseError> {
    let mut entries = Vec::new();
    for child in pair.into_inner() {
        if child.as_rule() == Rule::route_list {
            for item in child.into_inner() {
                if item.as_rule() == Rule::route_item {
                    entries.push(parse_route_item(item)?);
                }
            }
        }
    }
    Ok(entries)
}

fn parse_mix_line(
    pair: Pair,
    mix: &mut MixState,
    seen: &mut HashSet<&'static str>,
) -> Result<(), ParseError> {
    for child in pair.into_inner() {
        match child.as_rule() {
            Rule::mix_property_list => {
                for prop in child.into_inner() {
                    apply_mix_property(prop, mix, seen)?;
                }
            }
            Rule::mix_property => apply_mix_property(child, mix, seen)?,
            _ => {}
        }
    }
    Ok(())
}

fn apply_mix_property(
    prop: Pair,
    mix: &mut MixState,
    seen: &mut HashSet<&'static str>,
) -> Result<(), ParseError> {
    let inner = if prop.as_rule() == Rule::mix_property {
        prop.into_inner().next().unwrap()
    } else {
        prop
    };
    let key = match inner.as_rule() {
        Rule::vol_prop => Some("volume"),
        Rule::output_prop => Some("output"),
        Rule::pan_prop => Some("pan"),
        Rule::pan_law_prop => Some("pan_law"),
        Rule::send_prop => None,
        Rule::display_name_prop => Some("display_name"),
        Rule::solo_safe_prop => Some("solo_safe"),
        Rule::polarity_prop => Some("polarity"),
        Rule::pdc_prop => Some("pdc"),
        Rule::latency_prop => Some("latency"),
        Rule::smart_disable_prop => Some("smart_disable"),
        Rule::control_prop => Some("control"),
        _ => None,
    };
    if let Some(key) = key {
        mark_once(seen, &inner, key)?;
    }
    match inner.as_rule() {
        Rule::vol_prop => {
            let db = inner.into_inner().next().unwrap();
            mix.volume_db = parse_db_value(db);
        }
        Rule::output_prop => {
            mix.output = Some(name_of(inner.into_inner().next().unwrap()));
        }
        Rule::pan_prop => {
            let val = inner.into_inner().next().unwrap();
            mix.pan = val.as_str().parse::<f64>().unwrap_or(0.0);
        }
        Rule::pan_law_prop => {
            mix.stereo_balance = inner.into_inner().next().unwrap().as_str() == "balance";
        }
        Rule::send_prop => {
            let mut source = None;
            let mut destination = RouteDestination::Bus(String::new());
            let mut amount = 1.0;
            let mut pre_fader = false;
            let mut tap = RouteTap::Post;
            let mut pan = 0.0;
            let mut layout = None;
            let mut scope = RouteScope::All;
            let mut name = None;
            for part in inner.into_inner() {
                match part.as_rule() {
                    Rule::aux_source => {
                        let aux = part.into_inner().next().unwrap();
                        let mut owner = String::new();
                        let mut output = 0u8;
                        for field in aux.into_inner() {
                            match field.as_rule() {
                                Rule::identifier | Rule::string_literal => owner = name_of(field),
                                Rule::integer => {
                                    output = field.as_str().parse::<u8>().unwrap_or(u8::MAX);
                                }
                                _ => {}
                            }
                        }
                        source = Some(SendSource { owner, output });
                    }
                    Rule::route_destination => {
                        destination = parse_route_destination_from(&part)?;
                    }
                    Rule::send_level => {
                        let level = parse_route_level_value(part);
                        amount = level.amount;
                    }
                    Rule::route_map => {
                        let values = parse_route_map(part)?;
                        if let Some(level) = values.level {
                            amount = level.amount;
                        }
                        if let Some(value) = values.tap {
                            tap = value;
                            pre_fader = value == RouteTap::Pre;
                        }
                        if let Some(value) = values.pan {
                            pan = value;
                        }
                        if values.layout.is_some() {
                            layout = values.layout;
                        }
                        if let Some(value) = values.scope {
                            scope = value;
                        }
                        if values.name.is_some() {
                            name = values.name;
                        }
                    }
                    _ => {}
                }
            }
            let (target, stored_destination) = match destination {
                RouteDestination::Bus(bus) if bus != "master" => (bus, None),
                RouteDestination::Master => ("master".to_string(), Some(RouteDestination::Master)),
                RouteDestination::Bus(bus) => (bus.clone(), Some(RouteDestination::Bus(bus))),
                RouteDestination::Sidechain { .. } => (String::new(), Some(destination)),
            };
            mix.sends.push(Send {
                target,
                amount,
                source,
                pre_fader,
                pan,
                destination: stored_destination,
                tap,
                layout,
                scope,
                name,
            });
        }
        Rule::display_name_prop => {
            let value = inner.into_inner().next().unwrap();
            mix.overrides.display_name = Some(parse_string_literal(value));
        }
        Rule::solo_safe_prop => {
            let val = inner.into_inner().next().unwrap();
            mix.overrides.solo_safe = val.as_str() == "true";
        }
        Rule::polarity_prop => {
            let val = inner.into_inner().next().unwrap();
            mix.polarity_inverted = matches!(val.as_str(), "invert" | "true");
        }
        Rule::pdc_prop => {
            let val = inner.into_inner().next().unwrap();
            mix.latency_compensation = match val.as_str() {
                "off" => LatencyCompensation::Off,
                "when_recording" => LatencyCompensation::WhenRecording,
                _ => LatencyCompensation::On,
            };
        }
        Rule::latency_prop => {
            let val = inner.into_inner().next().unwrap();
            let (line, col) = val.line_col();
            let written = val.as_str();
            mix.latency_offset = written.parse::<i32>().map_err(|_| ParseError::Syntax {
                line,
                col,
                message: format!("latency: {written} is outside -2147483648..=2147483647 samples"),
            })?;
        }
        Rule::smart_disable_prop => {
            let val = inner.into_inner().next().unwrap();
            mix.smart_disable = val.as_str() == "true";
        }
        Rule::control_prop => {
            let mut source = String::new();
            let mut depth_db = 0.0;
            for field in inner.into_inner() {
                match field.as_rule() {
                    Rule::identifier | Rule::string_literal => source = name_of(field),
                    Rule::db_value => depth_db = parse_db_value(field),
                    _ => {}
                }
            }
            mix.control_gain = Some(ControlGain { source, depth_db });
        }
        _ => {}
    }
    Ok(())
}

// ============================================================================
// Effects
// ============================================================================

/// Refuse near-miss unit spellings in an effect value token with the canonical
/// rewrite hint.
fn reject_value_near_miss(raw: &str, line: usize, col: usize) -> Result<(), ParseError> {
    let bytes = raw.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let start = index;
        if matches!(bytes[index], b'+' | b'-') {
            index += 1;
        }
        let digits = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == digits {
            let Some(&byte) = bytes.get(index) else {
                break;
            };
            if byte.is_ascii_alphabetic() {
                let word_start = index;
                while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
                    index += 1;
                }
                let word = &raw[word_start..index];
                if let Some(suggestion) = crate::units::near_miss_suggestion(word)
                    && suggestion != word
                {
                    return Err(ParseError::Syntax {
                        line,
                        col: col + raw[..word_start].chars().count(),
                        message: format!("unknown unit `{word}`; write `{suggestion}`"),
                    });
                }
                continue;
            }
            index += 1;
            continue;
        }
        if bytes.get(index) == Some(&b'.') {
            index += 1;
            while index < bytes.len() && bytes[index].is_ascii_digit() {
                index += 1;
            }
        }
        let number = &raw[start..index];
        if index < bytes.len() && bytes[index].is_ascii_alphabetic() {
            let unit_start = index;
            while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
                index += 1;
            }
            let unit = &raw[unit_start..index];
            let canonical = if unit.eq_ignore_ascii_case("bpm") {
                None
            } else if let Some(suggestion) = crate::units::near_miss_suggestion(unit) {
                (suggestion != unit).then(|| format!("{number}{suggestion}"))
            } else {
                None
            };
            if let Some(canonical) = canonical {
                return Err(ParseError::Syntax {
                    line,
                    col: col + raw[..unit_start].chars().count(),
                    message: format!("unknown unit `{unit}`; write `{canonical}`"),
                });
            }
        }
    }
    Ok(())
}

fn parse_effects_block(pair: Pair) -> Result<Vec<Effect>, ParseError> {
    let mut effects = Vec::new();

    for inner in pair.into_inner() {
        if inner.as_rule() == Rule::effect_entry {
            effects.push(parse_effect_entry(inner)?);
        }
    }

    Ok(effects)
}

fn parse_effect_entry(pair: Pair) -> Result<Effect, ParseError> {
    let mut label = None;
    let mut effect_type = None;
    let mut params = Vec::new();
    // `bypass` is an effect field, not a device parameter, so it leaves the
    // parameter list wherever the entry writes it.
    let mut bypass: Option<bool> = None;

    for child in pair.clone().into_inner() {
        match child.as_rule() {
            Rule::effect_label => {
                if let Some(name) = child.into_inner().next() {
                    label = Some(name_of(name));
                }
            }
            Rule::effect_type => {
                let type_pair = child;
                let mut inner = type_pair.clone().into_inner();
                effect_type = Some(match inner.next() {
                    Some(plugin) if plugin.as_rule() == Rule::plugin_effect_type => {
                        let id_pair = plugin.into_inner().next().expect("plugin id");
                        let raw = id_pair.as_str();
                        let id = if raw.starts_with('"') {
                            serde_json::from_str::<String>(raw).map_err(|_| {
                                let (line, col) = id_pair.line_col();
                                ParseError::Syntax {
                                    line,
                                    col,
                                    message: "invalid quoted plugin identifier".into(),
                                }
                            })?
                        } else {
                            raw.to_string()
                        };
                        EffectType::Plugin(id)
                    }
                    Some(builtin) => {
                        let name = builtin.as_str();
                        EffectType::builtin_from_name(name).ok_or_else(|| {
                            let (line, col) = builtin.line_col();
                            ParseError::Syntax {
                                line,
                                col,
                                message: format!("unknown effect type: {name}"),
                            }
                        })?
                    }
                    None => {
                        let raw = type_pair.as_str();
                        EffectType::builtin_from_name(raw).ok_or_else(|| {
                            let (line, col) = type_pair.line_col();
                            ParseError::Syntax {
                                line,
                                col,
                                message: format!("unknown effect type: {raw}"),
                            }
                        })?
                    }
                });
            }
            Rule::effect_params => {
                for ep in child.into_inner() {
                    if ep.as_rule() != Rule::effect_param {
                        continue;
                    }
                    let mut ep_inner = ep.into_inner();
                    let name_pair = ep_inner.next().unwrap();
                    let name = name_pair.as_str().to_string();
                    let raw_pair = ep_inner.next().unwrap();
                    let (value_line, value_col) = raw_pair.line_col();
                    let raw_value = raw_pair.as_str().to_string();
                    if !raw_value.starts_with('"') {
                        reject_value_near_miss(&raw_value, value_line, value_col)?;
                    }
                    if name == "bypass" {
                        let (line, col) = name_pair.line_col();
                        if bypass.is_some() {
                            return Err(ParseError::Syntax {
                                line,
                                col,
                                message: "bypass appears twice".into(),
                            });
                        }
                        bypass = Some(parse_bool_token(&raw_value).ok_or_else(|| {
                            ParseError::Syntax {
                                line,
                                col,
                                message: "bypass expects true or false".into(),
                            }
                        })?);
                        continue;
                    }
                    let value = if raw_value.starts_with('"') {
                        let (line, col) = name_pair.line_col();
                        ParamValue::String(serde_json::from_str(&raw_value).map_err(|error| {
                            ParseError::Syntax {
                                line,
                                col,
                                message: format!("invalid quoted effect value: {error}"),
                            }
                        })?)
                    } else {
                        parse_effect_value(&raw_value)
                    };
                    params.push((name, value));
                }
            }
            _ => {}
        }
    }

    let effect_type = effect_type.ok_or_else(|| {
        let (line, col) = pair.line_col();
        ParseError::Syntax {
            line,
            col,
            message: "effect entry needs an effect type".into(),
        }
    })?;

    // Extract sidechain from params
    let sidechain_source =
        params
            .iter()
            .find(|(k, _)| k == "sidechain")
            .and_then(|(_, v)| match v {
                ParamValue::String(s) => Some(s.clone()),
                _ => None,
            });
    params.retain(|(k, _)| k != "sidechain");

    Ok(Effect {
        label,
        effect_type,
        params,
        bypass: bypass.unwrap_or(false),
        sidechain_source,
    })
}

// ============================================================================
// Phrase
// ============================================================================

fn parse_playlist_lane(
    property: Pair,
    target: &mut Option<std::num::NonZeroU16>,
) -> Result<(), ParseError> {
    let value = property.into_inner().next().unwrap();
    let (line, col) = value.line_col();
    if target.is_some() {
        return Err(ParseError::Syntax {
            line,
            col,
            message: "Duplicate playlist_lane".into(),
        });
    }
    *target = Some(value.as_str().parse().map_err(|_| ParseError::Syntax {
        line,
        col,
        message: "playlist_lane must be an integer from 1 to 65535".into(),
    })?);
    Ok(())
}

fn apply_phrase_prop(
    prop: Pair,
    channel: &mut Option<u8>,
    playlist_lane: &mut Option<std::num::NonZeroU16>,
    seen: &mut HashSet<&'static str>,
) -> Result<(), ParseError> {
    let inner = if prop.as_rule() == Rule::phrase_prop {
        prop.into_inner().next().unwrap()
    } else {
        prop
    };
    let key = match inner.as_rule() {
        Rule::ch_prop | Rule::channel_prop => Some("channel"),
        Rule::playlist_lane_prop => Some("playlist_lane"),
        _ => None,
    };
    if let Some(key) = key {
        mark_once(seen, &inner, key)?;
    }
    match inner.as_rule() {
        Rule::ch_prop | Rule::channel_prop => {
            let value = inner.into_inner().next().unwrap();
            let (line, col) = value.line_col();
            *channel = Some(parse_midi_channel_text(value.as_str(), line, col)?);
        }
        Rule::playlist_lane_prop => parse_playlist_lane(inner, playlist_lane)?,
        _ => {}
    }
    Ok(())
}

fn parse_phrase(pair: Pair, env: &ParseEnv) -> Result<Phrase, ParseError> {
    let mut name = String::new();
    let mut time_range = None;
    let mut items = Vec::new();
    let mut pedals = Vec::new();
    let mut hairpins = Vec::new();
    let mut controllers = Vec::new();
    let mut channel = None;
    let mut playlist_lane = None;
    let mut previous_end_position = None;
    let mut placement_bpm = env.base_tempo();
    let mut seen = HashSet::new();

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::phrase_header => {
                for h in inner.into_inner() {
                    match h.as_rule() {
                        Rule::identifier | Rule::string_literal => name = name_of(h),
                        Rule::time_range => {
                            let range = parse_time_range_pair(h, env)?;
                            let start_quarter = range
                                .start
                                .resolve_musical_exact(env.properties())
                                .map(|value| value.to_f64())
                                .unwrap_or(0.0);
                            placement_bpm = env.tempo_at_quarter(start_quarter);
                            time_range = Some(range);
                        }
                        Rule::phrase_prop_list => {
                            for prop in h.into_inner() {
                                apply_phrase_prop(
                                    prop,
                                    &mut channel,
                                    &mut playlist_lane,
                                    &mut seen,
                                )?;
                            }
                        }
                        Rule::phrase_prop => {
                            apply_phrase_prop(h, &mut channel, &mut playlist_lane, &mut seen)?;
                        }
                        _ => {}
                    }
                }
            }
            Rule::phrase_prop => {
                apply_phrase_prop(inner, &mut channel, &mut playlist_lane, &mut seen)?;
            }
            Rule::phrase_event => {
                // Only a malformed comma needs the previous event's end line;
                // resolving every end position rescans the source per note.
                let end_position = inner.as_span().end_pos();
                let evt = inner.into_inner().next().unwrap();
                match evt.as_rule() {
                    Rule::note_line => items.push(parse_note_line(evt, env, placement_bpm)?),
                    Rule::rest_event => {
                        let position = evt.line_col();
                        items.push(ParsedNote::Single(
                            Box::new(parse_rest_event(evt, env)?),
                            position,
                        ));
                    }
                    Rule::controller_event => items.push(ParsedNote::Controller(Box::new(
                        parse_controller_event(evt, env, placement_bpm)?,
                    ))),
                    Rule::pedal_event => pedals.push(parse_pedal_event(evt, env, placement_bpm)?),
                    Rule::pedal_missing_position => return Err(pedal_needs_position(evt)),
                    Rule::hairpin_event => {
                        hairpins.push(parse_hairpin_event(evt, env, placement_bpm)?)
                    }
                    Rule::hairpin_missing_position => return Err(hairpin_needs_position(evt)),
                    Rule::unclosed_chord => return Err(unclosed_chord_error(evt)),
                    Rule::bad_comma_line => return Err(comma_error(evt, previous_end_position)),
                    Rule::bar_line => {} // skip bar lines (visual only)
                    _ => {}
                }
                previous_end_position = Some(end_position);
            }
            _ => {}
        }
    }

    // Sequential model: each event starts where the previous one ended; rests
    // advance the position without sounding. A chord token expands into one
    // event per pitch, all sharing the chord's start and duration. A pedal mark
    // always carries its own position, so it never takes part in the sequence.
    let mut events = Vec::new();
    let mut positions = Vec::new();
    expand_notes(items, &mut events, &mut positions, &mut controllers);
    check_gliss_successors(&events, &positions, "phrase")?;

    Ok(Phrase {
        name,
        playlist_lane,
        time_range,
        events: events.into(),
        pedals,
        hairpins,
        controllers: controllers.into(),
        channel,
    })
}

fn parse_pedal_event(
    pair: Pair,
    env: &ParseEnv,
    placement_bpm: crate::units::Rational,
) -> Result<PedalEvent, ParseError> {
    let mut beat = 0.0;
    let mut down = true;
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::note_position => {
                let position = parse_note_position_pair(&inner, env)?;
                let (line, col) = inner.line_col();
                let quarters = position
                    .resolve_clip_quarters(env.properties(), placement_bpm)
                    .map_err(|message| ParseError::Syntax { line, col, message })?;
                beat = quarters.to_f64();
            }
            Rule::pedal_state => down = inner.as_str() == "down",
            _ => {}
        }
    }
    Ok(PedalEvent { beat, down })
}

fn parse_hairpin_event(
    pair: Pair,
    env: &ParseEnv,
    placement_bpm: crate::units::Rational,
) -> Result<HairpinMark, ParseError> {
    let mut beat = 0.0;
    let mut kind = HairpinKind::Crescendo;
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::note_position => {
                let position = parse_note_position_pair(&inner, env)?;
                let (line, col) = inner.line_col();
                let quarters = position
                    .resolve_clip_quarters(env.properties(), placement_bpm)
                    .map_err(|message| ParseError::Syntax { line, col, message })?;
                beat = quarters.to_f64();
            }
            Rule::hairpin_kind => {
                kind = HairpinKind::from_keyword(inner.as_str()).unwrap_or(kind);
            }
            _ => {}
        }
    }
    Ok(HairpinMark { beat, kind })
}

fn hairpin_needs_position(pair: Pair) -> ParseError {
    unsupported(
        pair,
        "hairpin needs a position: write `@2.0 cresc` or `@2.0 dim`".into(),
    )
}

fn hairpin_in_hits(pair: Pair) -> ParseError {
    unsupported(
        pair,
        "a hairpin needs sustained notes: drum hits are one-shots, so put `@2.0 cresc` in a @phrase or a pattern's `events:` block".into(),
    )
}

fn pedal_needs_position(pair: Pair) -> ParseError {
    unsupported(
        pair,
        "pedal needs a position: write `@2.0 pedal down` or `@4.0 pedal up`".into(),
    )
}

fn pedal_in_hits(pair: Pair) -> ParseError {
    unsupported(
        pair,
        "pedal needs notes: drum hits are one-shots, so put the pedal in a @phrase or in a pattern's `events:` block".into(),
    )
}

fn pedal_outside_phrase(pair: Pair) -> ParseError {
    unsupported(
        pair,
        "pedal belongs to a phrase: write it inside `@phrase` or a pattern's `events:` block"
            .into(),
    )
}

// === Controller events and MIDI channels ===

fn parse_midi_channel_text(text: &str, line: usize, col: usize) -> Result<u8, ParseError> {
    match text.parse::<u8>() {
        Ok(value) if oc_device_schema::midi::is_channel(value) => Ok(value),
        Ok(_) => Err(ParseError::Syntax {
            line,
            col,
            message: format!(
                "MIDI channel {text} is outside {}..={}",
                oc_device_schema::midi::CHANNEL_MIN,
                oc_device_schema::midi::CHANNEL_MAX
            ),
        }),
        Err(_) => Err(ParseError::Syntax {
            line,
            col,
            message: format!(
                "MIDI channel must be an integer from {} to {}, got `{text}`",
                oc_device_schema::midi::CHANNEL_MIN,
                oc_device_schema::midi::CHANNEL_MAX
            ),
        }),
    }
}

fn parse_channel_attr_pair(pair: &Pair) -> Result<u8, ParseError> {
    let (line, col) = pair.line_col();
    let text = pair.as_str();
    let value = text.strip_prefix("ch=").unwrap_or(text);
    let value_col = col + "ch=".chars().count();
    parse_midi_channel_text(value, line, value_col)
}

fn channel_hint_error(key_pair: &Pair) -> ParseError {
    let (line, col) = key_pair.line_col();
    ParseError::Syntax {
        line,
        col,
        message: "per-event MIDI channel is written `ch=`, not `channel=`".into(),
    }
}

fn validate_7bit_value(pair: &Pair, label: &str) -> Result<u8, ParseError> {
    let (line, col) = pair.line_col();
    let text = pair.as_str();
    if let Some(percent_text) = text.strip_suffix('%') {
        let percent = percent_text.parse::<f64>().map_err(|_| ParseError::Syntax {
            line,
            col,
            message: format!(
                "{label} value `{text}` must be an integer from 0 to 127 or a percentage from 0% to 100%"
            ),
        })?;
        return crate::controller::percent_to_7bit(percent).map_err(|_| ParseError::Syntax {
            line,
            col,
            message: format!("{label} value `{text}` is outside 0%..=100%"),
        });
    }
    if text.contains('.') {
        return Err(ParseError::Syntax {
            line,
            col,
            message: format!(
                "{label} value `{text}` must be an integer from 0 to 127 or a percentage from 0% to 100%"
            ),
        });
    }
    match text.parse::<i128>() {
        Ok(value)
            if value >= i128::from(oc_device_schema::midi::SEVEN_BIT_MIN)
                && value <= i128::from(oc_device_schema::midi::SEVEN_BIT_MAX) =>
        {
            Ok(value as u8)
        }
        Ok(_) => Err(ParseError::Syntax {
            line,
            col,
            message: format!(
                "{label} value {text} is outside {}..={}",
                oc_device_schema::midi::SEVEN_BIT_MIN,
                oc_device_schema::midi::SEVEN_BIT_MAX
            ),
        }),
        Err(_) => Err(ParseError::Syntax {
            line,
            col,
            message: format!(
                "{label} value `{text}` must be an integer from 0 to 127 or a percentage from 0% to 100%"
            ),
        }),
    }
}

fn controller_token_line_error(token: &Pair, expected_line: usize) -> Option<ParseError> {
    let (line, col) = token.line_col();
    if line == expected_line {
        return None;
    }
    Some(ParseError::Syntax {
        line,
        col,
        message: "controller event must stay on one line".into(),
    })
}

fn parse_cc_event(pair: Pair) -> Result<ControllerKind, ParseError> {
    let mut inner = pair.into_inner();
    let name = inner.next().expect("cc name");
    let value = inner.next().expect("cc value");
    let (line, col) = name.line_col();
    if let Some(error) = controller_token_line_error(&value, line) {
        return Err(error);
    }
    let text = name.as_str();
    let digits = text.strip_prefix("cc").unwrap_or(text);
    let number = digits
        .parse::<u8>()
        .ok()
        .filter(|number| oc_device_schema::midi::is_seven_bit(*number))
        .ok_or_else(|| ParseError::Syntax {
            line,
            col,
            message: format!(
                "unknown controller `{text}`: controller numbers are {}..={}",
                oc_device_schema::midi::SEVEN_BIT_MIN,
                oc_device_schema::midi::SEVEN_BIT_MAX
            ),
        })?;
    let value = validate_7bit_value(&value, &format!("cc{number}"))?;
    Ok(ControllerKind::ControlChange {
        controller: number,
        value,
    })
}

fn parse_bend_event(pair: Pair) -> Result<ControllerKind, ParseError> {
    let mut inner = pair.into_inner();
    let keyword = inner.next().expect("bend keyword");
    let value = inner.next().expect("bend value");
    let keyword_line = keyword.line_col().0;
    if let Some(error) = controller_token_line_error(&value, keyword_line) {
        return Err(error);
    }
    let (line, col) = value.line_col();
    match value.as_rule() {
        Rule::bend_raw => {
            let text = value.as_str();
            let raw_text = text.strip_prefix("raw=").unwrap_or(text);
            let raw_col = col + "raw=".chars().count();
            let raw = raw_text.parse::<i64>().map_err(|_| ParseError::Syntax {
                line,
                col: raw_col,
                message: format!(
                    "bend raw value `{raw_text}` must be an integer from -8192 to 8191"
                ),
            })?;
            if raw < i64::from(oc_device_schema::midi::PITCH_BEND_MIN)
                || raw > i64::from(oc_device_schema::midi::PITCH_BEND_MAX)
            {
                return Err(ParseError::Syntax {
                    line,
                    col: raw_col,
                    message: format!(
                        "bend raw value {raw_text} is outside {}..={}",
                        oc_device_schema::midi::PITCH_BEND_MIN,
                        oc_device_schema::midi::PITCH_BEND_MAX
                    ),
                });
            }
            Ok(ControllerKind::PitchBend {
                value: PitchBendValue::Raw { value: raw as i16 },
            })
        }
        _ => Ok(ControllerKind::PitchBend {
            value: PitchBendValue::Semitones {
                semitones: parse_bend_amount(&value)?.semitones(),
            },
        }),
    }
}

fn parse_bend_amount(value: &Pair<'_>) -> Result<crate::controller::BendInterval, ParseError> {
    use crate::controller::BendInterval;
    let (line, col) = value.line_col();
    let text = value.as_str().trim_end();
    let invalid = || ParseError::InvalidBendAmount {
        line,
        col,
        value: text.into(),
    };
    OcpParser::parse(Rule::bend_interval, text).map_err(|_| invalid())?;
    let interval = if let Some(number) = text.strip_suffix("st") {
        BendInterval::from_semitones(number.parse().map_err(|_| invalid())?)
    } else {
        let number = text.strip_suffix("ct").ok_or_else(invalid)?;
        BendInterval::from_cents(number.parse().map_err(|_| invalid())?)
    };
    if interval.semitones().abs() > oc_device_schema::midi::BEND_RANGE_MAX_SEMITONES {
        return Err(ParseError::Syntax {
            line,
            col,
            message: format!(
                "bend value `{text}` is outside the supported range -{}st..={}st",
                oc_device_schema::midi::BEND_RANGE_MAX_SEMITONES,
                oc_device_schema::midi::BEND_RANGE_MAX_SEMITONES
            ),
        });
    }
    Ok(interval)
}

fn parse_pressure_event(pair: Pair) -> Result<ControllerKind, ParseError> {
    let mut inner = pair.into_inner();
    let keyword = inner.next().expect("pressure keyword");
    let value = inner.next().expect("pressure value");
    if let Some(error) = controller_token_line_error(&value, keyword.line_col().0) {
        return Err(error);
    }
    Ok(ControllerKind::ChannelPressure {
        pressure: validate_7bit_value(&value, "pressure")?,
    })
}

fn parse_poly_note(pair: &Pair) -> Result<Pitch, ParseError> {
    let (line, col) = pair.line_col();
    let text = pair.as_str();
    if let Some(pitch) = Pitch::from_text(text) {
        if pitch.checked_to_midi().is_none() {
            return Err(ParseError::Syntax {
                line,
                col,
                message: format!(
                    "poly pressure note `{text}` is outside MIDI {}..={}",
                    oc_device_schema::midi::SEVEN_BIT_MIN,
                    oc_device_schema::midi::SEVEN_BIT_MAX
                ),
            });
        }
        return Ok(pitch);
    }
    let digits = text
        .strip_prefix('+')
        .or_else(|| text.strip_prefix('-'))
        .unwrap_or(text);
    if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
        let number = text.parse::<i64>().map_err(|_| ParseError::Syntax {
            line,
            col,
            message: format!(
                "poly pressure note `{text}` is outside MIDI {}..={}",
                oc_device_schema::midi::SEVEN_BIT_MIN,
                oc_device_schema::midi::SEVEN_BIT_MAX
            ),
        })?;
        if number < i64::from(oc_device_schema::midi::SEVEN_BIT_MIN)
            || number > i64::from(oc_device_schema::midi::SEVEN_BIT_MAX)
        {
            return Err(ParseError::Syntax {
                line,
                col,
                message: format!(
                    "poly pressure note `{text}` is outside MIDI {}..={}",
                    oc_device_schema::midi::SEVEN_BIT_MIN,
                    oc_device_schema::midi::SEVEN_BIT_MAX
                ),
            });
        }
        return Pitch::from_midi(number as u8).ok_or_else(|| ParseError::Syntax {
            line,
            col,
            message: format!(
                "poly pressure note `{text}` is outside MIDI {}..={}",
                oc_device_schema::midi::SEVEN_BIT_MIN,
                oc_device_schema::midi::SEVEN_BIT_MAX
            ),
        });
    }
    Err(ParseError::Syntax {
        line,
        col,
        message: format!(
            "poly pressure note `{text}` is not a pitch: write a note such as C4 or a MIDI note number 0..=127"
        ),
    })
}

fn parse_poly_event(pair: Pair) -> Result<ControllerKind, ParseError> {
    let mut inner = pair.into_inner();
    let keyword = inner.next().expect("poly keyword");
    let note = inner.next().expect("poly note");
    let value = inner.next().expect("poly value");
    let line = keyword.line_col().0;
    if let Some(error) = controller_token_line_error(&note, line) {
        return Err(error);
    }
    if let Some(error) = controller_token_line_error(&value, line) {
        return Err(error);
    }
    Ok(ControllerKind::PolyPressure {
        note: parse_poly_note(&note)?,
        pressure: validate_7bit_value(&value, "poly pressure")?,
    })
}

fn parse_controller_event(
    pair: Pair,
    env: &ParseEnv,
    placement_bpm: crate::units::Rational,
) -> Result<ControllerEvent, ParseError> {
    let (line, start_col) = pair.line_col();
    let mut start_beat = 0.0;
    let mut position = None;
    let mut kind = None;
    let mut channel = None;
    for child in pair.into_inner() {
        if child.line_col().0 != line {
            let (child_line, child_col) = child.line_col();
            return Err(ParseError::Syntax {
                line: child_line,
                col: child_col,
                message: "controller event must stay on one line".into(),
            });
        }
        match child.as_rule() {
            Rule::note_position => {
                let exact = parse_note_position_pair(&child, env)?;
                let (pos_line, pos_col) = child.line_col();
                let quarters = exact
                    .resolve_clip_quarters(env.properties(), placement_bpm)
                    .map_err(|message| ParseError::Syntax {
                        line: pos_line,
                        col: pos_col,
                        message,
                    })?;
                start_beat = quarters.to_f64();
                position = Some(Box::new(exact));
            }
            Rule::cc_event => kind = Some(parse_cc_event(child)?),
            Rule::bend_event => kind = Some(parse_bend_event(child)?),
            Rule::pressure_event => kind = Some(parse_pressure_event(child)?),
            Rule::poly_event => kind = Some(parse_poly_event(child)?),
            Rule::controller_attr => {
                let attr = child.into_inner().next().expect("controller attribute");
                match attr.as_rule() {
                    Rule::channel_attr => {
                        let (attr_line, attr_col) = attr.line_col();
                        if channel.is_some() {
                            return Err(ParseError::Syntax {
                                line: attr_line,
                                col: attr_col,
                                message: "duplicate attribute `ch`: write it once".into(),
                            });
                        }
                        channel = Some(parse_channel_attr_pair(&attr)?);
                    }
                    Rule::generic_mod => {
                        let mut gm = attr.into_inner();
                        let key_pair = gm.next().expect("attribute key");
                        let (key_line, key_col) = key_pair.line_col();
                        let key = key_pair.as_str();
                        if key == "channel" {
                            return Err(ParseError::Syntax {
                                line: key_line,
                                col: key_col,
                                message: "per-event MIDI channel is written `ch=`, not `channel=`"
                                    .into(),
                            });
                        }
                        return Err(ParseError::Syntax {
                            line: key_line,
                            col: key_col,
                            message: format!(
                                "unknown controller attribute `{key}`: only `ch=` is accepted on a controller event"
                            ),
                        });
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    let kind = kind.ok_or_else(|| ParseError::Syntax {
        line,
        col: start_col,
        message: "missing controller event".into(),
    })?;
    Ok(ControllerEvent {
        start_beat,
        position,
        channel,
        kind,
    })
}

/// A parsed note event before sequential positions are assigned. Events written
/// on one comma-separated line keep their members together until then, so every
/// member gets the line's start.
enum ParsedNote {
    Single(Box<NoteEvent>, (usize, usize)),
    Line(Vec<(NoteEvent, (usize, usize))>),
    Controller(Box<ControllerEvent>),
}

/// Assign `start_beat` in sequential order; a line's members all share its
/// start, and the line advances the position by its longest member. `positions`
/// keeps each emitted event's source position for the refusals that need the
/// whole phrase (a gliss mark has to name its destination).
fn expand_notes(
    items: Vec<ParsedNote>,
    events: &mut Vec<NoteEvent>,
    positions: &mut Vec<(usize, usize)>,
    controllers: &mut Vec<ControllerEvent>,
) {
    let mut sequential_beat = 0.0;
    for item in items {
        match item {
            ParsedNote::Single(mut event, position) => {
                if !event.explicit_position {
                    event.start_beat = sequential_beat;
                }
                sequential_beat = sequential_beat.max(event.start_beat + event.duration.to_beats());
                events.push(*event);
                positions.push(position);
            }
            ParsedNote::Line(members) => {
                let start_beat = if members[0].0.explicit_position {
                    members[0].0.start_beat
                } else {
                    sequential_beat
                };
                let mut end_beat = start_beat;
                for (member, _) in &members {
                    end_beat = end_beat.max(start_beat + member.duration.to_beats());
                }
                sequential_beat = sequential_beat.max(end_beat);
                for (mut member, position) in members {
                    member.start_beat = start_beat;
                    events.push(member);
                    positions.push(position);
                }
            }
            ParsedNote::Controller(mut controller) => {
                if controller.position.is_none() {
                    controller.start_beat = sequential_beat;
                }
                // A controller is durationless; the shared cursor still follows
                // the line's absolute position when it moves forward.
                sequential_beat = sequential_beat.max(controller.start_beat);
                controllers.push(*controller);
            }
        }
    }
}

// ============================================================================
// Note Event
// ============================================================================

/// One source line: `@N <member>, <member>, ...`. Every member shares the
/// line's position; the members may also carry chord tokens, which expand to
/// one event per pitch.
fn parse_note_line(
    pair: Pair,
    env: &ParseEnv,
    placement_bpm: crate::units::Rational,
) -> Result<ParsedNote, ParseError> {
    // Pairs share pest's line index; a span position scans from the file head.
    let line_start = pair.line_col().0;
    let mut start_beat = 0.0;
    let mut explicit_position = false;
    let mut exact_position: Option<Position> = None;
    let mut grace = false;
    let mut members: Vec<NoteMember> = Vec::new();
    let mut pending_comma: Option<Pair> = None;

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::grace_prefix => grace = true,
            Rule::note_position => {
                let position = parse_note_position_pair(&inner, env)?;
                let (line, col) = inner.line_col();
                let quarters = position
                    .resolve_clip_quarters(env.properties(), placement_bpm)
                    .map_err(|message| ParseError::Syntax { line, col, message })?;
                start_beat = quarters.to_f64();
                explicit_position = true;
                exact_position = Some(position);
            }
            Rule::comma => pending_comma = Some(inner),
            Rule::note_member => {
                if let Some(comma) = pending_comma.take() {
                    let (comma_line, comma_col) = comma.line_col();
                    let member_line = inner.line_col().0;
                    if comma_line != line_start || member_line != line_start {
                        return Err(ParseError::Syntax {
                            line: comma_line,
                            col: comma_col,
                            message:
                                "comma list cannot span a line break: keep every member on one line"
                                    .into(),
                        });
                    }
                }
                members.push(parse_note_member(inner, env)?);
            }
            _ => {}
        }
    }

    let mut seen: Vec<Pitch> = Vec::new();
    let mut events = Vec::new();
    for member in &members {
        let mark =
            crate::gliss::form(&member.event.modifiers).map_err(|message| ParseError::Syntax {
                line: member.line,
                col: member.col,
                message,
            })?;
        // A mark slides from its own note to a destination, so a note that
        // shares its onset with another pitch has no line of its own to slide.
        if members.len() > 1
            && let Some(mark) = mark
        {
            return Err(ParseError::Syntax {
                line: member.line,
                col: member.col,
                message: format!(
                    "{} needs a line of its own: a comma-list member sounds with every other member, so it cannot glide — move the mark to a single note",
                    mark.spelling()
                ),
            });
        }
        if members.len() > 1
            && let Some(ornament) =
                crate::ornament::form(&member.event.modifiers).map_err(|message| {
                    ParseError::Syntax {
                        line: member.line,
                        col: member.col,
                        message,
                    }
                })?
            && ornament.changes_pitch()
        {
            return Err(ParseError::Syntax {
                line: member.line,
                col: member.col,
                message: format!(
                    "ornament={} needs a line of its own: a comma-list member sounds with every other member, so it cannot become a trill or mordent — move the mark to a single note",
                    ornament.as_token()
                ),
            });
        }
        for pitch in &member.pitches {
            if seen.contains(pitch) {
                return Err(ParseError::Syntax {
                    line: member.line,
                    col: member.col,
                    message: format!(
                        "comma list repeats pitch {}: list each pitch once",
                        format_pitch_text(pitch)
                    ),
                });
            }
            seen.push(*pitch);
            events.push((
                NoteEvent {
                    pitch: *pitch,
                    start_beat,
                    explicit_position,
                    position: exact_position.clone().map(Box::new),
                    grace,
                    ..member.event.clone()
                },
                (member.line, member.col),
            ));
        }
    }

    if events.len() == 1 {
        let (event, position) = events.pop().unwrap();
        Ok(ParsedNote::Single(Box::new(event), position))
    } else {
        Ok(ParsedNote::Line(events))
    }
}

struct NoteMember {
    pitches: Vec<Pitch>,
    event: NoteEvent,
    line: usize,
    col: usize,
}

fn parse_note_member(pair: Pair, env: &ParseEnv) -> Result<NoteMember, ParseError> {
    let (line, col) = pair.line_col();
    let mut pitches = None;
    let mut duration = None;
    let mut dynamics = None;
    let mut articulation = None;
    let mut vibrato = None;
    let mut expression = None;
    let mut pitch_bend = None;
    let mut channel = None;
    let mut modifiers = Vec::new();

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::note_head => {
                let head = inner.into_inner().next().unwrap();
                match head.as_rule() {
                    Rule::pitch => pitches = Some(vec![parse_pitch(head)?]),
                    Rule::chord => pitches = Some(parse_chord(head)?),
                    _ => {}
                }
            }
            Rule::duration => duration = Some(parse_duration(inner, env)?),
            Rule::dynamics => dynamics = Some(parse_dynamics(inner)?),
            Rule::note_modifier => {
                let modifier = inner.into_inner().next().unwrap();
                match modifier.as_rule() {
                    Rule::channel_attr => {
                        let (attr_line, attr_col) = modifier.line_col();
                        if channel.is_some() {
                            return Err(ParseError::Syntax {
                                line: attr_line,
                                col: attr_col,
                                message: "duplicate attribute `ch`: write it once".into(),
                            });
                        }
                        channel = Some(parse_channel_attr_pair(&modifier)?);
                    }
                    Rule::articulation_mod => {
                        let val = modifier.into_inner().next().unwrap();
                        articulation = Some(parse_articulation(val)?);
                    }
                    Rule::vibrato_mod => {
                        vibrato = Some(parse_vibrato(modifier)?);
                    }
                    Rule::expression_mod => {
                        expression
                            .get_or_insert_with(Vec::new)
                            .extend(parse_expression(modifier)?);
                    }
                    Rule::pitch_bend_mod => {
                        let cents = modifier.into_inner().next().unwrap();
                        pitch_bend = Some(parse_cents_value(cents));
                    }
                    Rule::gliss_mod => {
                        let (mark_line, mark_col) = modifier.line_col();
                        let value =
                            parse_gliss_value(modifier).map_err(|message| ParseError::Syntax {
                                line: mark_line,
                                col: mark_col,
                                message,
                            })?;
                        modifiers.push((crate::gliss::MODIFIER.to_string(), value));
                    }
                    Rule::generic_mod => {
                        let mut gm = modifier.into_inner();
                        let key_pair = gm.next().unwrap();
                        let key = key_pair.as_str().to_string();
                        let val = parse_param_value(gm.next().unwrap());
                        if key == "channel" {
                            return Err(channel_hint_error(&key_pair));
                        }
                        modifiers.push((key, val));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    // Extract well-known modifiers into dedicated fields
    let muted = modifiers.iter().any(|(k, v)| {
        k == "muted"
            && (v == &ParamValue::Bool(true) || v.as_f64().map(|f| f != 0.0).unwrap_or(false))
    });
    modifiers.retain(|(k, _)| k != "muted");

    let velocity = modifiers
        .iter()
        .find(|(k, _)| k == "v")
        .and_then(|(_, v)| v.as_f64().map(|f| f as u8));
    modifiers.retain(|(k, _)| k != "v");

    let text = modifiers
        .iter()
        .find(|(k, _)| k == "text")
        .and_then(|(_, v)| match v {
            ParamValue::String(s) => Some(s.clone()),
            _ => None,
        });
    modifiers.retain(|(k, _)| k != "text");

    let pitches = pitches.ok_or_else(|| ParseError::InvalidPitch("missing pitch".into()))?;
    let mark = crate::gliss::form(&modifiers).map_err(|message| ParseError::Syntax {
        line,
        col,
        message,
    })?;
    if let Some(mark) = mark {
        if pitches.len() > 1 {
            return Err(ParseError::Syntax {
                line,
                col,
                message: format!(
                    "{} needs a line of its own: a chord member sounds with the other pitches, so it cannot glide — move the mark to a single note",
                    mark.spelling()
                ),
            });
        }
        // Every other pitch control is channel-wide or note-wide; a mark writes
        // the note's own pitch curve, so it cannot share the job.
        if let Some(conflict) = [
            (
                "pitch_curve_mode",
                modifiers.iter().any(|(key, _)| key == "pitch_curve_mode"),
            ),
            ("bend", pitch_bend.is_some()),
            ("vibrato", vibrato.is_some()),
            ("expression", expression.is_some()),
            (
                "pitch_curve",
                modifiers.iter().any(|(k, _)| k == "pitch_curve"),
            ),
        ]
        .into_iter()
        .find_map(|(name, present)| present.then_some(name))
        {
            return Err(ParseError::Syntax {
                line,
                col,
                message: format!(
                    "{} writes the note's own pitch curve, so it cannot share the note with {conflict}=: remove one of them",
                    mark.spelling()
                ),
            });
        }
    }
    let event = NoteEvent {
        start_beat: 0.0,
        explicit_position: false,
        position: None,
        pitch: pitches[0],
        duration: duration.ok_or_else(|| ParseError::InvalidDuration("missing duration".into()))?,
        dynamics,
        velocity,
        channel,
        articulation,
        vibrato,
        expression,
        pitch_bend,
        muted,
        grace: false,
        text,
        modifiers,
    };
    if let Some(ornament) = crate::ornament::form(&event.modifiers)
        .map_err(|message| ParseError::Syntax { line, col, message })?
    {
        crate::ornament::check_combinations(ornament, &event)
            .map_err(|message| ParseError::Syntax { line, col, message })?;
    }
    Ok(NoteMember {
        pitches,
        event,
        line,
        col,
    })
}

/// Resolve the previous event's end only for a malformed comma. Its line
/// separates a trailing comma from a leading one without per-note scans.
fn comma_error(pair: Pair, previous_end_position: Option<pest::Position<'_>>) -> ParseError {
    let previous_end_line = previous_end_position.map(|position| position.line_col().0);
    let fallback_span = pair.as_span();
    let mut comma = None;
    let mut position = None;
    let mut tail = String::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::note_position => position = Some(inner.as_str().to_string()),
            Rule::comma => comma = Some(inner.as_span()),
            Rule::line_tail => tail = inner.as_str().to_string(),
            _ => {}
        }
    }
    let span = comma.unwrap_or(fallback_span);
    let (line, col) = span.start_pos().line_col();
    let tail = tail.trim();
    let message = match (position.as_deref(), tail.is_empty()) {
        // `@0.0 ,`: a position with no event at all.
        (Some(position), true) => {
            format!("position '{position}' has no note event: write e.g. '{position} G4 q mf'")
        }
        // A comma with an event after it is a leading comma: nothing precedes it
        // as the first member of the line.
        (Some(_), false) => leading_comma_message(),
        (None, _) if previous_end_line == Some(line) => {
            if tail.is_empty() {
                "trailing comma: remove the ',' or add another note event after it".to_string()
            } else {
                member_problem(tail)
            }
        }
        (None, _) => leading_comma_message(),
    };
    ParseError::Syntax { line, col, message }
}

fn leading_comma_message() -> String {
    "comma list starts with ',': write the first note event before the comma".to_string()
}

fn member_problem(tail: &str) -> String {
    let token = tail.split_whitespace().next().unwrap_or("");
    if token == "rest" {
        return "rest is not a comma list member: write the rest on its own line".to_string();
    }
    if token.starts_with('@') {
        return "a comma list member shares the line's position: write it on its own line"
            .to_string();
    }
    if parse_pitch_text(token).is_some() {
        return format!("comma list member '{token}' has no duration: write e.g. '{token} q mf'");
    }
    format!("expected a note event after ',': found '{token}'")
}

fn unclosed_chord_error(pair: Pair) -> ParseError {
    let (line, col) = pair.line_col();
    ParseError::Syntax {
        line,
        col,
        message: "unclosed chord: expected ']' on the same line".into(),
    }
}

/// Parse a chord token's contents. The token text is `[<member> <member> ...]`;
/// whitespace both inside and around members is insignificant.
fn parse_chord(pair: Pair) -> Result<Vec<Pitch>, ParseError> {
    let (line, col) = pair.line_col();
    let text = pair.as_str();
    let inner = &text[1..text.len() - 1];
    let refuse = |message: String| ParseError::Syntax { line, col, message };

    let mut pitches: Vec<Pitch> = Vec::new();
    for member in inner.split_whitespace() {
        if member == "rest" {
            return Err(refuse(
                "rest is not a chord member: write the rest outside the brackets".into(),
            ));
        }
        let pitch = parse_pitch_text(member).ok_or_else(|| {
            refuse(format!(
                "invalid chord member '{member}': expected a pitch like C4, F#3, or Bb5"
            ))
        })?;
        if pitches.contains(&pitch) {
            return Err(refuse(format!(
                "chord repeats pitch {member}: list each pitch once"
            )));
        }
        pitches.push(pitch);
    }
    if pitches.is_empty() {
        return Err(refuse(
            "empty chord: expected at least one pitch between '[' and ']'".into(),
        ));
    }
    Ok(pitches)
}

fn parse_rest_event(pair: Pair, env: &ParseEnv) -> Result<NoteEvent, ParseError> {
    let dur_pair = pair.into_inner().next().unwrap();
    let duration = parse_duration(dur_pair, env)?;

    // A rest is a note event with a special "rest" representation
    // We use C0 as a sentinel pitch for rests
    Ok(NoteEvent {
        start_beat: 0.0,
        explicit_position: false,
        position: None,
        pitch: Pitch {
            note: NoteName::C,
            accidental: Accidental::Natural,
            octave: 0,
        },
        duration,
        dynamics: None,
        velocity: None,
        channel: None,
        articulation: None,
        vibrato: None,
        expression: None,
        pitch_bend: None,
        muted: false,
        grace: false,
        text: None,
        modifiers: vec![("rest".to_string(), ParamValue::Bool(true))],
    })
}

// ============================================================================
// Pitch
// ============================================================================

fn parse_pitch(pair: Pair) -> Result<Pitch, ParseError> {
    parse_pitch_text(pair.as_str())
        .ok_or_else(|| ParseError::InvalidPitch(pair.as_str().to_string()))
}

/// Parse one scientific pitch (`C4`, `F#3`, `Bb5`); `None` when the text is not
/// a pitch. Shared by the grammar-driven path and chord members.
fn parse_pitch_text(text: &str) -> Option<Pitch> {
    Pitch::from_text(text)
}

/// Render one pitch (`C4`, `F#3`, `Bb5`) for diagnostics.
fn format_pitch_text(pitch: &Pitch) -> String {
    pitch.to_text()
}

// ============================================================================
// Duration
// ============================================================================

fn parse_duration(pair: Pair, env: &ParseEnv) -> Result<Duration, ParseError> {
    let (line, col) = pair.line_col();
    let text = pair.as_str();
    let mut hits = Vec::new();
    let length = crate::position::parse_event_duration_inner(text, &mut hits)
        .map_err(|error| located_position_error(line, col, text, error))?;
    env.record(pair.as_span().start(), hits);
    if let Some(legacy) = length
        .authored
        .as_deref()
        .and_then(legacy_duration_fields)
        .or_else(|| legacy_duration_fields(text))
    {
        return Ok(legacy);
    }
    // A non-legacy vocabulary form keeps its exact rational and authored
    // spelling; `to_beats` converts at the scheduling boundary.
    Ok(Duration {
        base: BaseDuration::Quarter,
        dots: 0,
        triplet: false,
        tuplet: None,
        ties: Vec::new(),
        exact: Some(Box::new(length)),
    })
}

fn longest_base_duration(text: &str) -> Option<(BaseDuration, usize)> {
    for (token, base) in [
        ("64th", BaseDuration::SixtyFourth),
        ("32nd", BaseDuration::ThirtySecond),
        ("16th", BaseDuration::Sixteenth),
        ("8th", BaseDuration::Eighth),
        ("w", BaseDuration::Whole),
        ("h", BaseDuration::Half),
        ("q", BaseDuration::Quarter),
    ] {
        if text.starts_with(token) {
            return Some((base, token.len()));
        }
    }
    None
}

fn legacy_duration_fields(text: &str) -> Option<Duration> {
    let (base, mut cursor) = longest_base_duration(text)?;
    let bytes = text.as_bytes();
    let mut dots = 0_u8;
    if bytes.get(cursor) == Some(&b'.') {
        if bytes.get(cursor + 1) == Some(&b'.') {
            dots = 2;
            cursor += 2;
        } else {
            dots = 1;
            cursor += 1;
        }
    }
    let mut triplet = false;
    let mut tuplet = None;
    if bytes.get(cursor) == Some(&b't') {
        triplet = true;
        cursor += 1;
    } else if bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
        let start = cursor;
        while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
            cursor += 1;
        }
        if bytes.get(cursor) != Some(&b':') {
            return None;
        }
        let n = text[start..cursor].parse::<u8>().ok()?;
        cursor += 1;
        let m_start = cursor;
        while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
            cursor += 1;
        }
        if cursor == m_start {
            return None;
        }
        let m = text[m_start..cursor].parse::<u8>().ok()?;
        tuplet = Some((n, m));
    }
    let mut ties = Vec::new();
    while cursor < bytes.len() {
        if bytes[cursor] != b'~' {
            return None;
        }
        cursor += 1;
        let (tie_base, consumed) = longest_base_duration(&text[cursor..])?;
        cursor += consumed;
        if matches!(bytes.get(cursor), Some(b'.')) {
            // Legacy fields cannot carry a dotted tie; keep the exact form.
            return None;
        }
        ties.push(tie_base);
    }
    Some(Duration {
        base,
        dots,
        triplet,
        tuplet,
        ties,
        exact: None,
    })
}

// ============================================================================
// Dynamics
// ============================================================================

fn parse_dynamics(pair: Pair) -> Result<Dynamics, ParseError> {
    Dynamics::from_token(pair.as_str())
        .ok_or_else(|| ParseError::InvalidDynamics(pair.as_str().to_owned()))
}

// ============================================================================
// Articulation
// ============================================================================

fn parse_articulation(pair: Pair) -> Result<Articulation, ParseError> {
    Articulation::from_token(pair.as_str()).ok_or_else(|| ParseError::Syntax {
        line: 0,
        col: 0,
        message: format!("Unknown articulation: '{}'", pair.as_str()),
    })
}

// ============================================================================
// Vibrato & Expression
// ============================================================================

fn parse_vibrato(pair: Pair) -> Result<VibratoParams, ParseError> {
    let mut rate_hz = None;
    let mut depth_cents = None;
    let mut delay_s = None;

    for inner in pair.into_inner() {
        if inner.as_rule() == Rule::vibrato_params {
            for param in inner.into_inner() {
                if param.as_rule() != Rule::vibrato_param {
                    continue;
                }
                let vp = param.into_inner().next().unwrap();
                match vp.as_rule() {
                    Rule::vibrato_rate => {
                        let fv = vp.into_inner().next().unwrap();
                        rate_hz = Some(parse_freq_value(fv));
                    }
                    Rule::vibrato_depth => {
                        let cv = vp.into_inner().next().unwrap();
                        depth_cents = Some(parse_cents_value(cv));
                    }
                    Rule::vibrato_delay => {
                        let tv = vp.into_inner().next().unwrap();
                        delay_s = Some(parse_time_value(tv));
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(VibratoParams {
        rate_hz,
        depth_cents,
        delay_s,
    })
}

fn parse_expression(pair: Pair) -> Result<Vec<ExpressionCurve>, ParseError> {
    let mut curves = Vec::new();

    for inner in pair.into_inner() {
        if inner.as_rule() == Rule::expression_params {
            for param in inner.into_inner() {
                if param.as_rule() != Rule::expression_param {
                    continue;
                }
                let mut parts = param.into_inner();
                let param_name = parts.next().unwrap().as_str().to_string();
                let expr_value = parts.next().unwrap();

                let mut atoms = expr_value.into_inner();
                let start = parse_expr_atom(atoms.next().unwrap());
                let end = atoms.next().map(parse_expr_atom);

                curves.push(ExpressionCurve {
                    param: param_name,
                    start,
                    end,
                });
            }
        }
    }

    Ok(curves)
}

/// Parse an expression atom: either a dynamics name or a param_value
fn parse_expr_atom(pair: Pair) -> ParamValue {
    let inner = pair.into_inner().next().unwrap();
    match inner.as_rule() {
        Rule::dynamics => {
            // Convert dynamics name to a string value (e.g. "mp", "ff")
            ParamValue::String(inner.as_str().to_string())
        }
        Rule::param_value => parse_param_value(inner),
        _ => ParamValue::String(inner.as_str().to_string()),
    }
}

// ============================================================================
// Pattern (drums)
// ============================================================================

fn parse_pattern(pair: Pair, env: &ParseEnv) -> Result<Pattern, ParseError> {
    let mut name = String::new();
    let mut time_range = None;
    let mut repeat = 1;
    let mut controllers = Vec::new();
    let mut controller_cursor = 0.0;
    let mut hits = Vec::new();

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::pattern_header => {
                for h in inner.into_inner() {
                    match h.as_rule() {
                        Rule::identifier | Rule::string_literal => name = name_of(h),
                        Rule::time_range => time_range = Some(parse_time_range_pair(h, env)?),
                        Rule::repeat_count => {
                            // atomic rule: "x4" → strip "x" prefix, parse number
                            let s = h.as_str();
                            repeat = s[1..].parse().unwrap_or(1);
                        }
                        _ => {}
                    }
                }
            }
            Rule::pattern_event => {
                let evt = inner.into_inner().next().unwrap();
                match evt.as_rule() {
                    Rule::controller_event => {
                        let mut controller = parse_controller_event(evt, env, env.base_tempo())?;
                        if controller.position.is_none() {
                            controller.start_beat = controller_cursor;
                        }
                        controller_cursor = controller_cursor.max(controller.start_beat);
                        controllers.push(controller);
                    }
                    Rule::hit_event => hits.push(parse_hit_event(evt)?),
                    Rule::pedal_in_hits => return Err(pedal_in_hits(evt)),
                    Rule::hairpin_in_pattern => return Err(hairpin_in_hits(evt)),
                    Rule::pattern_rest => {} // skip rests (they're silence)
                    Rule::bar_line => {}     // skip bar lines (visual only)
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Ok(Pattern {
        name,
        time_range,
        repeat,
        controllers,
        hits,
    })
}

fn parse_hit_event(pair: Pair) -> Result<HitEvent, ParseError> {
    let mut drum = String::new();
    let mut position = BeatPosition {
        beat: 1,
        subdivision: 0,
    };
    let mut dynamics = None;
    let mut articulation = None;
    let mut channel = None;
    let mut modifiers = Vec::new();

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::drum_name => drum = inner.as_str().to_string(),
            Rule::beat_position => {
                let mut parts = inner.into_inner();
                let beat = parts.next().unwrap().as_str().parse().unwrap_or(1);
                let sub = parts.next().unwrap().as_str().parse().unwrap_or(0);
                position = BeatPosition {
                    beat,
                    subdivision: sub,
                };
            }
            Rule::dynamics => dynamics = Some(parse_dynamics(inner)?),
            Rule::hit_modifier => {
                let m = inner.into_inner().next().unwrap();
                match m.as_rule() {
                    Rule::hit_articulation_mod => {
                        let val = m.into_inner().next().unwrap();
                        articulation = Some(parse_drum_articulation(val)?);
                    }
                    Rule::channel_attr => {
                        let (attr_line, attr_col) = m.line_col();
                        if channel.is_some() {
                            return Err(ParseError::Syntax {
                                line: attr_line,
                                col: attr_col,
                                message: "duplicate attribute `ch`: write it once".into(),
                            });
                        }
                        channel = Some(parse_channel_attr_pair(&m)?);
                    }
                    Rule::generic_mod => {
                        let mut gm = m.into_inner();
                        let key_pair = gm.next().unwrap();
                        let key = key_pair.as_str().to_string();
                        let val = parse_param_value(gm.next().unwrap());
                        if key == "channel" {
                            return Err(channel_hint_error(&key_pair));
                        }
                        modifiers.push((key, val));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    // Hit velocity uses the same `v=NN` token a note uses; it is a typed field,
    // not a generic modifier, so the engine and the roll see one value.
    let velocity = modifiers
        .iter()
        .find(|(k, _)| k == "v")
        .and_then(|(_, v)| v.as_f64().map(|f| f as u8));
    modifiers.retain(|(k, _)| k != "v");

    Ok(HitEvent {
        drum,
        position,
        dynamics,
        velocity,
        channel,
        articulation,
        modifiers,
    })
}

fn parse_drum_articulation(pair: Pair) -> Result<DrumArticulation, ParseError> {
    match pair.as_str() {
        "closed" => Ok(DrumArticulation::Closed),
        "open" => Ok(DrumArticulation::Open),
        "half_open" => Ok(DrumArticulation::HalfOpen),
        "ghost_note" => Ok(DrumArticulation::GhostNote),
        "flam" => Ok(DrumArticulation::Flam),
        "roll" => Ok(DrumArticulation::Roll),
        "rim_shot" => Ok(DrumArticulation::RimShot),
        "cross_stick" => Ok(DrumArticulation::CrossStick),
        other => Err(ParseError::Syntax {
            line: 0,
            col: 0,
            message: format!("Unknown drum articulation: '{}'", other),
        }),
    }
}

// ============================================================================
// Automation
// ============================================================================

fn parse_automation(pair: Pair, env: &ParseEnv) -> Result<AutomationLane, ParseError> {
    let mut param = String::new();
    let mut address = None;
    let mut hold = false;
    let mut hold_location = None;
    let mut playlist_lane = None;
    let mut time_range = None;
    let mut muted = false;
    let mut preserve_discontinuities = false;
    let mut ppq = 0;
    let mut smoothing_ms = 0.0;
    let mut mode = LaneMode::Envelope;
    let mut lfo = LaneLfo::default();
    let mut points = Vec::new();
    let mut value_mapping = None;

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::automation_target => {
                if let Some(target) = child_address_pair(&inner) {
                    let parsed = parse_address_from(&target)?;
                    param = parsed.canonical_text();
                    address = Some(parsed);
                } else {
                    let legacy = inner
                        .clone()
                        .into_inner()
                        .find(|child| child.as_rule() == Rule::legacy_automation_target);
                    param = legacy
                        .map(|pair| pair.as_str().to_string())
                        .unwrap_or_else(|| inner.as_str().trim().to_string());
                }
            }
            Rule::automation_hold => {
                hold = true;
                hold_location = Some(inner.line_col());
            }
            Rule::automation_time_range => {
                if !inner.as_str().contains(" - ") {
                    let (line, col) = inner.line_col();
                    return Err(ParseError::Syntax {
                        line,
                        col,
                        message: "an automation range needs both a start and an end with ` - `"
                            .into(),
                    });
                }
                time_range = Some(parse_time_range(&inner, env)?);
            }
            Rule::automation_playlist_lane => parse_playlist_lane(inner, &mut playlist_lane)?,
            Rule::automation_muted => muted = true,
            Rule::automation_discontinuities => preserve_discontinuities = true,
            Rule::automation_ppq => {
                ppq = inner
                    .into_inner()
                    .next()
                    .and_then(|value| value.as_str().parse().ok())
                    .unwrap_or(0);
            }
            Rule::automation_smoothing => {
                smoothing_ms = inner
                    .into_inner()
                    .next()
                    .map(parse_time_value)
                    .unwrap_or(0.0)
                    * 1000.0;
            }
            Rule::automation_mode => {
                mode = inner
                    .into_inner()
                    .next()
                    .and_then(|name| LaneMode::from_keyword(name.as_str()))
                    .unwrap_or(LaneMode::Envelope);
            }
            Rule::automation_speed => {
                if let Some(speed) = inner
                    .into_inner()
                    .next()
                    .and_then(|pair| parse_lfo_speed(pair))
                {
                    lfo.speed = speed;
                }
            }
            Rule::automation_mult => {
                lfo.mult = inner
                    .into_inner()
                    .next()
                    .map(parse_number)
                    .unwrap_or(lfo.mult);
            }
            Rule::automation_pw => {
                lfo.pulse_width = inner
                    .into_inner()
                    .next()
                    .map(parse_number)
                    .unwrap_or(lfo.pulse_width);
            }
            Rule::automation_skew => {
                lfo.skew = inner
                    .into_inner()
                    .next()
                    .map(parse_number)
                    .unwrap_or(lfo.skew);
            }
            Rule::automation_tension => {
                lfo.tension = inner
                    .into_inner()
                    .next()
                    .map(parse_number)
                    .unwrap_or(lfo.tension);
            }
            Rule::automation_amount => {
                lfo.amount = inner
                    .into_inner()
                    .next()
                    .map(parse_number)
                    .unwrap_or(lfo.amount);
            }
            Rule::automation_value_mapping => {
                let mapping = parse_automation_mapping(inner);
                value_mapping = Some(mapping);
            }
            Rule::automation_points => {
                let pitch_bend = crate::automation::is_pitch_bend_lane(&param);
                for point in inner
                    .into_inner()
                    .filter(|point| point.as_rule() == Rule::automation_point)
                {
                    points.push(parse_automation_point(point, env, pitch_bend)?);
                }
            }
            _ => {}
        }
    }

    if address.is_none()
        && let Some((line, col)) = hold_location
    {
        return Err(ParseError::Syntax {
            line,
            col,
            message: "`hold` requires a typed address automation target".into(),
        });
    }
    Ok(AutomationLane {
        preserve_discontinuities,
        continuous_pitch: false,
        value_mapping,
        param,
        address,
        hold,
        playlist_lane,
        time_range,
        muted,
        ppq,
        smoothing_ms,
        mode,
        lfo,
        points,
    })
}

/// `speed=2.5Hz` is absolute; `speed=1/4` is a note length that follows tempo.
fn parse_lfo_speed(pair: Pair) -> Option<LfoSpeed> {
    match pair.as_rule() {
        Rule::lfo_speed_hz => pair.into_inner().next().map(|value| LfoSpeed::Hz {
            hz: parse_number(value),
        }),
        Rule::lfo_speed_note => {
            let mut parts = pair.into_inner();
            let numerator = parts.next()?.as_str().parse().ok()?;
            let denominator = parts.next()?.as_str().parse().ok()?;
            Some(LfoSpeed::Note {
                numerator,
                denominator,
            })
        }
        _ => None,
    }
}

// ============================================================================
// Control links
// ============================================================================

fn parse_control_link(pair: Pair) -> Result<ControlLink, ParseError> {
    let (line, col) = pair.line_col();
    let mut name = String::new();
    let mut source = None;
    let mut targets = Vec::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::identifier | Rule::string_literal => name = name_of(inner),
            Rule::control_link_source => {
                if source.is_some() {
                    let (line, col) = inner.line_col();
                    return Err(ParseError::Syntax {
                        line,
                        col,
                        message: "duplicate property `from`; write each key once".into(),
                    });
                }
                source = Some(parse_control_link_source(inner)?);
            }
            Rule::control_link_content => {
                let item = inner.into_inner().next().unwrap();
                match item.as_rule() {
                    Rule::control_link_source => {
                        if source.is_some() {
                            let (line, col) = item.line_col();
                            return Err(ParseError::Syntax {
                                line,
                                col,
                                message: "duplicate property `from`; write each key once".into(),
                            });
                        }
                        source = Some(parse_control_link_source(item)?);
                    }
                    Rule::control_link_target => targets.push(parse_control_link_target(item)?),
                    _ => {}
                }
            }
            Rule::control_link_target => targets.push(parse_control_link_target(inner)?),
            _ => {}
        }
    }
    let source = source.ok_or_else(|| ParseError::Syntax {
        line,
        col,
        message: format!("@control_link '{name}' needs `from:`"),
    })?;
    Ok(ControlLink {
        name,
        source,
        targets,
    })
}

fn parse_control_link_source(pair: Pair) -> Result<ControlLinkSource, ParseError> {
    let value = pair
        .into_inner()
        .next()
        .and_then(|value| value.into_inner().next())
        .ok_or_else(|| ParseError::Syntax {
            line: 0,
            col: 0,
            message: "empty @control_link source".into(),
        })?;
    match value.as_rule() {
        Rule::control_link_cc => {
            let start = value.as_span().start_pos();
            let mut numbers = value.into_inner();
            let controller = numbers.next().ok_or_else(|| {
                let (line, col) = start.line_col();
                ParseError::Syntax {
                    line,
                    col,
                    message: "cc requires a controller".into(),
                }
            })?;
            Ok(ControlLinkSource::MidiCc {
                controller: parse_cc_argument(controller, ControlLinkCcArgument::Controller)?,
                channel: numbers
                    .next()
                    .map(|number| parse_cc_argument(number, ControlLinkCcArgument::Channel))
                    .transpose()?
                    .unwrap_or_else(default_midi_channel),
            })
        }
        Rule::control_link_macro => {
            let mut fields = value.into_inner();
            let index = fields
                .next()
                .and_then(|pair| pair.as_str().parse::<u8>().ok())
                .unwrap_or(0);
            Ok(match fields.next() {
                Some(preset) => ControlLinkSource::PresetMacro {
                    preset: name_of(preset),
                    index,
                },
                None => ControlLinkSource::Macro { index },
            })
        }
        Rule::control_link_lane => {
            let mut names = value.into_inner().map(name_of);
            let track = names.next().unwrap_or_default();
            let param = names.next().unwrap_or_default();
            Ok(ControlLinkSource::Lane { track, param })
        }
        Rule::control_link_declared => {
            let name = value.into_inner().next().map(name_of).unwrap_or_default();
            Ok(ControlLinkSource::ControlSource { name })
        }
        other => Err(ParseError::Syntax {
            line: 0,
            col: 0,
            message: format!("unsupported @control_link source '{other:?}'"),
        }),
    }
}

fn parse_cc_argument(number: Pair, argument: ControlLinkCcArgument) -> Result<u8, ParseError> {
    let raw = number.as_str();
    raw.parse::<u8>()
        .ok()
        .filter(|value| argument.range().contains(value))
        .ok_or_else(|| {
            let (line, col) = number.line_col();
            ParseError::InvalidControlLinkCc {
                line,
                col,
                argument,
                value: raw.to_owned(),
            }
        })
}

fn parse_control_link_target(pair: Pair) -> Result<ControlLinkTarget, ParseError> {
    let (line, col) = pair.line_col();
    let body = pair
        .into_inner()
        .find(|target| target.as_rule() == Rule::control_link_target_body)
        .ok_or_else(|| ParseError::Syntax {
            line,
            col,
            message: "empty @control_link target".into(),
        })?;
    let mut track = String::new();
    let mut param = String::new();
    let mut address = None;
    let mut formula = LinkFormula::Linear;
    let mut amount = None;
    let mut value_mapping = None;
    let mut smoothing_ms = 0u32;
    let mut seen = HashSet::new();
    for item in body.into_inner() {
        let inner = if item.as_rule() == Rule::control_link_target_item {
            item.into_inner().next().unwrap()
        } else {
            item
        };
        let key = match inner.as_rule() {
            Rule::control_link_target_address_prop => Some("target"),
            Rule::control_link_track_prop => Some("track"),
            Rule::control_link_param_prop => Some("param"),
            Rule::control_link_formula_prop => Some("formula"),
            Rule::automation_value_mapping => Some("mapping"),
            Rule::control_link_smoothing => Some("smoothing"),
            Rule::control_link_amount_prop => Some("amount"),
            _ => None,
        };
        if let Some(key) = key {
            mark_once(&mut seen, &inner, key)?;
        }
        let item_line = inner.line_col();
        match inner.as_rule() {
            Rule::control_link_target_address_prop => {
                address = Some(parse_address_from(&inner)?);
            }
            Rule::control_link_track_prop => {
                track = inner.into_inner().next().map(name_of).unwrap_or_default();
            }
            Rule::control_link_param_prop => {
                param = inner
                    .into_inner()
                    .next()
                    .and_then(|param| param.into_inner().next())
                    .map(name_of)
                    .unwrap_or_default();
            }
            Rule::control_link_formula_prop => {
                let value = inner.into_inner().next().expect("formula value");
                let raw = value.as_str();
                formula = raw
                    .parse::<LinkFormula>()
                    .map_err(|message| ParseError::Syntax {
                        line: item_line.0,
                        col: item_line.1,
                        message,
                    })?;
            }
            Rule::automation_value_mapping => {
                value_mapping = Some(parse_automation_mapping(inner));
            }
            Rule::control_link_smoothing => {
                let value = inner
                    .into_inner()
                    .next()
                    .ok_or_else(|| ParseError::Syntax {
                        line: item_line.0,
                        col: item_line.1,
                        message: "empty smoothing time".into(),
                    })?;
                smoothing_ms = (parse_time_value(value) * 1000.0).round().max(0.0) as u32;
            }
            Rule::control_link_amount_prop => {
                let value = inner.into_inner().next().expect("amount value");
                amount = Some(match value.as_rule() {
                    Rule::percentage => parse_percentage(value) / 100.0,
                    _ => value.as_str().parse::<f64>().unwrap_or(0.0),
                });
            }
            _ => {}
        }
    }
    if let Some(parsed) = address {
        if seen.contains("track") || seen.contains("param") {
            return Err(ParseError::Syntax {
                line,
                col,
                message:
                    "a @control_link row uses either `target:` or `track:` and `param:`, not both"
                        .into(),
            });
        }
        if !seen.contains("formula") {
            return Err(ParseError::Syntax {
                line,
                col,
                message: "a @control_link target row needs `target:` and `formula:`".into(),
            });
        }
        let (projected_track, projected_param) = parsed.control_link_projection();
        track = projected_track;
        param = projected_param;
        address = Some(parsed);
    } else {
        if !seen.contains("track") || !seen.contains("param") || !seen.contains("formula") {
            return Err(ParseError::Syntax {
                line,
                col,
                message: "a @control_link row needs `track:`, `param:` and `formula:`".into(),
            });
        }
        address = None;
    }
    Ok(ControlLinkTarget {
        track,
        param,
        address,
        formula,
        amount,
        value_mapping,
        smoothing_ms,
    })
}

// ============================================================================
// Bus, Master, Section
// ============================================================================

fn parse_automation_point(
    pair: Pair,
    env: &ParseEnv,
    pitch_bend: bool,
) -> Result<AutomationPoint, ParseError> {
    let mut parts = pair.into_inner();
    let position_pair = parts.next().unwrap();
    let position = parse_position_expr_pair(&position_pair, PositionContext::Project, Some(env))?;
    let token = parts.next().unwrap();
    let value = if pitch_bend {
        parse_bend_amount(&token)?.point()
    } else if token.as_rule() == Rule::automation_semitones {
        let (line, col) = token.line_col();
        return Err(ParseError::Syntax {
            line,
            col,
            message: "st requires a pitch-bend lane".into(),
        });
    } else {
        parse_param_value(token)
    };
    let mut point = AutomationPoint {
        position,
        value,
        curve: Curve::Linear,
        tension: None,
        curvature: None,
    };
    for attribute in parts {
        match attribute.as_rule() {
            Rule::automation_curve => {
                let shape = attribute.into_inner().next().expect("curve grammar");
                point.curve = if shape.as_rule() == Rule::bezier_controls {
                    let (line, col) = shape.line_col();
                    let error = |message: &str| ParseError::Syntax {
                        line,
                        col,
                        message: message.into(),
                    };
                    let mut handles = [0.0; 4];
                    for (out, number) in handles.iter_mut().zip(shape.into_inner()) {
                        *out = number
                            .as_str()
                            .parse()
                            .map_err(|_| error("invalid Bézier coordinate"))?;
                    }
                    Curve::Bezier(AutomationBezier::try_from(handles).map_err(error)?)
                } else {
                    Curve::from_keyword(shape.as_str()).unwrap_or(Curve::Linear)
                };
            }
            Rule::automation_tension => {
                point.tension = attribute
                    .into_inner()
                    .next()
                    .and_then(|v| v.as_str().parse().ok())
            }
            Rule::automation_curvature => {
                point.curvature = attribute
                    .into_inner()
                    .next()
                    .and_then(|v| v.as_str().parse().ok())
            }
            _ => {}
        }
    }
    Ok(point)
}

fn parse_automation_mapping(pair: Pair) -> AutomationValueMapping {
    let mut mapping = AutomationValueMapping::default();
    for attribute in pair.into_inner() {
        match attribute.as_rule() {
            Rule::mapping_curve => {
                mapping.curve = if attribute.as_str() == "exponential" {
                    ValueMappingCurve::Exponential
                } else {
                    ValueMappingCurve::Linear
                }
            }
            Rule::automation_curvature => {
                mapping.curvature = attribute
                    .into_inner()
                    .next()
                    .and_then(|v| v.as_str().parse::<f64>().ok())
            }
            Rule::mapping_scale => {
                mapping.scale = attribute
                    .into_inner()
                    .next()
                    .and_then(|v| v.as_str().parse::<f64>().ok())
                    .unwrap_or(1.0)
            }
            Rule::mapping_quantization => {
                mapping.input_quantization_steps = Some(
                    attribute
                        .into_inner()
                        .next()
                        .and_then(|v| v.as_str().parse().ok())
                        .unwrap_or(0),
                );
            }
            Rule::mapping_offset => {
                mapping.offset = attribute
                    .into_inner()
                    .next()
                    .and_then(|v| v.as_str().parse::<f64>().ok())
                    .unwrap_or(0.0)
            }
            _ => {}
        }
    }
    mapping
}

fn parse_gain_automation(pair: Pair, env: &ParseEnv) -> Result<GainAutomation, ParseError> {
    let mut parts = pair.into_inner();
    let interpolation = match parts.next().unwrap().as_str() {
        "step" => GainInterpolation::Step,
        "segments" => GainInterpolation::Segments,
        _ => GainInterpolation::Linear,
    };
    let mut range = parts.next().unwrap();
    let ppq = if range.as_rule() == Rule::gain_ppq {
        let ppq = range
            .into_inner()
            .next()
            .unwrap()
            .as_str()
            .parse()
            .unwrap_or(0);
        range = parts.next().unwrap();
        ppq
    } else {
        oc_device_schema::automation_curves::DEFAULT_GAIN_PPQ
    };
    let time_range = parse_time_range(&range, env)?;
    let mut playlist_lane = None;
    let mut value_mapping = None;
    let mut preserve_discontinuities = false;
    let mut points = Vec::new();
    for part in parts {
        match part.as_rule() {
            Rule::automation_playlist_lane => parse_playlist_lane(part, &mut playlist_lane)?,
            Rule::automation_discontinuities => preserve_discontinuities = true,
            Rule::automation_value_mapping => value_mapping = Some(parse_automation_mapping(part)),
            Rule::automation_points => {
                for point in part
                    .into_inner()
                    .filter(|point| point.as_rule() == Rule::automation_point)
                {
                    points.push(parse_automation_point(point, env, false)?);
                }
            }
            _ => {}
        }
    }
    Ok(GainAutomation {
        playlist_lane,
        time_range,
        interpolation,
        ppq,
        points,
        value_mapping,
        preserve_discontinuities,
    })
}

struct BusDraft {
    name: String,
    routes_explicit: bool,
    route_entries: Vec<RouteEntry>,
    effects: Vec<Effect>,
    gain_automation: Vec<GainAutomation>,
    automation: Vec<AutomationLane>,
    volume_db: f64,
    mute: bool,
    input_routes: Vec<InputRoute>,
}

fn apply_bus_prop(
    prop: Pair,
    draft: &mut BusDraft,
    env: &ParseEnv,
    seen: &mut HashSet<&'static str>,
) -> Result<(), ParseError> {
    let key = match prop.as_rule() {
        Rule::vol_prop => Some("volume"),
        Rule::routes_line => Some("routes"),
        Rule::track_mute_flag => Some("mute"),
        Rule::effects_block => Some("effects"),
        _ => None,
    };
    if let Some(key) = key {
        mark_once(seen, &prop, key)?;
    }
    match prop.as_rule() {
        Rule::vol_prop => {
            draft.volume_db = parse_db_value(prop.into_inner().next().unwrap());
        }
        Rule::routes_line => {
            draft.routes_explicit = true;
            draft.route_entries.extend(parse_routes_line(prop)?);
        }
        Rule::track_mute_flag => {
            draft.mute = true;
        }
        Rule::effects_block => {
            draft.effects = parse_effects_block(prop)?;
        }
        Rule::route_line => draft.input_routes.push(parse_route_line(prop)?),
        Rule::gain_automation_line => draft
            .gain_automation
            .push(parse_gain_automation(prop, env)?),
        Rule::automation_line => draft.automation.push(parse_automation(prop, env)?),
        _ => {}
    }
    Ok(())
}

fn parse_bus(pair: Pair, env: &ParseEnv) -> Result<Bus, ParseError> {
    let mut draft = BusDraft {
        name: String::new(),
        routes_explicit: false,
        route_entries: Vec::new(),
        effects: Vec::new(),
        gain_automation: Vec::new(),
        automation: Vec::new(),
        volume_db: 0.0,
        mute: false,
        input_routes: Vec::new(),
    };

    let mut seen = HashSet::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::bus_header => {
                for h in inner.into_inner() {
                    match h.as_rule() {
                        Rule::identifier | Rule::string_literal => draft.name = name_of(h),
                        Rule::bus_prop_list => {
                            for prop in h.into_inner() {
                                apply_bus_prop(prop, &mut draft, env, &mut seen)?;
                            }
                        }
                        _ => {}
                    }
                }
            }
            Rule::bus_content => {
                let content = inner.into_inner().next().unwrap();
                apply_bus_prop(content, &mut draft, env, &mut seen)?;
            }
            _ => {}
        }
    }

    Ok(Bus {
        name: draft.name,
        routes_explicit: draft.routes_explicit,
        route_entries: draft.route_entries,
        effects: draft.effects,
        gain_automation: draft.gain_automation,
        automation: draft.automation,
        volume_db: draft.volume_db,
        mute: draft.mute,
        solo: false,
        input_routes: draft.input_routes,
    })
}

fn apply_master_prop(
    prop: Pair,
    draft: &mut Master,
    env: &ParseEnv,
    seen: &mut HashSet<&'static str>,
) -> Result<(), ParseError> {
    if prop.as_rule() == Rule::refused_loudness_prop {
        return Err(refused_loudness_error(&prop));
    }
    let key = match prop.as_rule() {
        Rule::vol_prop | Rule::volume_prop => Some("volume"),
        Rule::loudness_prop => Some("loudness"),
        Rule::effects_block => Some("effects"),
        _ => None,
    };
    if let Some(key) = key {
        mark_once(seen, &prop, key)?;
    }
    match prop.as_rule() {
        Rule::vol_prop | Rule::volume_prop => {
            draft.volume_db = parse_db_value(prop.into_inner().next().unwrap());
        }
        Rule::loudness_prop => {
            let value = prop.into_inner().next().unwrap();
            let raw = value.as_str().trim();
            let number = raw.strip_suffix("LUFS").unwrap_or(raw).trim();
            let (line, col) = value.line_col();
            draft.loudness_target =
                Some(number.parse::<f64>().map_err(|_| ParseError::Syntax {
                    line,
                    col,
                    message: format!("invalid loudness value `{raw}`"),
                })?);
        }
        Rule::effects_block => {
            draft.effects = parse_effects_block(prop)?;
        }
        Rule::route_line => draft.input_routes.push(parse_route_line(prop)?),
        Rule::gain_automation_line => draft
            .gain_automation
            .push(parse_gain_automation(prop, env)?),
        Rule::automation_line => draft.automation.push(parse_automation(prop, env)?),
        _ => {}
    }
    Ok(())
}

fn parse_master(pair: Pair, env: &ParseEnv) -> Result<Master, ParseError> {
    let mut master = Master {
        effects: Vec::new(),
        gain_automation: Vec::new(),
        automation: Vec::new(),
        loudness_target: None,
        volume_db: 0.0,
        input_routes: Vec::new(),
    };

    let mut seen = HashSet::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::master_prop_list => {
                for prop in inner.into_inner() {
                    apply_master_prop(prop, &mut master, env, &mut seen)?;
                }
            }
            Rule::master_content => {
                let content = inner.into_inner().next().unwrap();
                apply_master_prop(content, &mut master, env, &mut seen)?;
            }
            _ => {}
        }
    }
    Ok(master)
}

fn parse_marker(pair: Pair, env: &ParseEnv) -> Result<Marker, ParseError> {
    let mut name = String::new();
    let mut position = Position::new(1, 1, 0);
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::string_literal | Rule::identifier => name = name_of(inner),
            Rule::position_expr => {
                position = parse_position_expr_pair(&inner, PositionContext::Project, Some(env))?
            }
            _ => {}
        }
    }
    Ok(Marker { name, position })
}

fn parse_group(pair: Pair) -> ClipGroup {
    let mut id = String::new();
    let mut members = Vec::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::string_literal | Rule::identifier => id = name_of(inner),
            Rule::group_members_prop => {
                members = inner
                    .into_inner()
                    .flat_map(|list| list.into_inner())
                    .map(name_of)
                    .collect();
            }
            _ => {}
        }
    }
    ClipGroup { id, members }
}

fn apply_section_prop(
    prop: Pair,
    section: &mut Section,
    seen: &mut HashSet<&'static str>,
) -> Result<(), ParseError> {
    let key = match prop.as_rule() {
        Rule::repeat_line => Some("repeat"),
        Rule::label_line => Some("label"),
        Rule::flags_line => Some("flags"),
        _ => None,
    };
    if let Some(key) = key {
        if key == "flags" && seen.contains(&key) {
            let (line, col) = prop.line_col();
            return Err(ParseError::Syntax {
                line,
                col,
                message: "a section carries one `flags:` line".into(),
            });
        }
        mark_once(seen, &prop, key)?;
    }
    match prop.as_rule() {
        Rule::repeat_line => {
            let num = prop.into_inner().next().unwrap();
            section.repeat = Some(num.as_str().parse().unwrap_or(1));
        }
        Rule::label_line => {
            let s = prop.into_inner().next().unwrap();
            section.label = Some(parse_string_literal(s));
        }
        Rule::flags_line => {
            let value = prop.into_inner().next().unwrap();
            section.flags = Some(parse_sound_flag(value)?);
        }
        _ => {}
    }
    Ok(())
}

fn parse_section(pair: Pair, env: &ParseEnv) -> Result<Section, ParseError> {
    let mut name = String::new();
    let mut time_range = TimeRange {
        start: Position::new(1, 1, 0),
        end: Position::new(1, 1, 0),
    };
    let mut section = Section {
        name: String::new(),
        time_range: time_range.clone(),
        repeat: None,
        label: None,
        flags: None,
    };

    let mut seen = HashSet::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::identifier | Rule::string_literal => name = name_of(inner),
            Rule::time_range => time_range = parse_time_range_pair(inner, env)?,
            Rule::section_prop_list => {
                for prop in inner.into_inner() {
                    apply_section_prop(prop, &mut section, &mut seen)?;
                }
            }
            Rule::repeat_line | Rule::label_line | Rule::flags_line => {
                apply_section_prop(inner, &mut section, &mut seen)?;
            }
            _ => {}
        }
    }
    section.name = name;
    section.time_range = time_range;
    Ok(section)
}

fn parse_sound_flag(pair: Pair) -> Result<Articulation, ParseError> {
    match pair.as_str() {
        "pizz" | "pizzicato" => Ok(Articulation::Pizzicato),
        "arco" => Ok(Articulation::Arco),
        "con_sord" | "muted" => Ok(Articulation::Muted),
        "sul_pont" | "sul_ponticello" => Ok(Articulation::SulPonticello),
        "sul_tasto" => Ok(Articulation::SulTasto),
        other => Err(ParseError::Syntax {
            line: pair.line_col().0,
            col: pair.line_col().1,
            message: format!("unknown section sound flag '{other}'"),
        }),
    }
}

// ============================================================================
// Key-value list (for engine_params)
// ============================================================================

/// Parse a `key_value_list` pair's direct children (pad/layer inline props).
fn parse_key_value_pairs(pair: Pair) -> Result<Vec<(String, ParamValue)>, ParseError> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for kv in pair.into_inner() {
        if kv.as_rule() == Rule::key_value_pair {
            let (line, col) = kv.line_col();
            let mut parts = kv.into_inner();
            let key = parts.next().unwrap().as_str().to_string();
            if !seen.insert(key.clone()) {
                return Err(ParseError::Syntax {
                    line,
                    col,
                    message: format!("duplicate property `{key}`; write each key once"),
                });
            }
            let val = parse_param_value(parts.next().unwrap());
            result.push((key, val));
        }
    }
    Ok(result)
}

fn parse_key_value_list(pair: Pair) -> Result<Vec<(String, ParamValue)>, ParseError> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for inner in pair.into_inner() {
        if inner.as_rule() == Rule::key_value_list {
            for kv in inner.into_inner() {
                if kv.as_rule() == Rule::key_value_pair {
                    let (line, col) = kv.line_col();
                    let mut parts = kv.into_inner();
                    let key = parts.next().unwrap().as_str().to_string();
                    if !seen.insert(key.clone()) {
                        return Err(ParseError::Syntax {
                            line,
                            col,
                            message: format!("duplicate property `{key}`; write each key once"),
                        });
                    }
                    let val = parse_param_value(parts.next().unwrap());
                    result.push((key, val));
                }
            }
        }
    }

    Ok(result)
}

// ============================================================================
// Primitive value parsers
// ============================================================================

fn parse_time_signature(pair: Pair) -> TimeSignature {
    let mut parts = pair.into_inner();
    let num = parts.next().unwrap().as_str().parse().unwrap_or(4);
    let den = parts.next().unwrap().as_str().parse().unwrap_or(4);
    TimeSignature {
        numerator: num,
        denominator: den,
    }
}

fn parse_key_signature(pair: Pair) -> KeySignature {
    let mut note = NoteName::C;
    let mut accidental = Accidental::Natural;
    let mut mode = KeyMode::Major;

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::note_name => {
                note = match inner.as_str() {
                    "C" => NoteName::C,
                    "D" => NoteName::D,
                    "E" => NoteName::E,
                    "F" => NoteName::F,
                    "G" => NoteName::G,
                    "A" => NoteName::A,
                    "B" => NoteName::B,
                    _ => NoteName::C,
                };
            }
            Rule::accidental => {
                accidental = match inner.as_str() {
                    "#" => Accidental::Sharp,
                    "##" => Accidental::DoubleSharp,
                    "b" => Accidental::Flat,
                    "bb" => Accidental::DoubleFlat,
                    _ => Accidental::Natural,
                };
            }
            Rule::key_mode => {
                mode = match inner.as_str() {
                    "major" | "maj" => KeyMode::Major,
                    "minor" | "min" => KeyMode::Minor,
                    _ => KeyMode::Major,
                };
            }
            _ => {}
        }
    }

    KeySignature {
        root: note,
        accidental,
        mode,
    }
}

fn parse_param_value(pair: Pair) -> ParamValue {
    let inner = pair.into_inner().next().unwrap();
    match inner.as_rule() {
        Rule::db_value => ParamValue::Db(parse_db_value(inner)),
        Rule::signed_percentage => ParamValue::Percentage(parse_percentage(inner)),
        Rule::signed_freq_value => ParamValue::Frequency(parse_freq_value(inner)),
        Rule::signed_cents_value => ParamValue::Cents(parse_cents_value(inner)),
        Rule::signed_time_value => ParamValue::Time(parse_time_value(inner)),
        Rule::signed_number => ParamValue::Number(parse_number(inner)),
        Rule::array_value => ParamValue::Array(inner.into_inner().map(parse_number).collect()),
        Rule::string_literal => ParamValue::String(parse_string_literal(inner)),
        Rule::boolean => ParamValue::Bool(inner.as_str() == "true"),
        _ => ParamValue::String(inner.as_str().to_string()),
    }
}

/// Parse a raw effect parameter value string into a ParamValue.
/// Tries numeric+unit patterns first, falls back to string.
pub(crate) fn parse_effect_value(raw: &str) -> ParamValue {
    // Try dB: "-3dB", "+2dB", "0dB"
    if raw.ends_with("dB")
        && let Ok(v) = raw[..raw.len() - 2].parse::<f64>()
    {
        return ParamValue::Db(v);
    }
    // Try percentage: "100%", "30%"
    if raw.ends_with('%')
        && let Ok(v) = raw[..raw.len() - 1].parse::<f64>()
    {
        return ParamValue::Percentage(v);
    }
    // Try Hz: "440Hz", "10kHz" — but also complex like "-2dB@10kHz"
    if let Some(num_part) = raw.strip_suffix("Hz") {
        if let Ok(v) = num_part.parse::<f64>() {
            return ParamValue::Frequency(v);
        }
        // Handle kHz
        if num_part.ends_with('k')
            && let Ok(v) = num_part[..num_part.len() - 1].parse::<f64>()
        {
            return ParamValue::Frequency(v * 1000.0);
        }
    }
    // Try time: "3.2s", "30ms"
    if raw.ends_with("ms")
        && let Ok(v) = raw[..raw.len() - 2].parse::<f64>()
    {
        return ParamValue::Time(v / 1000.0);
    }
    if raw.ends_with('s')
        && !raw.ends_with("ms")
        && let Ok(v) = raw[..raw.len() - 1].parse::<f64>()
    {
        return ParamValue::Time(v);
    }
    // Try cents: "20ct"
    if raw.ends_with("ct")
        && let Ok(v) = raw[..raw.len() - 2].parse::<f64>()
    {
        return ParamValue::Cents(v);
    }
    // Try bare number
    if let Ok(v) = raw.parse::<f64>() {
        return ParamValue::Number(v);
    }
    // Try boolean
    if raw == "true" {
        return ParamValue::Bool(true);
    }
    if raw == "false" {
        return ParamValue::Bool(false);
    }
    // Fallback: raw string (handles "hall", "large", "plate", "2:1", "-2dB@10kHz", etc.)
    ParamValue::String(raw.to_string())
}

fn parse_db_value(pair: Pair) -> f64 {
    let num = pair.into_inner().next().unwrap();
    num.as_str().parse().unwrap_or(0.0)
}

fn parse_percentage(pair: Pair) -> f64 {
    let num = pair.into_inner().next().unwrap();
    num.as_str().parse().unwrap_or(0.0)
}

fn parse_freq_value(pair: Pair) -> f64 {
    let num = pair.into_inner().next().unwrap();
    num.as_str().parse().unwrap_or(440.0)
}

fn parse_cents_value(pair: Pair) -> f64 {
    let num = pair.into_inner().next().unwrap();
    num.as_str().parse().unwrap_or(0.0)
}

fn parse_time_value(pair: Pair) -> f64 {
    let s = pair.as_str();
    if let Some(num_str) = s.strip_suffix("ms") {
        num_str.trim().parse::<f64>().unwrap_or(0.0) / 1000.0
    } else if let Some(num_str) = s.strip_suffix('s') {
        num_str.trim().parse::<f64>().unwrap_or(0.0)
    } else {
        0.0
    }
}

/// The value of a `gliss` mark: absent (slide to the next note), a pitch, a
/// length, or a run style.
fn parse_gliss_value(pair: Pair) -> Result<ParamValue, String> {
    let Some(value) = pair
        .into_inner()
        .find(|inner| inner.as_rule() == Rule::gliss_value)
    else {
        return Ok(ParamValue::String(crate::gliss::NEXT.to_string()));
    };
    let value = value
        .into_inner()
        .next()
        .expect("gliss_value has one child");
    match value.as_rule() {
        Rule::gliss_pitch => match Pitch::from_text(value.as_str()) {
            Some(pitch) => Ok(ParamValue::String(pitch.to_text())),
            None => Err(format!(
                "gliss={} is not a pitch: {}",
                value.as_str(),
                crate::gliss::FORMS
            )),
        },
        Rule::time_value => Ok(ParamValue::Time(parse_time_value(value))),
        _ => {
            let text = value.as_str();
            if text == crate::gliss::RUN || text == crate::gliss::RUN_DIATONIC {
                Ok(ParamValue::String(text.to_string()))
            } else {
                Err(format!(
                    "gliss={text} is not a glissando form: {}",
                    crate::gliss::FORMS
                ))
            }
        }
    }
}

/// A mark with no written destination slides to the next note of its own
/// phrase, so that note has to exist and has to be a single pitch.
fn check_gliss_successors(
    events: &[NoteEvent],
    positions: &[(usize, usize)],
    place: &str,
) -> Result<(), ParseError> {
    for (index, event) in events.iter().enumerate() {
        let (line, col) = positions.get(index).copied().unwrap_or((1, 1));
        let mark = crate::gliss::form(&event.modifiers).map_err(|message| ParseError::Syntax {
            line,
            col,
            message,
        })?;
        let Some(mark) = mark.filter(|mark| mark.needs_successor()) else {
            continue;
        };
        match crate::gliss::successor(events, index) {
            crate::gliss::Successor::One(_) => {}
            crate::gliss::Successor::None => {
                return Err(ParseError::Syntax {
                    line,
                    col,
                    message: format!(
                        "{} at @{}: no note follows it in this {place}, so there is nothing to slide to — write the destination pitch with gliss=G4",
                        mark.spelling(),
                        event.start_beat
                    ),
                });
            }
            crate::gliss::Successor::Chord(pitches) => {
                let pitches = pitches
                    .iter()
                    .map(format_pitch_text)
                    .collect::<Vec<_>>()
                    .join(" ");
                return Err(ParseError::Syntax {
                    line,
                    col,
                    message: format!(
                        "{} at @{}: the next note is a chord ({pitches}), so the destination is not one pitch — write it with gliss=G4",
                        mark.spelling(),
                        event.start_beat
                    ),
                });
            }
        }
    }
    Ok(())
}

fn parse_number(pair: Pair) -> f64 {
    pair.as_str().parse().unwrap_or(0.0)
}

fn parse_channel_range(pair: Pair) -> MpeMemberRange {
    let mut channels = pair
        .into_inner()
        .map(|channel| channel.as_str().parse::<u8>().unwrap_or(1).clamp(1, 16));
    MpeMemberRange {
        first: channels.next().unwrap_or(1),
        last: channels.next().unwrap_or(16),
    }
}

fn parse_string_literal(pair: Pair) -> String {
    let mut result = String::new();
    for inner in pair.into_inner() {
        if inner.as_rule() == Rule::string_inner {
            result = inner.as_str().to_string();
        }
    }
    result
}

/// A declaration/reference name: bare identifier or a quoted literal.
fn name_of(pair: Pair) -> String {
    if pair.as_rule() == Rule::string_literal {
        parse_string_literal(pair)
    } else {
        pair.as_str().to_string()
    }
}

/// Reject a keyword whose value has no consumer, at the token that carries it.
fn unsupported(pair: Pair, message: String) -> ParseError {
    let (line, col) = pair.line_col();
    ParseError::Syntax { line, col, message }
}

// ============================================================================
// Named Pattern Definition (top-level @pattern)
// ============================================================================

struct PatternInlineDraft {
    instrument: InstrumentPath,
    preset: Option<String>,
    engine: Option<String>,
    transpose: Option<i8>,
    swing: Option<f64>,
    bars: Option<f64>,
    color: Option<String>,
}

fn apply_pattern_inline_prop(
    prop: Pair,
    draft: &mut PatternInlineDraft,
    pattern_name: &str,
    seen: &mut HashSet<&'static str>,
) -> Result<(), ParseError> {
    let p = if prop.as_rule() == Rule::pattern_inline_prop {
        prop.into_inner().next().unwrap()
    } else {
        prop
    };
    let key = match p.as_rule() {
        Rule::instrument_prop => Some("instrument"),
        Rule::preset_ref_prop => Some("preset"),
        Rule::engine_prop => Some("engine"),
        Rule::pattern_transpose_prop => Some("transpose"),
        Rule::pattern_swing_prop => Some("swing"),
        Rule::pattern_bars_prop => Some("bars"),
        Rule::pattern_color_prop => Some("color"),
        _ => None,
    };
    if let Some(key) = key {
        mark_once(seen, &p, key)?;
    }
    match p.as_rule() {
        Rule::instrument_prop => {
            let path = p.into_inner().next().unwrap();
            draft.instrument = parse_instrument_path(path);
        }
        Rule::preset_ref_prop => {
            let id = p.into_inner().next().unwrap();
            draft.preset = Some(name_of(id));
        }
        Rule::engine_prop => {
            return Err(unsupported(
                p,
                format!(
                    "pattern '{pattern_name}': `engine:` is not supported; the instrument and preset select the engine"
                ),
            ));
        }
        Rule::pattern_transpose_prop => {
            let token = p.into_inner().next().unwrap();
            let (line, col) = token.line_col();
            let raw = token.as_str().trim();
            let Some(st_text) = raw.strip_suffix("st") else {
                return Err(ParseError::Syntax {
                    line,
                    col,
                    message: format!("transpose requires the `st` unit; write `{raw}st`"),
                });
            };
            let semitones = st_text
                .trim()
                .parse::<i16>()
                .map_err(|_| ParseError::Syntax {
                    line,
                    col,
                    message: format!("transpose: {raw} is not an integer number of semitones"),
                })?;
            if !(-127..=127).contains(&semitones) {
                return Err(ParseError::Syntax {
                    line,
                    col,
                    message: format!("transpose: {raw} is outside -127..=127 semitones"),
                });
            }
            draft.transpose = Some(semitones as i8);
        }
        Rule::pattern_swing_prop => {
            let pct = p.into_inner().next().unwrap();
            draft.swing = Some(parse_percentage(pct));
        }
        Rule::pattern_bars_prop => {
            let val = p.into_inner().next().unwrap();
            let (line, col) = val.line_col();
            let length = parse_number(val);
            if !length.is_finite() || length <= 0.0 {
                return Err(ParseError::Syntax {
                    line,
                    col,
                    message: "bars: must be a number of bars above zero".into(),
                });
            }
            draft.bars = Some(length);
        }
        Rule::pattern_color_prop => {
            draft.color = Some(parse_string_literal(p.into_inner().next().unwrap()));
        }
        _ => {}
    }
    Ok(())
}

fn parse_pattern_def(pair: Pair, env: &ParseEnv) -> Result<PatternDef, ParseError> {
    let mut name = String::new();
    let mut draft = PatternInlineDraft {
        instrument: InstrumentPath::new("unknown", "unknown"),
        preset: None,
        engine: None,
        transpose: None,
        swing: None,
        bars: None,
        color: None,
    };
    let mut events = Vec::new();
    let mut positions = Vec::new();
    let mut pedals = Vec::new();
    let mut hairpins = Vec::new();
    let mut controllers = Vec::new();
    let mut hits = Vec::new();
    let effects = Vec::new();
    let placement_bpm = env.base_tempo();
    let mut seen = HashSet::new();

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::identifier | Rule::string_literal => name = name_of(inner),
            Rule::pattern_inline_props => {
                for prop in inner.into_inner() {
                    apply_pattern_inline_prop(prop, &mut draft, &name, &mut seen)?;
                }
            }
            Rule::pattern_inline_prop => {
                apply_pattern_inline_prop(inner, &mut draft, &name, &mut seen)?;
            }
            Rule::pattern_def_content => {
                let content = inner.into_inner().next().unwrap();
                match content.as_rule() {
                    Rule::pattern_inline_prop => {
                        apply_pattern_inline_prop(content, &mut draft, &name, &mut seen)?;
                    }
                    Rule::events_block => {
                        mark_once(&mut seen, &content, "events")?;
                        let mut items = Vec::new();
                        let mut previous_end_position = None;
                        for evt in content.into_inner() {
                            if evt.as_rule() == Rule::phrase_event {
                                let end_position = evt.as_span().end_pos();
                                let ev = evt.into_inner().next().unwrap();
                                match ev.as_rule() {
                                    Rule::note_line => {
                                        items.push(parse_note_line(ev, env, placement_bpm)?)
                                    }
                                    Rule::rest_event => {
                                        let position = ev.line_col();
                                        items.push(ParsedNote::Single(
                                            Box::new(parse_rest_event(ev, env)?),
                                            position,
                                        ));
                                    }
                                    Rule::controller_event => {
                                        items.push(ParsedNote::Controller(Box::new(
                                            parse_controller_event(ev, env, placement_bpm)?,
                                        )));
                                    }
                                    Rule::pedal_event => {
                                        pedals.push(parse_pedal_event(ev, env, placement_bpm)?)
                                    }
                                    Rule::pedal_missing_position => {
                                        return Err(pedal_needs_position(ev));
                                    }
                                    Rule::hairpin_event => {
                                        hairpins.push(parse_hairpin_event(ev, env, placement_bpm)?)
                                    }
                                    Rule::hairpin_missing_position => {
                                        return Err(hairpin_needs_position(ev));
                                    }
                                    Rule::unclosed_chord => return Err(unclosed_chord_error(ev)),
                                    Rule::bad_comma_line => {
                                        return Err(comma_error(ev, previous_end_position));
                                    }
                                    _ => {}
                                }
                                previous_end_position = Some(end_position);
                            }
                        }
                        expand_notes(items, &mut events, &mut positions, &mut controllers);
                        check_gliss_successors(&events, &positions, "pattern")?;
                    }
                    Rule::hits_block => {
                        mark_once(&mut seen, &content, "hits")?;
                        for evt in content.into_inner() {
                            if evt.as_rule() == Rule::hit_entry {
                                let h = evt.into_inner().next().unwrap();
                                match h.as_rule() {
                                    Rule::controller_event => {
                                        return Err(unsupported(
                                            h,
                                            "controller events belong in `events:`: `hits:` keeps drum one-shots only"
                                                .into(),
                                        ));
                                    }
                                    Rule::hit_event => hits.push(parse_hit_event(h)?),
                                    Rule::pedal_in_hits => return Err(pedal_in_hits(h)),
                                    Rule::hairpin_in_pattern => {
                                        return Err(hairpin_in_hits(h));
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    Rule::effects_block => {
                        return Err(unsupported(
                            content,
                            format!(
                                "pattern '{name}': `effects:` is not supported; put the effect chain on the track that hosts the clip"
                            ),
                        ));
                    }
                    Rule::automation_line => {
                        return Err(unsupported(
                            content,
                            format!(
                                "pattern '{name}': `automation:` is not supported; automate the track that hosts the clip"
                            ),
                        ));
                    }
                    Rule::mix_line => {
                        return Err(unsupported(
                            content,
                            format!(
                                "pattern '{name}': `mix:` is not supported; set the mix on the track that hosts the clip"
                            ),
                        ));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Ok(PatternDef {
        name,
        instrument: draft.instrument,
        preset: draft.preset,
        engine: draft.engine,
        transpose: draft.transpose,
        swing: draft.swing,
        bars: draft.bars,
        effects,
        events,
        pedals,
        hairpins,
        controllers,
        hits,
        color: draft.color,
    })
}

fn parse_clip(pair: Pair, env: &ParseEnv) -> Result<Clip, ParseError> {
    let mut pattern_name = String::new();
    let mut time_range = TimeRange {
        start: BarBeat::new(1, 1, 0),
        end: BarBeat::new(1, 1, 0),
    };
    let mut offset_quarters = 0.0;
    let mut loop_quarters = 0.0;
    let mut id = None;

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::identifier | Rule::string_literal => pattern_name = name_of(inner),
            Rule::time_range => time_range = parse_time_range_pair(inner, env)?,
            Rule::clip_offset_prop => offset_quarters = parse_beat_value(inner),
            Rule::clip_loop_prop => loop_quarters = parse_beat_value(inner),
            Rule::clip_id_prop => {
                id = inner.into_inner().next().map(name_of);
            }
            _ => {}
        }
    }

    Ok(Clip {
        pattern: pattern_name,
        time_range,
        offset_quarters,
        loop_quarters,
        id,
    })
}

/// Quarter notes from a `<number>q` value, e.g. `1.5q`.
fn parse_beat_value(pair: Pair) -> f64 {
    let Some(value) = pair
        .into_inner()
        .find(|inner| inner.as_rule() == Rule::beat_value)
    else {
        return 0.0;
    };
    value
        .as_str()
        .trim()
        .strip_suffix('q')
        .and_then(|number| number.trim().parse::<f64>().ok())
        .unwrap_or(0.0)
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrase_playlist_lane_and_midi_channel_are_independent() {
        let text = "@project\n@track lead | instrument: synth/lead\n\
                    @phrase theme [1:1 - 2:1] | channel: 2, playlist_lane: 7\n  C4 q mf\n";
        let project = parse(text).unwrap();
        let phrase = &project.tracks[0].phrases[0];
        assert_eq!(phrase.channel, Some(2));
        assert_eq!(phrase.playlist_lane.unwrap().get(), 7);
        assert_eq!(parse(&crate::serialize(&project)).unwrap(), project);
        assert!(parse(&text.replace("playlist_lane: 7", "playlist_lane: 0")).is_err());
    }

    #[test]
    fn audio_clip_playlist_lane_round_trips_independently_of_mix_track() {
        let text = "@project\n@track a | instrument: audio/clip\n@track b | instrument: audio/clip\n\
                    @audio_clip first [1:1 - 2:1] | track: a\n  file: \"a.wav\"\n  playlist_lane: 7\n\
                    @audio_clip next [2:1 - 3:1] | track: b\n  file: \"b.wav\"\n  playlist_lane: 7\n";
        let project = parse(text).unwrap();
        let values: Vec<_> = project
            .audio_clips()
            .into_iter()
            .map(|clip| (clip.track.as_str(), clip.playlist_lane.unwrap().get()))
            .collect();
        assert_eq!(values, vec![("a", 7), ("b", 7)]);
        assert_eq!(parse(&crate::serialize(&project)).unwrap(), project);
        for invalid in ["0", "65536", "7\n  playlist_lane: 8"] {
            assert!(
                parse(&text.replacen("playlist_lane: 7", &format!("playlist_lane: {invalid}"), 1))
                    .is_err()
            );
        }
    }

    #[test]
    fn automation_playlist_row_stays_separate_from_the_automation_target() {
        let text = r#"@project "Rows"
@bus test
  routes: [master]
  effects:
    - gain: factor=1
  automation: fx1.factor playlist_lane=12 [1:1 - 2:1] [ppq=96] {1:1=0.8, 2:1=1}
"#;
        let project = parse(text).unwrap();
        crate::validate(&project).unwrap();
        let lane = &project.buses[0].automation[0];
        assert_eq!(lane.playlist_lane.unwrap().get(), 12);
        assert_eq!(
            parse(&crate::serializer::serialize(&project)).unwrap(),
            project
        );
        assert!(parse(&text.replace("playlist_lane=12", "playlist_lane=0")).is_err());
        assert!(
            parse(&text.replace("playlist_lane=12", "playlist_lane=12 playlist_lane=4")).is_err()
        );
        let unscoped = parse(&text.replace("[1:1 - 2:1]", "")).unwrap();
        assert!(crate::validate(&unscoped).is_err());
    }

    #[test]
    fn gain_automation_playlist_row_round_trips() {
        let text = r#"@project "Gain rows"
@bus test
  routes: [master]
  gain_automation: linear [1:1 - 2:1] playlist_lane=6 {1:1=0.8, 2:1=1}
"#;
        let project = parse(text).unwrap();
        crate::validate(&project).unwrap();
        assert_eq!(
            project.buses[0].gain_automation[0]
                .playlist_lane
                .unwrap()
                .get(),
            6
        );
        assert_eq!(
            parse(&crate::serializer::serialize(&project)).unwrap(),
            project
        );
        assert!(parse(&text.replace("playlist_lane=6", "playlist_lane=0")).is_err());
    }

    #[test]
    fn parameter_keys_match_the_complete_dsl_grammar() {
        for key in [
            "amp.attack",
            "mod.1.source",
            "filter_env.attack",
            "open_synth_state_file",
        ] {
            assert!(is_parameter_key(key), "{key}");
        }
        for key in [
            "",
            "\"amp.attack\"",
            "amp.attack ",
            "mod..source",
            "amp.attack\n@track extra",
            "amp.attack, other",
        ] {
            assert!(!is_parameter_key(key), "{key}");
        }
    }

    #[test]
    fn kit_pad_notes_accept_sharps_and_flats() {
        let project = parse(
            r#"@project "Accidentals"
  tempo: 120
@kit basic
  pad hat_closed | note: F#2
  pad hat_open | note: Bb2
@track drums | instrument: drumkit, preset: basic
  @pattern beat [1:1 - 2:1]
    hat_closed 1:0 ff
"#,
        )
        .unwrap();
        let params = &project.presets[0].params;
        let note = |name: &str| {
            params
                .iter()
                .find(|(key, _)| key == &format!("pad.{name}.note"))
                .and_then(|(_, value)| value.as_f64())
        };
        assert_eq!(note("hat_closed"), Some(42.0), "F#2 is the closed hi-hat");
        assert_eq!(note("hat_open"), Some(46.0), "Bb2 is the open hi-hat");
    }

    #[test]
    fn numeric_drum_modifier_does_not_consume_next_hit_as_a_unit() {
        let project = parse(
            r#"@project "Boundary"
  tempo: 120
  time_signature: 4/4
@track drums | instrument: drums/acoustic_kit
  @pattern main [1:1 - 2:1]
    kick 1:0 mf velocity=110
    snare 2:0 mf velocity=77
    splash 3:0 mf velocity=95
"#,
        )
        .unwrap();
        let hits = &project.tracks[0].patterns[0].hits;
        assert_eq!(
            hits.iter().map(|h| h.drum.as_str()).collect::<Vec<_>>(),
            vec!["kick", "snare", "splash"]
        );
        for (hit, velocity) in hits.iter().zip([110.0, 77.0, 95.0]) {
            assert_eq!(
                hit.modifiers,
                vec![("velocity".into(), ParamValue::Number(velocity))]
            );
        }
        crate::validate(&project).unwrap();
    }

    #[test]
    fn physical_units_keep_numeric_children_and_horizontal_spacing() {
        for (source, expected) in [
            ("25ms", ParamValue::Time(0.025)),
            ("25 ms", ParamValue::Time(0.025)),
            ("2 s", ParamValue::Time(2.0)),
            ("440 Hz", ParamValue::Frequency(440.0)),
            ("-6 dB", ParamValue::Db(-6.0)),
            ("50 %", ParamValue::Percentage(50.0)),
            ("7 ct", ParamValue::Cents(7.0)),
            ("-25 ms", ParamValue::Time(-0.025)),
            ("-600 Hz", ParamValue::Frequency(-600.0)),
            ("-50 %", ParamValue::Percentage(-50.0)),
            ("-7 ct", ParamValue::Cents(-7.0)),
        ] {
            let pair = OcpParser::parse(Rule::param_value, source)
                .unwrap()
                .next()
                .unwrap();
            assert_eq!(parse_param_value(pair), expected, "{source}");
        }
    }

    #[test]
    fn test_parse_minimal_project() {
        let source = r#"@project "Test"
  tempo: 120
  time_signature: 4/4
  key: C major

@track piano | instrument: piano/acoustic_grand
  mix: | vol: -3dB, pan: 0

  @phrase intro [1:1 - 4:4]
    C4 q mf
    E4 q mf articulation=legato
    G4 h f
"#;
        let project = parse(source).expect("Failed to parse");
        assert_eq!(project.name, Some("Test".to_string()));
        assert_eq!(project.properties.tempo, 120.0);
        assert_eq!(project.properties.time_signature.numerator, 4);
        assert_eq!(project.properties.time_signature.denominator, 4);
        assert_eq!(project.tracks.len(), 1);

        let track = &project.tracks[0];
        assert_eq!(track.name, "piano");
        assert_eq!(track.instrument.as_path(), "piano/acoustic_grand");
        assert_eq!(track.mix.volume_db, -3.0);

        let phrase = &track.phrases[0];
        assert_eq!(phrase.name, "intro");
        assert_eq!(phrase.events.len(), 3);

        // First note: C4 q mf
        let n0 = &phrase.events[0];
        assert_eq!(n0.pitch.note, NoteName::C);
        assert_eq!(n0.pitch.octave, 4);
        assert_eq!(n0.pitch.to_midi(), 60);
        assert_eq!(n0.dynamics, Some(Dynamics::MF));

        // Third note: G4 h f
        let n2 = &phrase.events[2];
        assert_eq!(n2.pitch.note, NoteName::G);
        assert_eq!(n2.duration.base, BaseDuration::Half);
        assert_eq!(n2.dynamics, Some(Dynamics::F));
    }

    #[test]
    fn test_parse_pitch_variants() {
        // Test various pitch formats
        let cases = vec![
            ("C4", NoteName::C, Accidental::Natural, 4, 60),
            ("A4", NoteName::A, Accidental::Natural, 4, 69),
            ("F#5", NoteName::F, Accidental::Sharp, 5, 78),
            ("Bb3", NoteName::B, Accidental::Flat, 3, 58),
            ("Eb2", NoteName::E, Accidental::Flat, 2, 39),
        ];

        for (input, note, acc, oct, midi) in cases {
            let pair = OcpParser::parse(Rule::pitch, input)
                .unwrap()
                .next()
                .unwrap();
            let pitch = parse_pitch(pair).unwrap();
            assert_eq!(pitch.note, note, "note mismatch for {}", input);
            assert_eq!(pitch.accidental, acc, "accidental mismatch for {}", input);
            assert_eq!(pitch.octave, oct, "octave mismatch for {}", input);
            assert_eq!(pitch.to_midi(), midi, "midi mismatch for {}", input);
        }
    }

    #[test]
    fn test_parse_duration_variants() {
        let cases = vec![
            ("q", BaseDuration::Quarter, 0, false, 1.0),
            ("h", BaseDuration::Half, 0, false, 2.0),
            ("w", BaseDuration::Whole, 0, false, 4.0),
            ("8th", BaseDuration::Eighth, 0, false, 0.5),
            ("16th", BaseDuration::Sixteenth, 0, false, 0.25),
            ("q.", BaseDuration::Quarter, 1, false, 1.5),
            ("h.", BaseDuration::Half, 1, false, 3.0),
            ("qt", BaseDuration::Quarter, 0, true, 2.0 / 3.0),
        ];

        for (input, base, dots, triplet, beats) in cases {
            let pair = OcpParser::parse(Rule::duration, input)
                .unwrap()
                .next()
                .unwrap();
            let dur = parse_duration(pair, &ParseEnv::default()).unwrap();
            assert_eq!(dur.base, base, "base mismatch for {}", input);
            assert_eq!(dur.dots, dots, "dots mismatch for {}", input);
            assert_eq!(dur.triplet, triplet, "triplet mismatch for {}", input);
            assert!(
                (dur.to_beats() - beats).abs() < 0.01,
                "beats mismatch for {}: expected {}, got {}",
                input,
                beats,
                dur.to_beats()
            );
        }
    }

    #[test]
    fn test_parse_dynamics() {
        let cases = vec![
            ("ppp", Dynamics::PPP, 16),
            ("pp", Dynamics::PP, 33),
            ("p", Dynamics::P, 49),
            ("mp", Dynamics::MP, 64),
            ("mf", Dynamics::MF, 80),
            ("f", Dynamics::F, 96),
            ("ff", Dynamics::FF, 112),
            ("fff", Dynamics::FFF, 127),
        ];

        for (input, expected, velocity) in cases {
            let pair = OcpParser::parse(Rule::dynamics, input)
                .unwrap()
                .next()
                .unwrap();
            let dyn_val = parse_dynamics(pair).unwrap();
            assert_eq!(dyn_val, expected);
            assert_eq!(dyn_val.to_velocity(), velocity);
        }
    }

    #[test]
    fn test_parse_with_bar_lines() {
        let source = r#"@project
  tempo: 120
  time_signature: 4/4

@track piano | instrument: piano/acoustic_grand
  @phrase test [1:1 - 2:4]
    C4 q mf
    E4 q mf
    G4 q f
    C5 q f
    |
    D5 h mf
    C5 h mp
"#;
        let project = parse(source).expect("Failed to parse");
        let phrase = &project.tracks[0].phrases[0];
        // Bar lines are stripped, only notes remain
        assert_eq!(phrase.events.len(), 6);
    }

    #[test]
    fn test_parse_repeat_count() {
        // Verify the repeat_count rule parses "x4"
        let pairs = OcpParser::parse(Rule::repeat_count, "x4");
        assert!(
            pairs.is_ok(),
            "repeat_count should parse 'x4': {:?}",
            pairs.err()
        );
        let val = pairs.unwrap().next().unwrap().as_str();
        assert_eq!(val, "x4");
    }

    #[test]
    fn test_parse_pattern_header() {
        // Verify pattern_header with repeat
        let input = "@pattern beat [1:1], x4";
        let pairs = OcpParser::parse(Rule::pattern_header, input);
        assert!(
            pairs.is_ok(),
            "pattern_header should parse: {:?}",
            pairs.err()
        );
    }

    #[test]
    fn a_pattern_transpose_round_trips_through_the_serializer() {
        let source = "@project\n  tempo: 120\n@pattern riff | instrument: piano/acoustic_grand, transpose: -2st\n  events:\n    C4 q mf\n";
        let project = parse(source).expect("the pattern parses");
        assert_eq!(project.patterns[0].transpose, Some(-2));
        let text = super::super::serializer::serialize(&project);
        assert!(text.contains("transpose: -2"), "{text}");
        let reopened = parse(&text).expect("the serialized pattern parses");
        assert_eq!(reopened.patterns[0].transpose, Some(-2));
    }

    #[test]
    fn a_pattern_transpose_outside_the_accepted_range_is_refused_by_name() {
        for value in ["200", "-128", "128"] {
            let source = format!(
                "@project\n  tempo: 120\n@pattern riff | instrument: piano/acoustic_grand, transpose: {value}st\n  events:\n    C4 q mf\n"
            );
            let error = parse(&source).expect_err("an out-of-range transpose");
            let message = error.to_string();
            assert!(message.contains("transpose"), "{message}");
            assert!(message.contains("-127..=127"), "{message}");
            assert!(message.contains(value), "{message}");
        }
        let source = "@project\n  tempo: 120\n@pattern riff | instrument: piano/acoustic_grand, transpose: -2st\n  events:\n    C4 q mf\n";
        let project = parse(source).expect("a range transpose still parses");
        assert_eq!(project.patterns[0].transpose, Some(-2));
    }

    #[test]
    fn a_latency_offset_outside_i32_is_refused_by_name() {
        let source = "@project\n@track t | instrument: keys/piano\n  mix: | latency: 2147483648\n";
        let error = parse(source).expect_err("an out-of-range latency");
        let message = error.to_string();
        assert!(message.contains("latency"), "{message}");
        assert!(message.contains("-2147483648..=2147483647"), "{message}");
        let valid = parse("@project\n@track t | instrument: keys/piano\n  mix: | latency: -128\n")
            .expect("a range latency still parses");
        assert_eq!(valid.tracks[0].mix.latency_offset, -128);
    }

    #[test]
    fn a_preset_program_outside_u8_is_refused_by_name() {
        let source = "@project\n@preset grand\n  source: soundfont\n  program: 256\n";
        let error = parse(source).expect_err("an out-of-range program");
        let message = error.to_string();
        assert!(message.contains("program"), "{message}");
        assert!(message.contains("0..=255"), "{message}");
        let valid = parse("@project\n@preset grand\n  source: soundfont\n  program: 255\n")
            .expect("a range program still parses");
        assert_eq!(valid.presets[0].program, Some(255));
    }

    #[test]
    fn a_hit_velocity_round_trips_through_the_serializer() {
        let source = "@project\n  tempo: 120\n@pattern beat | instrument: drums/acoustic_kit\n  hits:\n    kick 1:0 mf v=120\n";
        let project = parse(source).expect("the hit velocity parses");
        let hit = &project.patterns[0].hits[0];
        assert_eq!(hit.velocity, Some(120));
        assert!(
            hit.modifiers.iter().all(|(key, _)| key != "v"),
            "the typed field owns the token: {:?}",
            hit.modifiers
        );
        let text = super::super::serializer::serialize(&project);
        assert!(text.contains("kick 1:0 mf v=120"), "{text}");
        let reopened = parse(&text).expect("the serialized hit parses");
        assert_eq!(reopened, project);
    }

    #[test]
    fn a_hit_without_a_velocity_serializes_as_before() {
        let source = "@project\n  tempo: 120\n@pattern beat | instrument: drums/acoustic_kit\n  hits:\n    kick 1:0 mf\n    snare 2:0\n";
        let project = parse(source).expect("the fixture parses");
        let text = super::super::serializer::serialize(&project);
        assert!(
            text.contains("kick 1:0 mf\n    snare 2:0\n"),
            "no velocity token is written: {text}"
        );
        assert!(!text.contains(" v="), "{text}");
        assert_eq!(
            parse(&text).expect("the serialized fixture parses"),
            project
        );
    }

    #[test]
    fn a_project_without_the_new_fields_keeps_its_json_shape() {
        let source = "@project\n  tempo: 120\n@pattern beat | instrument: drums/acoustic_kit\n  hits:\n    kick 1:0 mf\n";
        let project = parse(source).expect("the fixture parses");
        let json = serde_json::to_string(&project).expect("the project serialises");
        assert!(!json.contains("\"hairpins\""), "{json}");
        assert!(!json.contains("\"velocity\""), "{json}");
    }

    #[test]
    fn a_hit_velocity_outside_one_to_127_is_refused_by_validation() {
        for written in ["0", "128", "200"] {
            let source = format!(
                "@project\n  tempo: 120\n@pattern beat | instrument: drums/acoustic_kit\n  hits:\n    kick 1:0 mf v={written}\n"
            );
            let project = parse(&source).expect("the token parses");
            let errors = crate::validator::validate(&project)
                .expect_err("an out-of-range hit velocity is invalid");
            let message = errors
                .into_iter()
                .map(|error| error.to_string())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(message.contains("hit.velocity"), "{message}");
            assert!(message.contains("1..=127"), "{message}");
        }
    }

    #[test]
    fn test_parse_drum_pattern() {
        let source = "@project\n  tempo: 128\n  time_signature: 4/4\n\n@track drums | instrument: drums/acoustic_kit\n  @pattern beat [1:1 - 1:4], x4\n    kick 1:0 ff\n    snare 2:0 f\n    hihat 1:0 mp articulation=closed\n    hihat 2:0 mf articulation=open\n";
        let project = parse(source).expect("Failed to parse");
        let pattern = &project.tracks[0].patterns[0];
        assert_eq!(pattern.name, "beat");
        assert_eq!(pattern.repeat, 4);
        assert_eq!(pattern.hits.len(), 4);
        assert_eq!(pattern.hits[0].drum, "kick");
        assert_eq!(pattern.hits[2].articulation, Some(DrumArticulation::Closed));
        assert_eq!(pattern.hits[3].articulation, Some(DrumArticulation::Open));
    }

    #[test]
    fn test_parse_bus_and_master() {
        let source = r#"@project
  tempo: 120
  time_signature: 4/4

@bus reverb_bus
  routes: [master]
  effects:
    - reverb: decay=2.5s, mix=100%

@master
  volume: -6dB
  loudness: -14LUFS
  effects:
    - limiter: ceiling=-0.3dB
"#;
        let project = parse(source).expect("Failed to parse");
        assert_eq!(project.buses.len(), 1);
        assert_eq!(project.buses[0].name, "reverb_bus");
        assert_eq!(project.buses[0].routes(), vec!["master"]);
        assert_eq!(project.buses[0].effects.len(), 1);

        let master = project.master.as_ref().unwrap();
        assert_eq!(master.effects.len(), 1);
        assert_eq!(master.volume_db, -6.0);
        assert_eq!(master.loudness_target, Some(-14.0));
    }

    #[test]
    fn test_master_volume_defaults_to_unity() {
        let project = parse("@project\n@master\n").unwrap();
        assert_eq!(project.master.unwrap().volume_db, 0.0);
    }

    #[test]
    fn test_parse_explicit_start_beat() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 2:4]\n    @2.0 C4 q mf\n    @0.0 E4 q mf\n";
        let project = parse(source).expect("Failed to parse");
        let events = &project.tracks[0].phrases[0].events;
        assert_eq!(events.len(), 2);
        assert!((events[0].start_beat - 2.0).abs() < 0.001);
        assert!(events[0].explicit_position);
        assert!((events[1].start_beat - 0.0).abs() < 0.001);
        assert!(events[1].explicit_position);
    }

    #[test]
    fn test_parse_negative_generic_numeric_modifier() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 2:1]\n    C4 q mf humanize_offset_beats=-0.021\n";
        let project = parse(source).expect("Failed to parse");
        let modifier = &project.tracks[0].phrases[0].events[0].modifiers[0];
        assert_eq!(modifier.0, "humanize_offset_beats");
        assert!(
            matches!(modifier.1, ParamValue::Number(value) if (value + 0.021).abs() < 0.000_001)
        );
    }

    #[test]
    fn test_parse_chord_with_explicit_positions() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase chord [1:1 - 1:4]\n    @0.0 C4 q mf\n    @0.0 E4 q mf\n    @0.0 G4 q mf\n";
        let project = parse(source).expect("Failed to parse");
        let events = &project.tracks[0].phrases[0].events;
        assert_eq!(events.len(), 3);
        for e in events {
            assert!((e.start_beat - 0.0).abs() < 0.001);
            assert!(e.explicit_position);
        }
    }

    #[test]
    fn test_parse_mixed_explicit_and_sequential() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase mixed [1:1 - 2:4]\n    @0.0 C4 q mf\n    @0.0 E4 q mf\n    D4 h mf\n    F4 q mf\n";
        let project = parse(source).expect("Failed to parse");
        let events = &project.tracks[0].phrases[0].events;
        assert_eq!(events.len(), 4);
        assert!((events[2].start_beat - 1.0).abs() < 0.001);
        assert!(!events[2].explicit_position);
        assert!((events[3].start_beat - 3.0).abs() < 0.001);
        assert!(!events[3].explicit_position);
    }

    #[test]
    fn test_parse_plugin_effect() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - dynamic_eq: band4_freq=10kHz, band4_gain=-2dB, band4_q=0.707, band4_type=high_shelf, band4_enabled=true\n    - plugin(\"org.chowdsp.ChowMultiTool\")\n    - compression: ratio=2:1\n";
        let project = parse(source).expect("Failed to parse");
        let effects = &project.tracks[0].effects;
        assert_eq!(effects.len(), 3);
        assert_eq!(effects[0].effect_type, EffectType::DynamicEq);
        assert_eq!(
            effects[1].effect_type,
            EffectType::Plugin("org.chowdsp.ChowMultiTool".into())
        );
        assert_eq!(effects[2].effect_type, EffectType::Compression);
    }

    #[test]
    fn test_parse_lv2_preset_source_and_effect() {
        let source = "@project\n  tempo: 120\n@preset gain\n  source: lv2\n  plugin: \"http://example.org/lv2/gain\"\n  params: {gain: 0.5}\n@track t | preset: gain, instrument: synth/lead\n  effects:\n    - plugin(\"lv2.http://example.org/lv2/gain\"): gain=0.5\n";
        let project = parse(source).expect("Failed to parse");
        assert_eq!(project.presets[0].source.as_deref(), Some("lv2"));
        assert_eq!(
            project.presets[0].plugin.as_deref(),
            Some("http://example.org/lv2/gain")
        );
        assert_eq!(
            project.tracks[0].effects[0].effect_type,
            EffectType::Plugin("lv2.http://example.org/lv2/gain".into())
        );
    }

    #[test]
    fn test_parse_doubler_exciter_and_ducked_send_and_round_trip() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@bus verb\n  routes: [master]\n  effects:\n    - ducked_send: predelay=30ms, depth=9dB, attack=20ms, release=320ms, threshold=-45dB, width=120%, sidechain=t\n\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - doubler: voices=3, delay=18ms, rate=0.35, depth=2ms, detune=7, focus=300Hz, mix=60%\n    - exciter: amount=60%, drive=8dB, character=30%, low_freq=10kHz, high_freq=16kHz, output=-2dB\n  mix: | send(verb: 50%)\n";
        let project = crate::parse(source).unwrap();
        let effects = &project.tracks[0].effects;
        assert_eq!(effects[0].effect_type, EffectType::Doubler);
        assert_eq!(effects[1].effect_type, EffectType::Exciter);
        let bus_effects = &project.buses[0].effects;
        assert_eq!(bus_effects[0].effect_type, EffectType::DuckedSend);
        assert_eq!(bus_effects[0].sidechain_source.as_deref(), Some("t"));

        let text = super::super::serializer::serialize(&project);
        assert!(text.contains("doubler:"), "{text}");
        assert!(text.contains("exciter:"), "{text}");
        assert!(text.contains("ducked_send:"), "{text}");
        assert!(text.contains("sidechain=t"), "{text}");
        let reparsed = crate::parse(&text).unwrap();
        assert_eq!(
            reparsed.tracks[0].effects[0].effect_type,
            EffectType::Doubler
        );
        assert_eq!(
            reparsed.buses[0].effects[0].effect_type,
            EffectType::DuckedSend
        );
    }

    #[test]
    fn test_parse_resonance_and_round_trip() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track vocal | instrument: vocal/lead\n  effects:\n    - resonance: threshold=6dB, depth=9dB, selectivity=35%, attack=10ms, release=150ms, mix=100%, enabled=t\n";
        let project = crate::parse(source).unwrap();
        let effect = &project.tracks[0].effects[0];
        assert_eq!(effect.effect_type, EffectType::Resonance);
        assert_eq!(effect.params.len(), 7);
        let text = super::super::serializer::serialize(&project);
        assert!(text.contains("resonance:"), "{text}");
        assert!(text.contains("selectivity=35%"), "{text}");
        let reparsed = crate::parse(&text).unwrap();
        assert_eq!(
            reparsed.tracks[0].effects[0].effect_type,
            EffectType::Resonance
        );
    }

    #[test]
    fn test_parse_tuner_and_round_trip() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track vocal | instrument: vocal/lead\n  effects:\n    - tuner: amount=80%, retune=40ms, key=A, scale=major, mode=low_latency, enabled=t\n";
        let project = crate::parse(source).unwrap();
        let effect = &project.tracks[0].effects[0];
        assert_eq!(effect.effect_type, EffectType::Tuner);
        assert_eq!(effect.params.len(), 6);
        let text = super::super::serializer::serialize(&project);
        assert!(text.contains("tuner:"), "{text}");
        assert!(text.contains("scale=major"), "{text}");
        let reparsed = crate::parse(&text).unwrap();
        assert_eq!(reparsed.tracks[0].effects[0].effect_type, EffectType::Tuner);
    }

    #[test]
    fn test_parse_detector_eq_and_multiband_switches_and_round_trip() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track vocal | instrument: vocal/lead\n  effects:\n    - compression: threshold=-24dB, sidechain_eq1_on=true, sidechain_eq1_type=high_shelf, sidechain_eq1_frequency=6kHz, sidechain_eq1_gain=9dB, sidechain_eq1_q=0.9\n    - multiband: lookahead=5ms, band1_lookahead=4ms, band2_solo=true, band3_mute=true\n";
        let project = crate::parse(source).unwrap();
        let effects = &project.tracks[0].effects;
        assert_eq!(effects[0].effect_type, EffectType::Compression);
        assert_eq!(effects[0].params.len(), 6);
        assert!(effects[0].params.iter().any(|(name, value)| {
            name == "sidechain_eq1_type"
                && matches!(value, crate::ast::ParamValue::String(text) if text == "high_shelf")
        }));
        assert!(effects[0].params.iter().any(|(name, value)| {
            name == "sidechain_eq1_frequency"
                && matches!(value, crate::ast::ParamValue::Frequency(hz) if (*hz - 6_000.0).abs() < 1e-9)
        }));
        assert_eq!(effects[1].effect_type, EffectType::Multiband);
        assert_eq!(effects[1].params.len(), 4);

        let text = super::super::serializer::serialize(&project);
        assert!(text.contains("sidechain_eq1_type=high_shelf"), "{text}");
        assert!(text.contains("sidechain_eq1_frequency=6000Hz"), "{text}");
        assert!(text.contains("band2_solo=true"), "{text}");
        assert!(text.contains("lookahead=5ms"), "{text}");
        let reparsed = crate::parse(&text).unwrap();
        assert_eq!(reparsed.tracks[0].effects, project.tracks[0].effects);
    }

    #[test]
    fn test_parse_limiter_link_and_decay_eq_and_round_trip() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - limiter: link=40%, ceiling=-0.8dB\n    - reverb_fdn: decay_band1=6dB, decay_band1_freq=2kHz, decay_band1_q=1.4, decay_band1_shape=low_shelf\n";
        let project = crate::parse(source).expect("Failed to parse the new device controls");
        let effects = &project.tracks[0].effects;
        assert_eq!(effects[0].effect_type, EffectType::Limiter);
        assert_eq!(
            effects[0].params[0],
            ("link".into(), crate::ast::ParamValue::Percentage(40.0))
        );
        assert_eq!(effects[1].effect_type, EffectType::ReverbFdn);
        assert!(effects[1].params.iter().any(|(name, value)| {
            name == "decay_band1_shape"
                && matches!(value, crate::ast::ParamValue::String(text) if text == "low_shelf")
        }));
        assert!(effects[1].params.iter().any(|(name, value)| {
            name == "decay_band1_freq"
                && matches!(value, crate::ast::ParamValue::Frequency(hz) if (*hz - 2_000.0).abs() < 1e-9)
        }));

        let text = crate::serialize(&project);
        assert!(text.contains("link=40%"), "{text}");
        assert!(text.contains("decay_band1_shape=low_shelf"), "{text}");
        assert!(text.contains("decay_band1_freq=2000Hz"), "{text}");
        let reopened = crate::parse(&text).expect("serialized controls should parse");
        assert_eq!(&reopened.tracks[0].effects, effects);
    }

    #[test]
    fn test_parse_leveler_and_opto_effects_and_round_trip() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - leveler: target=-24dB, speed=4, window=800ms, gate=-50dB, gate_release=1200ms\n    - opto: peak_reduction=9dB, release=2s, makeup=+2dB\n";
        let project = parse(source).expect("Failed to parse vocal devices");
        let effects = &project.tracks[0].effects;
        assert_eq!(effects[0].effect_type, EffectType::Leveler);
        assert_eq!(
            effects[0].params[2],
            ("window".into(), ParamValue::Time(0.8))
        );
        assert_eq!(effects[1].effect_type, EffectType::Opto);
        assert_eq!(
            effects[1].params[1],
            ("release".into(), ParamValue::Time(2.0))
        );

        let text = crate::serialize(&project);
        assert!(text.contains("leveler:"), "{text}");
        assert!(text.contains("opto:"), "{text}");
        let reopened = parse(&text).expect("serialized vocal devices should parse");
        assert_eq!(&reopened.tracks[0].effects, effects);
    }

    #[test]
    fn test_parse_fet_effect_and_round_trip() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - fet: drive=6dB, attack=0.3ms, release=120ms, output=-1dB, bias=75%\n";
        let project = parse(source).expect("Failed to parse the FET");
        let effects = &project.tracks[0].effects;
        assert_eq!(effects[0].effect_type, EffectType::Fet);
        assert_eq!(effects[0].params[0], ("drive".into(), ParamValue::Db(6.0)));
        assert_eq!(
            effects[0].params[1],
            ("attack".into(), ParamValue::Time(0.0003))
        );
        assert_eq!(
            effects[0].params[4],
            ("bias".into(), ParamValue::Percentage(75.0))
        );

        let text = crate::serialize(&project);
        assert!(text.contains("fet:"), "{text}");
        let reopened = parse(&text).expect("serialized FET should parse");
        assert_eq!(&reopened.tracks[0].effects, effects);
    }

    #[test]
    fn test_parse_iron_and_passive_eq_effects_and_round_trip() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - iron: drive=6dB, bias=0.2, ceiling=30%, low_freq=25Hz, high_freq=18kHz, output=-2dB\n    - passive_eq: low_freq=100Hz, low_boost=5dB, low_cut=5dB, high_freq=8kHz, high_boost=3dB, high_q=1.2, high_cut_freq=10kHz, high_cut=4dB, tilt=2dB, air_freq=10kHz, air=3dB\n";
        let project = parse(source).expect("Failed to parse tone devices");
        let effects = &project.tracks[0].effects;
        assert_eq!(effects[0].effect_type, EffectType::Iron);
        assert_eq!(effects[0].params[0], ("drive".into(), ParamValue::Db(6.0)));
        assert_eq!(
            effects[0].params[2],
            ("ceiling".into(), ParamValue::Percentage(30.0))
        );
        assert_eq!(
            effects[0].params[4],
            ("high_freq".into(), ParamValue::Frequency(18_000.0))
        );
        assert_eq!(effects[1].effect_type, EffectType::PassiveEq);
        assert_eq!(
            effects[1].params[1],
            ("low_boost".into(), ParamValue::Db(5.0))
        );
        assert_eq!(
            effects[1].params[9],
            ("air_freq".into(), ParamValue::Frequency(10_000.0))
        );

        let text = crate::serialize(&project);
        assert!(text.contains("iron:"), "{text}");
        assert!(text.contains("passive_eq:"), "{text}");
        let reopened = parse(&text).expect("serialized tone devices should parse");
        assert_eq!(&reopened.tracks[0].effects, effects);
    }

    #[test]
    fn test_parse_dynamic_eq_effect_and_round_trip() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - dynamic_eq: band1_enabled=true, band1_type=bell, band1_freq=1kHz, band1_q=1, band1_gain=+3dB, band1_dynamic=true, band1_threshold=-30dB, band1_range=-6dB, band1_attack=10ms, band1_release=120ms, low_cut_enabled=true, low_cut_freq=30Hz, high_cut_enabled=true, high_cut_freq=18kHz\n";
        let project = parse(source).expect("Failed to parse dynamic EQ");
        let effect = &project.tracks[0].effects[0];
        assert_eq!(effect.effect_type, EffectType::DynamicEq);
        assert_eq!(effect.params.len(), 14);
        assert_eq!(
            effect.params[1],
            ("band1_type".into(), ParamValue::String("bell".into()))
        );
        assert_eq!(
            effect.params[2],
            ("band1_freq".into(), ParamValue::Frequency(1000.0))
        );

        let text = crate::serialize(&project);
        assert!(text.contains("dynamic_eq:"), "{text}");
        let reopened = parse(&text).expect("serialized dynamic EQ should parse");
        assert_eq!(project, reopened);
    }

    #[test]
    fn test_parse_deesser_and_multiband_round_trip() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - de_esser: threshold=-42dB, range=9dB, band_processing=split_band, high_frequency=6kHz\n    - multiband: band_count=three_bands, slope=48dB/oct, phase_mode=linear, crossover_1=250Hz, crossover_2=4kHz, band1_threshold=-24dB, band1_range=-6dB, band1_ratio=4:1, band2_enabled=false\n";
        let project = parse(source).expect("Failed to parse pro devices");
        let effects = &project.tracks[0].effects;
        assert_eq!(effects[0].effect_type, EffectType::DeEsser);
        assert_eq!(effects[1].effect_type, EffectType::Multiband);
        let text = crate::serialize(&project);
        assert!(text.contains("de_esser:"), "{text}");
        assert!(text.contains("multiband:"), "{text}");
        let reopened = parse(&text).expect("serialized pro devices should parse");
        assert_eq!(project, reopened);
    }

    #[test]
    fn breath_split_parses_and_serializes() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track vocal | instrument: vocal/lead\n  effects:\n    - breath_split: breath_level=-12dB, voice_level=-3dB, threshold=0.6, smoothing=20ms, monitor=true, split_frequency=2kHz\n";
        let project = parse(source).expect("Failed to parse breath split");
        let effect = &project.tracks[0].effects[0];
        assert_eq!(effect.effect_type, EffectType::BreathSplit);
        assert_eq!(
            effect.params[0],
            ("breath_level".into(), ParamValue::Db(-12.0))
        );
        assert_eq!(
            effect.params[1],
            ("voice_level".into(), ParamValue::Db(-3.0))
        );
        assert_eq!(
            effect.params[3],
            ("smoothing".into(), ParamValue::Time(0.020))
        );
        assert_eq!(effect.params[4], ("monitor".into(), ParamValue::Bool(true)));
        assert_eq!(
            effect.params[5],
            ("split_frequency".into(), ParamValue::Frequency(2_000.0))
        );
        let text = crate::serialize(&project);
        assert!(text.contains("breath_split:"), "{text}");
        let reopened = parse(&text).expect("serialized breath split should parse");
        assert_eq!(project, reopened);
    }

    #[test]
    fn plosive_parses_and_serializes() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track vocal | instrument: vocal/lead\n  effects:\n    - plosive: amount=80%, threshold=7dB, frequency=110Hz, release=55ms, monitor=true\n";
        let project = parse(source).expect("Failed to parse plosive");
        let effect = &project.tracks[0].effects[0];
        assert_eq!(effect.effect_type, EffectType::Plosive);
        assert_eq!(effect.effect_type.device_id(), Some("plosive"));
        assert_eq!(effect.effect_type.lane_name(), "plosive");
        assert_eq!(
            effect.params,
            vec![
                ("amount".into(), ParamValue::Percentage(80.0)),
                ("threshold".into(), ParamValue::Db(7.0)),
                ("frequency".into(), ParamValue::Frequency(110.0)),
                ("release".into(), ParamValue::Time(0.055)),
                ("monitor".into(), ParamValue::Bool(true)),
            ]
        );
        let text = crate::serialize(&project);
        assert!(text.contains("plosive:"), "{text}");
        let reopened = parse(&text).expect("serialized plosive should parse");
        assert_eq!(project, reopened);
    }

    #[test]
    fn test_parse_custom_drum_names() {
        let source = "@project\n  tempo: 128\n  time_signature: 4/4\n\n@track drums | instrument: drums/acoustic_kit\n  @pattern beat [1:1], x2\n    tabla 1:0 mf\n    djembe 2:0 f\n";
        let project = parse(source).expect("Failed to parse");
        let hits = &project.tracks[0].patterns[0].hits;
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].drum, "tabla");
        assert_eq!(hits[1].drum, "djembe");
    }

    #[test]
    fn test_parse_version_header() {
        let source = "@ocp \"0.2.0\"\n\n@project\n  tempo: 120\n  time_signature: 4/4\n";
        let project = parse(source).expect("Failed to parse");
        assert_eq!(project.ocp_version, Some("0.2.0".to_string()));
    }

    #[test]
    fn test_parse_without_version_header() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n";
        let project = parse(source).expect("Failed to parse");
        assert_eq!(project.ocp_version, None);
    }
    #[test]
    fn parses_aux_output_sends_and_midi_channels() {
        let source = "@project\n  tempo: 120\n@preset kontakt\n  source: vst3\n  plugin: \"com.native-instruments.kontakt\"\n@track kit | preset: kontakt, instrument: keys/kontakt, channel: 4\n  mix: | send(kit.out3->drums: 50%)\n  @phrase ride [1:1 - 2:1] | channel: 6\n    C4 q\n@bus drums\n  routes: [master]\n";
        let project = parse(source).unwrap();
        crate::validate(&project).unwrap();
        assert_eq!(project.tracks[0].channel, Some(4));
        assert_eq!(project.tracks[0].phrases[0].channel, Some(6));
        let send = &project.tracks[0].mix.sends[0];
        assert_eq!(send.target, "drums");
        assert_eq!(
            send.source,
            Some(SendSource {
                owner: "kit".to_string(),
                output: 3,
            })
        );
        assert_eq!(send.source.as_ref().unwrap().pair(), 2);

        let text = crate::serializer::serialize(&project);
        assert!(text.contains("send(kit.out3->drums: 50%)"), "{text}");
        assert!(text.contains("ch: 4"), "{text}");
        assert!(text.contains("| ch: 6"), "{text}");
        assert_eq!(parse(&text).unwrap(), project);
    }

    #[test]
    fn parses_and_round_trips_track_output_ports() {
        let source = "@project\n  tempo: 120\n@preset kontakt\n  source: vst3\n  plugin: \"com.native-instruments.kontakt\"\n@track out2 | preset: kontakt, instrument: keys/kontakt, port: 2, pair: 1\n@track main | preset: kontakt, instrument: keys/kontakt\n";
        let project = parse(source).unwrap();
        crate::validate(&project).unwrap();
        assert_eq!(project.tracks[0].output_port, Some(2));
        assert_eq!(project.tracks[0].output_pair, Some(1));
        assert_eq!(project.tracks[1].output_port, None);
        assert_eq!(project.tracks[1].output_pair, None);

        let text = crate::serializer::serialize(&project);
        assert!(text.contains("port: 2"), "{text}");
        assert!(text.contains("pair: 1"), "{text}");
        assert_eq!(parse(&text).unwrap(), project);
    }

    #[test]
    fn rejects_out_of_range_track_output_ports() {
        let mut project = parse("@project\n@track t | instrument: keys/piano\n").unwrap();
        project.tracks[0].output_port = Some(64);
        assert!(crate::validate(&project).is_err());
        project.tracks[0].output_port = None;
        project.tracks[0].output_pair = Some(64);
        assert!(crate::validate(&project).is_err());
    }

    #[test]
    fn track_mix_smart_disable_round_trips() {
        let project = parse(
            "@project\n@track t | instrument: keys/piano\n  mix: | vol: -3dB, smart_disable: false\n",
        )
        .unwrap();
        assert!(!project.tracks[0].mix.smart_disable);

        let text = crate::serializer::serialize(&project);
        assert!(text.contains("smart_disable: false"), "{text}");
        assert_eq!(parse(&text).unwrap(), project);

        let default = parse("@project\n@track t | instrument: keys/piano\n").unwrap();
        assert!(
            default.tracks[0].mix.smart_disable,
            "the gate is on by default"
        );
    }

    #[test]
    fn an_effect_smart_disable_parameter_stays_a_parameter() {
        let project = parse(
            "@project\n@track t | instrument: keys/piano\n  effects:\n    - plugin(\"vendor.reverb\"): smart_disable=false\n",
        )
        .unwrap();
        assert_eq!(
            project.tracks[0].effects[0].params,
            vec![(
                "smart_disable".to_string(),
                crate::ast::ParamValue::Bool(false)
            )]
        );
    }

    #[test]
    fn rejects_main_output_and_foreign_owner_as_aux_source() {
        let main = parse("@project\n@preset p\n  source: vst3\n  plugin: \"x\"\n@track t | preset: p, instrument: keys/k\n  mix: | send(t.out1->bus: 100%)\n@bus bus\n").unwrap();
        assert!(crate::validate(&main).is_err());

        let foreign = parse("@project\n@preset p\n  source: vst3\n  plugin: \"x\"\n@track t | preset: p, instrument: keys/k\n  mix: | send(other.out2->bus: 100%)\n@bus bus\n").unwrap();
        assert!(crate::validate(&foreign).is_err());
    }

    #[test]
    fn pattern_automation_is_rejected() {
        let err = parse(
            "@project\n@pattern p | instrument: synth/lead\n  events:\n    C4 q\n  automation: cutoff {1:1=0%, 2:1=50%}\n",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("automation"), "{err}");
        assert!(err.contains("pattern 'p'"), "{err}");
    }

    #[test]
    fn pattern_mix_is_rejected() {
        let err = parse(
            "@project\n@pattern p | instrument: synth/lead\n  mix: | vol: -3dB\n  events:\n    C4 q\n",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("mix"), "{err}");
        assert!(err.contains("pattern 'p'"), "{err}");
    }

    #[test]
    fn pattern_effects_are_rejected() {
        let err = parse(
            "@project\n@pattern p | instrument: synth/lead\n  effects:\n    - reverb: mix=20%\n  events:\n    C4 q\n",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("effects"), "{err}");
        assert!(err.contains("pattern 'p'"), "{err}");
    }

    #[test]
    fn pattern_engine_is_rejected() {
        let err = parse("@project\n@pattern p | instrument: synth/lead, engine: opensynth\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("engine"), "{err}");
        assert!(err.contains("pattern 'p'"), "{err}");
    }

    #[test]
    fn track_engine_is_rejected() {
        let err = parse("@project\n@track t | instrument: synth/lead, engine: opensynth\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("engine"), "{err}");
        assert!(err.contains("track 't'"), "{err}");
    }

    #[test]
    fn track_engine_params_still_parse() {
        let project = parse(
            "@project\n@track t | instrument: synth/lead\n  engine_params: { midi_program: 4 }\n",
        )
        .unwrap();
        assert_eq!(project.tracks[0].engine_params.as_ref().unwrap().len(), 1);
    }

    #[test]
    fn rejects_midi_channels_outside_one_to_sixteen() {
        let track = parse("@project\n@track t | instrument: synth/lead\n").unwrap();
        let mut project = track;
        project.tracks[0].channel = Some(17);
        assert!(crate::validate(&project).is_err());
        project.tracks[0].channel = Some(0);
        assert!(crate::validate(&project).is_err());
        project.tracks[0].channel = Some(16);
        assert!(crate::validate(&project).is_ok());

        let mut project =
            parse("@project\n@track t | instrument: synth/lead\n  @phrase p\n    C4 q\n").unwrap();
        project.tracks[0].phrases[0].channel = Some(17);
        assert!(crate::validate(&project).is_err());
        project.tracks[0].phrases[0].channel = Some(16);
        assert!(crate::validate(&project).is_ok());
    }

    #[test]
    fn effect_parameter_lanes_round_trip_on_track_bus_and_master() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - compression: threshold=-18dB, ratio=4\n    - plugin(\"vst3.test.fake\")\n  automation: compression.threshold {1:1=-24dB, 2:1=-6dB}\n  automation: fx2.Gain [ppq=480] {1:1=0.25, 1:1+1/240q=0.75}\n\n@bus b\n  routes: [master]\n  effects:\n    - eq: mid_freq=1kHz\n  automation: eq.mid_freq {1:1=1000Hz, 3:1=4000Hz}\n\n@master\n  effects:\n    - limiter: ceiling=-1dB\n  automation: limiter.ceiling {1:1=-3dB, 3:1=-1dB}\n";
        let project = crate::parse(source).unwrap();
        assert_eq!(
            project.tracks[0].automation_lane(0).unwrap().param,
            "compression.threshold"
        );
        assert_eq!(
            project.tracks[0].automation_lane(1).unwrap().param,
            "fx2.Gain"
        );
        assert_eq!(project.tracks[0].automation_lane(1).unwrap().ppq, 480);
        assert_eq!(project.buses[0].automation[0].param, "eq.mid_freq");
        assert_eq!(
            project.master.as_ref().unwrap().automation[0].param,
            "limiter.ceiling"
        );

        let text = super::super::serializer::serialize(&project);
        assert!(text.contains("automation: compression.threshold"), "{text}");
        assert!(text.contains("automation: fx2.Gain [ppq=480]"), "{text}");
        assert!(text.contains("automation: eq.mid_freq"), "{text}");
        assert!(text.contains("automation: limiter.ceiling"), "{text}");
        let reparsed = crate::parse(&text).unwrap();
        assert_eq!(reparsed, project);
    }

    #[test]
    fn smoothing_and_point_curves_round_trip_with_safe_defaults() {
        let source = "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - compression: threshold=-18dB\n  automation: compression.threshold smoothing=25ms {1:1=-24dB curve=stairs, 2:1=-6dB curve=half_sine, 3:1=-3dB curve=smooth tension=0.4, 4:1=-12dB}\n";
        let project = crate::parse(source).unwrap();
        assert!(crate::validate(&project).is_ok());
        let lane = &project.tracks[0].automation_lane(0).unwrap();
        assert_eq!(lane.smoothing_ms, 25.0);
        assert_eq!(lane.points[0].curve, Curve::Stairs);
        assert_eq!(lane.points[1].curve, Curve::HalfSine);
        assert_eq!(lane.points[2].curve, Curve::Smooth);
        assert_eq!(lane.points[2].tension, Some(0.4));
        assert_eq!(lane.points[3].curve, Curve::Linear);
        assert_eq!(lane.points[3].tension, None);

        let text = super::super::serializer::serialize(&project);
        assert!(text.contains("smoothing=25ms"), "{text}");
        assert!(text.contains("curve=stairs"), "{text}");
        assert!(text.contains("curve=half_sine"), "{text}");
        assert!(text.contains("curve=smooth tension=0.4"), "{text}");
        assert_eq!(crate::parse(&text).unwrap(), project);

        // Absent fields keep the legacy defaults: no smoothing, linear segments.
        let plain = crate::parse(
            "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=1\n  automation: gain.factor {1:1=1, 2:1=0.5}\n",
        )
        .unwrap();
        let lane = &plain.tracks[0].automation_lane(0).unwrap();
        assert_eq!(lane.smoothing_ms, 0.0);
        assert!(lane.points.iter().all(|point| point.curve == Curve::Linear));
        assert_eq!(lane.mode, LaneMode::Envelope);
        assert_eq!(lane.lfo, LaneLfo::default());
    }

    /// A lane in LFO mode carries its cycle as lane attributes, and the whole
    /// thing survives the serializer unchanged. Old projects parse to the
    /// envelope defaults.
    #[test]
    fn lfo_lane_attributes_round_trip_and_default_to_envelope() {
        let source = "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - compression: threshold=-18dB\n  automation: compression.threshold mode=lfo speed=1/8 mult=2 pw=0.25 skew=-0.5 tension=0.3 amount=0.75 smoothing=10ms {1:1=0, 1:2=1 curve=smooth tension=0.4, 1:3=-1}\n";
        let project = crate::parse(source).unwrap();
        assert!(crate::validate(&project).is_ok());
        let lane = &project.tracks[0].automation_lane(0).unwrap();
        assert_eq!(lane.mode, LaneMode::Lfo);
        assert_eq!(
            lane.lfo.speed,
            LfoSpeed::Note {
                numerator: 1,
                denominator: 8
            }
        );
        assert_eq!(lane.lfo.mult, 2.0);
        assert_eq!(lane.lfo.pulse_width, 0.25);
        assert_eq!(lane.lfo.skew, -0.5);
        assert_eq!(lane.lfo.tension, 0.3);
        assert_eq!(lane.lfo.amount, 0.75);
        assert_eq!(lane.smoothing_ms, 10.0);
        assert_eq!(lane.points[1].curve, Curve::Smooth);
        assert_eq!(lane.points[1].tension, Some(0.4));

        let text = super::super::serializer::serialize(&project);
        assert!(text.contains("mode=lfo"), "{text}");
        assert!(text.contains("speed=1/8"), "{text}");
        assert!(text.contains("mult=2"), "{text}");
        assert!(text.contains("pw=0.25"), "{text}");
        assert!(text.contains("skew=-0.5"), "{text}");
        assert!(text.contains("tension=0.3"), "{text}");
        assert!(text.contains("amount=0.75"), "{text}");
        assert_eq!(crate::parse(&text).unwrap(), project);

        // An absolute speed and the default cycle controls: only the attributed
        // fields are written, so a mostly-default lane stays short.
        let hz = crate::parse(
            "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=1\n  automation: gain.factor mode=lfo speed=2.5Hz {1:1=1, 1:2=0}\n",
        )
        .unwrap();
        assert!(crate::validate(&hz).is_ok());
        assert_eq!(
            hz.tracks[0].automation_lane(0).unwrap().lfo.speed,
            LfoSpeed::Hz { hz: 2.5 }
        );
        let text = super::super::serializer::serialize(&hz);
        assert!(text.contains("mode=lfo speed=2.5Hz {"), "{text}");
        assert!(!text.contains("mult="), "{text}");
        assert_eq!(crate::parse(&text).unwrap(), hz);

        // Envelope mode never writes cycle attributes, even when a lane carries
        // them in memory; switching modes changes nothing else in the file.
        let mut project = hz;
        project.tracks[0].automation_lane_mut(0).unwrap().mode = LaneMode::Envelope;
        let text = super::super::serializer::serialize(&project);
        assert!(!text.contains("mode="), "{text}");
        assert!(!text.contains("speed="), "{text}");
        assert_eq!(
            crate::parse(&text).unwrap().tracks[0]
                .automation_lane(0)
                .unwrap()
                .mode,
            LaneMode::Envelope
        );

        // Old projects are unchanged: no mode attribute, envelope evaluator.
        let old = crate::parse(
            "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=1\n  automation: gain.factor {1:1=1, 1:2=0}\n",
        )
        .unwrap();
        assert_eq!(
            old.tracks[0].automation_lane(0).unwrap().mode,
            LaneMode::Envelope
        );
        assert!(!super::super::serializer::serialize(&old).contains("mode="));
    }

    #[test]
    fn lfo_cycles_are_validated() {
        let base = "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=1\n  automation: gain.factor mode=lfo ";
        for (attribute, ok) in [
            ("speed=0Hz", false),
            ("speed=1000Hz", true),
            ("speed=1001Hz", false),
            ("speed=1/0", false),
            ("speed=65/4", false),
            ("mult=0", false),
            ("mult=64", true),
            ("pw=0", false),
            ("pw=1", false),
            ("pw=0.5", true),
            ("skew=-1.5", false),
            ("skew=1", true),
            ("tension=1.5", false),
            ("amount=0", true),
            ("amount=4.5", false),
        ] {
            let source = format!("{base}{attribute} {{1:1=1, 1:2=0}}\n");
            let parsed = crate::parse(&source);
            assert!(parsed.is_ok(), "{attribute}: {parsed:?}");
            assert_eq!(
                crate::validate(&parsed.unwrap()).is_ok(),
                ok,
                "{attribute} validation"
            );
        }

        // LFO mode is an effect-lane feature; a control lane stays a step list.
        let control = crate::parse(
            "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  automation: brightness mode=lfo speed=1Hz {1:1=1, 1:2=0}\n",
        )
        .unwrap();
        let errors = crate::validate(&control).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|error| format!("{error}").contains("LFO mode")),
            "{errors:?}"
        );
    }

    #[test]
    fn control_sources_and_gain_rides_round_trip_byte_for_byte() {
        let source = "@project \"control\"\n  tempo: 120\n  time_signature: 4/4\n\n@control_source kick_env | from: track(kick), attack: 5ms, release: 120ms\n\n@control_source wobble | from: track(kick), attack: 20ms, release: 300ms, lfo: sine@2Hz, lfo_depth: 0.5, formula: 1-x, scale: 2.5, offset: 0.125, curve: sqrt\n\n@preset tone | source: builtin, plugin: \"builtin.open_synth\"\n\n@track kick | preset: tone, instrument: drums/kick\n\n@track bass | preset: tone, instrument: synth/bass\n  mix: | control(kick_env: -12dB)\n";
        let project = crate::parse(source).unwrap();
        assert_eq!(project.properties.control_sources.len(), 2);
        let kick = &project.properties.control_sources[0];
        assert_eq!(kick.name, "kick_env");
        assert_eq!(kick.source_track, "kick");
        assert_eq!(kick.attack, 0.005);
        assert_eq!(kick.release, 0.12);
        assert_eq!(kick.lfo, None);
        assert_eq!(kick.formula, None);
        assert_eq!(kick.scale, 1.0);
        assert_eq!(kick.offset, 0.0);
        assert_eq!(kick.curve, crate::ast::ControlCurve::Linear);
        let wobble = &project.properties.control_sources[1];
        assert_eq!(wobble.lfo.unwrap().shape, crate::ast::ControlLfoShape::Sine);
        assert_eq!(wobble.lfo.unwrap().rate_hz, 2.0);
        assert_eq!(wobble.formula.as_deref(), Some("1-x"));
        assert_eq!(wobble.curve, crate::ast::ControlCurve::Sqrt);
        let gain = project.tracks[1].mix.control_gain.as_ref().unwrap();
        assert_eq!(gain.source, "kick_env");
        assert_eq!(gain.depth_db, -12.0);

        // `sidechain(...)` is the same tap; the canonical spelling is `track(...)`.
        let alias = crate::parse(
            "@project\n@control_source duck | from: sidechain(kick), attack: 5ms, release: 5ms\n",
        )
        .unwrap();
        assert_eq!(alias.properties.control_sources[0].source_track, "kick");

        let text = super::super::serializer::serialize(&project);
        assert_eq!(text, source, "serializer must reproduce the canonical text");
        assert_eq!(crate::parse(&text).unwrap(), project);

        crate::validate(&project).unwrap();
    }

    #[test]
    fn control_source_blocks_accept_properties_on_their_own_lines() {
        let project = crate::parse(
            "@project\n@control_source duck | from: track(kick)\n  attack: 3ms\n  release: 80ms\n  lfo: triangle@0.5Hz\n  lfo_depth: 0.25\n  formula: x*x\n  scale: 1.5\n  offset: 0.1\n  curve: squared\n\n@track kick | instrument: drums/kick\n",
        )
        .unwrap();
        let duck = &project.properties.control_sources[0];
        assert_eq!(duck.attack, 0.003);
        assert_eq!(duck.release, 0.08);
        assert_eq!(
            duck.lfo.unwrap().shape,
            crate::ast::ControlLfoShape::Triangle
        );
        assert_eq!(duck.lfo.unwrap().rate_hz, 0.5);
        assert_eq!(duck.lfo_depth, 0.25);
        assert_eq!(duck.formula.as_deref(), Some("x*x"));
        assert_eq!(duck.scale, 1.5);
        assert_eq!(duck.offset, 0.1);
        assert_eq!(duck.curve, crate::ast::ControlCurve::Squared);
    }

    #[test]
    fn control_source_rejects_unknown_fields_and_bad_formulas() {
        let unknown = crate::parse("@project\n@control_source duck | from: track(k), atack: 5ms\n")
            .unwrap_err()
            .to_string();
        assert!(unknown.contains("atack"), "{unknown}");
        assert!(unknown.contains("attack"), "{unknown}");

        let formula = crate::parse(
            "@project\n@control_source duck | from: track(k), attack: 5ms, release: 5ms, formula: sin(x)\n",
        )
        .unwrap_err()
        .to_string();
        assert!(formula.contains("unknown function"), "{formula}");

        let missing = crate::parse("@project\n@control_source duck | from: track(k)\n")
            .unwrap_err()
            .to_string();
        assert!(missing.contains("attack"), "{missing}");
    }

    // ---- Chord tokens ([G4 A4] q mf) ----

    fn chord_phrase(events: &str) -> Vec<NoteEvent> {
        let source = format!(
            "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 4:1]\n{events}"
        );
        let mut project = parse(&source).unwrap_or_else(|error| panic!("{error}\n{source}"));
        crate::validate(&project).unwrap_or_else(|errors| panic!("{errors:?}"));
        project.tracks.remove(0).phrases.remove(0).events.into_vec()
    }

    fn chord_refusal(events: &str) -> ParseError {
        let source = format!(
            "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 4:1]\n{events}"
        );
        parse(&source).expect_err("the chord should be refused")
    }

    fn syntax_message(error: &ParseError) -> &str {
        match error {
            ParseError::Syntax { message, .. } => message,
            other => panic!("expected a syntax error, got {other}"),
        }
    }

    #[test]
    fn two_note_chord_parses_as_one_simultaneous_event_group() {
        let events = chord_phrase("    [G4 A4] q mf\n    B4 q mf\n");
        assert_eq!(events.len(), 3);
        for event in &events[..2] {
            assert_eq!(event.start_beat, 0.0);
            assert!((event.duration.to_beats() - 1.0).abs() < 1e-9);
            assert_eq!(event.dynamics, Some(Dynamics::MF));
            assert!(!event.explicit_position);
        }
        assert_eq!(
            events[0].pitch,
            Pitch {
                note: NoteName::G,
                accidental: Accidental::Natural,
                octave: 4,
            }
        );
        assert_eq!(
            events[1].pitch,
            Pitch {
                note: NoteName::A,
                accidental: Accidental::Natural,
                octave: 4,
            }
        );
        assert_eq!(events[2].start_beat, 1.0);
    }

    #[test]
    fn chords_accept_three_and_eight_pitches() {
        let events = chord_phrase("    [C4 E4 G4] q mf\n    [C3 D3 E3 F3 G3 A3 B3 C4] q mf\n");
        assert_eq!(events.len(), 11);
        assert_eq!(
            events[..3]
                .iter()
                .map(|event| event.pitch.to_midi())
                .collect::<Vec<_>>(),
            vec![60, 64, 67]
        );
        assert_eq!(
            events[3..]
                .iter()
                .map(|event| event.pitch.to_midi())
                .collect::<Vec<_>>(),
            vec![48, 50, 52, 53, 55, 57, 59, 60]
        );
        assert!(events[3..].iter().all(|event| event.start_beat == 1.0));
    }

    #[test]
    fn dotted_chord_applies_duration_dynamic_and_modifier_to_every_note() {
        let events = chord_phrase("    [C4 E4 G4] q. mf articulation=legato\n    D4 q mf\n");
        assert_eq!(events.len(), 4);
        for event in &events[..3] {
            assert_eq!(event.duration.dots, 1);
            assert!((event.duration.to_beats() - 1.5).abs() < 1e-9);
            assert_eq!(event.articulation, Some(Articulation::Legato));
            assert_eq!(event.dynamics, Some(Dynamics::MF));
        }
        assert_eq!(events[3].start_beat, 1.5);
    }

    #[test]
    fn chord_whitespace_and_bar_lines_leave_positions_alone() {
        let events = chord_phrase("    [ G4   A4 ]\tq mf |\n    |\n    [B4 C5] q mf\n    |\n");
        assert_eq!(events.len(), 4);
        assert!(events[..2].iter().all(|event| event.start_beat == 0.0));
        assert!(events[2..].iter().all(|event| event.start_beat == 1.0));
    }

    #[test]
    fn chord_after_an_explicit_position_keeps_that_position() {
        let events = chord_phrase("    @2 [C4 E4] q mf\n    D4 q mf\n");
        assert_eq!(events.len(), 3);
        assert!(events[..2].iter().all(|event| event.start_beat == 2.0));
        assert!(events[..2].iter().all(|event| event.explicit_position));
        assert_eq!(events[2].start_beat, 3.0);
    }

    #[test]
    fn chord_refusals_are_readable() {
        let rest = chord_refusal("    [rest] q mf\n");
        assert_eq!(
            rest.to_string(),
            "Syntax error at line 7, column 5: rest is not a chord member: write the rest outside the brackets"
        );

        assert_eq!(
            syntax_message(&chord_refusal("    [] q mf\n")),
            "empty chord: expected at least one pitch between '[' and ']'"
        );
        assert_eq!(
            syntax_message(&chord_refusal("    [G4 q mf\n")),
            "unclosed chord: expected ']' on the same line"
        );
        assert_eq!(
            syntax_message(&chord_refusal("    [C4 C4] q mf\n")),
            "chord repeats pitch C4: list each pitch once"
        );
        assert_eq!(
            syntax_message(&chord_refusal("    [C4 H5] q mf\n")),
            "invalid chord member 'H5': expected a pitch like C4, F#3, or Bb5"
        );
    }

    // ---- Comma lists (one position, several note events) ----

    fn comma_phrase(events: &str) -> Vec<NoteEvent> {
        chord_phrase(events)
    }

    fn comma_refusal(events: &str) -> ParseError {
        chord_refusal(events)
    }

    fn syntax_at(error: &ParseError) -> (usize, usize, String) {
        match error {
            ParseError::Syntax { line, col, message } => (*line, *col, message.clone()),
            other => panic!("expected a syntax error, got {other}"),
        }
    }

    #[test]
    fn comma_list_at_one_position_parses_as_simultaneous_events() {
        let events = comma_phrase("    @0.0 G4 q mf, G5 q mf\n");
        assert_eq!(events.len(), 2);
        for event in &events {
            assert_eq!(event.start_beat, 0.0);
            assert!(event.explicit_position);
            assert_eq!(event.duration.base, BaseDuration::Quarter);
            assert_eq!(event.dynamics, Some(Dynamics::MF));
        }
        assert_eq!(events[0].pitch.to_midi(), 67);
        assert_eq!(events[1].pitch.to_midi(), 79);
    }

    #[test]
    fn comma_list_may_carry_a_chord_member() {
        let events = comma_phrase("    @0.0 [G4 G5] q mf, C4 q mf\n");
        assert_eq!(events.len(), 3);
        assert!(events.iter().all(|event| event.start_beat == 0.0));
        let pitches: Vec<_> = events.iter().map(|event| event.pitch.to_midi()).collect();
        assert_eq!(pitches, vec![67, 79, 60]);
    }

    #[test]
    fn comma_list_members_keep_their_own_duration_dynamics_and_modifiers() {
        let events = comma_phrase("    @0.0 G4 q mf, G5 h mp articulation=legato\n    A4 q mf\n");
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].start_beat, 0.0);
        assert_eq!(events[1].start_beat, 0.0);
        assert!((events[0].duration.to_beats() - 1.0).abs() < 1e-9);
        assert!((events[1].duration.to_beats() - 2.0).abs() < 1e-9);
        assert_eq!(events[0].dynamics, Some(Dynamics::MF));
        assert_eq!(events[1].dynamics, Some(Dynamics::MP));
        assert_eq!(events[0].articulation, None);
        assert_eq!(events[1].articulation, Some(Articulation::Legato));
        assert_eq!(
            events[2].start_beat, 2.0,
            "the line advances by its longest member"
        );
    }

    #[test]
    fn comma_list_without_a_position_shares_the_sequential_beat() {
        let events = comma_phrase("    C4 q mf, E4 q mf\n    G4 q mf\n");
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].start_beat, 0.0);
        assert_eq!(events[1].start_beat, 0.0);
        assert!(!events[0].explicit_position);
        assert!(!events[1].explicit_position);
        assert_eq!(events[2].start_beat, 1.0);
    }

    #[test]
    fn comma_list_accepts_three_or_more_members() {
        let events = comma_phrase("    @2 G4 q mf, A4 q mf, B4 q mf, C5 h mp\n");
        assert_eq!(events.len(), 4);
        assert!(events.iter().all(|event| event.start_beat == 2.0));
        assert_eq!(events[3].duration.base, BaseDuration::Half);
    }

    #[test]
    fn comma_list_refusals_are_readable_and_at_the_comma() {
        let (line, col, message) = syntax_at(&comma_refusal("    @0.0 G4 q mf,\n"));
        assert_eq!((line, col), (7, 17));
        assert_eq!(
            message,
            "trailing comma: remove the ',' or add another note event after it"
        );

        let (line, col, message) = syntax_at(&comma_refusal("    , G4 q mf\n"));
        assert_eq!((line, col), (7, 5));
        assert_eq!(
            message,
            "comma list starts with ',': write the first note event before the comma"
        );

        let (line, col, message) = syntax_at(&comma_refusal("    @0.0 ,\n"));
        assert_eq!((line, col), (7, 10));
        assert_eq!(
            message,
            "position '@0.0' has no note event: write e.g. '@0.0 G4 q mf'"
        );

        let (line, col, message) = syntax_at(&comma_refusal("    @0.0 G4 q mf, G5\n"));
        assert_eq!((line, col), (7, 17));
        assert_eq!(
            message,
            "comma list member 'G5' has no duration: write e.g. 'G5 q mf'"
        );

        let (line, col, message) = syntax_at(&comma_refusal("    @0.0 G4 q mf,\n    G5 q mf\n"));
        assert_eq!((line, col), (7, 17));
        assert_eq!(
            message,
            "comma list cannot span a line break: keep every member on one line"
        );
    }

    #[test]
    fn comma_list_works_in_a_pattern_events_block() {
        let source = "@project\n@pattern p | instrument: synth/lead\n  events:\n    @0 [G4 G5] q mf, C4 q mf\n    D4 q mf\n";
        let project = parse(source).unwrap();
        let events = &project.patterns[0].events;
        assert_eq!(events.len(), 4);
        assert!(events[..3].iter().all(|event| event.start_beat == 0.0));
        assert_eq!(events[3].start_beat, 1.0);
    }

    #[test]
    fn comma_list_refuses_a_repeated_pitch() {
        let (line, col, message) = syntax_at(&comma_refusal("    @0.0 C4 q mf, C4 q mf\n"));
        assert_eq!((line, col), (7, 19));
        assert_eq!(message, "comma list repeats pitch C4: list each pitch once");
    }

    // ---- Sustain pedal (@2.0 pedal down / @4.0 pedal up) ----

    fn pedal_source(events: &str) -> String {
        format!(
            "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 4:1]\n{events}"
        )
    }

    #[test]
    fn pedal_marks_parse_in_a_phrase_without_moving_the_notes() {
        let source = pedal_source(
            "    @0 pedal down\n    C4 q mf\n    rest q\n    @4.0 pedal up\n    E4 h mf\n",
        );
        let phrase = parse(&source).unwrap().tracks.remove(0).phrases.remove(0);
        assert_eq!(
            phrase.pedals,
            vec![
                PedalEvent {
                    beat: 0.0,
                    down: true
                },
                PedalEvent {
                    beat: 4.0,
                    down: false
                },
            ]
        );
        // A pedal mark takes no time: the notes keep their sequential positions.
        assert_eq!(phrase.events.len(), 3);
        assert_eq!(phrase.events[0].start_beat, 0.0);
        assert_eq!(phrase.events[1].start_beat, 1.0);
        assert_eq!(phrase.events[2].start_beat, 2.0);
    }

    #[test]
    fn pedal_marks_parse_in_a_pattern_events_block() {
        let source = "@project\n@pattern p | instrument: piano/acoustic_grand\n  events:\n    @0 pedal down\n    C4 q mf\n    @2 pedal up\n";
        let pattern = parse(source).unwrap().patterns.remove(0);
        assert_eq!(pattern.pedals.len(), 2);
        assert!(pattern.pedals[0].down);
        assert_eq!(pattern.pedals[1].beat, 2.0);
    }

    #[test]
    fn pedal_without_a_position_is_refused_by_name() {
        let error = parse(&pedal_source("    pedal down\n")).expect_err("no position");
        assert_eq!(
            syntax_message(&error),
            "pedal needs a position: write `@2.0 pedal down` or `@4.0 pedal up`"
        );
    }

    #[test]
    fn pedal_outside_a_phrase_is_refused_by_name() {
        let source = "@project\n@track t | instrument: piano/acoustic_grand\n  @2.0 pedal down\n";
        let error = parse(source).expect_err("a pedal outside a phrase");
        assert_eq!(
            syntax_message(&error),
            "pedal belongs to a phrase: write it inside `@phrase` or a pattern's `events:` block"
        );

        let top = "@project\n@2.0 pedal down\n";
        let error = parse(top).expect_err("a pedal at the project level");
        assert_eq!(
            syntax_message(&error),
            "pedal belongs to a phrase: write it inside `@phrase` or a pattern's `events:` block"
        );
    }

    #[test]
    fn pedal_in_a_hits_block_is_refused_by_name() {
        let source = "@project\n@pattern beat | instrument: drums/acoustic_kit\n  hits:\n    @2.0 pedal down\n    kick 1:0 f\n";
        let error = parse(source).expect_err("a pedal on drum hits");
        assert_eq!(
            syntax_message(&error),
            "pedal needs notes: drum hits are one-shots, so put the pedal in a @phrase or in a pattern's `events:` block"
        );
    }

    // Every top-level block parses in any order. The blocks below differ only in
    // where they sit, so the ASTs must be identical: a track may be followed by
    // a pattern definition or by a section.

    const ORDER_HEADER: &str =
        "@project \"Order\"\n  tempo: 120\n  time_signature: 4/4\n  key: C major\n";

    const ORDER_PRESET: &str =
        "\n@preset lead_patch\n  source: builtin\n  params: {waveform: saw}\n";

    const ORDER_PATTERNS: &str = r#"
@pattern riff | instrument: synth/lead_square, preset: lead_patch
  events:
    C4 q mf
    E4 q mf
    G4 h mf

@pattern groove | instrument: drums/acoustic_kit
  hits:
    kick 1:0 ff
    snare 2:0 f
"#;

    const ORDER_SECTION: &str = r#"
@section verse [1:1 - 9:1]
  repeat: 2
  label: "Verse"
"#;

    const ORDER_LEAD_TRACK: &str = r#"
@track lead | instrument: synth/lead_square, preset: lead_patch
  clip: riff [1:1 - 9:1]
"#;

    const ORDER_DRUM_TRACK: &str = r#"
@track drums | instrument: drums/acoustic_kit
  @pattern beat [1:1 - 3:1], x2
    kick 1:0 ff
    snare 2:0 f
"#;

    const ORDER_TAIL: &str = "\n@bus drums_bus\n  vol: -2dB\n\n@master\n  volume: -1dB\n";

    /// The five block kinds in the order the serializer writes them.
    fn canonical_order() -> String {
        format!(
            "{ORDER_HEADER}{ORDER_PRESET}{ORDER_PATTERNS}{ORDER_SECTION}\
             {ORDER_LEAD_TRACK}{ORDER_DRUM_TRACK}{ORDER_TAIL}"
        )
    }

    fn parsed(source: &str) -> Project {
        parse(source).unwrap_or_else(|error| panic!("{error}\n{source}"))
    }

    #[test]
    fn a_pattern_definition_after_a_track_parses_to_the_same_ast() {
        let source = format!(
            "{ORDER_HEADER}{ORDER_PRESET}{ORDER_SECTION}{ORDER_LEAD_TRACK}\
             {ORDER_PATTERNS}{ORDER_DRUM_TRACK}{ORDER_TAIL}"
        );
        let project = parsed(&source);
        assert_eq!(project, parsed(&canonical_order()));
        assert_eq!(project.patterns.len(), 2, "both definitions are top level");
        assert_eq!(
            project.tracks[0].patterns.len(),
            0,
            "the lead track carries no drum pattern"
        );
    }

    #[test]
    fn a_section_after_a_track_parses_to_the_same_ast() {
        let source = format!(
            "{ORDER_HEADER}{ORDER_PRESET}{ORDER_PATTERNS}{ORDER_LEAD_TRACK}\
             {ORDER_DRUM_TRACK}{ORDER_SECTION}{ORDER_TAIL}"
        );
        let project = parsed(&source);
        assert_eq!(project, parsed(&canonical_order()));
        assert_eq!(project.sections.len(), 1);
        assert_eq!(project.sections[0].repeat, Some(2));
    }

    /// The same five block kinds interleaved: a section, a track, a preset, a
    /// definition, a bus, a track with an inline drum pattern, a definition and
    /// the master, in that order.
    const ORDER_INTERLEAVED: &str = r#"@project "Order"
  tempo: 120
  time_signature: 4/4
  key: C major

@section verse [1:1 - 9:1]
  repeat: 2
  label: "Verse"

@track lead | instrument: synth/lead_square, preset: lead_patch
  clip: riff [1:1 - 9:1]

@preset lead_patch
  source: builtin
  params: {waveform: saw}

@pattern riff | instrument: synth/lead_square, preset: lead_patch
  events:
    C4 q mf
    E4 q mf
    G4 h mf

@bus drums_bus
  vol: -2dB

@track drums | instrument: drums/acoustic_kit
  @pattern beat [1:1 - 3:1], x2
    kick 1:0 ff
    snare 2:0 f

@pattern groove | instrument: drums/acoustic_kit
  hits:
    kick 1:0 ff
    snare 2:0 f

@master
  volume: -1dB
"#;

    #[test]
    fn every_block_kind_parses_in_any_order() {
        assert_eq!(parsed(ORDER_INTERLEAVED), parsed(&canonical_order()));
    }

    #[test]
    fn an_interleaved_project_round_trips_through_the_serializer() {
        let project = parsed(ORDER_INTERLEAVED);
        let text = crate::serializer::serialize(&project);
        let reparsed = parsed(&text);
        assert_eq!(reparsed, project);
        assert_eq!(crate::serializer::serialize(&reparsed), text);
    }

    #[test]
    fn an_inline_drum_pattern_stays_inside_its_track() {
        let source = format!("{ORDER_HEADER}{ORDER_DRUM_TRACK}");
        let project = parsed(&source);
        assert!(project.patterns.is_empty(), "no top-level definition");
        assert_eq!(project.tracks[0].patterns.len(), 1);
        assert_eq!(project.tracks[0].patterns[0].repeat, 2);
    }

    #[test]
    fn track_content_after_a_block_is_refused_by_name() {
        let source = "@project\n@track lead | instrument: synth/lead_square\n@section verse [1:1 - 9:1]\n  mix: vol=0dB\n";
        let error = parse(source).expect_err("the mix line belongs to the track");
        assert_eq!(
            syntax_message(&error),
            "`mix:` is track content, not a block: write it inside its `@track` block, above the next `@` keyword; line 4 is outside every open block"
        );

        let source = "@project\n@track lead | instrument: synth/lead_square\n@section verse [1:1 - 9:1]\n  @phrase intro [1:1 - 2:1]\n    C4 w\n";
        let error = parse(source).expect_err("the phrase belongs to the track");
        assert_eq!(
            syntax_message(&error),
            "`@phrase` is track content, not a block: write it inside its `@track` block, above the next `@` keyword; line 4 is outside every open block"
        );
    }

    #[test]
    fn an_inline_drum_pattern_outside_a_track_is_refused_by_name() {
        let source = "@project\n@bus main\n  vol: 0dB\n@pattern beat [1:1 - 2:1]\n  kick 1:0\n";
        let error = parse(source).expect_err("a drum pattern needs a track");
        assert_eq!(
            syntax_message(&error),
            "an inline drum pattern is track content, not a block: write it inside its `@track` block, above the next `@` keyword; line 4 is outside every open block"
        );
    }

    #[test]
    fn a_malformed_section_still_names_its_own_problem() {
        let source = "@project\n@track lead | instrument: synth/lead_square\n@section verse [1:1 - 9:1]\n  label: Verse\n";
        let error = parse(source).expect_err("the label needs quotes");
        assert_eq!(syntax_message(&error), "expected string_literal");
    }

    #[test]
    fn swing_subdivision_round_trips_and_defaults_to_eighth() {
        let plain = parse(
            r#"@project "x"
  tempo: 120
"#,
        )
        .unwrap();
        assert_eq!(
            plain.properties.swing_subdivision,
            crate::ast::SwingSubdivision::Eighth
        );
        assert!(!crate::serializer::serialize(&plain).contains("swing_subdivision"));

        let sixteenth = parse(
            r#"@project "x"
  tempo: 120
  swing: 55%
  swing_subdivision: 16th
"#,
        )
        .unwrap();
        assert_eq!(
            sixteenth.properties.swing_subdivision,
            crate::ast::SwingSubdivision::Sixteenth
        );
        let text = crate::serializer::serialize(&sixteenth);
        assert!(text.contains("swing_subdivision: 16th"), "{text}");
        let reparsed = parse(&text).unwrap();
        assert_eq!(
            reparsed.properties.swing_subdivision,
            crate::ast::SwingSubdivision::Sixteenth
        );
    }
}
