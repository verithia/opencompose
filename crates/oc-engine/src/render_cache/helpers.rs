//! Cache keys, shared-group and transport helpers.

use super::*;

/// Source buffers and window mixes share the resolved, played timeline.
/// The usual clip document already has concrete presets and no score repeats.
pub(super) fn render_timeline(project: &Project) -> Result<std::borrow::Cow<'_, Project>, String> {
    use std::borrow::Cow;
    let resolved = oc_dsl::preset::resolve_cow(project)?;
    if project.sections.is_empty() {
        Ok(resolved)
    } else {
        oc_dsl::arrangement::expand(&resolved).map(Cow::Owned)
    }
}

pub fn bounded_tail_samples(reported: u32, sample_rate: u32) -> u64 {
    let cap = u64::from(sample_rate) * u64::from(MAX_DECLARED_PLUGIN_TAIL_SECONDS);
    u64::from(reported).min(cap)
}

pub(crate) fn project_transport(
    project: &Project,
    sample_pos: u64,
    sample_rate: u32,
) -> PluginTransport {
    PluginTransport::from_project(sample_pos, sample_rate, &project.properties)
        .expect("render timing preflight must succeed")
}

/// These events can require an instrument even without an audio clip.
pub(super) fn instrument_event(event: &MidiEvent) -> bool {
    matches!(
        event.event,
        MidiMessage::NoteOn { .. } | MidiMessage::NoteOff { .. } | MidiMessage::NativeVoice(_)
    )
}

pub(super) fn group_tracks_by_preset(
    project: &Project,
    track_indices: &[usize],
) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut positions: HashMap<&str, usize> = HashMap::new();
    for &index in track_indices {
        let Some(preset) = project.tracks[index].preset.as_deref() else {
            continue;
        };
        // A reusable preset is not a shared instrument instance. Only explicit
        // multi-output routing opts tracks into a shared source; otherwise each
        // track must render its own notes, as the streaming source lanes do.
        let explicit_output = crate::source_lanes::shared_output(project, &project.tracks[index]);
        if !explicit_output {
            groups.push(vec![index]);
            continue;
        }
        if let Some(&position) = positions.get(preset) {
            groups[position].push(index);
        } else {
            positions.insert(preset, groups.len());
            groups.push(vec![index]);
        }
    }
    groups
}

fn shares_declared_plugin_output(preset: &PresetDef) -> bool {
    matches!(preset.source.as_deref(), Some("clap" | "vst2" | "vst3"))
        || is_sfizz_sample_preset(preset)
}

/// Expand a track selection so a shared multi-output plugin group is always
/// selected as a unit: one instance renders every output pair in one call.
pub(super) fn expand_shared_output_groups(project: &Project, selected: &mut Vec<usize>) {
    let external: Vec<usize> = project
        .tracks
        .iter()
        .enumerate()
        .filter_map(|(index, track)| {
            let preset = project
                .presets
                .iter()
                .find(|preset| Some(&preset.name) == track.preset.as_ref())?;
            shares_declared_plugin_output(preset).then_some(index)
        })
        .collect();
    for group in group_tracks_by_preset(project, &external) {
        if !group.iter().any(|index| selected.contains(index)) {
            continue;
        }
        for index in group {
            if !selected.contains(&index) {
                selected.push(index);
            }
        }
    }
    selected.sort_unstable();
}

/// Cache invalidation and source batching must agree on instance ownership.
pub(super) fn shared_plugin_groups(project: &Project) -> Vec<Vec<usize>> {
    let external: Vec<_> = project
        .tracks
        .iter()
        .enumerate()
        .filter_map(|(index, track)| {
            let preset_name = track.preset.as_deref()?;
            let preset = project
                .presets
                .iter()
                .find(|preset| preset.name == preset_name)?;
            (shares_declared_plugin_output(preset) || preset.source.as_deref() == Some("au"))
                .then_some(index)
        })
        .collect();
    group_tracks_by_preset(project, &external)
}

pub(super) fn propagate_shared_plugin_dirty(project: &Project, track_dirty: &mut [bool]) {
    for group in shared_plugin_groups(project) {
        if group.iter().any(|&index| track_dirty[index]) {
            for index in group {
                track_dirty[index] = true;
            }
        }
    }
}

pub(super) fn instrument_profile_for_track(
    project: &Project,
    track_index: usize,
    sample_rate: u32,
) -> InstrumentProfile {
    instrument_profile_for_track_at(project, track_index, sample_rate, None)
}

pub(super) fn instrument_profile_for_track_at(
    project: &Project,
    track_index: usize,
    sample_rate: u32,
    resource_root: Option<&Path>,
) -> InstrumentProfile {
    InstrumentProfile::from_track(
        &project.presets,
        &project.tracks[track_index],
        sample_rate,
        resource_root,
    )
}

