//! A single score track and preset per logical instrument keep source
//! allocation, patch lookup and cache identity aligned.
use super::*;
use crate::{ast::ParamValue, controller::BendInterval};
use contributions::{ExportScore, NoteOrigin, PassId, Performance, Source};

fn detector_targets<'a>(mix: &'a OutputMix, targets: &mut BTreeMap<(&'a str, &'a str), bool>) {
    if let AuthoredRoutes::Explicit(routes) = &mix.routes {
        for route in routes {
            if let RouteDestination::Sidechain {
                owner:
                    crate::address::SidechainOwner::Clip {
                        clip,
                        instrument,
                        output,
                    },
                ..
            } = &route.destination
            {
                *targets.entry((clip, instrument)).or_default() |=
                    matches!(output, OutputSelector::Port(_));
            }
        }
    }
}

impl Project {
    /// Build an ephemeral playback score. Never serialize this projection
    /// back into the authored document.
    pub fn lower(&self) -> Result<score::Project> {
        self.checked_for_lowering()?.playback()
    }
    /// Keep disconnected voices when a consumer reads the source performance.
    pub fn lower_for(&self, purpose: ScorePurpose) -> Result<score::Project> {
        self.lower_with_capabilities(purpose, &validation::Capabilities::default())
    }
    /// Resolve outputs and detector inputs using locally available native facts.
    pub fn lower_with_capabilities(
        &self,
        purpose: ScorePurpose,
        capabilities: &validation::Capabilities,
    ) -> Result<score::Project> {
        self.checked_for_lowering()?
            .project_score(purpose, capabilities, None, None, None)
    }
    /// Build only the native presets needed to bind authored output names.
    /// Each reusable preset is inspected once for the current projection.
    pub fn native_output_probes(&self) -> Result<Vec<(PresetId, score::PresetDef)>> {
        self.output_probes_for(None)
    }

    pub(super) fn output_probes_for(
        &self,
        instruments: Option<&BTreeSet<InstrumentId>>,
    ) -> Result<Vec<(PresetId, score::PresetDef)>> {
        let mut active = BTreeSet::new();
        for row in self.tracks.iter().filter(|row| !row.muted) {
            for placement in row.placements.iter().filter(|placement| !placement.muted) {
                match &placement.content {
                    PlacedContent::Inline(clip) => {
                        active.insert(clip.id);
                    }
                    PlacedContent::Shared(reference) => {
                        active.extend(reference.id);
                    }
                }
            }
        }
        let mut detectors = BTreeMap::new();
        let mut clip_targets = BTreeSet::new();
        let mut preset_targets = BTreeSet::new();
        for bus in &self.buses {
            detector_targets(&bus.mix, &mut detectors);
        }
        for clip in self.definitions().filter(|clip| active.contains(&clip.id)) {
            let lane = match &clip.content {
                ClipContent::Instrument(content) => {
                    for part in &content.instruments {
                        if let Some(mix) = &part.main_mix {
                            detector_targets(mix, &mut detectors);
                        }
                    }
                    for output in &content.outputs {
                        detector_targets(&output.mix, &mut detectors);
                    }
                    continue;
                }
                ClipContent::Sample(sample) => {
                    detector_targets(&sample.mix, &mut detectors);
                    continue;
                }
                ClipContent::Automation(lane) => lane,
            };
            if !matches!(lane.target.output_selector(), Some(OutputSelector::Port(_))) {
                continue;
            }
            match &lane.target {
                Address::ClipOutputEffect {
                    clip, instrument, ..
                }
                | Address::ClipMix {
                    clip,
                    instrument: Some(instrument),
                    ..
                } => {
                    clip_targets.insert((clip.as_str(), instrument.as_str()));
                }
                Address::PresetOutputEffect { preset, .. } => {
                    preset_targets.insert(preset.as_str());
                }
                _ => {}
            }
        }
        let presets: BTreeMap<_, _> = self
            .presets
            .iter()
            .map(|def| (def.name.as_str(), def))
            .collect();
        let mut probes = BTreeMap::new();
        let limits = crate::source_map::SourceLimits::default();
        let mut budget = Budget {
            work: limits.max_index_entries,
            payload: limits.document.max_decoded_bytes,
        };
        for clip in self.definitions() {
            let ClipContent::Instrument(content) = &clip.content else {
                continue;
            };
            let placed = active.contains(&clip.id);
            let configured: BTreeSet<_> = content
                .outputs
                .iter()
                .filter_map(|o| {
                    matches!(o.selector, OutputSelector::Port(_)).then_some(o.instrument)
                })
                .collect();
            for part in &content.instruments {
                if instruments.is_some_and(|ids| !ids.contains(&part.id)) {
                    continue;
                }
                let Some(&def) = presets.get(part.preset.as_str()) else {
                    continue;
                };
                let target = (clip.name.as_str(), part.name.as_str());
                let detector = detectors.get(&target);
                // A live send keeps its receiver's port identity even if
                // the receiver has no active placements.
                if !placed && detector.is_none() {
                    continue;
                }
                if matches!(
                    def.source,
                    PresetSource::Device {
                        kind: DeviceKind::Clap | DeviceKind::Vst3,
                        ..
                    }
                ) && (configured.contains(&part.id)
                    || detector == Some(&true)
                    || (placed
                        && (preset_targets.contains(def.name.as_str())
                            || clip_targets.contains(&target)))
                    || def
                        .effects
                        .iter()
                        .any(|group| matches!(group.selector, OutputSelector::Port(_))))
                    && let std::collections::btree_map::Entry::Vacant(entry) = probes.entry(def.id)
                {
                    entry.insert(preset(&def.name, def, ScorePurpose::Playback, &mut budget)?);
                }
            }
        }
        Ok(probes.into_iter().collect())
    }

