//! Lower agent authoring fragments without rewriting declarations outside the fragment.

use super::*;
use crate::authored::resolve::advance;
use std::ops::Range;

#[derive(Clone, Copy)]
pub enum ShorthandScope<'a> {
    Blocks,
    Placement { track: &'a str },
    InlineClip,
    Instrument { step: StepMode },
}

#[derive(Debug)]
pub struct LoweredShorthand {
    pub source: String,
    /// Newly materialized definitions in placement declaration order.
    pub declarations: Vec<MaterializedClip>,
}

#[derive(Debug)]
pub struct MaterializedClip {
    pub name: String,
    pub source: String,
}

pub fn lower_shorthand<'a>(
    source: &str,
    scope: ShorthandScope<'_>,
    occupied: impl IntoIterator<Item = &'a str>,
) -> Result<LoweredShorthand, Diagnostic> {
    let limits = SourceLimits::default();
    let tree = scan(source, limits).map_err(|issue| issue.locate(source, &[]))?;
    lower(&tree, scope, occupied, limits).map_err(|issue| issue.locate(source, &tree.blocks))
}

fn lower<'s, 'a>(
    tree: &SourceTree<'s>,
    scope: ShorthandScope<'_>,
    occupied: impl IntoIterator<Item = &'a str>,
    limits: SourceLimits,
) -> Read<'s, LoweredShorthand> {
    let mut timed = Timing::new(tree.text, limits);
    let mut inline = Vec::new();
    match scope {
        ShorthandScope::Blocks => {
            for root in &tree.blocks {
                let keyword = root.text.split_whitespace().next();
                if keyword == Some("@clip") {
                    timed.clip(root, false)?;
                } else if keyword == Some("@track") {
                    for child in &root.children {
                        if is_inline(child) {
                            inline.push((named(root.text)?.0, child));
                        }
                    }
                }
            }
        }
        ShorthandScope::Placement { track } => {
            inline.extend(
                tree.blocks
                    .iter()
                    .filter(|root| is_inline(root))
                    .map(|root| (track.to_owned(), root)),
            );
        }
        ShorthandScope::InlineClip => {
            for root in &tree.blocks {
                if is_inline(root) {
                    timed.clip(root, true)?;
                }
            }
        }
        ShorthandScope::Instrument { step } => {
            if let [root] = tree.blocks.as_slice()
                && root.text.starts_with("- ")
            {
                let body = timed.reader.instruments(step, vec![root])?;
                timed.instruments(&body)?;
            }
        }
    }
    let mut declarations = Vec::new();
    if !inline.is_empty() {
        let source = tree.text;
        let mut names: HashSet<_> = occupied.into_iter().map(str::to_owned).collect();
        let mut references = HashSet::new();
        for root in &tree.blocks {
            if root.text.starts_with("@clip ") && matches!(scope, ShorthandScope::Blocks) {
                names.insert(named(root.text)?.0);
            }
            for child in std::iter::once(root).chain(&root.children) {
                if let Some(body) = child.text.strip_prefix("clip:")
                    && let Some(first) = split_tokens(body, ' ').next()
                {
                    references.insert(name(first)?);
                }
            }
        }
        let mut parsed = Vec::with_capacity(inline.len());
        for (track, line) in inline {
            let placement = inline_header(line)?;
            let explicit = placement.symbol.map(name).transpose()?;
            if let (Some(symbol), Some(clip)) = (placement.symbol, &explicit)
                && !names.insert(clip.clone())
            {
                let available = unused_name(clip, &names, &mut 0);
                return Err(Issue(
                    symbol,
                    D::Duplicate(format!(
                        "clip name `{clip}`. Use `{available}` for a new definition or `clip:` to reference the existing clip"
                    )),
                ));
            }
            parsed.push((track, line, placement, explicit));
        }
        let mut next_suffix = HashMap::new();
        for (track, line, placement, explicit) in parsed {
            let (symbol, name) = if let (Some(symbol), Some(name)) = (placement.symbol, explicit) {
                (symbol.to_owned(), name)
            } else {
                let stem = clip_stem(&track);
                let generated =
                    unused_name(&stem, &names, next_suffix.entry(stem.clone()).or_default());
                if references.contains(&generated) {
                    return Err(expected(
                        line.text,
                        "an explicit clip name referenced by clip:",
                    ));
                }
                names.insert(generated.clone());
                (generated.clone(), generated)
            };
            let (range, reference, definition) = materialize(source, line, &placement, &symbol);
            let lowered = lower_shorthand(&definition, ShorthandScope::Blocks, [])
                .map_err(|error| Issue(line.text, error.kind))?;
            timed.edits.push((range, reference));
            declarations.push(MaterializedClip {
                name,
                source: lowered.source,
            });
        }
    }
    let source = splice(tree.text, timed.edits, limits)?;
    let size = declarations
        .iter()
        .try_fold(source.len(), |len, definition| {
            len.checked_add(definition.source.len())
        });
    if size.is_none_or(|len| len > limits.max_source_bytes()) {
        return Err(Issue(&tree.text[..0], D::Limit));
    }
    Ok(LoweredShorthand {
        source,
        declarations,
    })
}