/// Stereo pair a track reads from its instrument's declared output ports.
///
/// `plugin_output_pair` stays the absolute legacy selection; a declared port
/// selects the port's default pair, or a pair inside it when `pair:` is set.
pub fn resolve_output_pair(
    ports: &[AudioPort],
    profile: &InstrumentProfile,
    format: &str,
    preset: &str,
    track: &str,
) -> Result<usize, String> {
    let total_pairs: usize = ports.iter().map(AudioPort::pair_count).sum();
    let single_pair = ports.len() == 1 && ports[0].channels <= 2;
    let refuse = |what: &str, index: usize| {
        if single_pair {
            format!(
                "{format} preset '{preset}' exposes only the main stereo pair; track '{track}' requests output {what} {}",
                index + 1
            )
        } else {
            format!(
                "{format} preset '{preset}' declares {} output ports ({} stereo pairs); track '{track}' requests output {what} {}",
                ports.len(),
                total_pairs,
                index + 1
            )
        }
    };
    let pair = match profile.output_port() {
        Some(port) => {
            let declared = ports.get(port).ok_or_else(|| refuse("port", port))?;
            let offset = profile.output_port_pair().unwrap_or(0);
            if offset >= declared.pair_count() {
                return Err(format!(
                    "{format} preset '{preset}' port {} has {} stereo pair(s); track '{track}' requests pair {}",
                    port + 1,
                    declared.pair_count(),
                    offset + 1
                ));
            }
            declared.first_pair + offset
        }
        // Without a port, a first-class pair is absolute and takes precedence
        // over the legacy parameter, matching non-main-output admission.
        None => profile
            .output_port_pair()
            .unwrap_or_else(|| profile.output_pair()),
    };
    if pair >= total_pairs {
        return Err(refuse("pair", pair));
    }
    Ok(pair)
}

/// Resolve every track in one shared-instrument group to the pair it reads.
pub(super) fn resolve_group_pairs(
    project: &Project,
    group: &[usize],
    format: &str,
    preset: &str,
    sample_rate: u32,
    ports: &[AudioPort],
    resource_root: Option<&Path>,
) -> Result<Vec<usize>, String> {
    group
        .iter()
        .map(|&index| {
            let profile =
                instrument_profile_for_track_at(project, index, sample_rate, resource_root);
            resolve_output_pair(ports, &profile, format, preset, &project.tracks[index].name)
        })
        .collect()
}

/// Refuse a port/pair request a one-pair host cannot serve, before it loads.
pub(super) fn require_main_pair_only(
    project: &Project,
    group: &[usize],
    format: &str,
    preset: &str,
    sample_rate: u32,
    resource_root: Option<&Path>,
) -> Result<(), String> {
    resolve_group_pairs(
        project,
        group,
        format,
        preset,
        sample_rate,
        &[AudioPort::STEREO],
        resource_root,
    )
    .map(|_| ())
}

/// One track's routing inputs for a playback graph build. Its lanes may
/// have different port layouts, so only the profile is shared across lanes.
pub struct TrackOutputPlan<'a> {
    project: &'a Project,
    index: usize,
    sample_rate: u32,
    vst2: bool,
    profile: std::cell::OnceCell<Box<InstrumentProfile>>,
}

impl<'a> TrackOutputPlan<'a> {
    /// Rebuild the plan after an edit. A plain VST2 selection need not load
    /// the control profile or its external resources at all.
    pub fn new(project: &'a Project, index: usize, sample_rate: u32) -> Self {
        let preset = project.tracks[index].preset.as_deref().unwrap_or("");
        let vst2 = project
            .presets
            .iter()
            .any(|p| p.name == preset && p.source.as_deref() == Some("vst2"));
        Self {
            project,
            index,
            sample_rate,
            vst2,
            profile: std::cell::OnceCell::new(),
        }
    }

    fn profile(&self) -> &InstrumentProfile {
        self.profile.get_or_init(|| {
            Box::new(instrument_profile_for_track(
                self.project,
                self.index,
                self.sample_rate,
            ))
        })
    }

    /// Only losing a later pair merits a warning on fallback to the main mix.
    pub fn requests_non_main(&self) -> bool {
        self.profile().requests_non_main_output()
    }

    /// Resolve against the particular lane's ports. As in offline rendering,
    /// a VST2 parameter name never overrides first-class output selection.
    pub fn pair(&self, ports: &[AudioPort]) -> Result<usize, String> {
        let track = &self.project.tracks[self.index];
        let preset = track.preset.as_deref().unwrap_or("");
        if self.vst2 {
            return resolve_vst2_output_pair(ports, preset, track);
        }
        resolve_output_pair(ports, self.profile(), "Plugin", preset, &track.name)
    }
}

