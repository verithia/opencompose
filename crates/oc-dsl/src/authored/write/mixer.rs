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

pub(super) fn controls(lengths: &LengthSpellings, out: &mut String, controls: &ControlDefinitions) {
    for source in &controls.sources {
        let mut f = Props::default();
        f.add("from", source.from.canonical_text());
        f.opt("attack", source.attack.map(|v| lengths.seconds(v)));
        f.opt("release", source.release.map(|v| lengths.seconds(v)));
        writeln!(
            out,
            "\n@control_source {}{}",
            name(&source.name),
            f.header()
        )
        .unwrap();
    }
    for link in &controls.links {
        writeln!(
            out,
            "\n@control_link {} | from: {}",
            name(&link.name),
            match &link.from {
                LinkSource::Declared(n) => name(n),
                LinkSource::MidiCc {
                    controller,
                    channel,
                } => format!("cc({controller}, {})", channel.get()),
            }
        )
        .unwrap();
        for target in &link.targets {
            let mut f = Props::default();
            f.add("target", target.target.canonical_text());
            f.add("formula", target.formula);
            f.opt("amount", target.amount.as_ref().map(|v| value(lengths, v)));
            f.opt("smoothing", target.smoothing.map(|v| lengths.seconds(v)));
            writeln!(out, "  -> {}", f.join()).unwrap();
        }
    }
}

fn parameters(
    lengths: &LengthSpellings,
    params: &[(ParameterIdentity, Value)],
    sep: &str,
) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{}{sep}{}", k.canonical_text(), value(lengths, v)))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn inserts(lengths: &LengthSpellings, out: &mut String, effects: &[Effect]) {
    if !effects.is_empty() {
        out.push_str("  effects:\n");
        chain(lengths, out, "    ", effects);
    }
}
fn chain(lengths: &LengthSpellings, out: &mut String, indent: &str, effects: &[Effect]) {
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
        write!(out, "{indent}- {label}{device}:").unwrap();
        if !effect.attributes.is_empty() {
            write!(out, " {}", parameters(lengths, &effect.attributes, "=")).unwrap()
        }
        out.push('\n');
    }
}

pub(super) fn preset(lengths: &LengthSpellings, out: &mut String, p: &PresetDefinition) {
    let mut f = Props::default();
    match &p.source {
        PresetSource::Device {
            kind,
            plugin,
            program,
            file,
            root_note,
        } => {
            f.add(
                "source",
                match kind {
                    DeviceKind::Builtin => "builtin",
                    DeviceKind::Sample => "sample",
                    DeviceKind::Soundfont => "soundfont",
                    DeviceKind::Vst3 => "vst3",
                    DeviceKind::Vst2 => "vst2",
                    DeviceKind::Clap => "clap",
                    DeviceKind::Au => "au",
                    DeviceKind::Lv2 => "lv2",
                },
            );
            f.opt("plugin", plugin.as_deref().map(quote));
            f.opt("program", *program);
            f.opt("file", file.as_deref().map(quote));
            f.opt("root_note", root_note.as_ref().map(Pitch::to_text));
            f.opt("bend_range", p.bend_range);
            writeln!(out, "\n@preset {}{}", name(&p.name), f.header()).unwrap();
        }
        PresetSource::Kit {
            max_voices,
            pads,
            layers,
        } => {
            f.opt("max_voices", *max_voices);
            f.opt("bend_range", p.bend_range);
            writeln!(out, "\n@kit {}{}", name(&p.name), f.header()).unwrap();
            for pad in pads {
                let mut f = Props::default();
                f.add("note", pad.note.to_text());
                f.opt("gain", pad.gain.map(level));
                f.opt("decay", pad.decay.map(|v| lengths.seconds(v)));
                f.opt("one_shot", pad.one_shot);
                f.opt("choke", pad.choke);
                writeln!(out, "  pad {}{}", name(&pad.name), f.header()).unwrap();
            }
            for layer in layers {
                writeln!(
                    out,
                    "  layer {} | low: {}, high: {}, sample: {}",
                    name(&layer.pad),
                    layer.low,
                    layer.high,
                    quote(&layer.sample)
                )
                .unwrap();
            }
        }
    }
    if let Some(base) = &p.create_from {
        let (kind, id) = match base {
            CreateFrom::Native(n) => ("native", n),
            CreateFrom::File(n) => ("file", n),
        };
        writeln!(out, "  create_from: {kind}({})", quote(id)).unwrap();
    }
    if let Some(path) = &p.state {
        writeln!(out, "  state: {}", quote(path)).unwrap()
    }
    if !p.params.is_empty() {
        writeln!(
            out,
            "  params: {{{}}}",
            parameters(lengths, &p.params, ": ")
        )
        .unwrap()
    }
    if !p.effects.is_empty() {
        out.push_str("  effects:\n");
        for fx in &p.effects {
            if fx.selector == OutputSelector::Main && p.effects.len() == 1 {
                chain(lengths, out, "    ", &fx.chain);
            } else {
                let selector = match fx.selector {
                    OutputSelector::Output(n) => n.to_string(),
                    _ => fx.selector.canonical_selector(),
                };
                writeln!(out, "    out({selector}):").unwrap();
                chain(lengths, out, "      ", &fx.chain);
            }
        }
    }
}