    /// Keep the complete source performance and record its authored owners
    /// alongside the score. Validation precedes publication of either part.
    pub fn lower_with_contributions(&self) -> Result<ExportScore> {
        self.lower_with_contributions_and_capabilities(&validation::Capabilities::default())
    }
    /// Keep export provenance when using facts captured by the native host.
    pub fn lower_with_contributions_and_capabilities(
        &self,
        capabilities: &validation::Capabilities,
    ) -> Result<ExportScore> {
        let mut contributions = ContributionMap::default();
        let score = self.checked_for_lowering()?.project_score(
            ScorePurpose::FullPerformance,
            capabilities,
            None,
            Some(&mut contributions),
            None,
        )?;
        Ok(ExportScore {
            score,
            contributions,
        })
    }
    /// Supply a prepared receiver zone when the host allocates MPE notes.
    pub fn lower_with_mpe(&self, mpe: Option<score::MpeConfig>) -> Result<score::Project> {
        self.checked_for_lowering()?.project_score(
            ScorePurpose::Playback,
            &validation::Capabilities::default(),
            mpe,
            None,
            None,
        )
    }

    /// Prepare an editor candidate and retain its validated identity watermark
    /// even when the document contains an unsupported playback feature.
    pub fn prepare_playback(&mut self) -> Result<score::Project> {
        let checked = self.checked_for_lowering()?;
        let last_id = checked.last_id;
        let score = checked.playback();
        self.identity_high_water = last_id;
        score
    }
}

