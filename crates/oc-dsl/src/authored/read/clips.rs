use super::*;

struct PlacementHeader<'s> {
    parts: Vec<&'s str>,
    symbol: &'s str,
    range: &'s str,
}

fn placement_header<'s>(line: &Line<'s>) -> Read<'s, PlacementHeader<'s>> {
    let (head, props) = header(line.text)?;
    let rest = head
        .strip_prefix("clip:")
        .ok_or_else(|| {
            expected(
                line.text,
                "clip: name [start - end] referencing a top-level @clip",
            )
        })?
        .trim();
    if props.is_some() {
        return Err(expected(line.text, "placement fields after a comma"));
    }
    leaf(line)?;
    let parts = split(rest, ',');
    let [symbol, range] = split(parts[0], ' ')
        .try_into()
        .map_err(|_| Issue(parts[0], D::MissingRange))?;
    Ok(PlacementHeader {
        parts,
        symbol,
        range,
    })
}

impl Line<'_> {
    /// Whether this direct track child introduces a placement.
    pub fn is_track_placement(&self) -> bool {
        self.text.starts_with("clip:")
            || matches!(
                self.text.split_whitespace().next(),
                Some("@clip" | "@pattern" | "@phrase")
            )
    }

    /// Byte range of a placement field, including its key and value.
    pub fn placement_option_range(&self, key: &str) -> Option<std::ops::Range<usize>> {
        placement_header(self)
            .ok()?
            .parts
            .into_iter()
            .skip(1)
            .find(|part| part.split_once(':').is_some_and(|(k, _)| k.trim() == key))
            .map(|part| self.token_range(part))
    }

    /// Edit one placement option without rewriting neighboring fields or clip properties.
    pub fn placement_option_edit(
        &self,
        updated: &Line<'_>,
        key: &str,
    ) -> Option<(std::ops::Range<usize>, String)> {
        let field_matches = |part: &str| {
            let mut fields = Fields::new(Some(part)).ok()?;
            if fields.take(key).ok()?.is_some() {
                return Some(true);
            }
            Some(key == "loop" && fields.count().ok()?.is_some())
        };
        let next = placement_header(updated)
            .ok()?
            .parts
            .into_iter()
            .skip(1)
            .find(|part| field_matches(part) == Some(true));
        let tokens = placement_header(self).ok()?;
        let mut end = self.token_range(tokens.range).end;
        for part in tokens.parts.into_iter().skip(1) {
            let range = self.token_range(part);
            if field_matches(part)? {
                return Some(match next {
                    Some(text) => (range, text.to_owned()),
                    None => (end..range.end, String::new()),
                });
            }
            end = range.end;
        }
        next.map(|part| (end..end, format!(", {part}")))
    }

    /// A source patch for the placement flag only. Retain the spelling of the
    /// pass, repetitions and quoted names.
    pub fn placement_mute_edit(
        &self,
        muted: bool,
    ) -> Option<(std::ops::Range<usize>, &'static str)> {
        let tokens = placement_header(self).ok()?;
        let mut end = self.token_range(tokens.range).end;
        for part in tokens.parts.into_iter().skip(1) {
            let next = self.token_range(part).end;
            if part == "mute" {
                return Some((if muted { next..next } else { end..next }, ""));
            }
            end = next;
        }
        Some((end..end, if muted { ", mute" } else { "" }))
    }

    /// The optional placement alias, distinct from the clip symbol.
    pub fn placement_name_range(&self) -> Option<std::ops::Range<usize>> {
        let tokens = placement_header(self).ok()?;
        let mut fields = Fields::default();
        for part in &tokens.parts[1..] {
            fields.add(part).ok()?;
        }
        Some(self.token_range(fields.take("name").ok()??))
    }

    /// The name and pass tokens, in document bytes, for source-preserving edits.
    pub fn placement_tokens(&self) -> Option<(std::ops::Range<usize>, std::ops::Range<usize>)> {
        let tokens = placement_header(self).ok()?;
        Some((
            self.token_range(tokens.symbol),
            self.token_range(tokens.range),
        ))
    }
}