/// Resolve a single track without retaining a plan across calls.
pub fn track_output_pair(
    project: &Project,
    track_index: usize,
    ports: &[AudioPort],
    sample_rate: u32,
) -> Result<usize, String> {
    TrackOutputPlan::new(project, track_index, sample_rate).pair(ports)
}

pub(super) fn resolve_vst2_output_pair(
    ports: &[AudioPort],
    preset: &str,
    track: &oc_dsl::ast::Track,
) -> Result<usize, String> {
    // First-class routing never competes with a native parameter name.
    let mut routing = InstrumentProfile::default();
    routing.set_output_port(
        track.output_port.map(usize::from),
        track.output_pair.map(usize::from),
    );
    resolve_output_pair(ports, &routing, "VST2", preset, &track.name)
}

/// True when a track asks for an output other than its instrument's first pair.
///
/// Streaming playback falls back to the main pair when the instrument cannot
/// serve the request. That fallback only costs the track something when it
/// asked for a later pair; asking for the main pair and playing it is not a
/// routing problem.
pub fn track_requests_non_main_output(
    project: &Project,
    track_index: usize,
    sample_rate: u32,
) -> bool {
    instrument_profile_for_track(project, track_index, sample_rate).requests_non_main_output()
}

/// Stereo output pairs each track requests from its hosted instrument.
pub fn aux_pairs_by_track(project: &Project) -> Vec<Vec<usize>> {
    project
        .tracks
        .iter()
        .map(|track| {
            let mut pairs: Vec<usize> = track
                .mix
                .sends
                .iter()
                .filter_map(|send| send.source.as_ref().map(|source| source.pair()))
                .collect();
            pairs.sort_unstable();
            pairs.dedup();
            pairs
        })
        .collect()
}

/// A routed send asks for a pair outside the instrument's loaded layout.
#[derive(Debug, thiserror::Error)]
#[error(
    "instrument declares {capacity} stereo output pairs; auxiliary output {requested} was requested"
)]
pub struct InvalidAuxOutput {
    capacity: usize,
    requested: usize,
}

/// Qualify zero-based sends against the actual restored instrument layout.
pub fn validate_aux_output_pairs(
    capacity: usize,
    requested: impl IntoIterator<Item = usize>,
) -> Result<(), InvalidAuxOutput> {
    if let Some(pair) = requested.into_iter().find(|&pair| pair >= capacity) {
        return Err(InvalidAuxOutput {
            capacity,
            requested: pair.saturating_add(1),
        });
    }
    Ok(())
}

/// Auxiliary outputs are buffers captured from hosted multi-output instruments.
pub fn validate_aux_sends(project: &Project) -> Result<(), String> {
    for track in &project.tracks {
        if !track.mix.sends.iter().any(|send| send.source.is_some()) {
            continue;
        }
        let Some(preset) = track
            .preset
            .as_deref()
            .and_then(|name| project.presets.iter().find(|preset| preset.name == name))
        else {
            return Err(format!(
                "track '{}' auxiliary plugin outputs require a hosted instrument preset",
                track.name
            ));
        };
        if !matches!(preset.source.as_deref(), Some("clap" | "vst2" | "vst3"))
            && !is_sfizz_sample_preset(preset)
        {
            return Err(format!(
                "track '{}' auxiliary plugin outputs require a multi-output instrument",
                track.name
            ));
        }
    }
    Ok(())
}

pub(super) type NativeStateStamps = HashMap<PathBuf, oc_audio::bounded_file::FileStamp>;

pub(super) fn native_states_current(stamps: &NativeStateStamps) -> bool {
    stamps
        .iter()
        .all(|(path, stamp)| native_state_stamp(path).as_ref() == Ok(stamp))
}

impl RenderCache {
    pub(super) fn render_states_current(&self, stamps: &NativeStateStamps) -> bool {
        if self.eager_audition {
            stamps.iter().all(|(path, stamp)| {
                oc_audio::bounded_file::FileStamp::read_path_metadata(path)
                    .is_ok_and(|current| current == *stamp)
            })
        } else {
            native_states_current(stamps)
        }
    }
}

pub(super) fn native_state_stamp(path: &Path) -> Result<oc_audio::bounded_file::FileStamp, String> {
    crate::media_cache::media_key(path)?
        .version
        .ok_or_else(|| format!("Cannot verify resource identity: {}", path.display()))
}

/// Copy `frames` interleaved stereo samples starting at `start_sample`.
/// Samples outside the rendered length are zero, never a re-render.
pub(super) fn slice_stereo_range(buffer: &[f32], start_sample: u64, frames: usize) -> Vec<f32> {
    let mut output = vec![0.0; frames.saturating_mul(2)];
    copy_stereo_range(buffer, start_sample, &mut output);
    output
}