impl CheckedProject<'_> {
    pub(super) fn playback(&self) -> Result<score::Project> {
        self.playback_with(None)
    }

    pub(super) fn playback_with(
        &self,
        fill: Option<&mut cache::Refill<'_>>,
    ) -> Result<score::Project> {
        self.project_score_filling(
            ScorePurpose::Playback,
            &validation::Capabilities::default(),
            None,
            None,
            None,
            fill,
        )
    }

    pub(super) fn playback_reusing(
        &self,
        previous: &LoweringCache,
    ) -> (Result<score::Project>, LoweringCache) {
        let mut fill = cache::Refill::new(previous, &self.document.clock);
        let score = self.playback_with(Some(&mut fill));
        (score, fill.finish())
    }

    pub(super) fn project_score(
        &self,
        purpose: ScorePurpose,
        capabilities: &validation::Capabilities,
        mpe: Option<score::MpeConfig>,
        contributions: Option<&mut ContributionMap>,
        preview: Option<&projection::Scope<'_>>,
    ) -> Result<score::Project> {
        self.project_score_filling(purpose, capabilities, mpe, contributions, preview, None)
    }

    fn project_score_filling(
        &self,
        purpose: ScorePurpose,
        capabilities: &validation::Capabilities,
        mpe: Option<score::MpeConfig>,
        mut contributions: Option<&mut ContributionMap>,
        preview: Option<&projection::Scope<'_>>,
        fill: Option<&mut cache::Refill<'_>>,
    ) -> Result<score::Project> {
        crate::probe::record(crate::probe::Stage::Lowering);
        let project = self.document;
        let properties = project.properties();
        let clock = Clock::new(&properties)?;
        let swing = swing::Grid::from_properties(&properties);
        // Fragments describe ordinary playback only.
        let mut fill = fill.filter(|_| {
            purpose == ScorePurpose::Playback
                && capabilities.is_unknown()
                && mpe.is_none()
                && contributions.is_none()
                && preview.is_none()
        });
        let mut plan = project.resolve_schedule(
            &clock,
            contributions.as_deref_mut(),
            preview.map(|scope| &scope.excluded),
            swing,
            fill.as_deref_mut(),
        )?;
        let mut output = score::Project {
            name: project.name.clone(),
            ocp_version: project.version.clone(),
            properties,
            presets: vec![],
            tracks: vec![],
            patterns: vec![],
            buses: vec![],
            master: None,
            sections: vec![],
            markers: vec![],
            groups: vec![],
        };
        output.properties.mpe = mpe;
        // Authored instrument phrases already carry swung timing.
        if swing.is_some() && !plan.instances.is_empty() {
            output.properties.swing = None;
        }
        if purpose != ScorePurpose::Midi {
            if let Some(s) = project.controls.sources.first() {
                return Err(gap(&s.name, PlaybackGap::ClipControlTap));
            }
            if let Some(l) = project.controls.links.first() {
                return Err(gap(&l.name, PlaybackGap::UnsupportedControlLinkTarget));
            }
        }
        // Rebuilt performances need their full windows, including rests and
        // partial passes. Cached performances already contain that timing.
        let mut passes: BTreeMap<PlacementId, Vec<&Occurrence>> = plan
            .instances
            .keys()
            .filter(|id| !plan.reused.contains_key(id))
            .map(|id| (id.placement, Vec::new()))
            .collect();
        for occurrence in &plan.occurrences {
            if matches!(occurrence.clip.content, ClipContent::Sample(_)) {
                continue;
            }
            if let Some(windows) = passes.get_mut(&occurrence.placement.id) {
                crate::probe::record(crate::probe::Stage::InstrumentWindow);
                windows.push(occurrence);
            }
            let p = occurrence.placement;
            let f = &p.fades;
            if purpose != ScorePurpose::Midi
                && (f.fade_in.is_some()
                    || f.fade_out.is_some()
                    || f.crossfade.is_some()
                    || p.trim.is_some()
                    || p.stereo_offset.is_some())
            {
                return Err(gap(&occurrence.clip.name, PlaybackGap::PlacementProcessing));
            }
        }
        for instance in plan.instances.values() {
            if let Some(fragment) = plan.reused.get(&instance.id) {
                plan.budget.charge(fragment.charge.0)?;
                plan.budget.payload(fragment.charge.1)?;
                output.presets.push(fragment.preset_def.clone());
                output.tracks.push(fragment.track.clone());
                if let Some(fill) = fill.as_deref_mut() {
                    fill.keep(instance.id, fragment);
                }
                continue;
            }
            crate::probe::record(crate::probe::Stage::Fragment);
            let before = (plan.budget.work, plan.budget.payload);
            let key = instance.name.as_str();
            output
                .presets
                .push(preset(key, instance.preset, purpose, &mut plan.budget)?);
            let windows = passes
                .get(&instance.id.placement)
                .ok_or(LowerError::InvalidProject)?;
            let end = windows
                .iter()
                .map(|w| w.window.end)
                .max()
                .ok_or(LowerError::InvalidProject)?;
            let controlled = instance
                .instrument
                .events
                .iter()
                .any(|e| matches!(e.kind, EventKind::Controller(_)));
            let mut source = track(
                key,
                instance,
                end,
                controlled,
                &mut plan.budget,
                contributions.as_deref_mut(),
            )?;
            if controlled {
                source.phrases[0].controllers =
                    sustain::project(instance, windows, &clock, &mut plan.budget, mpe)?.into();
            }
            if let Some(fill) = fill.as_deref_mut() {
                fill.store(
                    instance,
                    cache::Built {
                        preset: output
                            .presets
                            .last()
                            .cloned()
                            .ok_or(LowerError::InvalidProject)?,
                        track: source.clone(),
                        charge: (before.0 - plan.budget.work, before.1 - plan.budget.payload),
                    },
                );
            }
            output.tracks.push(source);
        }
        let catalog = routing::PortCatalog::new(project, capabilities);
        let lookup = routing::OutputLookup::new(project, &catalog, capabilities);
        let nodes = if purpose == ScorePurpose::Midi {
            mixer::Nodes::default()
        } else {
            let samples =
                media::samples(&mut plan, &mut output, &clock, contributions.as_deref_mut())?;
            mixer::project(
                project,
                &mut plan,
                &lookup,
                &mut output,
                &samples,
                purpose,
                contributions,
            )?
        };
        lanes::project(
            project,
            &mut plan,
            &mut output,
            &clock,
            lanes::Projection {
                nodes: &nodes,
                lookup: &lookup,
                capabilities,
                purpose,
                preview,
                validated: self.validated && capabilities.is_unknown(),
            },
        )?;
        for (i, instance) in plan.instances.values().enumerate() {
            let track = &output.tracks[i];
            sustain::check_automation(track, instance)?;
            let fragment = fill
                .as_ref()
                .and_then(|f| f.next.get(&instance.id))
                .map(AsRef::as_ref);
            ownership::check(track, &output.presets[i], instance, mpe, fragment)?;
        }
        match fill {
            Some(fill) => fill.validate(&output)?,
            None => crate::validate(&output).map_err(LowerError::Score)?,
        }
        Ok(output)
    }
}

