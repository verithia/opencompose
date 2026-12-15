use super::*;

enum Targets {
    Notes(Vec<Pitch>),
    Hits(Vec<String>),
}

impl Reader {
    fn content<'a>(
        &mut self,
        s: &'a str,
        parts: &mut &[&'a str],
    ) -> Read<'a, (Option<Position>, &'a str)> {
        let position = if let [first, tail @ ..] = *parts
            && first.starts_with('@')
        {
            *parts = tail;
            Some(self.at(first, PositionContext::Clip)?)
        } else {
            None
        };
        let (head, tail) = parts.split_first().ok_or_else(|| expected(s, "an event"))?;
        *parts = tail;
        Ok((position, head))
    }
    pub(super) fn event<'s>(&mut self, row: &Line<'s>) -> Read<'s, InstrumentEvent> {
        let s = leaf(row)?;
        let tokens = split(s, ' ');
        let mut parts = tokens.as_slice();
        let (position, head) = self.content(s, &mut parts)?;
        let controller = matches!(head, "pressure" | "poly" | "bend")
            || head
                .strip_prefix("cc")
                .is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()));
        let (channel, kind) = if controller {
            let n = if head == "poly" { 2 } else { 1 };
            let values = parts.get(..n).ok_or(Issue(head, D::Controller))?;
            let message = format!("{head} {}", values.join(" "));
            let kind = crate::parser::leaf::controller(&message)
                .ok_or(Issue(values[n - 1], D::Controller))?;
            let mut attrs = Fields::attributes(&parts[n..])?;
            let ch = attrs.get("ch", channel)?;
            attrs.finish()?;
            (ch, EventKind::Controller(kind))
        } else {
            let duration = if let [token, tail @ ..] = parts
                && !token.contains('=')
                && Dynamics::from_token(token).is_none()
            {
                parts = tail;
                let base = token.as_ptr() as usize - self.base;
                let length = position::parse_duration_recording(token, |hit| {
                    self.warnings.record(base, hit)
                })
                .map_err(|err| Issue(token, D::Position(err.message)))?;
                self.lengths
                    .remember_event(length.quarters, length.authored.as_deref().unwrap_or(token));
                Some(length.quarters)
            } else {
                None
            };
            if head == "rest" {
                if !parts.is_empty() {
                    return Err(reject(parts[0]));
                }
                (None, EventKind::Rest { duration })
            } else {
                // Charge a chord before processing attributes but defer
                // pitch and pad diagnostics until the channel is checked.
                let chord = if head.starts_with('[') {
                    let body = wrapped(head, '[', ']')?;
                    for member in split_tokens(body, ' ') {
                        self.budget.item(member)?;
                    }
                    Some(body)
                } else {
                    None
                };
                let dynamics = parts.first().and_then(|v| Dynamics::from_token(v));
                if dynamics.is_some() {
                    parts = &parts[1..]
                }
                let mut attrs = Fields::attributes(parts)?;
                let ch = attrs.get("ch", channel)?;
                let velocity = attrs.get("v", |v| {
                    let value = seven(v)?;
                    if value == 0 {
                        Err(expected(v, "nonzero velocity"))
                    } else {
                        Ok(value)
                    }
                })?;
                let performance = Performance {
                    duration,
                    dynamics,
                    velocity,
                    articulation: attrs.get("articulation", name)?,
                    bend: attrs.get("bend", |s| bend(&mut self.lengths, s))?,
                    expression: attrs
                        .get("expression", |s| {
                            expression(&mut self.lengths, &mut self.budget, s)
                        })?
                        .unwrap_or_default(),
                };
                attrs.finish()?;
                let targets = match chord {
                    Some(body) => Self::targets(head, split_tokens(body, ' '))?,
                    None => Self::targets(head, std::iter::once(head))?,
                };
                let kind = match targets {
                    Targets::Notes(pitches) => EventKind::Notes {
                        pitches,
                        performance,
                    },
                    Targets::Hits(pads) => EventKind::Hits { pads, performance },
                };
                (ch, kind)
            }
        };
        Ok(InstrumentEvent {
            id: EventId(self.id(row)),
            position,
            channel,
            kind,
        })
    }

    fn targets<'s>(head: &'s str, members: impl Iterator<Item = &'s str>) -> Read<'s, Targets> {
        let mut targets = None;
        for member in members {
            let list = targets.get_or_insert_with(|| {
                if Pitch::from_text(member).is_some() {
                    Targets::Notes(Vec::new())
                } else {
                    Targets::Hits(Vec::new())
                }
            });
            match list {
                Targets::Notes(pitches) => pitches.push(pitch(member)?),
                Targets::Hits(pads) => {
                    if Pitch::from_text(member).is_some() || member == "rest" {
                        return Err(expected(member, "a pad name"));
                    }
                    pads.push(name(member)?);
                }
            }
        }
        targets.ok_or_else(|| expected(head, "a note or pad"))
    }

    pub(super) fn automation<'s>(
        &mut self,
        target: Address,
        f: &mut Fields<'s>,
        rows: Vec<&Line<'s>>,
    ) -> Read<'s, AutomationClip> {
        let pitch = target
            .parameter_identity()
            .and_then(|p| p.schema_path())
            .is_some_and(|p| p.len() == 1 && crate::automation::is_pitch_bend_lane(&p[0]));
        let step = self.step(f)?;
        let mut points = vec![];
        for row in rows {
            let s = leaf(row)?;
            let tokens = split(s, ' ');
            let mut parts = tokens.as_slice();
            let (position, head) = self.content(s, &mut parts)?;
            if position.is_none() && step == StepMode::Follow {
                return Err(expected(head, "@position or a fixed step"));
            }
            let value = if pitch {
                bend(&mut self.lengths, head)?
            } else {
                numeric_value(&mut self.lengths, head)?
            };
            let mut attrs = Fields::attributes(parts)?;
            let mut bezier_shape = attrs.get("bezier", bezier)?;
            let curve = match attrs.take("curve")? {
                Some(v) if v.starts_with("bezier(") => {
                    if bezier_shape.is_some() {
                        return Err(duplicate(v));
                    }
                    bezier_shape = Some(bezier(v)?);
                    None
                }
                Some(v) => Some(Curve::from_keyword(v).ok_or_else(|| expected(v, "a curve"))?),
                None => None,
            };
            points.push(AutomationPoint {
                id: PointId(self.id(row)),
                position,
                value,
                curve,
                curvature: attrs.get("curvature", number)?,
                tension: attrs.get("tension", number)?,
                bezier: bezier_shape,
            });
            attrs.finish()?;
        }
        let mode = f.take("mode")?;
        let lfo = if let Some(token @ "lfo") = mode {
            Some(self.lfo(token, f)?)
        } else {
            None
        };
        let receiver_token = f.take("receiver")?;
        let receiver = receiver_token
            .map(|token| {
                HostedReceiver::parse(&quoted(token)?)
                    .ok_or_else(|| expected(token, "a canonical VST3 or CLAP receiver selector"))
            })
            .transpose()?;
        let lane = AutomationClip {
            target,
            receiver,
            value_mapping: f.mapping()?,
            step,
            points,
            smoothing: f.get("smoothing", |s| seconds(&mut self.lengths, s))?,
            hold: f.flag("hold")?,
            mode: mode
                .map(|v| LaneMode::from_keyword(v).ok_or_else(|| reject(v)))
                .transpose()?,
            lfo,
            amount: f.get("amount", |s| numeric_value(&mut self.lengths, s))?,
        };
        if let Some(token) = receiver_token
            && !lane.has_valid_receiver_target()
        {
            return Err(expected(
                token,
                "a receiver on a hosted clip instrument or labelled main insert",
            ));
        }
        Ok(lane)
    }
    fn lfo<'s>(&mut self, mode: &'s str, f: &mut Fields<'s>) -> Read<'s, Lfo> {
        let speed = match (f.take("rate")?, f.take("period")?) {
            (Some(rate), None) => LfoSpeed::Hertz(
                rate.strip_suffix("Hz")
                    .and_then(|hz| positive(hz).ok())
                    .ok_or(Issue(rate, D::LfoSpeed))?,
            ),
            (None, Some(period)) => LfoSpeed::Period(
                self.musical(period)
                    .map_err(|_| Issue(period, D::LfoSpeed))?,
            ),
            (_, period) => return Err(Issue(period.unwrap_or(mode), D::LfoSpeed)),
        };
        let random = match (f.take("random")?, f.take("seed")?) {
            (None, None) => None,
            (Some(policy), Some(token)) => {
                let seed = integer(token).map_err(|_| Issue(token, D::LfoRandom))?;
                Some(match policy {
                    "fixed" => LfoRandom::Fixed { seed },
                    "occurrence" => LfoRandom::Occurrence { seed },
                    _ => return Err(Issue(policy, D::LfoRandom)),
                })
            }
            (Some(s), None) | (None, Some(s)) => {
                return Err(Issue(s, D::LfoRandom));
            }
        };
        Ok(Lfo {
            speed,
            phase_degrees: f.get("phase", phase)?,
            clock: f.get("clock", |s| match s {
                "free" => Ok(LfoClock::Free),
                "transport" => Ok(LfoClock::Transport),
                _ => Err(expected(s, "free or transport")),
            })?,
            retrigger: f.get("retrigger", |s| match s {
                "off" => Ok(LfoRetrigger::Off),
                "note" => Ok(LfoRetrigger::Note),
                "transport" => Ok(LfoRetrigger::Transport),
                _ => Err(expected(s, "off, note or transport")),
            })?,
            random,
        })
    }
}