/// Copy the available part into a zero-initialized stereo range buffer.
pub(super) fn copy_stereo_range(buffer: &[f32], start_sample: u64, output: &mut [f32]) {
    let start = usize::try_from(start_sample).unwrap_or(usize::MAX);
    let available = buffer.len() / 2;
    if start < available {
        let take = (output.len() / 2).min(available - start);
        output[..take * 2].copy_from_slice(&buffer[start * 2..(start + take) * 2]);
    }
}

/// Project audio clips are sorted by global document order. Build the
/// per-track views once without changing summation or fingerprint order.
pub(super) fn clips_by_track(project: &Project) -> HashMap<&str, Vec<&oc_dsl::ast::AudioClip>> {
    let mut tracks = HashMap::<_, Vec<_>>::new();
    for clip in project.audio_clips() {
        tracks.entry(clip.track.as_str()).or_default().push(clip);
    }
    tracks
}

#[cfg(test)]
pub(super) fn track_clip_fingerprint(
    project: &Project,
    track: &oc_dsl::ast::Track,
    sample_rate: u32,
    root: Option<&std::path::Path>,
) -> u64 {
    let clips = clips_by_track(project);
    fingerprint_with_clips(
        project,
        track,
        sample_rate,
        root,
        clips.get(track.name.as_str()).map_or(&[], Vec::as_slice),
    )
}

/// Observe an authored path once within one fingerprint pass. Keep the
/// version digest only, so it still excludes the absolute parent path.
pub(super) struct ClipMediaVersions<'project, 'root> {
    root: Option<&'root std::path::Path>,
    ready_stamps: Option<&'root NativeStateStamps>,
    versions: HashMap<&'project str, Option<u64>>,
}

impl<'project, 'root> ClipMediaVersions<'project, 'root> {
    pub(super) fn new(root: Option<&'root std::path::Path>) -> Self {
        Self {
            root,
            ready_stamps: None,
            versions: HashMap::new(),
        }
    }

    pub(super) fn with_ready_stamps(mut self, stamps: &'root NativeStateStamps) -> Self {
        self.ready_stamps = Some(stamps);
        self
    }

    fn version(&mut self, file: &'project str) -> Option<u64> {
        *self.versions.entry(file).or_insert_with(|| {
            use std::hash::{Hash, Hasher};

            let path = crate::audio_clip::resolve_path(file, self.root).ok()?;
            let stamp = match self.ready_stamps {
                Some(stamps) => *stamps.get(&path)?,
                None => crate::media_cache::media_key(&path).ok()?.version?,
            };
            let mut identity = std::hash::DefaultHasher::new();
            stamp.hash(&mut identity);
            Some(identity.finish())
        })
    }
}

/// Recheck a single track independently from the render cache's refresh.
pub(super) fn fingerprint_with_clips(
    project: &Project,
    track: &oc_dsl::ast::Track,
    sample_rate: u32,
    root: Option<&std::path::Path>,
    clips: &[&oc_dsl::ast::AudioClip],
) -> u64 {
    fingerprint_with_media(
        project,
        track,
        sample_rate,
        clips,
        &mut ClipMediaVersions::new(root),
    )
}

