//! A single score track and preset per logical instrument keep source
//! allocation, patch lookup and cache identity aligned.
use super::*;
use crate::{ast::ParamValue, controller::BendInterval};
use contributions::{ExportScore, NoteOrigin, PassId, Performance, Source};

mod control_links;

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

fn definition_detector_targets<'a>(
    content: &'a ClipContent,
    targets: &mut BTreeMap<(&'a str, &'a str), bool>,
) {
    match content {
        ClipContent::Instrument(content) => {
            for mix in content
                .instruments
                .iter()
                .filter_map(|part| part.main_mix.as_ref())
            {
                detector_targets(mix, targets);
            }
            for output in &content.outputs {
                detector_targets(&output.mix, targets);
            }
        }
        ClipContent::Sample(sample) => detector_targets(&sample.mix, targets),
        ClipContent::Automation(_) => {}
    }
}

impl Project {
    /// Capture the actual authored preset, including an unplaced preset's
    /// inserts. The playback score names voices per performance and keeps
    /// their routed effects separately.
    pub fn portable_synth_preset(
        &self,
        name: &str,
    ) -> std::result::Result<score::PresetDef, String> {
        crate::version::resolve(self.version.as_deref()).map_err(|error| error.to_string())?;
        let definition = self
            .presets
            .iter()
            .find(|preset| preset.name == name)
            .ok_or_else(|| format!("Preset '{name}' was not found"))?;
        if !matches!(
            &definition.source,
            PresetSource::Device {
                kind: DeviceKind::Builtin,
                plugin: Some(plugin),
                ..
            } if plugin == oc_device_schema::synth::SYNTH_PLUGIN_ID
        ) {
            return Err(format!("Preset '{name}' is not an OpenSynth patch"));
        }
        let mut chains = definition
            .effects
            .iter()
            .filter(|out| !out.chain.is_empty());
        let main = chains.next();
        if main.is_some_and(|out| !out.selector.is_main_port()) || chains.next().is_some() {
            return Err(format!(
                "Preset '{name}' uses output-specific inserts. Move its inserts to the main output before sharing the patch."
            ));
        }
        if main.is_some() {
            let mut detectors = BTreeMap::new();
            for bus in &self.buses {
                detector_targets(&bus.mix, &mut detectors);
            }
            let mut uses = BTreeSet::new();
            for clip in self.definitions() {
                definition_detector_targets(&clip.content, &mut detectors);
                if let ClipContent::Instrument(content) = &clip.content {
                    uses.extend(
                        content
                            .instruments
                            .iter()
                            .filter(|part| part.preset == name)
                            .map(|part| (clip.name.as_str(), part.name.as_str())),
                    );
                }
            }
            if let Some((clip, _)) = detectors.keys().find(|target| uses.contains(*target)) {
                return Err(format!(
                    "Preset '{name}' uses a project sidechain into clip '{clip}'. Remove the sidechain route or use the insert's internal detector before sharing the patch."
                ));
            }
        }
        let limits = crate::source_map::SourceLimits::default();
        let mut budget = Budget {
            work: limits.max_index_entries,
            payload: limits.document.max_decoded_bytes,
        };
        let contextual = |error| format!("Cannot capture OpenSynth preset '{name}': {error}");
        let mut captured =
            preset(name, definition, ScorePurpose::Playback, &mut budget).map_err(contextual)?;
        if let Some(main) = main {
            captured.effects = mixer::effects(&main.chain, &mut budget).map_err(contextual)?;
        }
        Ok(captured)
    }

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
    /// Distinct clip owners with at least one unmuted placement on an
    /// unmuted row. This does not prune by output gain or bus topology.
    pub fn unmuted_clip_ids(&self) -> std::collections::HashSet<ClipId> {
        self.tracks
            .iter()
            .filter(|row| !row.muted)
            .flat_map(|row| row.placements.iter().filter(|placement| !placement.muted))
            .filter_map(|placement| match &placement.content {
                PlacedContent::Inline(clip) => Some(clip.id),
                PlacedContent::Shared(reference) => reference.id,
            })
            .collect()
    }

    /// Build only the native presets needed to bind authored output names.
    /// Each reusable preset is inspected once for the current projection.
    pub fn native_output_probes(&self) -> Result<Vec<(PresetId, score::PresetDef)>> {
        self.output_probes_for(None, None)
    }

