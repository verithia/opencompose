use super::*;

pub(super) fn placement(lengths: &LengthSpellings, out: &mut Output, p: &Placement) -> fmt::Result {
    let symbol = match &p.content {
        PlacedContent::Shared(reference) => &reference.name,
        PlacedContent::Inline(_) => {
            out.expected = Some("a placement referencing a top-level clip");
            return Err(fmt::Error);
        }
    };
    writeln!(
        out,
        "  clip: {}{}",
        name(symbol),
        placement_fields(lengths, p)
    )
}
fn placement_fields(lengths: &LengthSpellings, p: &Placement) -> String {
    let mut f = Props::default();
    f.opt("name", p.name.as_deref().map(name));
    f.opt("offset", p.offset.map(|v| offset(lengths, v)));
    f.opt("loop", p.loop_length.map(|v| duration(lengths, v)));
    f.opt("fade_in", p.fades.fade_in.map(|v| offset(lengths, v)));
    f.opt("fade_out", p.fades.fade_out.map(|v| offset(lengths, v)));
    f.opt("fade_in_curve", p.fades.fade_in_curve.map(bezier));
    f.opt("fade_out_curve", p.fades.fade_out_curve.map(bezier));
    f.opt("crossfade", p.fades.crossfade.map(|v| offset(lengths, v)));
    f.opt("trim", p.trim.map(level));
    f.opt(
        "stereo_offset",
        p.stereo_offset.map(|v| lengths.signed_seconds(v)),
    );
    f.opt("take_group", p.take_group.as_deref().map(quote));
    f.opt("take", p.take);
    f.flag("mute", p.muted);
    let mut suffix = format!(" {}", range(&p.pass));
    if !f.0.is_empty() {
        write!(suffix, ", {}", f.join()).unwrap()
    }
    suffix
}

pub(super) fn clip(lengths: &LengthSpellings, out: &mut Output, c: &ClipDefinition) -> fmt::Result {
    clip_with_points(lengths, out, c, true)
}

pub(super) fn clip_with_points(
    lengths: &LengthSpellings,
    out: &mut Output,
    c: &ClipDefinition,
    points: bool,
) -> fmt::Result {
    write!(out, "@clip {}", name(&c.name))?;
    let mut f = Props::default();
    match &c.content {
        ClipContent::Sample(s) => f.add("sample", quote(&s.sample)),
        ClipContent::Automation(a) => f.add("automation", a.target.canonical_text()),
        ClipContent::Instrument(_) => {}
    }
    f.opt("length", c.authored_length.map(|q| lengths.musical(q)));
    f.opt("color", c.color.as_deref().map(quote));
    let pad = "  ";
    match &c.content {
        ClipContent::Instrument(i) => {
            if i.step != StepMode::Follow {
                out.expected = Some(super::super::syntax::EVENT_STEP);
                return Err(fmt::Error);
            }
            f.finish_header(out)?;
            instruments(lengths, out, pad, i)?;
        }
        ClipContent::Sample(s) => {
            mixer::mix(&mut f, &s.mix);
            f.finish_header(out)?;
            sample(lengths, out, pad, s)?;
        }
        ClipContent::Automation(a) => {
            if a.step != StepMode::Follow {
                out.expected = Some(super::super::syntax::EVENT_STEP);
                return Err(fmt::Error);
            }
            f.opt(
                "receiver",
                a.receiver.as_ref().map(|r| quote(&r.canonical_selector())),
            );
            f.opt("smoothing", a.smoothing.map(|v| lengths.seconds(v)));
            f.opt("mode", a.mode.map(|m| m.keyword()));
            if let Some(lfo) = a.lfo {
                modulation(&mut f, lengths, lfo);
            }
            f.opt("amount", a.amount.as_ref().map(|v| value(lengths, v)));
            f.flag("hold", a.hold);
            if let Some(mapping) = &a.value_mapping {
                f.0.push(serializer::format_automation_mapping(mapping));
            }
            f.finish_header(out)?;
            if points {
                for point in &a.points {
                    automation_line(lengths, out, pad, point)?;
                }
            }
        }
    }
    Ok(())
}
pub(super) fn automation_line(
    lengths: &LengthSpellings,
    out: &mut Output,
    pad: &str,
    point: &AutomationPoint,
) -> fmt::Result {
    out.write_str(pad)?;
    automation_point(lengths, out, point)?;
    writeln!(out)
}

pub(super) fn automation_point(
    lengths: &LengthSpellings,
    out: &mut Output,
    point: &AutomationPoint,
) -> fmt::Result {
    let mut f = Props::default();
    f.opt("curve", point.curve.map(|c| c.keyword()));
    f.opt("curvature", point.curvature);
    f.opt("tension", point.tension);
    f.opt("bezier", point.bezier.map(bezier));
    position(out, &point.position)?;
    write!(out, "{}{}", value(lengths, &point.value), f.attributes())
}

fn position(out: &mut Output, p: &Option<Position>) -> fmt::Result {
    let Some(p) = p else {
        out.expected = Some(super::super::syntax::EVENT_POSITION);
        return Err(fmt::Error);
    };
    write!(out, "@{} ", p.canonical_clip_text())
}