/// Content hash of one track's audio clips, including the frames the clock
/// derives, the media stamp of each clip's file, and the preset that plays each
/// of its musical containers.
///
/// A pattern's preset overrides the hosting track's preset, so it belongs to
/// the track's cache key: a changed pattern preset must not reuse the audio
/// rendered with the old instrument.
pub(super) fn fingerprint_with_media<'project>(
    project: &'project Project,
    track: &oc_dsl::ast::Track,
    sample_rate: u32,
    clips: &[&'project oc_dsl::ast::AudioClip],
    media: &mut ClipMediaVersions<'project, '_>,
) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    // Source content and inserts can change without changing lane count or a
    // preset name. Keep mixer-only effects and faders outside this identity.
    hash_source_value(
        &mut hash,
        &(
            &track.instrument,
            &track.engine,
            &track.engine_params,
            &track.phrases,
            &track.patterns,
            &track.inline_patterns,
            &track.performance,
            track.channel,
            track.output_port,
            track.output_pair,
        ),
    );
    hash_source_preset(&mut hash, project, track.preset.as_deref());
    hash_preset(&mut hash, track.preset.as_deref());
    for clip in track.pattern_clips() {
        let pattern = project.patterns.iter().find(|p| p.name == clip.pattern);
        hash_source_value(&mut hash, clip);
        hash_source_value(&mut hash, &pattern);
        hash_source_preset(
            &mut hash,
            project,
            pattern
                .and_then(|p| p.preset.as_deref())
                .or(track.preset.as_deref()),
        );
        hash_preset(
            &mut hash,
            pattern
                .and_then(|p| p.preset.as_deref())
                .or(track.preset.as_deref()),
        );
        // Slip and loop move the audible content without moving the clip.
        hash_u64(&mut hash, clip.offset_quarters.to_bits());
        hash_u64(&mut hash, clip.loop_quarters.to_bits());
    }
    for inline in &track.inline_patterns {
        hash_source_preset(
            &mut hash,
            project,
            inline.preset.as_deref().or(track.preset.as_deref()),
        );
        hash_preset(
            &mut hash,
            inline.preset.as_deref().or(track.preset.as_deref()),
        );
    }
    let quality = crate::resample::render_quality(project);
    let mut hashed_vocal_clock = false;
    for clip in clips {
        hash_audio_clip(&mut hash, clip, media);
        // A different rung is different audio for this clip.
        hash_u64(&mut hash, u64::from(quality.step()));
        let tune = crate::vocal_tune::tune_for_clip(project, clip);
        let harmony = crate::vocal_harmony::harmony_for_clip(project, clip);
        if !hashed_vocal_clock && (tune.is_some() || harmony.is_some()) {
            // A clock or key edit can change a note's resolved scale without
            // changing the source window or its authored tune and voice.
            let properties = &project.properties;
            hash_source_value(&mut hash, &properties.key);
            hash_source_value(&mut hash, &properties.key_map);
            hash_source_value(&mut hash, &properties.tempo);
            hash_source_value(&mut hash, &properties.tempo_map);
            hash_source_value(&mut hash, &properties.time_signature);
            hash_source_value(&mut hash, &properties.time_sig_map);
            hashed_vocal_clock = true;
        }
        if let Some(tune) = tune {
            hash_bytes(
                &mut hash,
                crate::vocal_tune::decision_stamp(tune).as_bytes(),
            );
            // A reference take is part of this clip's sound: if its media,
            // range or stretch changes, this clip has to re-bake.
            if let Some(reference) = crate::vocal_tune::reference_clip(project, tune) {
                hash_audio_clip(&mut hash, reference, media);
            }
        }
        // A harmony voice is part of this clip's audio, not a separate lane.
        if let Some(harmony) = harmony {
            hash_bytes(
                &mut hash,
                crate::vocal_harmony::voice_stamp(harmony).as_bytes(),
            );
        }
        let placement = crate::audio_clip::range_frames(project, clip, sample_rate);
        let (start, length) = placement.unwrap_or((u64::MAX, u64::MAX));
        hash_u64(&mut hash, start);
        hash_u64(&mut hash, length);
    }
    hash
}

/// Global note and automation timing, hashed once per refresh. Mixer-only
/// changes must leave the instrument buffers reusable.
pub(super) fn source_clock_fingerprint(project: &Project) -> u64 {
    let p = &project.properties;
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    hash_source_value(
        &mut hash,
        &(
            p.tempo,
            &p.tempo_map,
            p.time_signature,
            &p.time_sig_map,
            p.swing,
            &p.swing_subdivision,
            p.mpe,
            oc_dsl::version::resolve(project.ocp_version.as_deref()).map(|v| v.rules()),
        ),
    );
    hash
}

fn hash_source_value(hash: &mut u64, value: &impl serde::Serialize) {
    // These AST types contain string-keyed objects and serializable scalars.
    // A serialization error is a distinct identity rather than a reused value.
    match serde_json::to_vec(value) {
        Ok(bytes) => {
            hash_u64(hash, bytes.len() as u64);
            hash_bytes(hash, &bytes);
        }
        Err(error) => hash_bytes(hash, error.to_string().as_bytes()),
    }
}

fn hash_source_preset(hash: &mut u64, project: &Project, name: Option<&str>) {
    hash_source_value(
        hash,
        &name.and_then(|name| project.presets.iter().find(|preset| preset.name == name)),
    );
}

/// One clip's identity: the file it names and that file's content stamp.
///
/// A replaced file at the same path must invalidate the track, and a missing
/// file is an identity of its own so the entry is invalidated instead of
/// serving the audio the file used to hold.
fn hash_position(hash: &mut u64, position: &oc_dsl::ast::BarBeat) {
    hash_u64(hash, u64::from(position.bar));
    hash_u64(hash, u64::from(position.beat));
    hash_u64(hash, u64::from(position.subdivision));
    match position.exact() {
        None => hash_u64(hash, 0),
        Some(exact) => {
            hash_u64(hash, 1);
            hash_u64(
                hash,
                u64::from(exact.anchored)
                    | (u64::from(exact.has_musical) << 1)
                    | (u64::from(exact.has_time) << 2),
            );
            hash_u64(hash, exact.musical.numerator() as u64);
            hash_u64(hash, exact.musical.denominator() as u64);
            hash_u64(hash, exact.time.mantissa() as u64);
            hash_u64(hash, u64::from(exact.time.scale()));
        }
    }
}