pub(super) fn value(v: &Value) -> Result<ParamValue> {
    Ok(match v {
        Value::Number(n) => ParamValue::Number(*n),
        Value::Level(Level::Db(n)) | Value::TruePeak(n) => ParamValue::Db(*n),
        Value::Level(Level::Percent(n)) => ParamValue::Percentage(*n),
        Value::Hertz(n) => ParamValue::Frequency(*n),
        Value::Kilohertz(n) => ParamValue::Frequency(*n * 1000.0),
        Value::Seconds(t) => ParamValue::Time(t.to_f64()),
        Value::Semitones(n) => BendInterval::from_semitones(*n).point(),
        Value::Cents(n) => BendInterval::from_cents(*n).point(),
        Value::Bool(b) => ParamValue::Bool(*b),
        Value::Symbol(s) | Value::Text(s) => ParamValue::String(s.clone()),
        Value::Ratio(a, b) if *b > 0.0 => ParamValue::Number(a / b),
        _ => return Err(gap("parameter", PlaybackGap::ParameterValue)),
    })
}

pub(super) fn params(
    values: &[(ParameterIdentity, Value)],
    budget: &mut Budget,
) -> Result<Vec<(String, ParamValue)>> {
    device_params(values, budget, None)
}

fn device_params(
    values: &[(ParameterIdentity, Value)],
    budget: &mut Budget,
    plugin: Option<&str>,
) -> Result<Vec<(String, ParamValue)>> {
    budget.charge(values.len())?;
    values
        .iter()
        .map(|(k, v)| {
            if k.is_hosted() {
                return Err(gap(k.canonical_text(), PlaybackGap::ParameterValue));
            }
            let mut key = k.canonical_text();
            if plugin == Some(oc_device_schema::synth::SYNTH_PLUGIN_ID) {
                synth_control::bind(&mut key);
            }
            budget.payload(key.len())?;
            if let Value::Text(text) | Value::Symbol(text) = v {
                budget.payload(text.len())?;
            }
            // Preserve textual patch metadata and bare loader settings.
            let param = if plugin == Some(oc_device_schema::synth::SYNTH_PLUGIN_ID)
                && !matches!(v, Value::Text(_) | Value::Symbol(_))
                && (oc_device_schema::synth::numeric_domain(&key).is_some()
                    || !matches!(v, Value::Number(_) | Value::Bool(_)))
            {
                ParamValue::Number(patch::PatchControl::new(&key)?.native(v)?)
            } else {
                value(v)?
            };
            Ok((key, param))
        })
        .collect()
}

