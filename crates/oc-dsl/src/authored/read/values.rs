use super::*;

pub(super) fn number(s: &str) -> Read<'_, f64> {
    s.parse::<f64>()
        .ok()
        .filter(|n| n.is_finite() && !s.contains(['e', 'E']))
        .ok_or_else(|| expected(s, "a finite number"))
}
pub(super) fn positive(s: &str) -> Read<'_, f64> {
    let n = number(s)?;
    if n > 0.0 {
        Ok(n)
    } else {
        Err(expected(s, "a positive number"))
    }
}
pub(super) fn pan(s: &str) -> Read<'_, f64> {
    let n = number(s)?;
    if valid_pan(n) {
        Ok(n)
    } else {
        Err(expected(s, "pan in -1..1"))
    }
}
pub(super) fn integer<T: std::str::FromStr>(s: &str) -> Read<'_, T> {
    s.parse().map_err(|_| expected(s, "an integer"))
}
pub(super) fn seven(s: &str) -> Read<'_, u8> {
    let value = integer(s)?;
    if crate::midi::is_seven_bit(value) {
        Ok(value)
    } else {
        Err(expected(s, "a seven-bit number"))
    }
}
pub(super) fn channel(s: &str) -> Read<'_, MidiChannel> {
    s.parse::<u8>()
        .ok()
        .and_then(|value| MidiChannel::try_from(value).ok())
        .ok_or(Issue(s, D::Channel))
}
pub(super) fn boolean(s: &str) -> Read<'_, bool> {
    s.parse().map_err(|_| expected(s, "true or false"))
}
pub(super) fn unit<'a>(s: &'a str, suffix: &'static str) -> Read<'a, f64> {
    number(s.strip_suffix(suffix).ok_or_else(|| expected(s, suffix))?)
}
pub(super) fn percent(s: &str) -> Read<'_, f64> {
    unit(s, "%")
}
pub(super) fn level(s: &str) -> Read<'_, Level> {
    if s == "-inf" {
        Ok(Level::Silence)
    } else if s.ends_with('%') {
        Ok(Level::Percent(percent(s)?))
    } else {
        Ok(Level::Db(unit(s, "dB")?))
    }
}
pub(super) fn interval(s: &str) -> Read<'_, Interval> {
    let (head, tail) = s
        .split_once("st")
        .ok_or_else(|| expected(s, "semitones with st"))?;
    let semitones = number(head)?;
    let cents = if tail.is_empty() {
        None
    } else if tail.starts_with(['+', '-']) {
        Some(unit(tail, "ct")?)
    } else {
        return Err(expected(tail, "signed cents"));
    };
    Ok(Interval { semitones, cents })
}
pub(super) fn pitch(s: &str) -> Read<'_, Pitch> {
    Pitch::from_text(s)
        .filter(|p| p.checked_to_midi().is_some())
        .ok_or_else(|| expected(s, "a MIDI pitch"))
}
pub(super) fn key(s: &str) -> Read<'_, KeySignature> {
    crate::parser::leaf::key(s).ok_or_else(|| expected(s, "a key signature"))
}
pub(super) fn meter(s: &str) -> Read<'_, TimeSignature> {
    let (a, b) = s
        .split_once('/')
        .ok_or_else(|| expected(s, "a time signature"))?;
    let meter = TimeSignature {
        numerator: integer(a)?,
        denominator: integer(b)?,
    };
    if meter.numerator == 0 || !meter.denominator.is_power_of_two() || meter.denominator > 64 {
        return Err(expected(s, "a time signature"));
    }
    Ok(meter)
}