fn hash_audio_clip<'project>(
    hash: &mut u64,
    clip: &'project oc_dsl::ast::AudioClip,
    media: &mut ClipMediaVersions<'project, '_>,
) {
    hash_bytes(hash, clip.name.as_bytes());
    hash_bytes(hash, clip.file.as_bytes());
    // The file identity and change clock cover replacements with restored
    // modification times. A full project move keeps the same identity.
    match media.version(&clip.file) {
        Some(stamp) => {
            hash_u64(hash, 1);
            hash_u64(hash, stamp);
        }
        None => hash_u64(hash, 0),
    }
    if clip.muted {
        hash_u64(hash, 1);
    }
    for beat in [&clip.time_range.start, &clip.time_range.end] {
        hash_position(hash, beat);
    }
    hash_u64(hash, clip.placement.start_quantization as u64);
    for value in [
        clip.placement.start_offset_seconds,
        clip.placement.end_offset_seconds,
        clip.offset_seconds,
        clip.gain_db,
        clip.fade_in_seconds,
        clip.fade_out_seconds,
        clip.crossfade_seconds,
        clip.stretch,
        clip.pitch,
        clip.loop_seconds,
    ] {
        hash_u64(hash, value.to_bits());
    }
    for (tag, curve) in [
        (1, clip.fade_curves.fade_in),
        (2, clip.fade_curves.fade_out),
    ] {
        if let Some(handles) = curve {
            hash_bytes(hash, b"clip_fade_curve");
            hash_u64(hash, tag);
            for handle in handles {
                hash_u64(hash, handle.to_bits());
            }
        }
    }
    if clip.stereo_offset_seconds != 0.0 {
        hash_bytes(hash, b"stereo_offset");
        hash_u64(hash, clip.stereo_offset_seconds.to_bits());
    }
    hash_u64(hash, clip.stretch_mode as u64);
    hash_u64(hash, u64::from(clip.tempo_follow));
    if clip.bypass_processing {
        hash_bytes(hash, b"bypass_processing");
    }
    if clip.formant != 0.0 || clip.preserve_formants {
        hash_u64(hash, clip.formant.to_bits());
        hash_u64(hash, u64::from(clip.preserve_formants));
    }
    if !clip.warp_markers.is_empty() {
        hash_u64(hash, clip.warp_markers.len() as u64);
        for marker in &clip.warp_markers {
            hash_u64(hash, marker.source_seconds.to_bits());
            hash_u64(hash, marker.target_seconds.to_bits());
        }
    }
    hash_u64(hash, u64::from(clip.invert));
    if let Some(slice) = clip.source_slice {
        hash_bytes(hash, b"audio-source-slice");
        hash_u64(hash, u64::from(slice.reverse));
        hash_u64(hash, u64::from(slice.range.is_some()));
        if let Some(range) = slice.range {
            for bound in [range.start, range.end] {
                hash_bytes(hash, &bound.mantissa().to_le_bytes());
                hash_u64(hash, bound.scale().into());
            }
        }
    }
    if clip.reverse {
        hash_bytes(hash, b"reverse-clip-playback");
    }
    if !clip.gain_envelope_interpolation.is_decibels() {
        hash_bytes(hash, b"clip-envelope-linear-amplitude");
    }
    hash_u64(hash, clip.gain_envelope.len() as u64);
    for point in &clip.gain_envelope {
        hash_u64(hash, point.position.to_bits());
        hash_u64(hash, point.gain_db.to_bits());
    }
}

fn mix_byte(hash: &mut u64, byte: u8) {
    *hash ^= u64::from(byte);
    *hash = hash.wrapping_mul(0x0100_0000_01b3);
}

fn hash_bytes(hash: &mut u64, bytes: &[u8]) {
    for byte in (bytes.len() as u64).to_le_bytes() {
        mix_byte(hash, byte);
    }
    for byte in bytes {
        mix_byte(hash, *byte);
    }
}

fn hash_u64(hash: &mut u64, value: u64) {
    for byte in value.to_le_bytes() {
        mix_byte(hash, byte);
    }
}