fn instruments(
    lengths: &LengthSpellings,
    out: &mut Output,
    pad: &str,
    clip: &InstrumentClip,
) -> fmt::Result {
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
        write!(out, "{pad}- {}", name(&instrument.name))?;
        f.finish_header(out)?;
        for event in &instrument.events {
            write!(out, "{pad}  ")?;
            position(out, &event.position)?;
            match &event.kind {
                EventKind::Controller(k) => {
                    let mut message = String::new();
                    serializer::write_controller(k, &mut message);
                    out.write_str(&message)?;
                }
                EventKind::Rest { duration } => {
                    out.write_str("rest")?;
                    if let Some(q) = duration {
                        write!(out, " {}", lengths.event(*q))?;
                    }
                }
                EventKind::Notes {
                    pitches,
                    performance,
                } => play(
                    lengths,
                    out,
                    pitches.iter().map(Pitch::to_text).collect(),
                    performance,
                )?,
                EventKind::Hits { pads, performance } => play(
                    lengths,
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
                )?,
            }
            if let Some(ch) = event.channel {
                write!(out, " ch={}", ch.get())?;
            }
            out.write_char('\n')?;
        }
        // Retain interleaved port declarations across a standalone reopen.
        let next = clip.instruments.get(index + 1);
        while let Some(output) = outputs
            .next_if(|o| names.contains_key(&o.instrument) && next.is_none_or(|n| o.id.0 < n.id.0))
        {
            let mut f = Props::default();
            mixer::mix(&mut f, &output.mix);
            write!(
                out,
                "{pad}- {}.{}",
                names[&output.instrument],
                output.selector.canonical_selector()
            )?;
            f.finish_header(out)?;
        }
    }
    Ok(())
}
fn play(
    lengths: &LengthSpellings,
    out: &mut Output,
    targets: Vec<String>,
    p: &Performance,
) -> fmt::Result {
    if let [only] = targets.as_slice() {
        out.write_str(only)?;
    } else {
        write!(out, "[{}]", targets.join(" "))?;
    }
    if let Some(q) = p.duration {
        write!(out, " {}", lengths.event(q))?;
    }
    if let Some(d) = &p.dynamics {
        write!(out, " {}", serializer::format_dynamics(d))?;
    }
    let mut f = Props::default();
    f.opt("v", p.velocity);
    f.opt("articulation", p.articulation.as_deref().map(name));
    f.opt("bend", p.bend.as_ref().map(|v| value(lengths, v)));
    if !p.expression.is_empty() {
        let expr = p
            .expression
            .iter()
            .map(|e| {
                let to =
                    e.to.as_ref()
                        .map(|v| format!("->{}", value(lengths, v)))
                        .unwrap_or_default();
                format!("{}: {}{to}", name(&e.parameter), value(lengths, &e.from))
            })
            .collect::<Vec<_>>()
            .join(", ");
        f.add("expression", format!("{{{expr}}}"));
    }
    out.write_str(&f.attributes())?;
    Ok(())
}

fn sample(lengths: &LengthSpellings, out: &mut Output, pad: &str, s: &SampleClip) -> fmt::Result {
    let mut f = Props::default();
    if let Some(r) = &s.source_range {
        f.add(
            "source_range",
            format!(
                "[{} - {}]",
                lengths.seconds(r.start),
                lengths.seconds(r.end)
            ),
        )
    }
    if s.stereo_balance {
        f.add("pan_law", "balance");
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
        writeln!(out, "{pad}{field}")?;
    }
    for w in &s.warp {
        writeln!(
            out,
            "{pad}warp: {} -> {}",
            lengths.seconds(w.source),
            lengths.seconds(w.destination)
        )?;
    }
    if !s.gain_envelope.is_empty() {
        writeln!(out, "{pad}gain_envelope:")?;
        for point in &s.gain_envelope {
            writeln!(
                out,
                "{pad}  @{} {}",
                lengths.seconds(point.at),
                level(point.level)
            )?;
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
        f.opt("max_move", t.max_move.map(|v| lengths.seconds(v)));
        settings(lengths, &mut f, &t.settings);
        write!(out, "{pad}tune:")?;
        f.finish_header(out)?;
        for note in &t.notes {
            let mut f = Props::default();
            settings(lengths, &mut f, &note.settings);
            f.opt("start", note.start.map(|v| lengths.signed_seconds(v)));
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
                lengths.seconds(note.at),
                f.attributes()
            )?;
        }
    }
    for h in &s.harmonies {
        let mut f = Props::default();
        f.add("interval", h.interval);
        f.opt("vol", h.vol.map(level));
        f.opt("pan", h.pan);
        write!(out, "{pad}harmony:")?;
        f.finish_header(out)?;
    }
    Ok(())
}
fn settings(lengths: &LengthSpellings, f: &mut Props, s: &TuneSettings) {
    f.opt("amount", s.amount.map(|v| format!("{v}%")));
    f.opt("retune", s.retune.map(|v| lengths.seconds(v)));
    f.opt("formant", s.formant.map(|v| format!("{v}ct")));
    f.opt("vibrato", s.vibrato.map(|v| v.as_str()));
}

fn modulation(f: &mut Props, lengths: &LengthSpellings, lfo: Lfo) {
    match lfo.speed {
        LfoSpeed::Hertz(hz) => f.add("rate", format!("{hz}Hz")),
        LfoSpeed::Period(q) => f.add("period", lengths.musical(q)),
    }
    f.opt(
        "phase",
        lfo.phase_degrees
            .map(|d| format!("{}deg", d.to_plain_string())),
    );
    f.opt(
        "clock",
        lfo.clock.map(|c| match c {
            LfoClock::Free => "free",
            LfoClock::Transport => "transport",
        }),
    );
    f.opt(
        "retrigger",
        lfo.retrigger.map(|r| match r {
            LfoRetrigger::Off => "off",
            LfoRetrigger::Note => "note",
            LfoRetrigger::Transport => "transport",
        }),
    );
    if let Some(policy) = lfo.random {
        let (kind, seed) = match policy {
            LfoRandom::Fixed { seed } => ("fixed", seed),
            LfoRandom::Occurrence { seed } => ("occurrence", seed),
        };
        f.add("random", kind);
        f.add("seed", seed);
    }
}