impl Reader {
    pub(super) fn timed<'s, T>(
        &mut self,
        token: &'s str,
        parse: impl FnOnce(&Self, &mut Vec<WarningHit>) -> Result<T, position::PositionError>,
    ) -> Read<'s, T> {
        let mut hits = vec![];
        let result = parse(self, &mut hits).map_err(|e| Issue(token, D::Position(e.message)))?;
        let offset = token.as_ptr() as usize - self.base;
        for hit in hits {
            self.warnings.record(offset, hit);
        }
        Ok(result)
    }
    pub(super) fn at<'s>(&mut self, s: &'s str, context: PositionContext) -> Read<'s, Position> {
        let token = s
            .strip_prefix('@')
            .ok_or_else(|| expected(s, "@position"))?;
        if context == PositionContext::Clip
            && let Some(p) = self.local.get(token)
        {
            return Ok(p.clone());
        }
        let before = self.warnings.total();
        let p = self.timed(token, |reader, hits| {
            if context == PositionContext::Project {
                position::parse_position_cached(
                    token,
                    context,
                    Some(&reader.clock),
                    Some(&reader.timeline.clock),
                    hits,
                )
            } else {
                position::parse_position_inner(token, context, None, hits)
            }
        })?;
        // Only short, context-free spellings without per-occurrence hints
        // can be replayed without clock or source-location dependencies.
        if context == PositionContext::Clip
            && self.warnings.total() == before
            && token.len() <= 32
            && self.local.len() < CACHED_POSITIONS
        {
            self.local.insert(token.to_owned(), p.clone());
        }
        Ok(p)
    }
}
pub(super) fn seconds<'s>(lengths: &mut LengthSpellings, s: &'s str) -> Read<'s, ExactDecimal> {
    let p = position::parse_source_time(s).map_err(|e| Issue(s, D::Position(e.message)))?;
    let t = p
        .time_terms()
        .ok_or_else(|| expected(s, "seconds or milliseconds"))?;
    lengths.remember_seconds(t, p.authored_text().unwrap_or(s));
    Ok(t)
}
pub(super) fn signed_time<'s>(lengths: &mut LengthSpellings, s: &'s str) -> Read<'s, ExactDecimal> {
    if let Some(t) = s.strip_prefix('-') {
        seconds(lengths, t)?
            .checked_neg()
            .map_err(|_| expected(s, "an elapsed time"))
    } else {
        seconds(lengths, s.strip_prefix('+').unwrap_or(s))
    }
}
// A typed time value has no placement arithmetic. Keep its decimal precision
// without changing the denominator bounds of general position expressions.
fn value_seconds<'s>(lengths: &mut LengthSpellings, s: &'s str) -> Read<'s, ExactDecimal> {
    let original_error = match signed_time(lengths, s) {
        Ok(time) => return Ok(time),
        Err(error) => error,
    };
    let magnitude = s.strip_prefix(['-', '+']).unwrap_or(s);
    let Some((number, decimal_shift)) = magnitude
        .strip_suffix("ms")
        .map(|number| (number, 3))
        .or_else(|| magnitude.strip_suffix('s').map(|number| (number, 0)))
        .filter(|(number, _)| {
            number
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.')
        })
    else {
        return Err(original_error);
    };
    let decimal =
        ExactDecimal::parse_decimal(number).map_err(|e| Issue(s, D::Position(e.message)))?;
    if !LengthSpellings::supports_exact_seconds(decimal) {
        return Err(original_error);
    }
    let time = ExactDecimal::new(decimal.mantissa(), decimal.scale() + decimal_shift)
        .ok_or_else(|| expected(s, "an elapsed time with up to 18 decimal places in seconds"))?;
    if s.starts_with('-') {
        time.checked_neg()
            .map_err(|_| expected(s, "an elapsed time"))
    } else {
        Ok(time)
    }
}