fn hash_preset(hash: &mut u64, preset: Option<&str>) {
    match preset {
        Some(name) => {
            hash_u64(hash, 1);
            hash_bytes(hash, name.as_bytes());
        }
        None => hash_u64(hash, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_timeline_uses_the_shared_preset_resolution() {
        use std::borrow::Cow;
        let mut project = oc_dsl::parse("@project\n@preset first | source: builtin\n").unwrap();
        assert!(matches!(
            render_timeline(&project).unwrap(),
            Cow::Borrowed(resolved) if std::ptr::eq(resolved, &project)
        ));

        let mut duplicate = project.presets[0].clone();
        duplicate.source = Some("soundfont".into());
        project.presets.push(duplicate);
        let timeline = render_timeline(&project).unwrap();
        assert!(matches!(timeline, Cow::Owned(_)));
        assert_eq!(timeline.presets[1], project.presets[0]);
        drop(timeline);

        project.presets[0].extends = Some("missing".into());
        assert_eq!(
            render_timeline(&project).unwrap_err(),
            "Unknown preset missing"
        );
    }

    fn project(block: &str) -> Project {
        oc_dsl::parse(&format!(
            "@project \"Fingerprint\"\n  tempo: 120\n@audio_clip lead [1:1 - 2:1] | track: vocal\n  file: \"lead.wav\"\n{block}@track vocal | instrument: audio/clip\n"
        ))
        .unwrap()
    }

    fn temp_root(name: &str) -> std::path::PathBuf {
        let root =
            std::env::temp_dir().join(format!("oc-clip-media-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn fingerprint(project: &Project, root: Option<&std::path::Path>) -> u64 {
        track_clip_fingerprint(project, &project.tracks[0], 48_000, root)
    }

    #[test]
    fn authored_sample_bounds_and_direction_invalidate_rendered_tracks() {
        let identity = |start: u32, reverse: bool| {
            let score = oc_dsl::authored::parse(&format!(
                "@clip a | sample: \"lead.wav\", source_range: [{start}s - 4s], reverse: {reverse}\n@track t\n  clip: a [0q - 1q]"
            )).unwrap().lower().unwrap();
            fingerprint(&score, None)
        };
        assert_ne!(identity(0, false), identity(1, false));
        assert_ne!(identity(1, false), identity(1, true));
    }

    #[test]
    fn a_reversed_clip_is_a_different_render() {
        let plain = project("");
        let reversed = project("  reverse: true\n");
        assert_ne!(
            fingerprint(&plain, None),
            fingerprint(&reversed, None),
            "reversing a clip must not reuse the forward render"
        );
        assert_eq!(
            fingerprint(&reversed, Some(std::path::Path::new(""))),
            fingerprint(&reversed, None),
            "the direction is part of the document, not of the media path"
        );
    }

    #[test]
    fn a_replaced_media_file_invalidates_the_clip() {
        let root = temp_root("replace");
        let media = root.join("lead.wav");
        std::fs::write(&media, b"take one!!").unwrap();
        let project = project("");
        let original = fingerprint(&project, Some(&root));
        assert_eq!(
            original,
            fingerprint(&project, Some(&root)),
            "an unchanged media file must keep the identity"
        );

        let time = std::fs::metadata(&media).unwrap().modified().unwrap();
        let replacement = root.join("new.wav");
        std::fs::write(&replacement, b"take two!!").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_modified(time)
            .unwrap();
        std::fs::rename(&replacement, &media).unwrap();
        assert_eq!(std::fs::metadata(&media).unwrap().len(), 10);
        let replaced = fingerprint(&project, Some(&root));
        assert_ne!(
            original, replaced,
            "a replaced media file must invalidate the clip"
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn repeated_paths_share_one_observation_and_refresh_with_replacement() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("lead.wav");
        std::fs::write(&path, b"first").unwrap();
        let score = oc_dsl::parse(
            r#"@project
@audio_clip a [1:1 - 2:1] | track: left
  file: "lead.wav"
@audio_clip b [2:1 - 3:1] | track: right
  file: "lead.wav"
@track left | instrument: audio/clip
@track right | instrument: audio/clip
"#,
        )
        .unwrap();
        let clips = clips_by_track(&score);
        let mut media = ClipMediaVersions::new(Some(root.path()));
        let before = std::array::from_fn::<_, 2, _>(|index| {
            let track = &score.tracks[index];
            fingerprint_with_media(
                &score,
                track,
                48_000,
                &clips[track.name.as_str()],
                &mut media,
            )
        });
        assert_eq!(media.versions.len(), 1);
        assert_ne!(before[0], before[1], "placements keep their own identity");

        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(root.path().to_path_buf()));
        cache.refresh_clip_fingerprints(&score, 48_000);
        assert_eq!(cache.track_clip_fingerprints, before);

        let replacement = root.path().join("new.wav");
        std::fs::write(&replacement, b"second").unwrap();
        std::fs::rename(&replacement, &path).unwrap();
        cache.refresh_clip_fingerprints(&score, 48_000);
        for (index, track) in score.tracks.iter().enumerate() {
            assert_ne!(cache.track_clip_fingerprints[index], before[index]);
            assert_eq!(
                cache.track_clip_fingerprints[index],
                track_clip_fingerprint(&score, track, 48_000, Some(root.path()))
            );
        }
    }

    #[test]
    fn a_missing_media_file_invalidates_and_stays_stable() {
        let root = temp_root("missing");
        let media = root.join("lead.wav");
        std::fs::write(&media, b"take one!!").unwrap();
        let project = project("");
        let present = fingerprint(&project, Some(&root));
        std::fs::remove_file(&media).unwrap();
        let missing = fingerprint(&project, Some(&root));
        assert_ne!(
            present, missing,
            "a deleted media file must invalidate the clip"
        );
        assert_eq!(
            missing,
            fingerprint(&project, Some(&root)),
            "a missing file is an identity of its own, not a changing one"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn moving_the_project_keeps_the_media_identity() {
        let root = temp_root("move");
        std::fs::write(root.join("lead.wav"), b"take one!!").unwrap();
        let project = project("");
        let before = fingerprint(&project, Some(&root));
        let moved = root.with_file_name(format!(
            "{}-moved",
            root.file_name().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_dir_all(&moved);
        std::fs::rename(&root, &moved).unwrap();
        assert_eq!(
            before,
            fingerprint(&project, Some(&moved)),
            "moving the project must not invalidate identical media"
        );
        let _ = std::fs::remove_dir_all(moved);
    }

    #[test]
    fn a_changed_reference_take_invalidates_the_tuned_clip() {
        let reference = |file: &str| {
            oc_dsl::parse(&format!(
                "@project \"Fingerprint\"\n  tempo: 120\n@audio_clip lead [1:1 - 2:1] | track: vocal\n  file: \"lead.wav\"\n@audio_clip guide [1:1 - 2:1] | track: guide\n  file: \"{file}\"\n@vocal_tune t | clip: lead\n  snap: reference\n  reference: guide\n@track vocal | instrument: audio/clip\n@track guide | instrument: audio/clip\n"
            ))
            .unwrap()
        };
        let first = reference("guide-a.wav");
        let second = reference("guide-b.wav");
        assert_ne!(
            track_clip_fingerprint(&first, &first.tracks[0], 48_000, None),
            track_clip_fingerprint(&second, &second.tracks[0], 48_000, None),
            "a different reference take did not invalidate the take"
        );
    }

    #[test]
    fn inherited_harmony_key_edits_invalidate_the_clip_fingerprint() {
        let original = project("@vocal_harmony voice | clip: lead\n  interval: 2\n");
        let minor = oc_dsl::ast::KeySignature {
            root: oc_dsl::ast::NoteName::C,
            accidental: oc_dsl::ast::Accidental::Natural,
            mode: oc_dsl::ast::KeyMode::Minor,
        };
        let mut changed = original.clone();
        changed.properties.key = Some(minor);
        assert_ne!(fingerprint(&original, None), fingerprint(&changed, None));
        let mut mapped = original.clone();
        mapped.properties.key_map.push(oc_dsl::ast::KeyPoint {
            position: oc_dsl::position::Position::from_quarters(oc_dsl::units::Rational::zero()),
            key: minor,
        });
        assert_ne!(fingerprint(&original, None), fingerprint(&mapped, None));
    }

    #[test]
    fn tune_decisions_invalidate_the_clip_fingerprint() {
        let without = project("");
        let zero = project("@vocal_tune t | clip: lead\n  amount: 0%\n");
        let tuned = project("@vocal_tune t | clip: lead\n  amount: 50%\n    @0.2s A4\n");
        let baseline = track_clip_fingerprint(&without, &without.tracks[0], 48_000, None);
        let zero_print = track_clip_fingerprint(&zero, &zero.tracks[0], 48_000, None);
        let tuned_print = track_clip_fingerprint(&tuned, &tuned.tracks[0], 48_000, None);
        assert_ne!(baseline, zero_print, "adding a block did not invalidate");
        assert_ne!(
            zero_print, tuned_print,
            "editing a decision did not invalidate"
        );
    }
    #[test]
    fn exact_and_elapsed_range_positions_change_the_cache_identity() {
        let mut plain = project("");
        let base = fingerprint(&plain, None);
        let clip = plain
            .tracks
            .iter_mut()
            .flat_map(|track| track.clips.iter_mut())
            .find_map(|clip| clip.as_audio().cloned())
            .expect("audio clip");
        let mut exact_clip = clip.clone();
        exact_clip.time_range.start = oc_dsl::position::Position::anchored_time_offset(
            1,
            1,
            oc_dsl::units::ExactDecimal::new(250, 3).unwrap(),
        );
        plain
            .tracks
            .iter_mut()
            .flat_map(|track| track.clips.iter_mut())
            .filter_map(|clip| clip.as_audio_mut())
            .for_each(|audio| audio.time_range = exact_clip.time_range.clone());
        assert_ne!(
            base,
            fingerprint(&plain, None),
            "a time-term range must invalidate the cached render"
        );
    }
}
