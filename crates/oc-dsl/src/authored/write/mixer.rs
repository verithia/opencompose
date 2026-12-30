use super::*;

pub(super) fn mix(f: &mut Props, m: &OutputMix) {
    f.opt("vol", m.gain.map(level));
    f.opt("pan", m.pan);
    if let AuthoredRoutes::Explicit(routes) = &m.routes {
        let items = routes.iter().map(route).collect::<Vec<_>>().join(", ");
        f.add("routes", format!("[{items}]"));
    }
}

fn route(r: &Route) -> String {
    let dest = r.destination.canonical_text();
    let mut f = Props::default();
    f.opt("level", r.level.map(level));
    f.opt("tap", r.tap.map(|t| t.keyword()));
    f.opt("pan", r.pan);
    f.opt("layout", r.layout.as_deref().map(name));
    f.opt(
        "scope",
        r.scope.as_ref().map(|s| match s {
            RouteScope::All => "all".into(),
            RouteScope::Placement(n) => format!("placement({})", name(n)),
        }),
    );
    f.opt("name", r.name.as_deref().map(name));
    if f.0.is_empty() {
        dest
    } else if f.0.len() == 1
        && let Some(g) = r.level
    {
        format!("{dest}: {}", level(g))
    } else {
        format!("{dest}: {{{}}}", f.join())
    }
}

pub(super) fn controls(
    lengths: &LengthSpellings,
    out: &mut Output,
    controls: &ControlDefinitions,
) -> fmt::Result {
    for source in &controls.sources {
        let mut f = Props::default();
        f.add("from", source.from.canonical_text());
        f.opt("attack", source.attack.map(|v| lengths.seconds(v)));
        f.opt("release", source.release.map(|v| lengths.seconds(v)));
        write!(out, "\n@control_source {}", name(&source.name))?;
        f.finish_header(out)?;
    }
    for link in &controls.links {
        write!(out, "\n@control_link {}", name(&link.name))?;
        let mut f = Props::default();
        f.add(
            "from",
            match &link.from {
                LinkSource::Declared(n) => name(n),
                LinkSource::MidiCc {
                    controller,
                    channel,
                } => format!("cc({controller}, {})", channel.get()),
            },
        );
        f.finish_header(out)?;
        for target in &link.targets {
            let mut f = Props::default();
            f.add("target", target.target.canonical_text());
            f.add("formula", target.formula);
            f.opt("amount", target.amount.as_ref().map(|v| value(lengths, v)));
            f.opt("smoothing", target.smoothing.map(|v| lengths.seconds(v)));
            let fields = f.join();
            if fields.len() + "  -> ".len() <= MAX_LINE_BYTES {
                writeln!(out, "  -> {fields}")?;
            } else {
                writeln!(out, "  -> {}", f.0.join("\n    "))?;
            }
        }
    }
    Ok(())
}

fn parameters(
    lengths: &LengthSpellings,
    out: &mut Output,
    params: &[(ParameterIdentity, Value)],
    sep: &str,
) -> fmt::Result {
    for (index, (key, val)) in params.iter().enumerate() {
        if index != 0 {
            out.write_str(", ")?;
        }
        write!(out, "{}{sep}{}", key.canonical_text(), value(lengths, val))?;
    }
    Ok(())
}

pub(super) fn preset_params(
    lengths: &LengthSpellings,
    out: &mut Output,
    params: &[(ParameterIdentity, Value)],
) -> fmt::Result {
    out.write_char('{')?;
    parameters(lengths, out, params, ": ")?;
    out.write_char('}')
}

pub(super) fn inserts(
    lengths: &LengthSpellings,
    out: &mut Output,
    effects: &[Effect],
) -> fmt::Result {
    if !effects.is_empty() {
        out.write_str("  effects:\n")?;
        chain(lengths, out, "    ", effects)?;
    }
    Ok(())
}
fn chain(
    lengths: &LengthSpellings,
    out: &mut Output,
    indent: &str,
    effects: &[Effect],
) -> fmt::Result {
    for effect in effects {
        let label = effect
            .label
            .as_ref()
            .map(|n| format!("{} | ", name(n)))
            .unwrap_or_default();
        let device = match &effect.device {
            EffectType::Plugin(id) => format!("plugin({})", quote(id)),
            other => other.token(),
        };
        write!(out, "{indent}- {label}{device}:")?;
        if !effect.attributes.is_empty() {
            out.write_char(' ')?;
            parameters(lengths, out, &effect.attributes, "=")?;
        }
        out.write_char('\n')?;
    }
    Ok(())
}

pub(super) fn preset(
    lengths: &LengthSpellings,
    out: &mut Output,
    p: &PresetDefinition,
) -> fmt::Result {
    let mut f = Props::default();
    match &p.source {
        PresetSource::Device {
            kind,
            plugin,
            program,
            file,
            root_note,
        } => {
            f.add("source", kind.token());
            f.opt("plugin", plugin.as_deref().map(quote));
            f.opt("program", *program);
            f.opt("file", file.as_deref().map(quote));
            f.opt("root_note", root_note.as_ref().map(Pitch::to_text));
            f.opt("bend_range", p.bend_range);
            write!(out, "\n@preset {}", name(&p.name))?;
            f.finish_header(out)?;
        }
        PresetSource::Kit {
            max_voices,
            pads,
            layers,
        } => {
            f.opt("max_voices", *max_voices);
            f.opt("bend_range", p.bend_range);
            write!(out, "\n@kit {}", name(&p.name))?;
            f.finish_header(out)?;
            for pad in pads {
                let mut f = Props::default();
                f.add("note", pad.note.to_text());
                f.opt("gain", pad.gain.map(level));
                f.opt("decay", pad.decay.map(|v| lengths.seconds(v)));
                f.opt("one_shot", pad.one_shot);
                f.opt("choke", pad.choke);
                write!(out, "  pad {}", name(&pad.name))?;
                f.finish_header(out)?;
            }
            for layer in layers {
                let mut f = Props::default();
                f.add("low", layer.low);
                f.add("high", layer.high);
                f.add("sample", quote(&layer.sample));
                write!(out, "  layer {}", name(&layer.pad))?;
                f.finish_header(out)?;
            }
        }
    }
    if let Some(base) = &p.create_from {
        let (kind, id) = match base {
            CreateFrom::Native(n) => ("native", n),
            CreateFrom::File(n) => ("file", n),
        };
        writeln!(out, "  create_from: {kind}({})", quote(id))?;
    }
    if let Some(path) = &p.state {
        writeln!(out, "  state: {}", quote(path))?;
    }
    if !p.params.is_empty() {
        out.write_str("  params: ")?;
        preset_params(lengths, out, &p.params)?;
        out.write_char('\n')?;
    }
    if !p.effects.is_empty() {
        out.write_str("  effects:\n")?;
        for fx in &p.effects {
            if fx.selector == OutputSelector::Main && p.effects.len() == 1 {
                chain(lengths, out, "    ", &fx.chain)?;
            } else {
                let selector = match fx.selector {
                    OutputSelector::Output(n) => n.to_string(),
                    _ => fx.selector.canonical_selector(),
                };
                writeln!(out, "    out({selector}):")?;
                chain(lengths, out, "      ", &fx.chain)?;
            }
        }
    }
    Ok(())
}
