use super::*;

pub(super) fn placement(out: &mut String, p: &Placement) {
    match &p.content {
        PlacedContent::Shared(reference) => {
            writeln!(
                out,
                "  clip: {}{}",
                name(&reference.name),
                placement_fields(p)
            )
            .unwrap();
        }
        PlacedContent::Inline(c) => clip(out, c, Some(p)),
    }
}
fn placement_fields(p: &Placement) -> String {
    let mut f = Props::default();
    f.opt("name", p.name.as_deref().map(name));
    f.opt("offset", p.offset.map(offset));
    f.opt("loop", p.loop_length.map(duration));
    f.opt("fade_in", p.fades.fade_in.map(offset));
    f.opt("fade_out", p.fades.fade_out.map(offset));
    f.opt("fade_in_curve", p.fades.fade_in_curve.map(bezier));
    f.opt("fade_out_curve", p.fades.fade_out_curve.map(bezier));
    f.opt("crossfade", p.fades.crossfade.map(offset));
    f.opt("trim", p.trim.map(level));
    f.opt("stereo_offset", p.stereo_offset.map(seconds));
    f.opt("take_group", p.take_group.as_deref().map(quote));
    f.opt("take", p.take);
    f.flag("mute", p.muted);
    let mut suffix = format!(" {}", range(&p.pass));
    if !f.0.is_empty() {
        write!(suffix, ", {}", f.join()).unwrap()
    }
    suffix
}

pub(super) fn clip(out: &mut String, c: &ClipDefinition, p: Option<&Placement>) {
    let pad = if p.is_some() { "  " } else { "" };
    let placement = p.map(placement_fields).unwrap_or_default();
    write!(out, "{pad}@clip {}{placement}", name(&c.name)).unwrap();
    let mut f = Props::default();
    match &c.content {
        ClipContent::Sample(s) => f.add("sample", quote(&s.sample)),
        ClipContent::Automation(a) => f.add("automation", a.target.canonical_text()),
        ClipContent::Instrument(_) => {}
    }
    f.opt("length", c.authored_length.map(|q| format!("{q}q")));
    f.opt("color", c.color.as_deref().map(quote));
    let pad = &format!("{pad}  ");
    match &c.content {
        ClipContent::Instrument(i) => {
            step(&mut f, i.step);
            writeln!(out, "{}", f.header()).unwrap();
            instruments(out, pad, i);
        }
        ClipContent::Sample(s) => {
            mixer::mix(&mut f, &s.mix);
            writeln!(out, "{}", f.header()).unwrap();
            sample(out, pad, s);
        }
        ClipContent::Automation(a) => {
            step(&mut f, a.step);
            f.opt("smoothing", a.smoothing.map(seconds));
            f.opt("mode", a.mode.map(|m| m.keyword()));
            f.opt("period", a.period.map(duration));
            f.opt("amount", a.amount.as_ref().map(value));
            f.flag("hold", a.hold);
            writeln!(out, "{}", f.header()).unwrap();
            for point in &a.points {
                let mut f = Props::default();
                f.opt("curve", point.curve.map(|c| c.keyword()));
                f.opt("curvature", point.curvature);
                f.opt("tension", point.tension);
                f.opt("bezier", point.bezier.map(bezier));
                writeln!(
                    out,
                    "{pad}{}{}{}",
                    position(&point.position),
                    value(&point.value),
                    f.attributes()
                )
                .unwrap();
            }
        }
    }
}
fn position(p: &Option<Position>) -> String {
    p.as_ref()
        .map(|p| format!("@{} ", p.canonical_clip_text()))
        .unwrap_or_default()
}
fn step(f: &mut Props, mode: StepMode) {
    if let StepMode::Fixed(q) = mode {
        f.add("step", format!("{q}q"))
    }
}