    /// A named audition can need a native inventory even when all routes
    /// in the document use numbers. Probe only the additional requested owner.
    pub fn output_probes_for(
        &self,
        instruments: Option<&BTreeSet<InstrumentId>>,
        named_tap: Option<InstrumentId>,
    ) -> Result<Vec<(PresetId, score::PresetDef)>> {
        // Only these device types can require a named port probe. Avoid
        // reconstructing the placement and detector sets for built-in projects.
        let native = |def: &PresetDefinition| {
            matches!(
                def.source,
                PresetSource::Device {
                    kind: DeviceKind::Clap | DeviceKind::Vst3,
                    ..
                }
            )
        };
        if !self.presets.iter().any(|def| native(def)) {
            return Ok(Vec::new());
        }
        let active = self.unmuted_clip_ids();
        let mut detectors = BTreeMap::new();
        let mut clip_targets = BTreeSet::new();
        let mut preset_targets = BTreeSet::new();
        for bus in &self.buses {
            detector_targets(&bus.mix, &mut detectors);
        }
        for clip in self.definitions().filter(|clip| active.contains(&clip.id)) {
            definition_detector_targets(&clip.content, &mut detectors);
            let ClipContent::Automation(lane) = &clip.content else {
                continue;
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
                if native(def)
                    && (named_tap == Some(part.id)
                        || configured.contains(&part.id)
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
        self.lower_projected_with_contributions(ScorePurpose::FullPerformance, capabilities)
    }

    /// Keep source note identities for the actual playback projection.
    pub fn lower_playback_with_contributions(
        &self,
        capabilities: &validation::Capabilities,
    ) -> Result<ExportScore> {
        self.lower_projected_with_contributions(ScorePurpose::Playback, capabilities)
    }

    fn lower_projected_with_contributions(
        &self,
        purpose: ScorePurpose,
        capabilities: &validation::Capabilities,
    ) -> Result<ExportScore> {
        let mut contributions = ContributionMap::default();
        let score = self.checked_for_lowering()?.project_score(
            purpose,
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
        crate::version::resolve(project.version.as_deref())?;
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
            if !plan.placement_processing.placements.is_empty() {
                return Err(LowerError::PlacementProcessing(plan.placement_processing));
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
            if let Some(windows) = passes.get_mut(&occurrence.placement.id) {
                crate::probe::record(crate::probe::Stage::InstrumentWindow);
                windows.push(occurrence);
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
                        passes: windows.len(),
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
            let samples = media::samples(
                &mut plan,
                &mut output,
                &clock,
                contributions.as_deref_mut(),
                preview,
            )?;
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
        if purpose != ScorePurpose::Midi {
            control_links::project(
                &project.controls.links,
                &nodes,
                &mut output,
                &mut plan.budget,
            )?;
        }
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
                reads: fill.as_deref_mut().map(|fill| &mut fill.automation),
            },
        )?;
        for (i, instance) in plan.instances.values().enumerate() {
            let track = &mut output.tracks[i];
            sustain::check_automation(track, instance)?;
            let fragment = fill
                .as_ref()
                .and_then(|f| f.next.get(&instance.id))
                .map(AsRef::as_ref);
            track.phrases[0].identified_notes = ownership::check(
                track,
                &output.presets[i],
                instance,
                mpe,
                fragment,
                &clock.0,
                purpose,
            )?;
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
        Value::Seconds(t) => ParamValue::Time(t.to_f64()),
        Value::Semitones(n) => BendInterval::from_semitones(*n).point(),
        Value::Cents(n) => BendInterval::from_cents(*n).point(),
        Value::Bool(b) => ParamValue::Bool(*b),
        Value::Symbol(s) | Value::Text(s) => ParamValue::String(s.clone()),
        Value::Array(items) => ParamValue::Array(items.clone()),
        _ => v
            .scalar()
            .ok_or_else(|| gap("parameter", PlaybackGap::ParameterValue))?,
    })
}

pub(super) fn params(
    values: &[(ParameterIdentity, Value)],
    budget: &mut Budget,
) -> Result<Vec<(String, ParamValue)>> {
    device_params(values, budget, None, false)
}

fn device_params(
    values: &[(ParameterIdentity, Value)],
    budget: &mut Budget,
    plugin: Option<&str>,
    declares_synth_patch: bool,
) -> Result<Vec<(String, ParamValue)>> {
    budget.charge(values.len())?;
    let is_open_synth = plugin == Some(oc_device_schema::synth::SYNTH_PLUGIN_ID);
    let fx_slots = if is_open_synth {
        synth_control::resolve_fx_slot_types(values)
    } else {
        [None; 16]
    };
    values
        .iter()
        .map(|(k, v)| {
            if k.is_hosted() {
                return Err(gap(k.canonical_text(), PlaybackGap::ParameterValue));
            }
            let mut key = k.canonical_text();
            if is_open_synth {
                synth_control::bind(&mut key);
            }
            budget.payload(key.len())?;
            if let Value::Text(text) | Value::Symbol(text) = v {
                budget.payload(text.len())?;
            } else if let Value::Array(items) = v {
                budget.payload(items.len())?;
            }
            let control = if is_open_synth {
                synth_control::SynthControl::for_preset_param(&key, &fx_slots)
            } else {
                None
            };
            // When an OpenSynth preset inherits its rack from an external state
            // file (`open_synth_state_file`, `state:`, `create_from:`, etc.),
            // keep dimensioned `fx.<slot>.<field>` overrides typed so the patch
            // loader resolves units against the state file's concrete slot type.
            let deferred_fx = if is_open_synth && declares_synth_patch && control.is_none() {
                synth_control::SynthControl::accepts_deferred_fx_assignment(&key, v, &fx_slots)
            } else {
                None
            };
            let param = match deferred_fx {
                Some(true) => value(v)?,
                Some(false) => return Err(gap(&key, PlaybackGap::ParameterValue)),
                None if is_open_synth
                    && matches!(v, Value::Text(_) | Value::Symbol(_))
                    && let Some(n) = control.as_ref().and_then(|c| c.native(v)) =>
                {
                    ParamValue::Number(n)
                }
                None if is_open_synth
                    && !matches!(v, Value::Text(_) | Value::Symbol(_) | Value::Array(_))
                    && (control.is_some() || !matches!(v, Value::Number(_) | Value::Bool(_))) =>
                {
                    let native = control
                        .as_ref()
                        .and_then(|c| c.native(v))
                        .ok_or_else(|| gap(&key, PlaybackGap::ParameterValue))?;
                    ParamValue::Number(native)
                }
                None => value(v)?,
            };
            Ok((key, param))
        })
        .collect()
}

impl PresetDefinition {
    /// Resolve one definition's parameter values in playback coordinates.
    /// The caller does not need to prepare the project or load patch assets.
    pub fn playback_parameters(&self) -> Result<Vec<(String, ParamValue)>> {
        let plugin = match &self.source {
            PresetSource::Device { plugin, .. } => plugin.as_deref(),
            PresetSource::Kit { .. } => None,
        };
        device_params(
            &self.params,
            &mut control_discovery_budget(),
            plugin,
            self.declares_synth_patch(),
        )
    }
}

impl Effect {
    /// Read a single insert using the same parameter and bypass mapping as playback.
    pub fn playback_definition(&self) -> Result<score::Effect> {
        let mut definitions =
            mixer::effects(std::slice::from_ref(self), &mut control_discovery_budget())?;
        definitions.pop().ok_or(LowerError::InvalidProject)
    }
}

fn control_discovery_budget() -> Budget {
    let limits = crate::source_map::SourceLimits::default();
    Budget {
        work: limits.max_index_entries,
        payload: limits.document.max_decoded_bytes,
    }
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
    let parameters = device_params(
        &p.params,
        budget,
        p.source
            .is_open_synth()
            .then_some(oc_device_schema::synth::SYNTH_PLUGIN_ID),
        p.declares_synth_patch(),
    )?;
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
        identified_notes: Default::default(),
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
        for (member, pitch) in pitches.iter().enumerate() {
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
                    member,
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
        let row = map
            .placements()
            .get(&instance.id.placement)
            .ok_or(LowerError::InvalidProject)?
            .row;
        map.sources.push(Source {
            row,
            detector_only: false,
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
mod tests;
