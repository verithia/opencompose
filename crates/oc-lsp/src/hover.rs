//! Resolve project symbols in their owning clip, preset or mixer chain.
use crate::context::{Cursor, head, is_clip, keyword, name, split, symbol};
use oc_dsl::{
    address::{self, Address, EffectSelector, OutputSelector, ParameterIdentity},
    ast::{Dynamics, Pitch, ProjectProperties},
    authored::{ClipContent, Effect, Project},
    position::{PositionContext, parse_event_duration, parse_position},
    timing::ProjectClock,
};
use tower_lsp::lsp_types::*;
#[cfg(test)]
mod tests;

pub fn hover_info(source: &str, project: &Option<Project>, pos: Position) -> Option<Hover> {
    let c = Cursor::new(source, pos)?;
    let token = token_at(c.line, c.column)?;
    let value = describe(&c, token, project.as_ref())?;
    let start = token.as_ptr() as usize - c.line.as_ptr() as usize;
    let character = c.line[..start].encode_utf16().count() as u32;
    let range = Range::new(
        Position::new(pos.line, character),
        Position::new(pos.line, character + token.encode_utf16().count() as u32),
    );
    Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value,
        }),
        range: Some(range),
    })
}

fn token_at(line: &str, column: usize) -> Option<&str> {
    let mut quote = false;
    let mut escaped = false;
    let mut start = 0;
    for (i, c) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if quote && c == '\\' {
            escaped = true;
            continue;
        }
        if c == '"' {
            quote = !quote;
            continue;
        }
        if !quote
            && (c.is_whitespace()
                || "[]{}|,=".contains(c)
                || c == ':' && !line[i + 1..].starts_with(|c: char| c.is_ascii_digit()))
        {
            if (start..i).contains(&column) {
                return Some(&line[start..i]);
            }
            start = i + c.len_utf8();
        }
    }
    (start..line.len())
        .contains(&column)
        .then(|| &line[start..])
}

fn describe(cursor: &Cursor, word: &str, project: Option<&Project>) -> Option<String> {
    let row = cursor.line.trim();
    if let Some(p) = project {
        if let Ok(target) = address::parse_address(word) {
            return address_info(p, &target);
        }
        if let Ok(address::RouteDestination::Sidechain {
            owner,
            effect,
            input,
        }) = address::parse_route_destination(word)
        {
            let (owner, chain) = match owner {
                address::SidechainOwner::Master => {
                    ("Master".into(), p.master.as_ref()?.effects.as_slice())
                }
                address::SidechainOwner::Bus(name) => {
                    let bus = p.buses.iter().find(|bus| bus.name == name)?;
                    (
                        format!("Bus `{name}` (ID {})", bus.id.0),
                        bus.effects.as_slice(),
                    )
                }
                address::SidechainOwner::Clip {
                    clip,
                    instrument,
                    output,
                } => output_identity(p, &clip, &instrument, &output)?,
            };
            return Some(format!(
                "{owner}, {}, auxiliary input {input}",
                effect_info(chain, &effect)?
            ));
        }
        if let Ok(address::ControlTapAddress::Clip {
            clip,
            instrument,
            output,
        }) = address::parse_tap_address(word)
        {
            let (identity, _) = output_identity(p, &clip, &instrument, &output)?;
            return Some(format!("Control tap on {identity}"));
        }
        if keyword(row) == "-"
            && symbol(row).is_some()
            && head(row).strip_prefix("- ") == Some(word)
            && let Some(description) = entry(cursor, word, p)
        {
            return Some(description);
        }
        if let Some(label) = name(word) {
            let start = word.as_ptr() as usize - cursor.line.as_ptr() as usize;
            let field = cursor.line[..start].trim_end();
            if field.ends_with("preset:") || field.ends_with("@preset") {
                let preset = p.presets.iter().find(|r| r.name == label)?;
                return Some(format!("Preset `{word}` (ID {})", preset.id.0));
            }
            if let Some(bus) = p.buses.iter().find(|b| b.name == label) {
                return Some(format!(
                    "Bus `{word}` (ID {}) with {} effects",
                    bus.id.0,
                    bus.effects.len()
                ));
            }
            if let Some(track) = p.tracks.iter().find(|r| r.name == label) {
                return Some(format!(
                    "Track `{word}` with {} placements",
                    track.placements.len()
                ));
            }
            if let Some(preset) = p.presets.iter().find(|r| r.name == label) {
                return Some(format!("Preset `{word}` (ID {})", preset.id.0));
            }
            if let Some(clip) = p.definitions().find(|r| r.name == label) {
                return Some(format!("Clip `{word}` (ID {})", clip.id.0));
            }
        }
    }
    let in_range = cursor.prefix().rfind('[') > cursor.prefix().rfind(']') && row.contains(" - ");
    if in_range
        || word.starts_with('@') && !word.starts_with("@clip") && !word.starts_with("@project")
    {
        let context = if matches!(keyword(cursor.parent()), "tune:" | "gain_envelope:")
            || row.starts_with("source_range:")
        {
            PositionContext::SourceTime
        } else if !in_range && cursor.parents.iter().any(|p| is_clip(p)) {
            PositionContext::Clip
        } else {
            PositionContext::Project
        };
        if let Some(result) = point(word, context, project) {
            return Some(result);
        }
    }
    if let Ok(length) = parse_event_duration(word) {
        return Some(format!("Musical duration `{word}` = {}q", length.quarters));
    }
    if let Some(midi) = Pitch::from_text(word).and_then(|p| p.checked_to_midi()) {
        return Some(format!("Pitch `{word}` — MIDI {midi}"));
    }
    if let Some(dynamics) = Dynamics::from_token(word) {
        return Some(format!(
            "Dynamics `{word}` — velocity {} / 127",
            dynamics.to_velocity()
        ));
    }
    let meaning = match word {
        "tempo" => "Quarter notes per minute",
        "time_signature" => "Beats per bar and beat unit",
        "key" => "Project key",
        "@clip" => "Clip definition",
        "@phrase" | "@pattern" => "Clip alias. The formatter writes @clip.",
        "@track" => "Playlist row with clip placements",
        "preset" => "Instrument sound from a shared preset or kit",
        "ch" | "channel" => "Public MIDI channel. The formatter writes ch.",
        "step" => "Follow event ends or advance a fixed musical duration",
        "vol" | "volume" => "Output level in dB or linear amplitude percent",
        "pan" => "Stereo position",
        "effects" => "Ordered insert chain",
        "routes" => "Output destinations. An explicit empty list disconnects this output.",
        "rate" => "LFO frequency in Hz, mutually exclusive with period",
        "period" => "Musical LFO duration, mutually exclusive with rate",
        "phase" => "Degrees or cycles. The formatter writes degrees.",
        "source" => "Preset device type",
        "articulation" => "Playing technique",
        "bend" => "Pitch interval in st or ct, or a raw MIDI wheel position",
        _ => return None,
    };
    Some(format!("**{word}:** {meaning}"))
}