fn preset(
    key: &str,
    p: &PresetDefinition,
    purpose: ScorePurpose,
    budget: &mut Budget,
) -> Result<score::PresetDef> {
    // Preset, track, reference and phrase each retain the instance key.
    budget.payload(key.len() * 4)?;
    if purpose == ScorePurpose::Midi {
        let (source, plugin, program) = match &p.source {
            PresetSource::Device {
                kind,
                plugin,
                program,
                ..
            } => {
                budget.payload(plugin.as_ref().map_or(0, String::len))?;
                (Some(kind.token().into()), plugin.clone(), *program)
            }
            PresetSource::Kit { .. } => (None, None, None),
        };
        return Ok(score::PresetDef {
            name: key.into(),
            source,
            plugin,
            program,
            bend_range: p.bend_range,
            patch: None,
            file: None,
            root_note: None,
            params: vec![],
            effects: vec![],
            extends: None,
            create_from: None,
            state: None,
        });
    }
    if let Some(state) = &p.state {
        budget.payload(state.len())?;
    }
    if let Some(CreateFrom::Native(s) | CreateFrom::File(s)) = &p.create_from {
        budget.payload(s.len())?;
    }
    let PresetSource::Device {
        kind,
        plugin,
        program,
        file,
        root_note,
    } = &p.source
    else {
        return media::kit(key, p, budget);
    };
    budget
        .payload(plugin.as_ref().map_or(0, String::len) + file.as_ref().map_or(0, String::len))?;
    let parameters = device_params(&p.params, budget, plugin.as_deref())?;
    Ok(score::PresetDef {
        name: key.into(),
        source: Some(kind.token().into()),
        plugin: plugin.clone(),
        program: *program,
        patch: None,
        file: file.clone(),
        root_note: *root_note,
        params: parameters,
        effects: vec![],
        extends: None,
        create_from: p.create_from.clone(),
        state: p.state.clone(),
        bend_range: p.bend_range,
    })
}

