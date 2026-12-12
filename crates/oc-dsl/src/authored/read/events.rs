use super::*;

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
                let length = self.timed(token, |_, hits| {
                    position::parse_event_duration_inner(token, hits)
                })?;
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
                        .get("expression", |s| expression(&mut self.lengths, s))?
                        .unwrap_or_default(),
                };
                attrs.finish()?;
                let members = if head.starts_with('[') {
                    split(wrapped(head, '[', ']')?, ' ')
                } else {
                    vec![head]
                };
                let first = members
                    .first()
                    .ok_or_else(|| expected(head, "a note or pad"))?;
                let kind = if Pitch::from_text(first).is_some() {
                    EventKind::Notes {
                        pitches: members.into_iter().map(pitch).collect::<Read<_>>()?,
                        performance,
                    }
                } else {
                    let mut pads = vec![];
                    for pad in members {
                        if Pitch::from_text(pad).is_some() || pad == "rest" {
                            return Err(expected(pad, "a pad name"));
                        }
                        pads.push(name(pad)?)
                    }
                    EventKind::Hits { pads, performance }
                };
                (ch, kind)
            }
        };
        Ok(InstrumentEvent {
            id: EventId(self.id()),
            position,
            channel,
            kind,
        })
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
                id: PointId(self.id()),
                position,
                value,
                curve,
                curvature: attrs.get("curvature", number)?,
                tension: attrs.get("tension", number)?,
                bezier: bezier_shape,
            });
            attrs.finish()?;
        }
        Ok(AutomationClip {
            target,
            step,
            points,
            smoothing: f.get("smoothing", |s| seconds(&mut self.lengths, s))?,
            hold: f.flag("hold")?,
            mode: f.get("mode", |v| {
                LaneMode::from_keyword(v).ok_or_else(|| reject(v))
            })?,
            period: f.get("period", |v| self.duration(v))?,
            amount: f.get("amount", |s| numeric_value(&mut self.lengths, s))?,
        })
    }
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
fn expression<'s>(lengths: &mut LengthSpellings, s: &'s str) -> Read<'s, Vec<Expression>> {
    let mut result = vec![];
    for item in split(wrapped(s, '{', '}')?, ',') {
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