fn point(word: &str, context: PositionContext, project: Option<&Project>) -> Option<String> {
    let mut props = ProjectProperties::default();
    if let Some(p) = project {
        props.tempo = p.clock.tempo.unwrap_or(props.tempo);
        props.time_signature = p.clock.time_signature.unwrap_or(props.time_signature);
        props.time_sig_map.clone_from(&p.clock.time_sig_map);
        props.tempo_map.clone_from(&p.clock.tempo_map);
    }
    let position = parse_position(
        word.strip_prefix('@').unwrap_or(word),
        context,
        Some(&props),
    )
    .ok()?;
    if context == PositionContext::SourceTime {
        return Some(format!("Original-file time `{word}`"));
    }
    let origin = if context == PositionContext::Clip {
        "clip"
    } else {
        "project"
    };
    let quarters = if position.time_terms().is_some() {
        if context == PositionContext::Clip && !props.tempo_map.is_empty() {
            return Some(format!(
                "Clip time `{word}` depends on the placement tempo map"
            ));
        }
        ProjectClock::new(&props)
            .ok()?
            .quarter_notes_at(&position)
            .ok()?
            .to_string()
    } else {
        position
            .resolve_musical_exact(Some(&props))
            .ok()?
            .to_string()
    };
    Some(format!(
        "Position `{word}` = {quarters}q from {origin} start"
    ))
}

fn port_info(selector: &OutputSelector) -> String {
    match selector {
        s if s.is_main_port() => "output 1 (main)".into(),
        OutputSelector::Output(n) => format!("output {n} (out{n}), name supplied by the device"),
        OutputSelector::Port(name) => format!("output `{name}`, index supplied by the device"),
        OutputSelector::Main => unreachable!(),
    }
}
fn output_identity<'a>(
    p: &'a Project,
    clip: &str,
    instrument: &str,
    port: &OutputSelector,
) -> Option<(String, &'a [Effect])> {
    let definition = p.definitions().find(|d| d.name == clip)?;
    let ClipContent::Instrument(content) = &definition.content else {
        return None;
    };
    let entry = content
        .instruments
        .iter()
        .find(|entry| entry.name == instrument)?;
    let preset = p
        .presets
        .iter()
        .find(|preset| preset.name == entry.preset)?;
    let chain = preset
        .effects
        .iter()
        .find(|fx| &fx.selector == port || fx.selector.is_main_port() && port.is_main_port())
        .map_or(&[][..], |fx| fx.chain.as_slice());
    Some((
        format!(
            "Clip `{clip}` (ID {}), instrument `{instrument}` (ID {}), preset `{}` (ID {}), {}",
            definition.id.0,
            entry.id.0,
            preset.name,
            preset.id.0,
            port_info(port)
        ),
        chain,
    ))
}