fn is_inline(line: &Line<'_>) -> bool {
    line.text.split_whitespace().next() == Some("@clip")
}

struct InlineHeader<'a> {
    symbol: Option<&'a str>,
    placement: &'a str,
    fields: &'a str,
}

fn inline_header<'s>(line: &Line<'s>) -> Read<'s, InlineHeader<'s>> {
    let (head, _) = header(line.text)?;
    let tail = head
        .strip_prefix("@clip")
        .ok_or_else(|| expected(head, "an inline clip"))?
        .trim();
    let first = split_tokens(tail, ',')
        .next()
        .ok_or(Issue(tail, D::MissingRange))?;
    let (symbol, start) = match split(first, ' ').as_slice() {
        [range] if range.starts_with('[') => (None, *range),
        [symbol, range] if range.starts_with('[') => (Some(*symbol), *range),
        _ => return Err(Issue(first, D::MissingRange)),
    };
    Ok(InlineHeader {
        symbol,
        placement: &head[(start.as_ptr() as usize - head.as_ptr() as usize)..],
        fields: &line.text[head.len()..],
    })
}

fn unused_name(stem: &str, names: &HashSet<String>, next: &mut usize) -> String {
    loop {
        let candidate = if *next == 0 {
            stem.to_owned()
        } else {
            format!("{stem}_{next}")
        };
        *next += 1;
        if !names.contains(&candidate) {
            return candidate;
        }
    }
}

fn clip_stem(track: &str) -> String {
    let stem: String = track
        .chars()
        .take(64)
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect();
    let stem = stem.trim_matches('_');
    if stem.is_empty() {
        "clip".into()
    } else if stem.starts_with(|ch: char| ch.is_ascii_digit()) {
        format!("clip_{stem}")
    } else {
        format!("{stem}_clip")
    }
}

fn materialize(
    source: &str,
    line: &Line<'_>,
    header: &InlineHeader<'_>,
    symbol: &str,
) -> (Range<usize>, String, String) {
    let start = line.span.start();
    let indent = source[..start]
        .rsplit(['\r', '\n'])
        .next()
        .unwrap_or_default();
    let header_end = line_end(source, line.span.end());
    let mut last = line;
    while let Some(child) = last.children.last() {
        last = child;
    }
    let end = line_end(source, last.span.end());
    let comment = &source[line.span.end()..header_end];
    let reference = format!("clip: {symbol} {}{comment}", header.placement);
    let mut definition = format!("@clip {symbol}{}", header.fields);
    for row in source[header_end..end].split_inclusive('\n') {
        definition.push_str(row.strip_prefix(indent).unwrap_or(row));
    }
    (start..end, reference, definition)
}

fn line_end(source: &str, start: usize) -> usize {
    source[start..]
        .find(['\r', '\n'])
        .map_or(source.len(), |offset| start + offset)
}

type Edits = Vec<(Range<usize>, String)>;

struct Timing<'s> {
    source: &'s str,
    reader: Reader,
    edits: Edits,
}

impl<'s> Timing<'s> {
    fn new(source: &'s str, limits: SourceLimits) -> Self {
        let mut reader = Reader::new(source, limits);
        reader.expand_shorthand = true;
        Self {
            source,
            reader,
            edits: Vec::new(),
        }
    }