fn phase(s: &str) -> Read<'_, ExactDecimal> {
    let bad = || Issue(s, D::LfoPhase);
    let (number, factor) = if let Some(n) = s.strip_suffix("cycles") {
        (n, 360)
    } else {
        (s.strip_suffix("deg").ok_or_else(bad)?, 1)
    };
    let magnitude = number.strip_prefix(['-', '+']).unwrap_or(number);
    let decimal = ExactDecimal::parse_decimal(magnitude).map_err(|_| bad())?;
    let multiplier = if number.starts_with('-') {
        -factor
    } else {
        factor
    };
    let scaled = decimal.mantissa().checked_mul(multiplier).ok_or_else(bad)?;
    ExactDecimal::new(scaled, decimal.scale()).ok_or_else(bad)
}

fn bend<'s>(lengths: &mut LengthSpellings, s: &'s str) -> Read<'s, Value> {
    let val = value(lengths, s)?;
    if matches!(val, Value::Cents(_) | Value::Semitones(_)) {
        Ok(val)
    } else {
        Err(expected(s, "a bend in st or ct"))
    }
}
pub(super) fn numeric_value<'s>(lengths: &mut LengthSpellings, s: &'s str) -> Read<'s, Value> {
    match value(lengths, s)? {
        Value::Text(_) | Value::Symbol(_) | Value::Bool(_) => Err(expected(s, "a numeric value")),
        n => Ok(n),
    }
}
fn expression<'s>(
    lengths: &mut LengthSpellings,
    budget: &mut bounds::Budget,
    s: &'s str,
) -> Read<'s, Vec<Expression>> {
    let mut result = vec![];
    for item in split_tokens(wrapped(s, '{', '}')?, ',') {
        budget.item(item)?;
        let (k, v) = item
            .split_once(':')
            .ok_or_else(|| expected(item, "an expression curve"))?;
        let (before, after) = if let Some((a, b)) = v.split_once("->") {
            (a, Some(value(lengths, b.trim())?))
        } else {
            (v, None)
        };
        result.push(Expression {
            parameter: name(k.trim())?,
            from: value(lengths, before.trim())?,
            to: after,
        });
    }
    Ok(result)
}
