use super::*;

pub(super) fn mix<'a>(budget: &mut bounds::Budget, f: &mut Fields<'a>) -> Read<'a, OutputMix> {
    Ok(OutputMix {
        gain: f.aliases(&["vol", "volume"], level)?,
        pan: f.get("pan", pan)?,
        routes: match f.get("routes", list)? {
            None => AuthoredRoutes::Omitted,
            Some(items) => {
                let mut routes = Vec::new();
                for item in items {
                    budget.edge(item)?;
                    routes.push(route(item)?);
                }
                AuthoredRoutes::Explicit(routes)
            }
        },
    })
}

fn route(s: &str) -> Read<'_, Route> {
    let mut f = Fields::default();
    let mut level_value = None;
    let parts = split(s, ':');
    match parts.as_slice() {
        [_] => {}
        [_, settings] if settings.starts_with('{') => f.add(wrapped(settings, '{', '}')?)?,
        [_, gain] => level_value = Some(level(gain)?),
        _ => return Err(expected(s, "a route destination and optional level or map")),
    }
    let destination = address::parse_route_destination(parts[0])
        .map_err(|e| Issue(parts[0], D::Address(e.kind)))?;
    let route = Route {
        destination,
        level: level_value.or(f.get("level", level)?),
        pan: f.get("pan", pan)?,
        tap: f.get("tap", |v| {
            RouteTap::from_keyword(v).ok_or_else(|| reject(v))
        })?,
        scope: f.get("scope", |v| {
            if v == "all" {
                Ok(RouteScope::All)
            } else {
                let inner = v.strip_prefix("placement").ok_or_else(|| reject(v))?;
                Ok(RouteScope::Placement(name(wrapped(inner, '(', ')')?)?))
            }
        })?,
        layout: f.get("layout", name)?,
        name: f.get("name", name)?,
    };
    f.finish()?;
    Ok(route)
}

fn device(s: &str) -> Read<'_, DeviceKind> {
    match s {
        "builtin" => Ok(DeviceKind::Builtin),
        "soundfont" => Ok(DeviceKind::Soundfont),
        "sample" => Ok(DeviceKind::Sample),
        "clap" => Ok(DeviceKind::Clap),
        "vst3" => Ok(DeviceKind::Vst3),
        "vst2" => Ok(DeviceKind::Vst2),
        "au" => Ok(DeviceKind::Au),
        "lv2" => Ok(DeviceKind::Lv2),
        _ => Err(reject(s)),
    }
}

fn create_from(s: &str) -> Read<'_, CreateFrom> {
    if let Some(v) = s.strip_prefix("native") {
        Ok(CreateFrom::Native(quoted(wrapped(v, '(', ')')?)?))
    } else if let Some(v) = s.strip_prefix("file") {
        Ok(CreateFrom::File(quoted(wrapped(v, '(', ')')?)?))
    } else {
        Err(expected(s, "native(...) or file(...)"))
    }
}