    fn clip(&mut self, line: &Line<'s>, inline: bool) -> Read<'s, ()> {
        let (head, props) = header(line.text)?;
        let symbol = if inline {
            inline_header(line)?
                .symbol
                .ok_or_else(|| expected(head, "a named existing clip"))?
        } else {
            head.strip_prefix("@clip")
                .ok_or_else(|| expected(head, "a clip"))?
                .trim()
        };
        let clip = self.reader.clip(symbol, props, line)?;
        match clip.content {
            ClipContent::Instrument(body) => self.instruments(&body)?,
            ClipContent::Automation(body) => {
                let mut cursor = Cursor::Musical(Rational::zero());
                for point in &body.points {
                    self.timed(
                        point.id.0,
                        point.position.as_ref(),
                        None,
                        body.step,
                        true,
                        &mut cursor,
                    )?;
                }
            }
            ClipContent::Sample(_) => return Ok(()),
        }
        if let Some(props) = props {
            self.remove_step(props, Some(head));
        }
        for child in &line.children {
            if child.children.is_empty()
                && (child.text.starts_with("step") || child.text.contains(','))
            {
                self.remove_step(child.text, None);
            }
        }
        Ok(())
    }

    fn instruments(&mut self, body: &InstrumentClip) -> Read<'s, ()> {
        for part in &body.instruments {
            let mut cursor = Cursor::Musical(Rational::zero());
            for event in &part.events {
                self.timed(
                    event.id.0,
                    event.position.as_ref(),
                    event.duration(),
                    body.step,
                    false,
                    &mut cursor,
                )?;
            }
        }
        Ok(())
    }

    fn timed<'p>(
        &mut self,
        id: u64,
        position: Option<&'p Position>,
        duration: Option<Rational>,
        step: StepMode,
        point: bool,
        cursor: &mut Cursor<'p>,
    ) -> Read<'s, ()> {
        let span = self.reader.lines[id as usize - 1];
        let line = &self.source[span.start()..span.end()];
        if let Some(position) = position {
            *cursor = match position.exact() {
                Some(exact) if exact.time.is_zero() && !exact.anchored => {
                    Cursor::Musical(exact.musical)
                }
                _ => Cursor::Authored(
                    position
                        .authored_text()
                        .ok_or_else(|| expected(line, "an explicit position"))?,
                ),
            };
        } else {
            let position = match *cursor {
                Cursor::Musical(quarters) => {
                    let token = Position::from_quarters(quarters).canonical_clip_text();
                    // A sum of valid durations may exceed the single-term limits.
                    // Never publish an onset the formal reader cannot reproduce.
                    if LengthSpellings::wide(quarters)
                        && Position::parse(&token, PositionContext::Clip, None).is_err()
                    {
                        return Err(expected(
                            line,
                            "an explicit @position sum for this exact onset",
                        ));
                    }
                    token
                }
                Cursor::Authored(token) => token.to_owned(),
                Cursor::Unknown => {
                    return Err(expected(
                        line,
                        "an explicit position after a point without a step or an elapsed anchor",
                    ));
                }
            };
            self.edits
                .push((span.start()..span.start(), format!("@{position} ")));
        }
        *cursor = match *cursor {
            _ if point && step == StepMode::Follow => Cursor::Unknown,
            Cursor::Musical(start) => {
                let position_error =
                    |error: crate::units::UnitError| Issue(line, D::Position(error.to_string()));
                let end = start
                    .checked_add(duration.unwrap_or(Rational::zero()))
                    .map_err(position_error)?;
                Cursor::Musical(advance(step, start, end).map_err(position_error)?)
            }
            Cursor::Authored(_)
                if step != StepMode::Follow || duration.is_some_and(|value| !value.is_zero()) =>
            {
                Cursor::Unknown
            }
            cursor => cursor,
        };
        Ok(())
    }

    fn remove_step(&mut self, properties: &'s str, header: Option<&'s str>) {
        let fields = split(properties, ',');
        for (index, field) in fields.iter().enumerate() {
            if field
                .split_once(':')
                .is_none_or(|(key, _)| key.trim() != "step")
            {
                continue;
            }
            let span = span(self.source, field);
            let range = if index > 0 {
                span_end(self.source, fields[index - 1])..span.end()
            } else if let Some(next) = fields.get(1) {
                span.start()..super::span(self.source, next).start()
            } else {
                header.map_or(span.start(), |head| span_end(self.source, head))..span.end()
            };
            self.edits.push((range, String::new()));
        }
    }
}