impl Reader {
    pub(super) fn track<'s>(&mut self, line: &Line<'s>) -> Read<'s, TrackRow> {
        let (name, props) = named(line.text)?;
        let mut f = Fields::new(props)?;
        let mut placements = vec![];
        for child in &line.children {
            if child.is_track_placement() {
                placements.push(self.placement(child)?);
            } else {
                if !child.children.is_empty() {
                    return Err(reject(child.text));
                }
                f.add(child.text)?;
            }
        }
        let row = TrackRow {
            id: TrackId(self.id(line)),
            name,
            color: f.get("color", quoted)?,
            muted: f.flag("mute")?,
            placements,
        };
        f.finish()?;
        Ok(row)
    }

    fn placement<'s>(&mut self, line: &Line<'s>) -> Read<'s, Placement> {
        let PlacementHeader {
            symbol,
            range,
            parts,
        } = placement_header(line)?;
        let pass = self.range(range)?;
        let mut f = Fields::default();
        for part in &parts[1..] {
            f.add(part)?
        }
        let id = PlacementId(self.id(line));
        let label = f.get("name", name)?;
        if let Some(n) = &label
            && self.placements.insert(n.clone(), id).is_some()
        {
            return Err(duplicate(line.text));
        }
        let bare = f.count()?;
        let explicit = f.take("loop")?;
        if let (Some(_), Some(v)) = (bare, explicit) {
            return Err(duplicate(v));
        }
        let loop_length = match bare.or(explicit) {
            None => None,
            Some(token) if token.starts_with('x') => {
                let digits = &token[1..];
                let count = digits
                    .parse::<i128>()
                    .ok()
                    .filter(|n| {
                        (1..=crate::units::MAX_COEFFICIENT).contains(n)
                            && digits.bytes().all(|b| b.is_ascii_digit())
                    })
                    .ok_or(Issue(token, D::Loop))?;
                let q = self
                    .pass_length(&pass, range)?
                    .checked_mul(Rational::from_i128(count))
                    .map_err(|_| Issue(token, D::Loop))?;
                if q.numerator() > crate::units::MAX_COEFFICIENT
                    || q.denominator() > crate::units::MAX_PARSE_DENOMINATOR
                {
                    return Err(Issue(token, D::Loop));
                }
                Some(PlaybackLength::Quarters(q))
            }
            Some(v) => Some(self.duration(v).map_err(|_| Issue(v, D::Loop))?),
        };
        let n = name(symbol)?;
        let content = PlacedContent::Shared(ClipReference {
            id: self.clips.get(&n).copied(),
            name: n,
        });
        let placement = Placement {
            id,
            name: label,
            content,
            pass,
            loop_length,
            offset: f.get("offset", |v| self.offset(v))?,
            fades: BoundaryFades {
                fade_in: f.get("fade_in", |v| self.offset(v))?,
                fade_out: f.get("fade_out", |v| self.offset(v))?,
                fade_in_curve: f.get("fade_in_curve", bezier)?,
                fade_out_curve: f.get("fade_out_curve", bezier)?,
                crossfade: f.get("crossfade", |v| self.offset(v))?,
            },
            trim: f.get("trim", level)?,
            take_group: f.get("take_group", name)?,
            take: f.get("take", integer)?,
            stereo_offset: f.get("stereo_offset", |s| signed_time(&mut self.lengths, s))?,
            muted: f.flag("mute")?,
        };
        f.finish()?;
        Ok(placement)
    }

    pub(super) fn clip<'s>(
        &mut self,
        symbol: &'s str,
        props: Option<&'s str>,
        line: &Line<'s>,
    ) -> Read<'s, ClipDefinition> {
        let n = name(symbol)?;
        if !self.clip_names.insert(n.clone()) {
            return Err(duplicate(symbol));
        }
        let mut f = Fields::new(props)?;
        let mut rows = vec![];
        for child in &line.children {
            let text = child.text;
            if text.starts_with(['-', '@'])
                || text.starts_with("tune:")
                || text.starts_with("harmony:")
                || text.starts_with("gain_envelope:")
                || text.starts_with("warp:")
                || !text.contains(':') && text != "hold" && !text.starts_with("mapping(")
            {
                rows.push(child);
            } else {
                if !child.children.is_empty() {
                    return Err(reject(text));
                }
                f.add(text)?;
            }
        }
        let authored_length = f.get("length", |v| self.musical(v))?;
        let color = f.get("color", quoted)?;
        let content = if let Some(sample) = f.get("sample", quoted)? {
            ClipContent::Sample(Box::new(samples::sample(
                &mut self.lengths,
                &mut self.budget,
                sample,
                &mut f,
                rows,
            )?))
        } else if let Some(target) = f.get("automation", |s| address(&mut self.budget, s))? {
            ClipContent::Automation(Box::new(self.automation(target, &mut f, rows)?))
        } else {
            let step = self.step(&mut f)?;
            f.finish()?;
            let instruments = self.instruments(step, rows)?;
            return self.definition(
                line,
                symbol,
                n,
                authored_length,
                color,
                ClipContent::Instrument(instruments),
            );
        };
        f.finish()?;
        self.definition(line, symbol, n, authored_length, color, content)
    }

    fn definition<'s>(
        &mut self,
        line: &Line,
        symbol: &'s str,
        name: String,
        authored_length: Option<Rational>,
        color: Option<String>,
        content: ClipContent,
    ) -> Read<'s, ClipDefinition> {
        let clip = ClipDefinition {
            id: ClipId(self.id(line)),
            name,
            color,
            authored_length,
            content,
        };
        match clip.extent() {
            Ok(Extent::Musical(length)) if !length.is_positive() => {
                Err(Issue(symbol, D::MissingExtent))
            }
            Err(e) => Err(Issue(symbol, D::Position(e.message))),
            _ => Ok(clip),
        }
    }

    pub(super) fn instruments<'s>(
        &mut self,
        step: StepMode,
        rows: Vec<&Line<'s>>,
    ) -> Read<'s, InstrumentClip> {
        let mut instruments = Vec::new();
        let mut outputs = Vec::new();
        let mut names = HashMap::new();
        let mut ports = HashSet::new();
        for row in rows {
            let body = row
                .text
                .strip_prefix("- ")
                .ok_or_else(|| reject(row.text))?;
            let (head, props) = header(body.trim())?;
            let mut f = Fields::new(props)?;
            let mut events = vec![];
            for child in &row.children {
                let token = child.text;
                if token
                    .split_once('=')
                    .is_some_and(|(key, _)| key.trim() == "output")
                {
                    return Err(reject(token));
                }
                let key = token.split_once(':').map(|(k, _)| k);
                if key.is_some_and(|k| k.chars().all(|c| c.is_ascii_alphabetic() || c == '_')) {
                    if !child.children.is_empty() {
                        return Err(reject(token));
                    }
                    f.add(token)?;
                } else {
                    events.push(child)
                }
            }
            let mix = mixer::mix(&mut self.budget, &mut f)?;
            match split(head, '.').as_slice() {
                [n] => {
                    let n = name(n)?;
                    let id = InstrumentId(self.id(row));
                    if names.insert(n.clone(), id).is_some() {
                        return Err(duplicate(head));
                    }
                    let preset = name(f.required("preset", head)?)?;
                    let midi_channel = f.aliases(&["ch", "channel"], channel)?;
                    let transpose = f.get("transpose", interval)?;
                    f.finish()?;
                    instruments.push(InstrumentDefinition {
                        id,
                        name: n,
                        preset,
                        midi_channel,
                        transpose,
                        events: events
                            .into_iter()
                            .map(|line| self.event(line))
                            .collect::<Read<_>>()?,
                        main_mix: (mix != OutputMix::default()).then_some(mix),
                    });
                }
                [n, port] => {
                    let instrument = *names
                        .get(&name(n)?)
                        .ok_or(Issue(n, D::Unresolved("instrument")))?;
                    let selector = selector(port)?;
                    if selector.is_main_port() {
                        return Err(Issue(port, D::MainEntry));
                    }
                    if !ports.insert((instrument, selector.clone())) {
                        return Err(duplicate(port));
                    }
                    if let Some(event) = events.first() {
                        return Err(Issue(event.text, D::OutputEntry));
                    }
                    f.finish()?;
                    outputs.push(ExplicitOutputConfiguration {
                        id: OutputConfigurationId(self.id(row)),
                        instrument,
                        selector,
                        mix,
                    });
                }
                _ => return Err(reject(head)),
            }
        }
        Ok(InstrumentClip {
            step,
            instruments,
            outputs,
        })
    }
}