impl Reader {
    pub(super) fn preset<'s>(&mut self, line: &Line<'s>) -> Read<'s, PresetDefinition> {
        let (n, props) = named(line.text)?;
        let kit = line.text.starts_with("@kit");
        let mut f = Fields::new(props)?;
        let mut pads = vec![];
        let mut layers = vec![];
        let mut effects = None;
        for child in &line.children {
            if child.text == "effects:" {
                if effects.is_some() {
                    return Err(duplicate(child.text));
                }
                effects = Some(self.effects(child)?);
            } else if kit && (child.text.starts_with("pad ") || child.text.starts_with("layer ")) {
                let (pad, mut pf) = named_fields(child)?;
                if child.text.starts_with("pad ") {
                    let raw = pf.required("note", child.text)?;
                    let note = if raw.starts_with(|c: char| c.is_ascii_digit()) {
                        Pitch::from_midi(seven(raw)?).ok_or_else(|| expected(raw, "a pad pitch"))?
                    } else {
                        pitch(raw)?
                    };
                    pads.push(Pad {
                        name: pad,
                        note,
                        gain: pf.get("gain", level)?,
                        decay: pf.get("decay", |s| seconds(&mut self.lengths, s))?,
                        one_shot: pf.get("one_shot", boolean)?,
                        choke: pf.get("choke", integer)?,
                    });
                } else {
                    layers.push(Layer {
                        pad,
                        low: seven(pf.required("low", child.text)?)?,
                        high: seven(pf.required("high", child.text)?)?,
                        sample: quoted(pf.required("sample", child.text)?)?,
                    });
                }
                pf.finish()?;
            } else {
                f.add(leaf(child)?)?
            }
        }
        let source = if kit {
            PresetSource::Kit {
                max_voices: f.get("max_voices", integer)?,
                pads,
                layers,
            }
        } else {
            let kind = f.get("source", device)?;
            f.reject_key("extends")?;
            PresetSource::Device {
                kind: kind.ok_or_else(|| expected(line.text, "source"))?,
                plugin: f.get("plugin", quoted)?,
                program: f.get("program", seven)?,
                file: f.get("file", quoted)?,
                root_note: f.get("root_note", pitch)?,
            }
        };
        let preset = PresetDefinition {
            id: PresetId(self.id(line)),
            name: n,
            source,
            create_from: f.get("create_from", create_from)?,
            state: f.get("state", quoted)?,
            bend_range: f.get("bend_range", |s| {
                let n = positive(s)?;
                if n > crate::midi::BEND_RANGE_MAX_SEMITONES {
                    Err(expected(s, "a valid bend range"))
                } else {
                    Ok(n)
                }
            })?,
            params: f
                .get("params", |s| {
                    attributes(
                        &mut self.lengths,
                        &mut self.budget,
                        wrapped(s, '{', '}')?,
                        ':',
                    )
                })?
                .unwrap_or_default(),
            effects: effects.unwrap_or_default(),
        };
        f.finish()?;
        Ok(preset)
    }

    fn effects<'s>(&mut self, block: &Line<'s>) -> Read<'s, Vec<OutputEffects>> {
        let mut result = vec![];
        let mut seen = HashSet::new();
        let mut main = vec![];
        for line in &block.children {
            if line.text.starts_with("- ") {
                main.push(line);
                continue;
            }
            let inner = line
                .text
                .strip_prefix("out(")
                .and_then(|v| v.strip_suffix("):"))
                .ok_or_else(|| reject(line.text))?;
            let selector = if inner.bytes().all(|b| b.is_ascii_digit()) {
                let n: u32 = integer(inner)?;
                if n == 0 {
                    return Err(expected(inner, "a one-based port"));
                }
                OutputSelector::Output(n)
            } else {
                selector(inner)?
            };
            let identity = if selector.is_main_port() {
                OutputSelector::Main
            } else {
                selector.clone()
            };
            if !seen.insert(identity) {
                return Err(duplicate(inner));
            }
            result.push((selector, line));
        }
        let mut groups = vec![];
        if !main.is_empty() {
            if seen.contains(&OutputSelector::Main) {
                return Err(duplicate(main[0].text));
            }
            groups.push(OutputEffects {
                selector: OutputSelector::Main,
                chain: self.chain_rows(block.text, main)?,
            });
        }
        for (selector, line) in result {
            groups.push(OutputEffects {
                selector,
                chain: self.chain(line)?,
            });
        }
        if groups.is_empty() {
            return Err(expected(block.text, "an effect"));
        }
        Ok(groups)
    }
    fn chain<'s>(&mut self, block: &Line<'s>) -> Read<'s, Vec<Effect>> {
        self.chain_rows(block.text, block.children.iter().collect())
    }
    fn chain_rows<'s>(&mut self, token: &'s str, rows: Vec<&Line<'s>>) -> Read<'s, Vec<Effect>> {
        if rows.is_empty() {
            return Err(expected(token, "an effect"));
        }
        let mut result = vec![];
        let mut labels = HashSet::new();
        for row in rows {
            let body = leaf(row)?
                .strip_prefix("- ")
                .ok_or_else(|| reject(row.text))?
                .trim();
            let (first, second) = header(body)?;
            let (label, effect) = if let Some(e) = second {
                let label = name(first)?;
                if !labels.insert(label.clone()) {
                    return Err(duplicate(first));
                }
                (Some(label), e)
            } else {
                (None, first)
            };
            let colon = split(effect, ':');
            let kind = colon[0];
            let device = if let Some(id) = kind
                .strip_prefix("plugin(")
                .and_then(|s| s.strip_suffix(')'))
            {
                EffectType::Plugin(quoted(id)?)
            } else {
                EffectType::builtin_from_name(kind).ok_or_else(|| expected(kind, "an effect"))?
            };
            let attrs = effect[kind.len()..]
                .trim()
                .strip_prefix(':')
                .ok_or_else(|| expected(effect, "effect: attributes"))?;
            result.push(Effect {
                id: EffectId(self.id(row)),
                label,
                device,
                attributes: attributes(&mut self.lengths, &mut self.budget, attrs.trim(), '=')?,
            });
        }
        Ok(result)
    }

    fn mix_properties<'s>(&mut self, line: &Line<'s>, f: &mut Fields<'s>) -> Read<'s, Vec<Effect>> {
        let mut effects = vec![];
        for child in &line.children {
            if child.text == "effects:" && effects.is_empty() {
                effects = self.chain(child)?
            } else if !child.children.is_empty() {
                return Err(reject(child.text));
            } else {
                f.add(child.text)?
            }
        }
        Ok(effects)
    }
    pub(super) fn bus<'s>(&mut self, line: &Line<'s>) -> Read<'s, Bus> {
        let (name, props) = named(line.text)?;
        let mut f = Fields::new(props)?;
        let effects = self.mix_properties(line, &mut f)?;
        let bus = Bus {
            id: BusId(self.id(line)),
            name,
            muted: f.flag("mute")?,
            mix: mix(&mut self.budget, &mut f)?,
            effects,
        };
        f.finish()?;
        Ok(bus)
    }
    pub(super) fn master<'s>(&mut self, line: &Line<'s>) -> Read<'s, Master> {
        let (head, props) = header(line.text)?;
        if head != "@master" {
            return Err(reject(head));
        }
        let mut f = Fields::new(props)?;
        let effects = self.mix_properties(line, &mut f)?;
        let master = Master {
            gain: f.aliases(&["vol", "volume"], level)?,
            loudness: f.get("loudness", |s| unit(s, "LUFS"))?,
            effects,
        };
        f.finish()?;
        Ok(master)
    }
}