fn span_end(source: &str, text: &str) -> usize {
    span(source, text).end()
}

#[derive(Clone, Copy)]
enum Cursor<'a> {
    Musical(Rational),
    Authored(&'a str),
    Unknown,
}

fn splice(source: &str, mut edits: Edits, limits: SourceLimits) -> Read<'_, String> {
    edits.sort_by_key(|(range, _)| range.start);
    let mut result = String::new();
    let mut cursor = 0;
    for (span, replacement) in edits {
        if span.start < cursor {
            return Err(expected(
                &source[span],
                "a single shorthand edit for this source range",
            ));
        }
        result.push_str(&source[cursor..span.start]);
        result.push_str(&replacement);
        cursor = span.end;
        if result.len() > limits.max_source_bytes() {
            return Err(Issue(&source[..0], D::Limit));
        }
    }
    result.push_str(&source[cursor..]);
    if result.len() > limits.max_source_bytes() {
        return Err(Issue(&source[..0], D::Limit));
    }
    Ok(result)
}

#[test]
fn shorthand_uses_exact_onsets_and_an_independent_cursor_per_instrument() {
    let source = concat!(
        "@clip melody | length: 4q, step: follow // header\r\n",
        "  - lead | preset: p\r\n",
        "    [C4 E4] 1/3q // chord\r\n",
        "    cc1 32 ch=3\r\n",
        "    rest 1/3q\r\n",
        "    @2q G4 1/2q\r\n",
        "    A4 1/2q\r\n",
        "  - reply | preset: p\r\n",
        "    D4 q\r\n",
        "@clip fixed | step: 1/2q, length: 2q\r\n",
        "  - one | preset: p\r\n",
        "    C4 q\r\n",
        "    D4 q\r\n",
    );
    let result = lower_shorthand(source, ShorthandScope::Blocks, []).unwrap();
    assert!(result.declarations.is_empty());
    assert_eq!(
        result.source,
        concat!(
            "@clip melody | length: 4q // header\r\n",
            "  - lead | preset: p\r\n",
            "    @0 [C4 E4] 1/3q // chord\r\n",
            "    @1/3q cc1 32 ch=3\r\n",
            "    @1/3q rest 1/3q\r\n",
            "    @2q G4 1/2q\r\n",
            "    @2.5 A4 1/2q\r\n",
            "  - reply | preset: p\r\n",
            "    @0 D4 q\r\n",
            "@clip fixed | length: 2q\r\n",
            "  - one | preset: p\r\n",
            "    @0 C4 q\r\n",
            "    @0.5 D4 q\r\n",
        )
    );
}

#[test]
fn shorthand_requires_an_anchor_after_a_durationless_point_or_elapsed_note() {
    for invalid in [
        "@clip gain | automation: master.vol, length: 4q\n  50%\n  80%\n",
        "@clip line | length: 4q\n  - x | preset: p\n    @1s C4 q\n    D4 q\n",
    ] {
        assert!(lower_shorthand(invalid, ShorthandScope::Blocks, []).is_err());
    }
    let valid = "@clip gain | automation: master.vol, length: 4q\n  50%\n  @2q 80%\n";
    assert_eq!(
        lower_shorthand(valid, ShorthandScope::Blocks, [])
            .unwrap()
            .source,
        valid.replace("  50%", "  @0 50%")
    );
}

#[test]
fn shorthand_materializes_inline_clips_and_checks_the_staged_namespace() {
    let source = concat!(
        "@track Keys\n",
        "  @clip [0q - 2q], name: a, x2 | step: follow // placement\n",
        "    // instrument\n",
        "    - lead | preset: p\n",
        "      C4 q // note\n",
        "  clip: existing [4q - 5q]\n",
        "  @clip \"Reply B\" [5q - 7q], name: b | length: 2q\n",
        "    - lead | preset: p\n",
        "      D4 q\n",
    );
    let result =
        lower_shorthand(source, ShorthandScope::Blocks, ["Keys_clip", "existing"]).unwrap();
    assert_eq!(
        result.source,
        concat!(
            "@track Keys\n",
            "  clip: Keys_clip_1 [0q - 2q], name: a, x2 // placement\n",
            "  clip: existing [4q - 5q]\n",
            "  clip: \"Reply B\" [5q - 7q], name: b\n",
        )
    );
    assert_eq!(
        result.declarations[0].source,
        "@clip Keys_clip_1\n  // instrument\n  - lead | preset: p\n    @0 C4 q // note"
    );
    assert_eq!(
        result.declarations[1].source,
        "@clip \"Reply B\" | length: 2q\n  - lead | preset: p\n    @0 D4 q"
    );
    let collision = lower_shorthand(source, ShorthandScope::Blocks, ["Reply B"]).unwrap_err();
    assert!(collision.to_string().contains("`Reply B_1`"));
    let dangling = source.replace("clip: existing", "clip: Keys_clip");
    assert!(lower_shorthand(&dangling, ShorthandScope::Blocks, []).is_err());
}