impl Reader {
    pub(super) fn offset<'s>(&mut self, s: &'s str) -> Read<'s, ClipOffset> {
        let p = self.timed(s, |_, hits| {
            position::parse_position_inner(s, PositionContext::Clip, None, hits)
        })?;
        let exact = p.exact().ok_or_else(|| expected(s, "an offset"))?;
        match (exact.has_musical, exact.has_time) {
            (true, false) if !exact.musical.is_negative() => {
                self.lengths
                    .remember_musical(exact.musical, p.authored_text().unwrap_or(s));
                Ok(ClipOffset::Quarters(exact.musical))
            }
            (false, true) if !exact.time.is_negative() => {
                self.lengths
                    .remember_seconds(exact.time, p.authored_text().unwrap_or(s));
                Ok(ClipOffset::Seconds(exact.time))
            }
            _ => Err(expected(s, "a nonnegative offset in one domain")),
        }
    }
    pub(super) fn duration<'s>(&mut self, s: &'s str) -> Read<'s, PlaybackLength> {
        match self.offset(s)? {
            ClipOffset::Quarters(q) if q.is_positive() => Ok(PlaybackLength::Quarters(q)),
            ClipOffset::Seconds(t) if !t.is_zero() => Ok(PlaybackLength::Seconds(t)),
            _ => Err(expected(s, "a positive duration")),
        }
    }
    pub(super) fn musical<'s>(&mut self, s: &'s str) -> Read<'s, Rational> {
        if let PlaybackLength::Quarters(q) = self.duration(s)? {
            Ok(q)
        } else {
            Err(expected(s, "a musical duration"))
        }
    }
    pub(super) fn step<'a>(&mut self, f: &mut Fields<'a>) -> Read<'a, StepMode> {
        match f.take("step")? {
            Some(value) if !self.expand_shorthand => {
                Err(expected(value, super::super::syntax::EVENT_STEP))
            }
            None | Some("follow") => Ok(StepMode::Follow),
            Some(s) => self
                .musical(s)
                .map(StepMode::Fixed)
                .map_err(|_| Issue(s, D::Step)),
        }
    }
}
pub(super) fn bezier(s: &str) -> Read<'_, Bezier> {
    let args = wrapped(
        s.strip_prefix("bezier")
            .ok_or_else(|| expected(s, "bezier"))?,
        '(',
        ')',
    )?;
    let [a, b, c, d] = split(args, ',')
        .try_into()
        .map_err(|_| expected(args, "four Bezier coordinates"))?;
    Ok(Bezier([number(a)?, number(b)?, number(c)?, number(d)?]))
}
pub(super) fn value<'s>(lengths: &mut LengthSpellings, s: &'s str) -> Read<'s, Value> {
    if s.starts_with('[') {
        let body = wrapped(s, '[', ']')?;
        if body.is_empty() {
            return Ok(Value::Array(Vec::new()));
        }
        let mut items = Vec::new();
        for item in split_tokens(body, ',') {
            if items.len() >= 256 {
                return Err(expected(item, "at most 256 array entries"));
            }
            items.push(number(item)?);
        }
        return Ok(Value::Array(items));
    }
    if s.starts_with('"') {
        return Ok(Value::Text(quoted(s)?));
    }
    if s == "true" || s == "false" {
        return Ok(Value::Bool(boolean(s)?));
    }
    if s.ends_with("dB") || s.ends_with('%') || s == "-inf" {
        return Ok(Value::Level(level(s)?));
    }
    if s.ends_with("kHz") {
        return Ok(Value::Kilohertz(unit(s, "kHz")?));
    }
    if s.ends_with("Hz") {
        return Ok(Value::Hertz(unit(s, "Hz")?));
    }
    if s.ends_with("st") {
        return Ok(Value::Semitones(unit(s, "st")?));
    }
    // Preserve the device's octave unit through lowering. Match before cents.
    let octaves = oc_device_schema::ParamUnit::Octaves
        .definition()
        .write_suffix;
    if s.ends_with(octaves) {
        unit(s, octaves)?;
        return Ok(Value::Text(s.to_owned()));
    }
    if s.ends_with("ct") {
        return Ok(Value::Cents(unit(s, "ct")?));
    }
    if s.ends_with("dBTP") {
        return Ok(Value::TruePeak(unit(s, "dBTP")?));
    }
    if s.ends_with('s') && s.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '+') {
        return Ok(Value::Seconds(value_seconds(lengths, s)?));
    }
    if let Ok(n) = number(s) {
        return Ok(Value::Number(n));
    }
    if s.parse::<f64>().is_ok() {
        return Err(expected(s, "a finite decimal"));
    }
    Ok(Value::Symbol(name(s)?))
}
pub(super) fn attributes<'s>(
    lengths: &mut LengthSpellings,
    budget: &mut bounds::Budget,
    body: &'s str,
    sep: char,
) -> Read<'s, Vec<(ParameterIdentity, Value)>> {
    let mut result = vec![];
    let mut names = HashSet::new();
    if body.is_empty() {
        return Ok(result);
    }
    for item in split_tokens(body, ',') {
        budget.item(item)?;
        let [k, v] = split(item, sep)
            .try_into()
            .map_err(|_| expected(item, "a parameter assignment"))?;
        path_components(budget, k)?;
        let key = address::parameter_identity(k).map_err(|e| Issue(k, D::Address(e.kind)))?;
        if !names.insert(key.canonical_parameter()) {
            return Err(duplicate(k));
        }
        let val = if sep == '='
            && !v.starts_with('"')
            && let Some((gain, freq)) = v.split_once('@')
        {
            let frequency = match value(lengths, freq)? {
                Value::Hertz(hz) => BandFrequency::Hertz(hz),
                Value::Kilohertz(khz) => BandFrequency::Kilohertz(khz),
                _ => return Err(expected(freq, "a frequency")),
            };
            Value::Band {
                gain: level(gain)?,
                frequency,
            }
        } else if sep == '='
            && !v.starts_with('"')
            && let Some((a, b)) = v.split_once(':')
        {
            Value::Ratio(positive(a)?, positive(b)?)
        } else {
            value(lengths, v)?
        };
        result.push((key, val));
    }
    Ok(result)
}
pub(super) fn selector(s: &str) -> Read<'_, OutputSelector> {
    address::port_selector(s).map_err(|e| Issue(s, D::Address(e.kind)))
}
// The first component belongs to the assignment or address itself.
fn path_components<'a>(budget: &mut bounds::Budget, s: &'a str) -> Read<'a, ()> {
    for part in split_tokens(s, '.').skip(1) {
        budget.item(part)?;
    }
    Ok(())
}

pub(super) fn address<'a>(budget: &mut bounds::Budget, s: &'a str) -> Read<'a, Address> {
    path_components(budget, s)?;
    address::parse_address(s).map_err(|e| Issue(s, D::Address(e.kind)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_clip_positions_keep_each_warning_and_exclude_project_time() {
        let text = "@clip c\n  - lead | preset: p\n    @1/129q C4\n    @1/129q E4\n    @32th G4\n    @32th A4";
        let doc = parse_document(text).unwrap();
        let offsets: Vec<_> = doc.warnings.iter().map(|w| w.span.start()).collect();
        assert_eq!(
            offsets,
            [text.find("1/129q").unwrap(), text.rfind("1/129q").unwrap()]
        );
        let mut reader = Reader::default();
        reader.at("@1q", PositionContext::Clip).unwrap();
        reader.at("@2q", PositionContext::Project).unwrap();
        assert_eq!(reader.local.len(), 1);
        assert!(reader.local.contains_key("1q"));
        assert_eq!(serialize(&doc.project).matches("@32nd").count(), 2);
    }
}