fn instruments(out: &mut String, pad: &str, clip: &InstrumentClip) {
    let mut outputs = clip.outputs.iter().peekable();
    let mut names = HashMap::new();
    for (index, instrument) in clip.instruments.iter().enumerate() {
        names.insert(instrument.id, name(&instrument.name));
        let mut f = Props::default();
        f.add("preset", name(&instrument.preset));
        f.opt("ch", instrument.midi_channel.map(MidiChannel::get));
        f.opt("transpose", instrument.transpose.map(interval));
        if let Some(mix) = &instrument.main_mix {
            mixer::mix(&mut f, mix)
        }
        writeln!(out, "{pad}- {}{}", name(&instrument.name), f.header()).unwrap();
        for event in &instrument.events {
            write!(out, "{pad}  {}", position(&event.position)).unwrap();
            match &event.kind {
                EventKind::Controller(k) => serializer::write_controller(k, out),
                EventKind::Rest { duration } => {
                    out.push_str("rest");
                    if let Some(q) = duration {
                        write!(out, " {q}q").unwrap()
                    }
                }
                EventKind::Notes {
                    pitches,
                    performance,
                } => play(
                    out,
                    pitches.iter().map(Pitch::to_text).collect(),
                    performance,
                ),
                EventKind::Hits { pads, performance } => play(
                    out,
                    pads.iter()
                        .map(|n| {
                            if Pitch::from_text(n).is_some()
                                || matches!(n.as_str(), "rest" | "bend" | "poly" | "pressure")
                                || n.starts_with("cc")
                            {
                                quote(n)
                            } else {
                                name(n)
                            }
                        })
                        .collect(),
                    performance,
                ),
            }
            if let Some(ch) = event.channel {
                write!(out, " ch={}", ch.get()).unwrap()
            }
            out.push('\n');
        }
        // Retain interleaved port declarations across a standalone reopen.
        let next = clip.instruments.get(index + 1);
        while let Some(output) = outputs
            .next_if(|o| names.contains_key(&o.instrument) && next.is_none_or(|n| o.id.0 < n.id.0))
        {
            let mut f = Props::default();
            mixer::mix(&mut f, &output.mix);
            writeln!(
                out,
                "{pad}- {}.{}{}",
                names[&output.instrument],
                output.selector.canonical_selector(),
                f.header()
            )
            .unwrap();
        }
    }
}
fn play(out: &mut String, targets: Vec<String>, p: &Performance) {
    if let [only] = targets.as_slice() {
        out.push_str(only)
    } else {
        write!(out, "[{}]", targets.join(" ")).unwrap()
    }
    if let Some(q) = p.duration {
        write!(out, " {q}q").unwrap()
    }
    if let Some(d) = &p.dynamics {
        write!(out, " {}", serializer::format_dynamics(d)).unwrap()
    }
    let mut f = Props::default();
    f.opt("v", p.velocity);
    f.opt("articulation", p.articulation.as_deref().map(name));
    f.opt("bend", p.bend.as_ref().map(value));
    if !p.expression.is_empty() {
        let expr = p
            .expression
            .iter()
            .map(|e| {
                let to =
                    e.to.as_ref()
                        .map(|v| format!("->{}", value(v)))
                        .unwrap_or_default();
                format!("{}: {}{to}", name(&e.parameter), value(&e.from))
            })
            .collect::<Vec<_>>()
            .join(", ");
        f.add("expression", format!("{{{expr}}}"));
    }
    out.push_str(&f.attributes())
}

fn sample(out: &mut String, pad: &str, s: &SampleClip) {
    let mut f = Props::default();
    if let Some(r) = &s.source_range {
        f.add(
            "source_range",
            format!("[{} - {}]", seconds(r.start), seconds(r.end)),
        )
    }
    f.opt("gain", s.gain.map(level));
    f.opt("invert", s.invert);
    f.opt("reverse", s.reverse);
    f.opt("speed", s.speed);
    f.opt("stretch", s.stretch);
    f.opt("keep_pitch", s.keep_pitch);
    f.opt("tempo_follow", s.tempo_follow);
    f.opt("source_tempo", s.source_tempo);
    f.opt("pitch", s.pitch.map(interval));
    f.opt("formant", s.formant);
    f.opt("preserve_formants", s.preserve_formants);
    f.opt("bypass_processing", s.bypass_processing);
    for field in f.0 {
        writeln!(out, "{pad}{field}").unwrap()
    }
    for w in &s.warp {
        writeln!(
            out,
            "{pad}warp: {} -> {}",
            seconds(w.source),
            seconds(w.destination)
        )
        .unwrap()
    }
    if !s.gain_envelope.is_empty() {
        writeln!(out, "{pad}gain_envelope:").unwrap();
        for point in &s.gain_envelope {
            writeln!(out, "{pad}  @{} {}", seconds(point.at), level(point.level)).unwrap()
        }
    }
    if let Some(t) = &s.tune {
        let mut f = Props::default();
        f.opt(
            "scale",
            t.scale.as_ref().map(|scale| match scale {
                Scale::Inherit => "inherit".into(),
                Scale::Key(key) => serializer::format_key(key),
            }),
        );
        f.opt("snap", t.snap.map(|s| s.as_str()));
        f.opt("reference", t.reference.as_deref().map(name));
        f.opt("cap", t.cap.map(|n| format!("{n}ct")));
        f.opt("window", t.window.map(|n| format!("{n}ct")));
        f.opt("max_move", t.max_move.map(seconds));
        settings(&mut f, &t.settings);
        writeln!(out, "{pad}tune:{}", f.header()).unwrap();
        for note in &t.notes {
            let mut f = Props::default();
            settings(&mut f, &note.settings);
            f.opt("start", note.start.map(seconds));
            f.opt("length", note.length);
            f.opt("bypass", note.bypass);
            let target = note
                .target
                .as_ref()
                .map(|t| format!(" {}", serializer::format_vocal_target(t)))
                .unwrap_or_default();
            writeln!(
                out,
                "{pad}  @{}{target}{}",
                seconds(note.at),
                f.attributes()
            )
            .unwrap();
        }
    }
    for h in &s.harmonies {
        let mut f = Props::default();
        f.add("interval", h.interval);
        f.opt("vol", h.vol.map(level));
        f.opt("pan", h.pan);
        writeln!(out, "{pad}harmony:{}", f.header()).unwrap();
    }
}
fn settings(f: &mut Props, s: &TuneSettings) {
    f.opt("amount", s.amount.map(|v| format!("{v}%")));
    f.opt("retune", s.retune.map(seconds));
    f.opt("formant", s.formant.map(|v| format!("{v}ct")));
    f.opt("vibrato", s.vibrato.map(|v| v.as_str()));
}