#[test]
fn only_the_agent_boundary_accepts_shorthand() {
    for input in [
        "@track t\n  @clip x [0 - 2]\n    - v | preset: p\n      @0 C4 q\n",
        "@clip c | step: follow\n  - v | preset: p\n    @0 C4 q\n",
        "@clip c\n  - v | preset: p\n    C4 q\n",
        "@clip c\n  - v | preset: p\n    @0 C4 q\n    D4 q\n",
        "@clip c\n  - v | preset: p\n    rest q\n",
        "@clip c | length: q\n  - v | preset: p\n    cc1 80\n",
        "@clip gain | automation: master.vol, length: 4q\n  50%\n",
    ] {
        assert!(parse_document(input).is_err(), "{input}");
        let lowered = lower_shorthand(input, ShorthandScope::Blocks, []).unwrap();
        let mut text = String::from("@preset p | source: builtin\n");
        for declaration in lowered.declarations {
            text.push_str(&declaration.source);
            text.push('\n');
        }
        text.push_str(&lowered.source);
        let document = parse_document(&text).unwrap();
        let canonical = serialize_checked(&document.project).unwrap();
        assert_eq!(serialize(&parse(&canonical).unwrap()), canonical);
    }

    let text = "@preset p | source: builtin\n@clip c\n  - v | preset: p\n    @0 C4 q\n";
    let session = OwnedEditSession::open(text, Default::default()).unwrap();
    let at = text.find("@0").unwrap();
    assert!(session.refresh_splice(at..at + 3, "").is_none());
    let mut invalid = session.project().clone();
    let ClipContent::Instrument(body) = &mut invalid.clips[0].make_mut().content else {
        unreachable!()
    };
    body.instruments[0].events[0].position = None;
    assert!(serialize_checked(&invalid).is_err());
}

#[test]
fn wide_onsets_require_an_explicit_sum_instead_of_rounding() {
    let text = "@clip c\n  - v | preset: p\n    C4 q1001:1~q1003:1\n    D4 q\n";
    assert!(lower_shorthand(text, ShorthandScope::Blocks, []).is_err());
    let explicit = text.replace("D4 q", "@1/1001q+1/1003q D4 q");
    let lowered = lower_shorthand(&explicit, ShorthandScope::Blocks, []).unwrap();
    let project = parse(&lowered.source).unwrap();
    assert!(
        serialize_checked(&project)
            .unwrap()
            .contains("@1/1001q+1/1003q ")
    );
}

#[test]
fn snapshot_and_writer_reject_unexpanded_typed_shorthand() {
    let original = parse("@preset p | source: builtin\n@clip c\n  - v | preset: p\n    @0 C4 q\n@track t\n  clip: c [0 - 1]\n").unwrap();
    let mut inline = original.clone();
    inline.tracks[0].make_mut().placements[0].content =
        PlacedContent::Inline(inline.clips.remove(0));
    assert_eq!(inline.definitions().count(), 0);
    assert!(inline.check_session().is_err());
    assert!(serialize_checked(&inline).is_err());
    assert!(serialize_track(&inline, 0).is_err());

    let mut fixed = original;
    let ClipContent::Instrument(body) = &mut fixed.clips[0].make_mut().content else {
        unreachable!()
    };
    body.step = StepMode::Fixed(Rational::from_i128(1));
    assert!(fixed.check_session().is_err());
    assert!(serialize_checked(&fixed).is_err());
    assert!(serialize_clip(&fixed, 0).is_err());
}