pub(super) fn source<'s>(
    lengths: &mut LengthSpellings,
    line: &Line<'s>,
) -> Read<'s, ControlSource> {
    let (name, mut f) = named_fields(line)?;
    let from = f.required("from", line.text)?;
    let source = ControlSource {
        name,
        from: address::parse_tap_address(from).map_err(|e| Issue(from, D::Address(e.kind)))?,
        attack: f.get("attack", |s| seconds(lengths, s))?,
        release: f.get("release", |s| seconds(lengths, s))?,
    };
    f.finish()?;
    Ok(source)
}
pub(super) fn link<'s>(
    lengths: &mut LengthSpellings,
    budget: &mut bounds::Budget,
    line: &Line<'s>,
) -> Read<'s, ControlLink> {
    let (n, props) = named(line.text)?;
    let mut f = Fields::new(props)?;
    let mut targets = vec![];
    for child in &line.children {
        if let Some(body) = child.text.strip_prefix("->") {
            budget.edge(child.text)?;
            let mut row = Fields::new(Some(body.trim()))?;
            for item in &child.children {
                row.add(leaf(item)?)?
            }
            targets.push(LinkTarget {
                target: address(budget, row.required("target", body)?)?,
                formula: row
                    .get("formula", |s| s.parse().map_err(|_| reject(s)))?
                    .ok_or_else(|| expected(body, "formula"))?,
                amount: row.get("amount", |s| events::numeric_value(lengths, s))?,
                smoothing: row.get("smoothing", |s| seconds(lengths, s))?,
            });
            row.finish()?;
        } else {
            f.add(leaf(child)?)?
        }
    }
    let raw = f.required("from", line.text)?;
    let from = if let Some(args) = raw
        .strip_prefix("cc(")
        .and_then(|body| body.strip_suffix(')'))
    {
        use crate::ast::ControlLinkCcArgument;
        let parts = split(args, ',');
        let argument = |token: &'s str, field: ControlLinkCcArgument| {
            token
                .parse::<u8>()
                .ok()
                .filter(|n| token.bytes().all(|b| b.is_ascii_digit()) && field.range().contains(n))
                .ok_or(Issue(token, D::CcArgument(field)))
        };
        let controller = argument(parts[0], ControlLinkCcArgument::Controller)?;
        let channel = match parts.as_slice() {
            [_] => crate::midi::DEFAULT_CHANNEL,
            [_, ch] => argument(ch, ControlLinkCcArgument::Channel)?,
            _ => return Err(expected(raw, "cc(controller, channel)")),
        };
        LinkSource::MidiCc {
            controller,
            channel: MidiChannel(channel),
        }
    } else {
        LinkSource::Declared(name(raw)?)
    };

    f.finish()?;
    if targets.is_empty() {
        return Err(expected(line.text, "a link target"));
    }
    Ok(ControlLink {
        name: n,
        from,
        targets,
    })
}