fn effect_info(chain: &[Effect], selector: &EffectSelector) -> Option<String> {
    let index = match selector {
        EffectSelector::Position(n) => n.checked_sub(1)?,
        EffectSelector::Label(label) => {
            chain.iter().position(|e| e.label.as_ref() == Some(label))?
        }
    };
    let effect = chain.get(index)?;
    Some(format!(
        "fx{}{} — {} (effect ID {})",
        index + 1,
        effect
            .label
            .as_ref()
            .map_or(String::new(), |s| format!(" / fx({s})")),
        effect.device.lane_name(),
        effect.id.0
    ))
}

fn entry(c: &Cursor, word: &str, p: &Project) -> Option<String> {
    if c.parents.contains(&"effects:") {
        let root = c.parents.last()?;
        let chain = match keyword(root) {
            "@bus" => {
                &p.buses
                    .iter()
                    .find(|b| Some(&b.name) == symbol(root).as_ref())?
                    .effects
            }
            "@master" => &p.master.as_ref()?.effects,
            "@kit" | "@preset" => {
                let preset = p
                    .presets
                    .iter()
                    .find(|b| Some(&b.name) == symbol(root).as_ref())?;
                &preset
                    .effects
                    .iter()
                    .find(|fx| {
                        if c.parent() == "effects:" {
                            fx.selector.is_main_port()
                        } else {
                            match &fx.selector {
                                OutputSelector::Output(n) => format!("out({n}):") == c.parent(),
                                selector => {
                                    selector.canonical_text() == c.parent().trim_end_matches(':')
                                }
                            }
                        }
                    })?
                    .chain
            }
            _ => return None,
        };
        return effect_info(chain, &EffectSelector::Label(name(word)?));
    }
    let clip_name = symbol(c.parent())?;
    let definition = p.definitions().find(|d| d.name == clip_name)?;
    let ClipContent::Instrument(content) = &definition.content else {
        return None;
    };
    let mut parts = split(word, '.');
    let entry = name(parts.next()?)?;
    let instrument = content.instruments.iter().find(|i| i.name == entry)?;
    let mut outputs = content
        .outputs
        .iter()
        .filter(|o| o.instrument == instrument.id);
    if let Some(port) = parts.next() {
        let output = outputs.find(|o| o.selector.canonical_selector() == port)?;
        return Some(format!(
            "{} / {entry} — {}",
            definition.name,
            port_info(&output.selector)
        ));
    }
    let selectors = outputs
        .map(|o| o.selector.canonical_selector())
        .collect::<Vec<_>>();
    let mut info = format!(
        "Instrument `{entry}` in clip `{clip_name}` (ID {}), preset `{}`",
        instrument.id.0, instrument.preset
    );
    if instrument.main_mix.is_some() && !selectors.is_empty() {
        info.push_str(&format!("\n\nMain (output 1) also plays alongside {}. Check which ports the device includes in main.",selectors.join(", ")));
    }
    Some(info)
}

fn address_info(p: &Project, target: &Address) -> Option<String> {
    use Address::*;
    let mut info = format!("`{}`", target.canonical_text());
    let mut preset_name = target.preset_name();
    let mut effects = None;
    if let Some(bus) = target.bus_name() {
        let bus = p.buses.iter().find(|b| b.name == bus)?;
        info.push_str(&format!(" — bus ID {}", bus.id.0));
        effects = Some(&bus.effects);
    } else if let Some(clip) = target.clip_name() {
        let definition = p.definitions().find(|d| d.name == clip)?;
        info.push_str(&format!(" — clip ID {}", definition.id.0));
        if let ClipParameter { instrument, .. }
        | ClipOutputEffect { instrument, .. }
        | ClipMix {
            instrument: Some(instrument),
            ..
        } = target
        {
            let ClipContent::Instrument(content) = &definition.content else {
                return None;
            };
            let entry = content.instruments.iter().find(|i| &i.name == instrument)?;
            info.push_str(&format!(", instrument ID {}", entry.id.0));
            preset_name = Some(&entry.preset);
        }
    } else if matches!(target, MasterEffect { .. } | MasterMix { .. }) {
        info.push_str(" — master");
        effects = p.master.as_ref().map(|m| &m.effects);
    }
    if let Some(port) = target.output_selector() {
        info.push_str(&format!(", {}", port_info(port)));
    }
    if let Some(name) = preset_name {
        let preset = p.presets.iter().find(|b| b.name == name)?;
        info.push_str(&format!(", preset `{name}` (ID {})", preset.id.0));
        if let Some(port) = target.output_selector() {
            effects = preset
                .effects
                .iter()
                .find(|fx| {
                    &fx.selector == port || fx.selector.is_main_port() && port.is_main_port()
                })
                .map(|fx| &fx.chain);
        }
    }
    if let Some(effect) = target.effect_selector() {
        info.push_str(&format!(", {}", effect_info(effects?, effect)?));
    }
    if let Some(ParameterIdentity::Hosted { id, .. }) = target.parameter_identity() {
        info.push_str(&format!(", native parameter ID {id}"));
    }
    Some(info)
}