fn track(
    key: &str,
    instance: &Instance,
    end: Rational,
    controlled: bool,
    budget: &mut Budget,
    contributions: Option<&mut ContributionMap>,
) -> Result<score::Track> {
    let entry = instance.instrument;
    let mut phrase = score::Phrase {
        name: key.into(),
        playlist_lane: None,
        // Scheduled note starts are absolute quarters, even for a first
        // placement late in the song. Keep the phrase origin at zero.
        time_range: Some(score::TimeRange {
            start: Position::from_quarters(Rational::zero()),
            end: Position::from_quarters(end),
        }),
        events: Default::default(),
        pedals: vec![],
        hairpins: vec![],
        controllers: Default::default(),
        channel: None,
    };
    let mut pad_notes = BTreeMap::new();
    if let PresetSource::Kit { pads, .. } = &instance.preset.source {
        for pad in pads {
            pad_notes.insert(pad.name.as_str(), pad.note);
        }
    }
    let mut notes = Vec::new();
    for scheduled in &instance.events {
        let (pitches, performance) = match &scheduled.event.kind {
            EventKind::Notes {
                pitches,
                performance,
            } => (std::borrow::Cow::Borrowed(pitches.as_slice()), performance),
            EventKind::Hits { pads, performance } => {
                let notes = pads
                    .iter()
                    .map(|pad| {
                        pad_notes
                            .get(pad.as_str())
                            .copied()
                            .ok_or_else(|| gap(pad, PlaybackGap::ClipSource))
                    })
                    .collect::<Result<Vec<_>>>()?;
                (std::borrow::Cow::Owned(notes), performance)
            }
            EventKind::Controller(_) => continue,
            _ => return Err(gap(instance.label(), PlaybackGap::ClipSource)),
        };
        budget.charge(pitches.len())?;
        let off = scheduled.end.ok_or(LowerError::InvalidProject)?;
        let duration = off.checked_sub(scheduled.start)?;
        // Preserve the exact onset when adding two rounded values would
        // move a key release across a simultaneous pedal change.
        let exact_start =
            controlled && scheduled.start.to_f64() + duration.to_f64() != off.to_f64();
        let available = scheduled.window_end.checked_sub(scheduled.start)?.to_f64();
        let unsupported = || gap(instance.label(), PlaybackGap::ClipExpression);
        if !performance.expression.is_empty() {
            return Err(unsupported());
        }
        let articulation = performance
            .articulation
            .as_deref()
            .map(|s| score::Articulation::from_token(s).ok_or_else(unsupported))
            .transpose()?;
        let pitch_bend = performance
            .bend
            .as_ref()
            .map(|bend| match value(bend)? {
                ParamValue::Cents(n) => Ok(n),
                _ => Err(unsupported()),
            })
            .transpose()?;
        for pitch in pitches.iter() {
            let pitch = if let Some(t) = entry.transpose {
                if t.cents.unwrap_or_default() != 0.0 || t.semitones.fract() != 0.0 {
                    return Err(unsupported());
                }
                let note =
                    f64::from(pitch.checked_to_midi().ok_or_else(unsupported)?) + t.semitones;
                if !(0.0..=f64::from(crate::midi::SEVEN_BIT_MAX)).contains(&note) {
                    return Err(unsupported());
                }
                Pitch::from_midi(note as u8).ok_or_else(unsupported)?
            } else {
                *pitch
            };
            if contributions.is_some() {
                notes.push(NoteOrigin {
                    occurrence: PassId {
                        placement: scheduled.placement,
                        pass: scheduled.pass,
                    },
                    event: scheduled.event.id,
                    channel: scheduled.channel,
                });
            }
            phrase.events.push(score::NoteEvent {
                start_beat: scheduled.start.to_f64(),
                explicit_position: true,
                position: exact_start.then(|| Box::new(Position::from_quarters(scheduled.start))),
                pitch,
                duration: score::Duration {
                    base: score::BaseDuration::Quarter,
                    dots: 0,
                    triplet: false,
                    tuplet: None,
                    ties: vec![],
                    exact: Some(Box::new(crate::units::LengthValue::new(duration, None))),
                },
                dynamics: performance.dynamics,
                velocity: performance.velocity,
                channel: scheduled.event.channel.map(MidiChannel::get),
                articulation,
                vibrato: None,
                expression: None,
                pitch_bend,
                muted: false,
                grace: false,
                text: None,
                // A legato gate can extend beyond its written duration. At
                // re-entry the previous occurrence must release first.
                modifiers: if articulation == Some(score::Articulation::Legato)
                    && duration.to_f64() * score::Articulation::LEGATO_GATE_RATIO > available
                {
                    vec![("gate_quarters".into(), ParamValue::Number(available))]
                } else {
                    vec![]
                },
            });
        }
    }
    if let Some(map) = contributions {
        map.sources.push(Source {
            clip: instance.clip.id,
            performance: Performance::Instrument {
                placement: instance.id.placement,
                id: entry.id,
                preset: instance.preset.id,
                notes,
            },
            // The mixer determines whether the main port is selected.
            main: None,
        });
    }
    let mut track = source_track(key);
    if matches!(instance.preset.source, PresetSource::Kit { .. }) {
        track.instrument = score::InstrumentPath::new("drums", "kit")
    }
    track.phrases.push(phrase);
    track.channel = Some(
        entry
            .midi_channel
            .map_or(crate::midi::DEFAULT_CHANNEL, MidiChannel::get),
    );
    Ok(track)
}
pub(super) fn source_track(key: &str) -> score::Track {
    score::Track {
        name: key.into(),
        instrument: score::InstrumentPath::new("synth", "lead"),
        preset: Some(key.into()),
        engine: None,
        mix: Default::default(),
        effects: vec![],
        phrases: vec![],
        patterns: vec![],
        inline_patterns: vec![],
        clips: Default::default(),
        gain_automation: vec![],
        engine_params: None,
        performance: None,
        channel: Some(crate::midi::DEFAULT_CHANNEL),
        output_port: None,
        output_pair: None,
        input_routes: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::{self, Stage};

    #[test]
    fn warm_trim_rebuilds_a_window_when_the_meter_distinguishes_aliased_passes() {
        use crate::authored::ops::{Boundary, Edit, Editor};

        let project = parse(concat!(
            "@project\n  time_signature: 3/4\n",
            "@preset p | source: builtin\n@clip c\n  - x | preset: p\n",
            "    @0q D4 q\n    @7/2q C4 q\n",
            "@track row\n  clip: c [1:1 - 2:1]",
        ))
        .unwrap();
        let original = Checked::new(project).unwrap().prepare();
        assert_eq!(original.score.unwrap().tracks[0].phrases[0].events.len(), 1);
        let editor = Editor::with_proof(original.project, 1, Some(&original.proof)).unwrap();
        let placement = &editor.project().tracks[0].placements[0];
        let end = Position::from_quarters(Rational::from_i128(4));
        assert_eq!(placement.pass.end, end);
        assert!(!placement.pass.end.same_spelling(&end));
        let mut gesture = editor.begin();
        gesture
            .push(Edit::TrimBoundary {
                id: placement.id,
                boundary: Boundary::End(end),
            })
            .unwrap();
        let deferred = editor
            .defer_placement(&gesture, &original.proof, 0, 0)
            .unwrap()
            .unwrap();
        deferred.validate().unwrap();
        let trimmed = deferred
            .into_validated()
            .reusing(Some(&original.proof))
            .prepare();
        let warm = trimmed.score.unwrap();
        let cold = trimmed
            .project
            .checked_for_lowering()
            .unwrap()
            .playback()
            .unwrap();
        assert_eq!(warm.tracks[0].phrases[0].events.len(), 2);
        assert_eq!(warm, cold);
    }

    #[test]
    fn warm_lowering_rebuilds_after_a_value_equal_tempo_position_moves() {
        let project = parse(concat!(
            "@project\n  time_signature: 3/4\n  tempo: 120\n    @2:1 60\n",
            "@preset p | source: builtin\n@clip c\n  - x | preset: p\n",
            "    @0q D4 q\n    @15/4q C4 q\n",
            "@track row\n  clip: c [0s - 2s]",
        ))
        .unwrap();
        let (original, cache) = project
            .checked_for_lowering()
            .unwrap()
            .playback_reusing(&LoweringCache::default());
        assert_eq!(original.unwrap().tracks[0].phrases[0].events.len(), 1);

        let mut changed = project.clone();
        changed.clock.tempo_map[0].position = Position::from_quarters(Rational::from_i128(4));
        assert_eq!(changed.clock, project.clock);
        let checked = changed.checked_for_lowering().unwrap();
        let work = probe::scope();
        let warm = checked.playback_reusing(&cache).0.unwrap();
        assert_eq!(work.work(Stage::LoweringClock), usize::from(probe::ENABLED));
        assert_eq!(work.work(Stage::InferredExtent), 0);
        assert_eq!(warm.tracks[0].phrases[0].events.len(), 2);
        assert_eq!(warm, checked.playback().unwrap());
    }

    #[test]
    fn warm_move_and_mute_collect_windows_only_for_rebuilt_performances() {
        let project = parse(concat!(
            "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
            "@clip c\n  - x | preset: p\n    @0 cc64 127\n    @1 C4 q\n    @3 cc64 0\n",
            "@clip fade | automation: clip(c).x.mix.vol, hold, length: q\n  @0 50%\n",
            "@track retained\n  clip: c [0 - 4], x32\n",
            "@track row\n  clip: c [128 - 132]\n  clip: fade [0 - 1], mute",
        ))
        .unwrap();
        let work = probe::scope();
        let original = Checked::new(project).unwrap().prepare();
        assert!(original.score.is_ok());
        assert_eq!(
            work.work(Stage::InstrumentWindow),
            33 * usize::from(probe::ENABLED)
        );
        drop(work);

        let owner = EditOwner::Track(1);
        let mut moved = original.project.clone();
        let pass = &mut moved.tracks[1].make_mut().placements[0].pass;
        pass.start = Position::from_quarters(Rational::from_i128(132));
        pass.end = Position::from_quarters(Rational::from_i128(136));
        let work = probe::scope();
        let moved = Checked::from_subtree(moved, &original.proof, owner)
            .unwrap()
            .reusing(Some(&original.proof))
            .prepare();
        let warm = moved.score.unwrap();
        assert_eq!(
            work.work(Stage::InstrumentWindow),
            usize::from(probe::ENABLED)
        );
        assert_eq!(work.work(Stage::LoweringClock), usize::from(probe::ENABLED));
        assert_eq!(work.work(Stage::AutomationTargets), 0);
        drop(work);
        assert_eq!(
            warm,
            moved
                .project
                .checked_for_lowering()
                .unwrap()
                .playback()
                .unwrap()
        );

        let mut muted = moved.project;
        let row = muted.tracks[1].make_mut();
        row.placements[0].muted = true;
        row.placements[1].muted = false;
        let work = probe::scope();
        let muted = Checked::from_subtree(muted, &moved.proof, owner)
            .unwrap()
            .reusing(Some(&moved.proof))
            .prepare();
        let warm = muted.score.unwrap();
        assert_eq!(work.work(Stage::InstrumentWindow), 0);
        assert_eq!(work.work(Stage::LoweringClock), usize::from(probe::ENABLED));
        assert_eq!(
            work.work(Stage::AutomationTargets),
            usize::from(probe::ENABLED)
        );
        drop(work);
        assert_eq!(
            warm.tracks[0].gain_automation[0].time_range.end,
            Position::from_quarters(Rational::from_i128(128)),
        );
        assert_eq!(
            warm,
            muted
                .project
                .checked_for_lowering()
                .unwrap()
                .playback()
                .unwrap()
        );
    }

    #[test]
    fn warm_lowering_shares_phrase_payloads_and_preserves_score_wire_parity() {
        let project = crate::authored::parse(concat!(
            "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
            "@clip a\n  - x | preset: p\n    @0 cc64 127\n    @1 C4 q\n    @3 cc64 0\n",
            "@track row\n  clip: a [0 - 2]",
        ))
        .unwrap();
        let checked = project.checked_for_lowering().unwrap();
        let (cold, cache) = checked.playback_reusing(&LoweringCache::default());
        let (warm, _) = checked.playback_reusing(&cache);
        let cold = cold.unwrap();
        let mut warm = warm.unwrap();
        assert_eq!(warm, checked.playback().unwrap());

        let mut exported = project.clone();
        let settings = score::ExportSettings {
            sample_rate: Some(48_000),
            ..Default::default()
        };
        exported.export = Some(settings);
        let checked = exported.checked_for_lowering().unwrap();
        let work = probe::scope();
        let refreshed = checked.playback_reusing(&cache).0.unwrap();
        assert_eq!(work.counts().fragments, 0);
        assert_eq!(refreshed.properties.export, Some(settings));
        drop(work);
        assert_eq!(refreshed, checked.playback().unwrap());
        exported.export.as_mut().unwrap().sample_rate = Some(1);
        let checked = exported.checked_for_lowering().unwrap();
        assert!(matches!(
            checked.playback_reusing(&cache).0,
            Err(LowerError::Score(_))
        ));

        let before = &cold.tracks[0].phrases[0];
        let after = &mut warm.tracks[0].phrases[0];
        assert!(!before.events.is_empty());
        assert!(!before.controllers.is_empty());
        assert_eq!(before.events.as_ptr(), after.events.as_ptr());
        assert_eq!(before.controllers.as_ptr(), after.controllers.as_ptr());

        let wire = serde_json::to_value(&*after).unwrap();
        assert!(wire["events"].is_array());
        assert!(wire["controllers"].is_array());
        let reopened: score::Phrase = serde_json::from_value(wire).unwrap();
        assert_eq!(&reopened, before);

        after.events[0].start_beat = f64::NAN;
        assert_ne!(before.events.as_ptr(), after.events.as_ptr());
        assert_ne!(after.events, after.events.clone());
        assert!(before.events[0].start_beat.is_finite());
        after.controllers[0].channel = Some(16);
        assert_ne!(before.controllers.as_ptr(), after.controllers.as_ptr());
        assert_ne!(before.controllers[0].channel, Some(16));
    }
}
