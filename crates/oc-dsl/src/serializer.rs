//! Serializer: AST → OpenCompose DSL text
//!
//! Produces canonical .ocp text from an AST. The output should round-trip:
//! parse(serialize(ast)) == ast (modulo whitespace/comments)

use crate::address::{RouteDestination, RouteEntry, RouteLevel, RouteScope, RouteTap};
use crate::ast::*;
use crate::position::{ExactMeterMap, Position, PositionContext};

// Public helpers for ops module (serialize individual nodes)
/// Append a track and its phrases to DSL text.
pub fn serialize_track_to(track: &Track, out: &mut String) {
    serialize_track_to_with(track, None, out);
}
pub(crate) fn serialize_track_to_with(
    track: &Track,
    properties: Option<&ProjectProperties>,
    out: &mut String,
) {
    serialize_track(track, properties, None, out);
}
/// Append a phrase to DSL text.
pub fn serialize_phrase_to(phrase: &Phrase, out: &mut String) {
    serialize_phrase_to_with(phrase, None, out);
}
pub(crate) fn serialize_phrase_to_with(
    phrase: &Phrase,
    properties: Option<&ProjectProperties>,
    out: &mut String,
) {
    serialize_phrase(phrase, properties, out);
}
/// Append a pattern instance to DSL text.
pub fn serialize_pattern_to(pattern: &Pattern, out: &mut String) {
    serialize_pattern_to_with(pattern, None, out);
}
pub(crate) fn serialize_pattern_to_with(
    pattern: &Pattern,
    properties: Option<&ProjectProperties>,
    out: &mut String,
) {
    serialize_pattern(pattern, properties, out);
}
/// Append a named pattern definition to DSL text.
pub fn serialize_pattern_def_to(pat: &PatternDef, out: &mut String) {
    serialize_pattern_def(pat, out);
}
/// Append a bus to DSL text.
pub fn serialize_bus_to(bus: &Bus, out: &mut String) {
    serialize_bus_to_with(bus, None, out);
}
pub(crate) fn serialize_bus_to_with(
    bus: &Bus,
    properties: Option<&ProjectProperties>,
    out: &mut String,
) {
    serialize_bus(bus, properties, out);
}
/// Append the master strip to DSL text.
pub fn serialize_master_to(master: &Master, out: &mut String) {
    serialize_master_to_with(master, None, out);
}
pub(crate) fn serialize_master_to_with(
    master: &Master,
    properties: Option<&ProjectProperties>,
    out: &mut String,
) {
    serialize_master(master, properties, out);
}
/// Append a preset definition to DSL text.
pub fn serialize_preset_to(preset: &PresetDef, out: &mut String) {
    serialize_preset_def(preset, out);
}
/// Append a section to DSL text.
pub fn serialize_section(section: &Section, out: &mut String) {
    serialize_section_inner(section, None, out);
}
pub(crate) fn serialize_section_with(
    section: &Section,
    properties: Option<&ProjectProperties>,
    out: &mut String,
) {
    serialize_section_inner(section, properties, out);
}
/// Append a timeline marker to DSL text.
pub fn serialize_marker_to(marker: &Marker, out: &mut String) {
    serialize_marker_with(marker, None, out);
}
pub(crate) fn serialize_marker_to_with(
    marker: &Marker,
    properties: Option<&ProjectProperties>,
    out: &mut String,
) {
    serialize_marker_with(marker, properties, out);
}

fn serialize_marker_with(
    marker: &Marker,
    properties: Option<&ProjectProperties>,
    out: &mut String,
) {
    out.push_str(&format!(
        "@marker {} @{}\n",
        format_name(&marker.name),
        format_position(&marker.position, PositionContext::Project, properties)
    ));
}
/// Append an automation lane to DSL text.
pub fn serialize_automation_to(lane: &AutomationLane, out: &mut String) {
    serialize_automation_to_with(lane, None, out);
}
/// Append a score automation lane using the containing project's clock.
pub fn serialize_automation_to_with(
    lane: &AutomationLane,
    properties: Option<&ProjectProperties>,
    out: &mut String,
) {
    serialize_automation(lane, properties, out);
}
/// Append an effect chain to DSL text.
pub fn serialize_effects_to(effects: &[Effect], out: &mut String) {
    serialize_effects(effects, out);
}

/// Project header carrying only the properties that position expressions
/// depend on: tempo, meter, meter map and tempo map.
pub(crate) fn serialize_position_header(properties: &ProjectProperties) -> String {
    let mut out = String::from("@project\n");
    write_position_lines(properties, &mut out);
    out.push('\n');
    out
}

pub(crate) fn serialize_position_maps(properties: &ProjectProperties) -> String {
    let mut out = String::new();
    write_position_lines(properties, &mut out);
    out
}

pub(crate) fn write_export(export: &ExportSettings, out: &mut String) {
    out.push_str(&format!("  export: {}\n", export_value(export)));
}

pub(crate) fn export_value(export: &ExportSettings) -> String {
    let mut settings = format!(
        "container: {}, wav: {{depth: {}, dither: {}}}",
        export.container.as_str(),
        export.wav.depth.as_str(),
        export.wav.dither
    );
    // Omit codec blocks that match the defaults.
    if export.flac != crate::ast::FlacSettings::default() {
        settings.push_str(&format!(
            ", flac: {{depth: {}, level: {}}}",
            export.flac.depth.as_str(),
            export.flac.level
        ));
    }
    if export.mp3 != crate::ast::Mp3Settings::default() {
        let mut mp3 = vec![format!("bitrate: {}", export.mp3.bitrate)];
        if let Some(quality) = export.mp3.vbr_quality {
            mp3.push(format!("vbr_quality: {quality}"));
        }
        settings.push_str(&format!(", mp3: {{{}}}", mp3.join(", ")));
    }
    if let Some(rate) = export.sample_rate {
        settings.push_str(&format!(", sample_rate: {rate}"));
    }
    if let Some(step) = export.resample {
        settings.push_str(&format!(", resample: {step}"));
    }
    format!("{{{settings}}}")
}

fn write_position_lines(properties: &ProjectProperties, out: &mut String) {
    out.push_str(&format!("  tempo: {}\n", format_number(properties.tempo)));
    for point in &properties.tempo_map {
        let mut position =
            format_position(&point.position, PositionContext::Project, Some(properties));
        if point.offset_quarters != 0.0 && point.offset_quarters.is_finite() {
            position = appended_quarter_offset(&position, point.offset_quarters);
        }
        out.push_str(&format!("    @{} {}\n", position, format_number(point.bpm)));
    }
    out.push_str(&format!(
        "  time_signature: {}/{}\n",
        properties.time_signature.numerator, properties.time_signature.denominator
    ));
    for point in &properties.time_sig_map {
        out.push_str(&format!(
            "    @{} {}/{}\n",
            format_position(&point.position, PositionContext::Project, Some(properties)),
            point.numerator,
            point.denominator
        ));
    }
    if let Some(key) = &properties.key {
        out.push_str(&format!("  key: {}\n", format_key(key)));
    } else if !properties.key_map.is_empty() {
        out.push_str("  key:\n");
    }
    if properties.key.is_some() || !properties.key_map.is_empty() {
        for point in &properties.key_map {
            out.push_str(&format!(
                "    @{} {}\n",
                format_position(&point.position, PositionContext::Project, Some(properties)),
                format_key(&point.key)
            ));
        }
    }
}

fn appended_quarter_offset(position: &str, offset: f64) -> String {
    let bare = position
        .bytes()
        .all(|byte| byte.is_ascii_digit() || byte == b'.');
    let term = crate::units::Rational::from_f64_bounded(offset, crate::units::MAX_DENOMINATOR)
        .map(crate::position::format_quarter_residual)
        .filter(|term| !term.is_empty())
        .unwrap_or_else(|| {
            if offset >= 0.0 {
                format!("+{}q", format_number(offset))
            } else {
                format!("{}q", format_number(offset))
            }
        });
    if bare {
        format!("{position}q{term}")
    } else {
        format!("{position}{term}")
    }
}

/// Serialize a Project AST to OpenCompose DSL text
pub fn serialize(project: &Project) -> String {
    serialize_project(project, None)
}

/// A lane and optional preset replacement to write without changing the score.
pub struct AutomationSourceEdit<'a> {
    pub track_index: usize,
    pub lane_index: usize,
    pub lane: &'a AutomationLane,
    pub preset: Option<(usize, &'a PresetDef)>,
}

/// Write a score with a staged automation edit when source locations are unavailable.
pub fn serialize_automation_edit(project: &Project, edit: AutomationSourceEdit<'_>) -> String {
    serialize_project(project, Some(edit))
}

fn serialize_project(project: &Project, automation: Option<AutomationSourceEdit<'_>>) -> String {
    let mut out = String::new();

    // Version header
    if let Some(ver) = &project.ocp_version {
        out.push_str(&format!("@ocp \"{}\"\n\n", ver));
    }

    // Project header
    out.push_str("@project");
    if let Some(name) = &project.name {
        out.push_str(&format!(" \"{}\"", escape_quotes(name)));
    }
    let mut header_properties = Vec::new();
    if let Some(swing) = project.properties.swing {
        header_properties.push(format!("swing: {}%", format_number(swing)));
    }
    if project.properties.swing_subdivision == crate::ast::SwingSubdivision::Sixteenth {
        header_properties.push("swing_subdivision: 16th".to_string());
    }
    if !project.properties.solo_mode.is_both() {
        header_properties.push(format!("solo_mode: {}", project.properties.solo_mode));
    }
    if let Some(step) = project.properties.live_resample {
        header_properties.push(format!("live_resample: {step}"));
    }
    if !header_properties.is_empty() {
        out.push_str(&format!(" | {}", header_properties.join(", ")));
    }
    out.push('\n');

    write_position_lines(&project.properties, &mut out);

    if let Some(export) = &project.properties.export {
        write_export(export, &mut out);
    }
    if let Some(mpe) = &project.properties.mpe {
        let mut settings = Vec::new();
        if let Some(range) = mpe.lower {
            settings.push(format!("lower: {}-{}", range.first, range.last));
        }
        if let Some(range) = mpe.upper {
            settings.push(format!("upper: {}-{}", range.first, range.last));
        }
        if let Some(range) = mpe.bend_range {
            settings.push(format!("bend_range: {}", format_number(range)));
        }
        out.push_str(&format!("  mpe: {{{}}}\n", settings.join(", ")));
    }
    if !project.properties.playlist_rows.is_empty() {
        out.push_str("  playlist_rows:\n");
        for (row, name) in &project.properties.playlist_rows {
            out.push_str(&format!("    {row} = \"{}\"\n", escape_quotes(name)));
        }
    }
    if let Some(clock) = &project.properties.picture_clock {
        out.push_str("  ");
        out.push_str(&picture_clock_property(clock));
        out.push('\n');
    }

    // Audio-derived control sources, before the tracks that consume them.
    for source in &project.properties.control_sources {
        out.push('\n');
        serialize_control_source(source, &mut out);
    }

    // Control links next to the sources; both are project-level records.
    for link in &project.properties.control_links {
        out.push('\n');
        serialize_control_link(link, &mut out);
    }

    // Presets; drum kits are authored as @kit blocks, not raw preset params.
    let edited_preset = automation.as_ref().and_then(|edit| edit.preset);
    for (index, preset) in project.presets.iter().enumerate() {
        let preset = edited_preset
            .filter(|(edited, _)| *edited == index)
            .map_or(preset, |(_, edited)| edited);
        out.push('\n');
        if is_kit_preset(preset) {
            serialize_kit(preset, &mut out);
        } else {
            serialize_preset_def(preset, &mut out);
        }
    }

    // Named patterns (top-level)
    for pattern in &project.patterns {
        out.push('\n');
        serialize_pattern_def(pattern, &mut out);
    }

    // Audio clips (top-level)
    for clip in project.audio_clips() {
        out.push('\n');
        serialize_audio_clip(clip, Some(&project.properties), &mut out);
    }

    // Stored tuning decisions, after the clips they reference
    for tune in &project.properties.vocal_tunes {
        out.push('\n');
        serialize_vocal_tune(tune, &mut out);
    }

    // Harmony voices, after the tuning they read their scale from
    for harmony in &project.properties.vocal_harmonies {
        out.push('\n');
        serialize_vocal_harmony(harmony, &mut out);
    }

    // Sections
    for section in &project.sections {
        out.push('\n');
        serialize_section_inner(section, Some(&project.properties), &mut out);
    }

    // Markers last of the timeline landmarks: they annotate the spans above.
    for marker in &project.markers {
        out.push('\n');
        serialize_marker_with(marker, Some(&project.properties), &mut out);
    }

    // Clip groups, next to the markers: both annotate the arrangement, and a
    // group names its members by identifier rather than by position.
    for group in &project.groups {
        out.push('\n');
        let members: Vec<String> = group.members.iter().map(|m| format_name(m)).collect();
        out.push_str(&format!(
            "@group {} | members: [{}]\n",
            format_name(&group.id),
            members.join(", ")
        ));
    }

    // Tracks
    for (index, track) in project.tracks.iter().enumerate() {
        out.push('\n');
        let lane = automation
            .as_ref()
            .filter(|edit| edit.track_index == index)
            .map(|edit| (edit.lane_index, edit.lane));
        serialize_track(track, Some(&project.properties), lane, &mut out);
    }

    // Buses
    for bus in &project.buses {
        out.push('\n');
        serialize_bus(bus, Some(&project.properties), &mut out);
    }

    // Master
    if let Some(master) = &project.master {
        out.push('\n');
        serialize_master(master, Some(&project.properties), &mut out);
    }

    out
}

fn serialize_audio_clip(
    clip: &AudioClip,
    properties: Option<&ProjectProperties>,
    out: &mut String,
) {
    let mut props = Vec::new();
    props.push(format!("track: {}", format_name(&clip.track)));
    props.push(format!("file: \"{}\"", escape_quotes(&clip.file)));
    if let Some(lane) = clip.playlist_lane {
        props.push(format!("playlist_lane: {lane}"));
    }
    if clip.placement.start_offset_seconds != 0.0 {
        props.push(format!(
            "placement_start: {}s",
            format_number(clip.placement.start_offset_seconds)
        ));
    }
    if clip.placement.start_quantization == AudioClipStartQuantization::Nearest {
        props.push("placement_start_quantization: nearest".to_string());
    }
    if clip.placement.end_offset_seconds != 0.0 {
        props.push(format!(
            "placement_end: {}s",
            format_number(clip.placement.end_offset_seconds)
        ));
    }
    if clip.offset_seconds != 0.0 {
        props.push(format!("offset: {}s", format_number(clip.offset_seconds)));
    }
    if clip.stereo_offset_seconds != 0.0 {
        props.push(format!(
            "stereo_offset: {}s",
            format_number(clip.stereo_offset_seconds)
        ));
    }
    if clip.loop_seconds != 0.0 {
        props.push(format!("loop: {}s", format_number(clip.loop_seconds)));
    }
    if clip.gain_db != 0.0 {
        props.push(format!("gain: {}dB", format_signed(clip.gain_db)));
    }
    if clip.fade_in_seconds != 0.0 {
        props.push(format!("fade_in: {}s", format_number(clip.fade_in_seconds)));
    }
    if clip.fade_out_seconds != 0.0 {
        props.push(format!(
            "fade_out: {}s",
            format_number(clip.fade_out_seconds)
        ));
    }
    if let Some(points) = clip.fade_curves.fade_in {
        let [x1, y1, x2, y2] = points.map(format_number);
        props.push(format!("fade_in_curve: bezier({x1}, {y1}, {x2}, {y2})"));
    }
    if let Some(points) = clip.fade_curves.fade_out {
        let [x1, y1, x2, y2] = points.map(format_number);
        props.push(format!("fade_out_curve: bezier({x1}, {y1}, {x2}, {y2})"));
    }
    if clip.invert {
        props.push("invert: true".to_string());
    }
    if clip.reverse {
        props.push("reverse: true".to_string());
    }
    if clip.crossfade_seconds != 0.0 {
        props.push(format!(
            "crossfade: {}s",
            format_number(clip.crossfade_seconds)
        ));
    }
    if clip.gain_envelope_interpolation == ClipGainInterpolation::LinearAmplitude {
        props.push("gain_envelope_interpolation: linear_amplitude".to_string());
    }
    if clip.stretch != 1.0 {
        props.push(format!("stretch: {}", format_number(clip.stretch)));
    }
    if clip.stretch_mode != StretchMode::Musical {
        props.push(format!("mode: {}", clip.stretch_mode.as_str()));
    }
    if clip.bypass_processing {
        props.push("bypass_processing: true".to_string());
    }
    if clip.tempo_follow {
        props.push("tempo_follow: true".to_string());
    }
    if clip.pitch != 0.0 {
        props.push(format!("pitch: {}st", format_signed(clip.pitch)));
    }
    if clip.formant != 0.0 {
        props.push(format!("formant: {}", format_signed(clip.formant)));
    }
    if clip.preserve_formants {
        props.push("preserve_formants: true".to_string());
    }
    if let Some(group) = &clip.take_group {
        props.push(format!("take_group: \"{}\"", escape_quotes(group)));
    }
    if let Some(take) = clip.take {
        props.push(format!("take: {take}"));
    }
    if clip.muted {
        props.push("mute".to_string());
    }
    out.push_str(&format!(
        "@audio_clip {} [{} - {}] | {}\n",
        format_name(&clip.name),
        format_position(&clip.time_range.start, PositionContext::Project, properties),
        format_position(&clip.time_range.end, PositionContext::Project, properties),
        props.join(", ")
    ));
    if !clip.gain_envelope.is_empty() {
        out.push_str("  gain_envelope:\n");
        for point in &clip.gain_envelope {
            let authored = point
                .authored_position
                .as_deref()
                .filter(|position| authored_source_position_matches(position, point.position));
            let position = match authored {
                Some(position) => format_position(position, PositionContext::SourceTime, None),
                None => format!("{}s", format_number(point.position)),
            };
            out.push_str(&format!(
                "    @{} {}dB\n",
                position,
                format_signed(point.gain_db)
            ));
        }
    }
    for marker in &clip.warp_markers {
        out.push_str(&format!(
            "  warp: {}s -> {}s\n",
            format_number(marker.source_seconds),
            format_number(marker.target_seconds)
        ));
    }
}

fn authored_source_position_matches(position: &Position, seconds: f64) -> bool {
    position.time_terms().is_some_and(|time| {
        let value = time.to_f64();
        (value - seconds).abs() <= 1e-9 * seconds.abs().max(1.0)
    })
}

fn serialize_vocal_tune(tune: &VocalTune, out: &mut String) {
    let mut props = Vec::new();
    if let Some(clip) = &tune.clip {
        props.push(format!("clip: {}", format_name(clip)));
    }
    if let Some(track) = &tune.track {
        props.push(format!("track: {}", format_name(track)));
    }
    if let Some(scale) = &tune.scale {
        props.push(format!("scale: {}", format_key(scale)));
    }
    if tune.snap != VocalSnapPolicy::Auto {
        props.push(format!("snap: {}", tune.snap.as_str()));
    }
    if let Some(reference) = &tune.reference {
        props.push(format!("reference: {}", format_name(reference)));
    }
    if tune.snap_cap_cents != 100.0 {
        props.push(format!("cap: {}ct", format_number(tune.snap_cap_cents)));
    }
    if tune.snap_window_cents != 35.0 {
        props.push(format!(
            "window: {}ct",
            format_number(tune.snap_window_cents)
        ));
    }
    if tune.max_move_seconds != 0.120 {
        props.push(format!(
            "max_move: {}",
            format_seconds(tune.max_move_seconds)
        ));
    }
    props.push(format!("amount: {}%", format_number(tune.amount)));
    if tune.retune_seconds != 0.025 {
        props.push(format!("retune: {}", format_seconds(tune.retune_seconds)));
    }
    if tune.formant_cents != 0.0 {
        props.push(format!("formant: {}ct", format_signed(tune.formant_cents)));
    }
    if tune.vibrato != VocalVibratoMode::Preserve {
        props.push(format!("vibrato: {}", tune.vibrato.as_str()));
    }
    out.push_str(&format!("@vocal_tune {}", format_name(&tune.name)));
    if !props.is_empty() {
        out.push_str(&format!(" | {}", props.join(", ")));
    }
    out.push('\n');
    for note in &tune.notes {
        let authored = note
            .authored_position
            .as_deref()
            .filter(|position| authored_source_position_matches(position, note.at));
        let position = match authored {
            Some(position) => format_position(position, PositionContext::SourceTime, None),
            None => format!("{}s", format_number(note.at)),
        };
        let mut line = format!("  @{}", position);
        if let Some(target) = &note.target {
            line.push(' ');
            line.push_str(&format_vocal_target(target));
        }
        if let Some(amount) = note.amount {
            line.push_str(&format!(" amount={}%", format_number(amount)));
        }
        if let Some(retune) = note.retune_seconds {
            line.push_str(&format!(" retune={}", format_seconds(retune)));
        }
        if let Some(formant) = note.formant_cents {
            line.push_str(&format!(" formant={}ct", format_signed(formant)));
        }
        if let Some(start) = note.start_seconds {
            line.push_str(&format!(" start={}", format_seconds(start)));
        }
        if let Some(length) = note.length {
            line.push_str(&format!(" length={}", format_number(length)));
        }
        if let Some(vibrato) = note.vibrato {
            line.push_str(&format!(" vibrato={}", vibrato.as_str()));
        }
        if note.bypass {
            line.push_str(" bypass=true");
        }
        out.push_str(&line);
        out.push('\n');
    }
}

fn serialize_vocal_harmony(harmony: &VocalHarmony, out: &mut String) {
    let mut props = Vec::new();
    if let Some(clip) = &harmony.clip {
        props.push(format!("clip: {}", format_name(clip)));
    }
    if let Some(track) = &harmony.track {
        props.push(format!("track: {}", format_name(track)));
    }
    props.push(format!("interval: {}", harmony.interval));
    props.push(format!("vol: {}dB", format_signed(harmony.level_db)));
    if harmony.pan != 0.0 {
        props.push(format!("pan: {}", format_signed(harmony.pan)));
    }
    out.push_str(&format!("@vocal_harmony {}", format_name(&harmony.name)));
    if !props.is_empty() {
        out.push_str(&format!(" | {}", props.join(", ")));
    }
    out.push('\n');
}

pub(crate) fn format_vocal_target(target: &VocalTarget) -> String {
    match target {
        VocalTarget::Pitch(midi) => format_midi(*midi),
        VocalTarget::Cents(cents) => format!("{}ct", format_number(*cents)),
        VocalTarget::Semitones(semitones) => {
            format!("{}st", format_signed_always(*semitones))
        }
        VocalTarget::OffsetCents(cents) => format!("{}ct", format_signed_always(*cents)),
        VocalTarget::Degree { degree, octave } => format!("{degree}@{octave}"),
    }
}

/// Milliseconds when the conversion is lossless, otherwise plain seconds.
fn format_seconds(seconds: f64) -> String {
    let millis = format_number(seconds * 1000.0);
    if millis
        .parse::<f64>()
        .ok()
        .map(|value| (value / 1000.0).to_bits())
        == Some(seconds.to_bits())
    {
        format!("{millis}ms")
    } else {
        format!("{}s", format_number(seconds))
    }
}

fn format_signed_always(value: f64) -> String {
    if value >= 0.0 {
        format!("+{}", format_number(value))
    } else {
        format!("-{}", format_number(value.abs()))
    }
}

fn format_midi(midi: u8) -> String {
    const NAMES: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    format!(
        "{}{}",
        NAMES[(midi % 12) as usize],
        i32::from(midi) / 12 - 1
    )
}

/// The engine's follower is the only control law; this writes the settings.
fn serialize_control_source(source: &ControlSource, out: &mut String) {
    let tap = source
        .tap
        .as_ref()
        .map(|tap| format!("from: {tap}"))
        .unwrap_or_else(|| format!("from: track({})", format_name(&source.source_track)));
    let mut props = vec![tap];
    props.push(format!("attack: {}", format_seconds(source.attack)));
    props.push(format!("release: {}", format_seconds(source.release)));
    if let Some(lfo) = &source.lfo {
        props.push(format!(
            "lfo: {}@{}Hz",
            lfo_shape_name(lfo.shape),
            format_number(lfo.rate_hz)
        ));
        if source.lfo_depth != 1.0 {
            props.push(format!("lfo_depth: {}", format_number(source.lfo_depth)));
        }
    }
    if let Some(formula) = &source.formula {
        props.push(format!("formula: {formula}"));
    }
    if source.scale != 1.0 {
        props.push(format!("scale: {}", format_number(source.scale)));
    }
    if source.offset != 0.0 {
        props.push(format!("offset: {}", format_number(source.offset)));
    }
    if source.curve != ControlCurve::Linear {
        props.push(format!("curve: {}", control_curve_name(source.curve)));
    }
    out.push_str(&format!(
        "@control_source {} | {}\n",
        format_name(&source.name),
        props.join(", ")
    ));
}

fn lfo_shape_name(shape: ControlLfoShape) -> &'static str {
    match shape {
        ControlLfoShape::Sine => "sine",
        ControlLfoShape::Triangle => "triangle",
        ControlLfoShape::Square => "square",
        ControlLfoShape::Saw => "saw",
    }
}

fn control_curve_name(curve: ControlCurve) -> &'static str {
    match curve {
        ControlCurve::Linear => "linear",
        ControlCurve::Squared => "squared",
        ControlCurve::Sqrt => "sqrt",
        ControlCurve::Log => "log",
    }
}

fn serialize_control_link(link: &ControlLink, out: &mut String) {
    out.push_str(&format!(
        "@control_link {} | from: {}\n",
        format_name(&link.name),
        control_link_source_name(&link.source)
    ));
    for target in &link.targets {
        let mut parts = if let Some(address) = &target.address {
            vec![
                format!("target: {}", address.canonical_text()),
                format!("formula: {}", target.formula),
            ]
        } else {
            vec![
                format!("track: {}", format_name(&target.track)),
                format!("param: {}", format_param(&target.param)),
                format!("formula: {}", target.formula),
            ]
        };
        if let Some(amount) = target.amount {
            parts.push(format!("amount: {}", format_link_amount(amount)));
        }
        if let Some(mapping) = &target.value_mapping {
            parts.push(format_automation_mapping(mapping));
        }
        if target.smoothing_ms > 0 {
            parts.push(format!("smoothing: {}ms", target.smoothing_ms));
        }
        out.push_str(&format!("  -> {}\n", parts.join(", ")));
    }
}

fn control_link_source_name(source: &ControlLinkSource) -> String {
    match source {
        ControlLinkSource::MidiCc {
            channel,
            controller,
        } => {
            if *channel == default_midi_channel() {
                format!("cc({controller})")
            } else {
                format!("cc({controller}, {channel})")
            }
        }
        ControlLinkSource::Macro { index } => format!("macro({index})"),
        ControlLinkSource::PresetMacro { preset, index } => {
            format!("macro({index}, {})", format_name(preset))
        }
        ControlLinkSource::Lane { track, param } => {
            format!("lane({}, {})", format_name(track), format_name(param))
        }
        ControlLinkSource::ControlSource { name } => format_name(name),
    }
}

fn format_link_amount(amount: f64) -> String {
    let percent = amount * 100.0;
    if format_number(percent)
        .parse::<f64>()
        .ok()
        .map(|value| (value / 100.0).to_bits())
        == Some(amount.to_bits())
    {
        format!("{}%", format_number(percent))
    } else {
        format_number(amount)
    }
}

/// Quote a parameter key only when it is not a bare token the grammar accepts.
fn format_param(param: &str) -> String {
    let mut chars = param.chars();
    let bare = chars
        .next()
        .map(|c| c.is_ascii_alphanumeric() || c == '_')
        .unwrap_or(false)
        && param
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-');
    if bare {
        param.to_string()
    } else {
        format!("\"{}\"", param.replace('"', "'"))
    }
}

fn serialize_preset_def(preset: &PresetDef, out: &mut String) {
    let mut header_props = Vec::new();
    if let Some(source) = &preset.source {
        header_props.push(format!("source: {source}"));
    }
    if let Some(plugin) = &preset.plugin {
        header_props.push(format!("plugin: \"{}\"", escape_quotes(plugin)));
    }
    if let Some(program) = preset.program {
        header_props.push(format!("program: {program}"));
    }
    if let Some(patch) = &preset.patch {
        header_props.push(format!("patch: \"{}\"", escape_quotes(patch)));
    }
    if let Some(file) = &preset.file {
        header_props.push(format!("file: \"{}\"", escape_quotes(file)));
    }
    if let Some(root) = &preset.root_note {
        header_props.push(format!("root_note: {}", format_pitch(root)));
    }
    if let Some(ext) = &preset.extends {
        header_props.push(format!("extends: {}", format_name(ext)));
    }
    if let Some(range) = preset.bend_range {
        header_props.push(format!("bend_range: {}", format_number(range)));
    }
    out.push_str(&format!("@preset {}", format_name(&preset.name)));
    if !header_props.is_empty() {
        out.push_str(&format!(" | {}", header_props.join(", ")));
    }
    out.push('\n');
    if let Some(create_from) = &preset.create_from {
        match create_from {
            crate::ast::CreateFrom::Native(path) => out.push_str(&format!(
                "  create_from: native(\"{}\")\n",
                escape_quotes(path)
            )),
            crate::ast::CreateFrom::File(path) => out.push_str(&format!(
                "  create_from: file(\"{}\")\n",
                escape_quotes(path)
            )),
        }
    }
    if let Some(state) = &preset.state {
        out.push_str(&format!("  state: \"{}\"\n", escape_quotes(state)));
    }
    if !preset.params.is_empty() {
        out.push_str("  params: {");
        for (i, (k, v)) in preset.params.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(&format!("{}: {}", k, format_map_value(v)));
        }
        out.push_str("}\n");
    }
    if !preset.effects.is_empty() {
        serialize_effects(&preset.effects, out);
    }
}

/// True when a preset document is a drum kit lowered from `@kit`.
pub fn is_kit_preset(preset: &PresetDef) -> bool {
    preset.source.as_deref() == Some("builtin")
        && preset.plugin.as_deref() == Some(crate::DRUMKIT_PLUGIN_ID)
}

fn kit_field<'a>(params: &'a [(String, ParamValue)], key: &str) -> Option<&'a ParamValue> {
    params
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn serialize_kit(preset: &PresetDef, out: &mut String) {
    out.push_str(&format!("@kit {}", format_name(&preset.name)));
    if let Some(value) = kit_field(&preset.params, "kit.max_voices")
        && let Some(voices) = value.as_f64()
    {
        out.push_str(&format!(" | max_voices: {}", format_number(voices)));
    }
    out.push('\n');

    let mut pads: Vec<&str> = Vec::new();
    for (key, _) in &preset.params {
        let pad = key
            .strip_prefix("pad.")
            .or_else(|| key.strip_prefix("layer."))
            .and_then(|rest| rest.split_once('.').map(|(pad, _)| pad));
        if let Some(pad) = pad
            && !pads.contains(&pad)
        {
            pads.push(pad);
        }
    }

    for pad in pads {
        let mut fields = Vec::new();
        for field in [
            "note", "gain", "pan", "tune", "cents", "decay", "release", "reverse", "one_shot",
            "choke", "voice",
        ] {
            if let Some(value) = kit_field(&preset.params, &format!("pad.{pad}.{field}")) {
                fields.push(format!("{field}: {}", format_param_value(value)));
            }
        }
        out.push_str(&format!("  pad {pad}"));
        if !fields.is_empty() {
            out.push_str(" | ");
            out.push_str(&fields.join(", "));
        }
        out.push('\n');

        let mut indices: Vec<u32> = Vec::new();
        for (key, _) in &preset.params {
            if let Some(rest) = key.strip_prefix(&format!("layer.{pad}."))
                && let Some((index, _)) = rest.split_once('.')
                && let Ok(index) = index.parse::<u32>()
                && !indices.contains(&index)
            {
                indices.push(index);
            }
        }
        indices.sort_unstable();
        for index in indices {
            let prefix = format!("layer.{pad}.{index}.");
            let mut fields = Vec::new();
            for field in ["low", "high", "sample", "gain"] {
                if let Some(value) = kit_field(&preset.params, &format!("{prefix}{field}")) {
                    fields.push(format!("{field}: {}", format_map_value(value)));
                }
            }
            out.push_str(&format!("  layer {pad} | {}\n", fields.join(", ")));
        }
    }
}

fn serialize_track(
    track: &Track,
    properties: Option<&ProjectProperties>,
    mut lane_edit: Option<(usize, &AutomationLane)>,
    out: &mut String,
) {
    // Header — include both instrument and preset if set
    let mut inline_props = Vec::new();
    if let Some(preset) = &track.preset {
        inline_props.push(format!("preset: {}", format_name(preset)));
    }
    // Always include instrument (even when preset is set)
    inline_props.push(format!("instrument: {}", track.instrument.as_path()));
    if let Some(engine) = &track.engine {
        inline_props.push(format!("engine: {}", engine));
    }
    if let Some(channel) = track.channel {
        inline_props.push(format!("ch: {channel}"));
    }
    if let Some(port) = track.output_port {
        inline_props.push(format!("port: {port}"));
    }
    if let Some(pair) = track.output_pair {
        inline_props.push(format!("pair: {pair}"));
    }
    if let Some(color) = &track.mix.overrides.color {
        inline_props.push(format!("color: \"{}\"", escape_quotes(color)));
    }
    if track.mix.mute {
        inline_props.push("mute".to_string());
    }
    out.push_str(&format!(
        "@track {} | {}\n",
        format_name(&track.name),
        inline_props.join(", ")
    ));

    // Mix: header owns mute and color; solo is preview state and never written.
    let mut props = Vec::new();
    if track.mix.volume_db != 0.0 {
        props.push(format!("vol: {}dB", format_signed(track.mix.volume_db)));
    }
    if track.mix.pan != 0.0 {
        props.push(format!("pan: {}", format_number_float(track.mix.pan)));
    }
    if let Some(output) = &track.mix.output {
        props.push(format!("output: {}", format_name(output)));
    }
    if track.mix.stereo_balance {
        props.push("pan_law: balance".to_string());
    }
    for send in &track.mix.sends {
        let destination = send
            .destination
            .as_ref()
            .map(RouteDestination::canonical_text)
            .unwrap_or_else(|| format_name(&send.target));
        let aux = send
            .source
            .as_ref()
            .map(|source| format!("{}.out{}->", format_name(&source.owner), source.output))
            .unwrap_or_default();
        let tap = send.effective_tap();
        let map_needed = tap != RouteTap::Post
            || send.pan != 0.0
            || send.layout.is_some()
            || !matches!(send.scope, RouteScope::All)
            || send.name.is_some();
        let inner = if map_needed {
            let mut props = Vec::new();
            if send.amount.to_bits() != 1.0_f64.to_bits() {
                let percent = send.amount * 100.0;
                let percent_spelling = if format_number(percent)
                    .parse::<f64>()
                    .ok()
                    .map(|value| (value / 100.0).to_bits())
                    == Some(send.amount.to_bits())
                {
                    Some(percent)
                } else {
                    None
                };
                let level = RouteLevel {
                    amount: send.amount,
                    percent: percent_spelling,
                };
                if let Some(text) = format_route_level(&level) {
                    props.push(format!("level: {text}"));
                }
            }
            if tap != RouteTap::Post {
                props.push(format!("tap: {}", tap.keyword()));
            }
            if send.pan != 0.0 {
                props.push(format!("pan: {}", format_number_float(send.pan)));
            }
            if let Some(layout) = &send.layout {
                props.push(format!("layout: {}", format_name(layout)));
            }
            if let RouteScope::Placement(placement) = &send.scope {
                props.push(format!("scope: placement({})", format_name(placement)));
            }
            if let Some(name) = &send.name {
                props.push(format!("name: {}", format_name(name)));
            }
            format!("{aux}{destination}: {{{}}}", props.join(", "))
        } else {
            // Percent conversion is not exactly invertible for every f64.
            // Preserve the legacy spelling where lossless, otherwise write
            // the linear gain directly to retain exact editable state.
            let percent = format_number(send.amount * 100.0);
            let value = if percent.parse::<f64>().ok().map(|v| (v / 100.0).to_bits())
                == Some(send.amount.to_bits())
            {
                format!("{percent}%")
            } else {
                format_number_float(send.amount)
            };
            format!("{aux}{destination}: {value}")
        };
        props.push(format!("send({inner})"));
    }
    if track.mix.polarity_inverted {
        props.push("polarity: invert".to_string());
    }
    if !track.mix.latency_compensation.is_on() {
        props.push(format!("pdc: {}", track.mix.latency_compensation.as_str()));
    }
    if track.mix.latency_offset != 0 {
        props.push(format!("latency: {}", track.mix.latency_offset));
    }
    if !track.mix.smart_disable {
        props.push("smart_disable: false".to_string());
    }
    if let Some(gain) = &track.mix.control_gain {
        props.push(format!(
            "control({}: {}dB)",
            format_name(&gain.source),
            format_signed(gain.depth_db)
        ));
    }
    if let Some(display_name) = &track.mix.overrides.display_name {
        props.push(format!("display_name: \"{}\"", escape_quotes(display_name)));
    }
    if track.mix.overrides.solo_safe {
        props.push("solo_safe: true".to_string());
    }
    if !props.is_empty() {
        out.push_str(&format!("  mix: | {}\n", props.join(", ")));
    }

    // Effects
    if !track.effects.is_empty() {
        serialize_effects(&track.effects, out);
    }

    serialize_input_routes(&track.input_routes, out);

    // Engine params
    if let Some(ref engine_params) = track.engine_params {
        out.push_str("  engine_params: {");
        for (i, (k, v)) in engine_params.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(&format!("{}: {}", k, format_map_value(v)));
        }
        out.push_str("}\n");
    }

    // Inline patterns (new model)
    if let Some(timeline) = &track.performance {
        out.push_str("  performance: {\n");
        for event in &timeline.events {
            out.push_str(&format!(
                "    @{} ch{} {};\n",
                event.quarter,
                event.channel,
                crate::performance::format_command(&event.message)
            ));
        }
        out.push_str("  }\n");
    }
    for pattern in &track.inline_patterns {
        serialize_pattern_def(pattern, out);
    }

    // Clips
    for clip in track.pattern_clips() {
        out.push_str(&format!("  clip: {} [", format_name(&clip.pattern)));
        out.push_str(&format_position(
            &clip.time_range.start,
            PositionContext::Project,
            properties,
        ));
        out.push_str(&format!(
            " - {}]",
            format_position(&clip.time_range.end, PositionContext::Project, properties)
        ));
        if clip.offset_quarters != 0.0 {
            out.push_str(&format!(
                ", offset: {}q",
                format_number(clip.offset_quarters)
            ));
        }
        if clip.loop_quarters != 0.0 {
            out.push_str(&format!(", loop: {}q", format_number(clip.loop_quarters)));
        }
        if let Some(id) = &clip.id {
            out.push_str(&format!(", id: {}", format_name(id)));
        }
        out.push('\n');
    }

    // Phrases
    for phrase in &track.phrases {
        serialize_phrase(phrase, properties, out);
    }

    // Patterns
    for pattern in &track.patterns {
        serialize_pattern(pattern, properties, out);
    }

    // Automation
    for (index, lane) in track.automation().enumerate() {
        let lane = if lane_edit.is_some_and(|(edited, _)| edited == index) {
            lane_edit.take().expect("matched the edited lane").1
        } else {
            lane
        };
        serialize_automation(lane, properties, out);
    }
    if let Some((_, lane)) = lane_edit {
        serialize_automation(lane, properties, out);
    }

    // Post-insert gain clips, including the ones a hairpin expands to
    serialize_gain_automation(&track.gain_automation, properties, out);
}

fn serialize_phrase(phrase: &Phrase, properties: Option<&ProjectProperties>, out: &mut String) {
    out.push_str(&format!("  @phrase {}", format_name(&phrase.name)));
    if let Some(tr) = &phrase.time_range {
        out.push_str(&format!(
            " [{} - {}]",
            format_position(&tr.start, PositionContext::Project, properties),
            format_position(&tr.end, PositionContext::Project, properties)
        ));
    }
    let mut props = Vec::new();
    if let Some(channel) = phrase.channel {
        props.push(format!("ch: {channel}"));
    }
    if let Some(lane) = phrase.playlist_lane {
        props.push(format!("playlist_lane: {lane}"));
    }
    if !props.is_empty() {
        out.push_str(&format!(" | {}", props.join(", ")));
    }
    out.push('\n');

    serialize_pedal_events(&phrase.pedals, out);
    serialize_hairpins(phrase, properties, out);
    serialize_event_stream(&phrase.events, &phrase.controllers, out);
}

/// Hairpin marks carry their own position, like pedals. The expansion is shown
/// as a comment because a line the parser would read back is a second ramp on
/// the same span.
fn serialize_hairpins(phrase: &Phrase, properties: Option<&ProjectProperties>, out: &mut String) {
    let expansions = properties
        .map(|properties| crate::dynamics::expand_phrase(phrase, properties).unwrap_or_default())
        .unwrap_or_default();
    for (index, mark) in phrase.hairpins.iter().enumerate() {
        serialize_hairpin_mark(mark, out);
        if let Some(expansion) = expansions.iter().find(|expansion| expansion.mark == index) {
            let mut line = String::new();
            serialize_gain_automation(std::slice::from_ref(&expansion.clip), properties, &mut line);
            out.push_str(&format!("    // {}\n", line.trim()));
        }
    }
}

/// Pattern hairpins keep the phrase's spelling but show no expansion comment:
/// a mark expands once per placement, so there is no single clip to name.
fn serialize_pattern_hairpins(hairpins: &[HairpinMark], out: &mut String) {
    for mark in hairpins {
        serialize_hairpin_mark(mark, out);
    }
}

fn serialize_hairpin_mark(mark: &HairpinMark, out: &mut String) {
    out.push_str(&format!(
        "    @{} {}\n",
        format_clip_f64(mark.beat),
        mark.kind.keyword()
    ));
}

/// Pedal marks carry their own position, so they keep the order they were
/// written in and never disturb the sequential note lines below them.
fn serialize_pedal_events(pedals: &[PedalEvent], out: &mut String) {
    for pedal in pedals {
        out.push_str(&format!(
            "    @{} pedal {}\n",
            format_clip_f64(pedal.beat),
            if pedal.down { "down" } else { "up" }
        ));
    }
}

fn position_matches_start(position: &Position, start_beat: f64) -> bool {
    if position.time_terms().is_some() {
        return true;
    }
    match position.resolve_clip_quarters(None, crate::units::Rational::from_i128(120)) {
        Ok(quarters) => {
            let expected = quarters.to_f64();
            let tolerance = 1e-9 * start_beat.abs().max(1.0);
            (expected - start_beat).abs() <= tolerance
        }
        Err(_) => false,
    }
}

fn note_position_matches(event: &NoteEvent, position: &Position) -> bool {
    position_matches_start(position, event.start_beat)
}

fn push_note_group_line(
    events: &[NoteEvent],
    index: usize,
    group_end: usize,
    sequential_beat: f64,
    out: &mut String,
) {
    let event = &events[index];
    out.push_str("    ");
    if event.grace {
        out.push_str("@grace ");
    }
    let position = event
        .position
        .as_deref()
        .filter(|position| note_position_matches(event, position));
    if let Some(position) = position {
        out.push_str(&format!("@{} ", format_note_position(position)));
    } else if event.position.is_some()
        || event.explicit_position
        || (event.start_beat - sequential_beat).abs() > 0.001
    {
        out.push_str(&format!("@{} ", format_clip_f64(event.start_beat)));
    }
    out.push_str(&format_pitch(&event.pitch));
    out.push(' ');
    push_note_tail(event, out);
    for member in &events[index + 1..group_end] {
        out.push_str(", ");
        out.push_str(&format_pitch(&member.pitch));
        out.push(' ');
        push_note_tail(member, out);
    }
    out.push('\n');
}

const EVENT_TIE_TOLERANCE: f64 = 1e-9;

fn controller_precedes_event(controller_start: f64, event_start: f64) -> bool {
    (controller_start - event_start).abs() <= EVENT_TIE_TOLERANCE || controller_start < event_start
}

fn serialize_event_stream(events: &[NoteEvent], controllers: &[ControllerEvent], out: &mut String) {
    let mut sequential_beat = 0.0;
    let mut index = 0;
    let mut controller_index = 0;
    while index < events.len() || controller_index < controllers.len() {
        let emit_controller = match (events.get(index), controllers.get(controller_index)) {
            (Some(event), Some(controller)) => {
                controller_precedes_event(controller.start_beat, event.start_beat)
            }
            (None, Some(_)) => true,
            _ => false,
        };
        if emit_controller {
            let controller = &controllers[controller_index];
            push_controller_line(controller, sequential_beat, out);
            sequential_beat = sequential_beat.max(controller.start_beat);
            controller_index += 1;
            continue;
        }
        let event = &events[index];
        let is_rest = event.modifiers.iter().any(|(key, _)| key == "rest");
        if is_rest {
            out.push_str(&format!("    rest {}\n", format_duration(&event.duration)));
            sequential_beat = sequential_beat.max(event.start_beat + event.duration.to_beats());
            index += 1;
            continue;
        }
        let group_end = comma_group_end(events, index);
        push_note_group_line(events, index, group_end, sequential_beat, out);
        sequential_beat = sequential_beat.max(event.start_beat + event.duration.to_beats());
        index = group_end;
    }
}

pub(crate) fn write_controller(kind: &ControllerKind, out: &mut String) {
    match kind {
        ControllerKind::ControlChange { controller, value } => {
            out.push_str(&format!("cc{controller} {value}"));
        }
        ControllerKind::PitchBend {
            value: PitchBendValue::Semitones { semitones },
        } => {
            out.push_str(&format!("bend {}st", format_number(*semitones)));
        }
        ControllerKind::PitchBend {
            value: PitchBendValue::Raw { value },
        } => {
            out.push_str(&format!("bend raw={value}"));
        }
        ControllerKind::ChannelPressure { pressure } => {
            out.push_str(&format!("pressure {pressure}"));
        }
        ControllerKind::PolyPressure { note, pressure } => {
            out.push_str(&format!("poly {} {pressure}", format_pitch(note)));
        }
    }
}

fn push_controller_line(controller: &ControllerEvent, sequential_beat: f64, out: &mut String) {
    out.push_str("    ");
    let position = controller
        .position
        .as_deref()
        .filter(|position| position_matches_start(position, controller.start_beat));
    if let Some(position) = position {
        out.push_str(&format!("@{} ", format_note_position(position)));
    } else if controller.position.is_some()
        || (controller.start_beat - sequential_beat).abs() > 0.001
    {
        out.push_str(&format!("@{} ", format_clip_f64(controller.start_beat)));
    }
    write_controller(&controller.kind, out);
    if let Some(channel) = controller.channel {
        out.push_str(&format!(" ch={channel}"));
    }
    out.push('\n');
}

/// End (exclusive) of the comma list starting at `index`; the members differ
/// only in pitch.
fn comma_group_end(events: &[NoteEvent], index: usize) -> usize {
    let first = &events[index];
    let mut end = index + 1;
    while end < events.len()
        && shares_comma_event(first, &events[end])
        // A comma list refuses a repeated pitch, so a legacy duplicate stays its
        // own event instead of becoming `C4 q, C4 q`.
        && !events[index..end]
            .iter()
            .any(|member| member.pitch == events[end].pitch)
    {
        end += 1;
    }
    end
}

fn shares_comma_event(left: &NoteEvent, right: &NoteEvent) -> bool {
    !right.modifiers.iter().any(|(key, _)| key == "rest")
        && (left.start_beat - right.start_beat).abs() <= 1e-6
        && left.explicit_position == right.explicit_position
        && left.position == right.position
        && left.position.as_deref().and_then(Position::authored_text)
            == right.position.as_deref().and_then(Position::authored_text)
        && left.duration == right.duration
        && left.dynamics == right.dynamics
        && left.velocity == right.velocity
        && left.channel == right.channel
        && left.articulation == right.articulation
        && left.vibrato == right.vibrato
        && left.expression == right.expression
        && left.pitch_bend == right.pitch_bend
        && left.muted == right.muted
        && left.grace == right.grace
        && left.text == right.text
        && left.modifiers == right.modifiers
}

/// Everything after the pitch: duration, dynamics and modifiers.
fn push_note_tail(event: &NoteEvent, out: &mut String) {
    out.push_str(&format_duration(&event.duration));

    if let Some(dyn_val) = &event.dynamics {
        out.push_str(&format!(" {}", format_dynamics(dyn_val)));
    }
    if let Some(vel) = event.velocity {
        out.push_str(&format!(" v={}", vel));
    }
    if let Some(channel) = event.channel {
        out.push_str(&format!(" ch={channel}"));
    }
    if event.muted {
        out.push_str(" muted=true");
    }
    if let Some(ref txt) = event.text {
        out.push_str(&format!(" text=\"{}\"", txt));
    }

    if let Some(art) = &event.articulation {
        out.push_str(&format!(" articulation={}", format_articulation(art)));
    }

    if let Some(vib) = &event.vibrato {
        out.push_str(" vibrato={");
        let mut params = Vec::new();
        if let Some(rate) = vib.rate_hz {
            params.push(format!("rate: {}Hz", format_number(rate)));
        }
        if let Some(depth) = vib.depth_cents {
            params.push(format!("depth: {}ct", format_number(depth)));
        }
        if let Some(delay) = vib.delay_s {
            params.push(format!("delay: {}s", format_number(delay)));
        }
        out.push_str(&params.join(", "));
        out.push('}');
    }

    if let Some(curves) = &event.expression {
        for curve in curves {
            out.push_str(&format!(
                " expression={{{}: {}",
                curve.param,
                format_param_value(&curve.start)
            ));
            if let Some(end) = &curve.end {
                out.push_str(&format!("->{}", format_param_value(end)));
            }
            out.push('}');
        }
    }

    if let Some(bend) = event.pitch_bend {
        out.push_str(&format!(" bend={}ct", format_number(bend)));
    }

    if event.muted {
        out.push_str(" muted=true");
    }

    // Generic modifiers (skip "rest" which we already handled)
    for (key, val) in &event.modifiers {
        if key == "rest" {
            continue;
        }
        if key == crate::gliss::MODIFIER {
            out.push_str(&format_gliss(val));
            continue;
        }
        let value = if key == "pitch_curve" {
            format_map_value(val)
        } else {
            format_param_value(val)
        };
        out.push_str(&format!(" {}={}", key, value));
    }
}

/// A mark prints as it was written: bare `gliss` for the next note, then the
/// value in its own spelling.
fn format_gliss(value: &ParamValue) -> String {
    match value {
        ParamValue::String(text) if text == crate::gliss::NEXT => " gliss".to_string(),
        _ => format!(" gliss={}", format_param_value(value)),
    }
}

fn serialize_pattern(pattern: &Pattern, properties: Option<&ProjectProperties>, out: &mut String) {
    out.push_str(&format!("  @pattern {}", format_name(&pattern.name)));
    if let Some(tr) = &pattern.time_range {
        out.push_str(&format!(
            " [{} - {}]",
            format_position(&tr.start, PositionContext::Project, properties),
            format_position(&tr.end, PositionContext::Project, properties)
        ));
    }
    if pattern.repeat > 1 {
        out.push_str(&format!(", x{}", pattern.repeat));
    }
    out.push('\n');

    serialize_event_stream(&[], &pattern.controllers, out);
    for hit in &pattern.hits {
        out.push_str(&format!(
            "    {} {}:{}",
            hit.drum, hit.position.beat, hit.position.subdivision
        ));
        if let Some(dyn_val) = &hit.dynamics {
            out.push_str(&format!(" {}", format_dynamics(dyn_val)));
        }
        if let Some(velocity) = hit.velocity {
            out.push_str(&format!(" v={velocity}"));
        }
        if let Some(channel) = hit.channel {
            out.push_str(&format!(" ch={channel}"));
        }
        if let Some(art) = &hit.articulation {
            out.push_str(&format!(" articulation={}", format_drum_articulation(art)));
        }
        serialize_hit_modifiers(hit, out);
        out.push('\n');
    }
}

fn serialize_hit_modifiers(hit: &HitEvent, out: &mut String) {
    for (key, value) in &hit.modifiers {
        let value = match value {
            // The generic number formatter rounds to four decimal places.
            ParamValue::Number(offset) if key == "grid_offset_beats" => offset.to_string(),
            _ => format_param_value(value),
        };
        out.push_str(&format!(" {key}={value}"));
    }
}

fn serialize_automation(
    lane: &AutomationLane,
    properties: Option<&ProjectProperties>,
    out: &mut String,
) {
    let target = lane
        .address
        .as_ref()
        .map(|address| address.canonical_text())
        .unwrap_or_else(|| lane.param.clone());
    out.push_str(&format!("  automation: {target}"));
    if let Some(row) = lane.playlist_lane {
        out.push_str(&format!(" playlist_lane={row}"));
    }
    if let Some(range) = &lane.time_range {
        out.push_str(&format!(
            " [{} - {}]",
            format_automation_position(&range.start, lane.ppq, properties),
            format_automation_position(&range.end, lane.ppq, properties)
        ));
    }
    if lane.muted {
        out.push_str(" muted");
    }
    if lane.hold {
        out.push_str(" hold");
    }
    if lane.mode != LaneMode::Envelope {
        out.push_str(&format!(" mode={}", lane.mode.keyword()));
        if lane.is_lfo() {
            serialize_lane_lfo(&lane.lfo, out);
        }
    }
    if lane.smoothing_ms != 0.0 {
        out.push_str(&format!(
            " smoothing={}",
            format_param_value(&ParamValue::Time(lane.smoothing_ms / 1000.0))
        ));
    }
    if lane.preserve_discontinuities {
        out.push_str(" discontinuities");
    }
    serialize_automation_mapping(lane.value_mapping.as_ref(), out);
    if lane.ppq != 0 {
        out.push_str(&format!(" [ppq={}]", lane.ppq));
    }
    out.push_str(" {");
    let points: Vec<String> = lane
        .points
        .iter()
        .map(|p| {
            let value = match &p.value {
                ParamValue::Number(value) if lane.is_recorded() => value.to_string(),
                value => format_param_value(value),
            };
            let mut text = format!(
                "{}={value}",
                format_automation_position(&p.position, lane.ppq, properties)
            );
            if p.curve != Curve::Linear {
                write_automation_curve(&mut text, p.curve);
            }
            if let Some(curvature) = p.curvature {
                text.push_str(&format!(" curvature={}", format_number(curvature)));
            }
            if let Some(tension) = p.tension {
                text.push_str(&format!(" tension={}", format_number(tension)));
            }
            text
        })
        .collect();
    out.push_str(&points.join(", "));
    out.push_str("}\n");
}

/// Only non-default cycle controls are written, so a lane that never used them
/// keeps its old text byte for byte.
fn serialize_lane_lfo(lfo: &LaneLfo, out: &mut String) {
    match lfo.speed {
        LfoSpeed::Hz { hz } => {
            if hz != 1.0 {
                out.push_str(&format!(" speed={}Hz", format_number(hz)));
            }
        }
        LfoSpeed::Note {
            numerator,
            denominator,
        } => {
            out.push_str(&format!(" speed={numerator}/{denominator}"));
        }
    }
    if lfo.phase_cycles != 0.0 {
        out.push_str(&format!(" phase={}cycles", format_number(lfo.phase_cycles)));
    }
    if lfo.mult != 1.0 {
        out.push_str(&format!(" mult={}", format_number(lfo.mult)));
    }
    if lfo.pulse_width != 0.5 {
        out.push_str(&format!(" pw={}", format_number(lfo.pulse_width)));
    }
    if lfo.skew != 0.0 {
        out.push_str(&format!(" skew={}", format_number(lfo.skew)));
    }
    if lfo.tension != 0.0 {
        out.push_str(&format!(" tension={}", format_number(lfo.tension)));
    }
    if lfo.amount != 1.0 {
        out.push_str(&format!(" amount={}", format_number(lfo.amount)));
    }
}

fn serialize_effects(effects: &[Effect], out: &mut String) {
    out.push_str("  effects:\n");
    for effect in effects {
        out.push_str("    - ");
        if let Some(label) = &effect.label {
            out.push_str(&format!("{} | ", format_name(label)));
        }
        out.push_str(&format_effect_type(&effect.effect_type));
        let mut params = effect.params.clone();
        if effect.bypass {
            params.push(("bypass".to_string(), ParamValue::Bool(true)));
        }
        if let Some(ref sc) = effect.sidechain_source {
            params.push(("sidechain".to_string(), ParamValue::String(sc.clone())));
        }
        if !params.is_empty() {
            let param_list: Vec<String> = params
                .iter()
                .map(|(k, v)| format!("{}={}", k, format_effect_value(v)))
                .collect();
            out.push_str(&format!(": {}", param_list.join(", ")));
        }
        out.push('\n');
    }
}

/// One `route:` line per device-input route. The audio kind is the default and
/// is left implicit, so a project without control routes writes nothing new.
fn serialize_input_routes(routes: &[InputRoute], out: &mut String) {
    for route in routes {
        let source = match route.source.as_str() {
            // A source whose name is also a kind keyword needs quotes, or the
            // parser reads it as the kind and loses the name.
            "audio" | "control" => format!("\"{}\"", route.source.replace('"', "'")),
            _ => format_name(&route.source),
        };
        let kind = match route.kind {
            RouteKind::Audio => String::new(),
            RouteKind::Control => "control ".to_string(),
            RouteKind::Midi => "midi ".to_string(),
        };
        out.push_str(&format!(
            "  route: {kind}{source} -> {}\n",
            format_name(&route.target)
        ));
    }
}

fn format_route_level(level: &RouteLevel) -> Option<String> {
    if level.is_default() {
        return None;
    }
    if let Some(percent) = level.percent {
        let round = (percent * 100.0).round() / 100.0 == percent;
        let text = format_number(percent);
        if round
            && text
                .parse::<f64>()
                .ok()
                .map(|value| (value / 100.0).to_bits())
                == Some(level.amount.to_bits())
        {
            return Some(format!("{text}%"));
        }
    }
    if level.amount <= 0.0 {
        return Some("0%".to_string());
    }
    let db = 20.0 * level.amount.log10();
    let rounded = (db * 1e9).round() / 1e9;
    let text = format_number(rounded);
    if text
        .parse::<f64>()
        .ok()
        .map(|value| 10.0_f64.powf(value / 20.0).to_bits())
        == Some(level.amount.to_bits())
    {
        return Some(format!("{text}dB"));
    }
    Some(format!("{}dB", format_number(db)))
}

fn format_route_entry(entry: &RouteEntry) -> String {
    let destination = entry.destination.canonical_text();
    let level = format_route_level(&entry.level);
    if entry.is_plain() {
        return destination;
    }
    if entry.is_compact() {
        return match level {
            Some(level) => format!("{destination}: {level}"),
            None => destination,
        };
    }
    let mut props = Vec::new();
    if let Some(level) = level {
        props.push(format!("level: {level}"));
    }
    if entry.tap != RouteTap::Post {
        props.push(format!("tap: {}", entry.tap.keyword()));
    }
    if entry.pan.to_bits() != 0.0_f64.to_bits() {
        props.push(format!("pan: {}", format_number_float(entry.pan)));
    }
    if let Some(layout) = &entry.layout {
        props.push(format!("layout: {}", format_name(layout)));
    }
    if let RouteScope::Placement(placement) = &entry.scope {
        props.push(format!("scope: placement({})", format_name(placement)));
    }
    if let Some(name) = &entry.name {
        props.push(format!("name: {}", format_name(name)));
    }
    if props.is_empty() {
        return destination;
    }
    format!("{destination}: {{{}}}", props.join(", "))
}

fn serialize_bus(bus: &Bus, properties: Option<&ProjectProperties>, out: &mut String) {
    let mut props = Vec::new();
    if bus.volume_db != 0.0 {
        props.push(format!("vol: {}dB", format_signed(bus.volume_db)));
    }
    if bus.routes_explicit || !bus.route_entries.is_empty() {
        let routes: Vec<String> = bus.route_entries.iter().map(format_route_entry).collect();
        props.push(format!("routes: [{}]", routes.join(", ")));
    }
    if bus.mute {
        props.push("mute".to_string());
    }
    out.push_str(&format!("@bus {}", format_name(&bus.name)));
    if !props.is_empty() {
        out.push_str(&format!(" | {}", props.join(", ")));
    }
    out.push('\n');
    if !bus.effects.is_empty() {
        serialize_effects(&bus.effects, out);
    }
    serialize_input_routes(&bus.input_routes, out);
    for lane in &bus.automation {
        serialize_automation(lane, properties, out);
    }
    serialize_gain_automation(&bus.gain_automation, properties, out);
}

pub(crate) fn format_automation_mapping(mapping: &AutomationValueMapping) -> String {
    let mut text = String::from(match mapping.curve {
        ValueMappingCurve::Linear => "mapping(linear",
        ValueMappingCurve::Exponential => "mapping(exponential",
    });
    if let Some(curvature) = mapping.curvature {
        text.push_str(&format!(", curvature={}", format_number(curvature)));
    }
    if mapping.scale != 1.0 {
        text.push_str(&format!(", scale={}", format_number(mapping.scale)));
    }
    if mapping.offset != 0.0 {
        text.push_str(&format!(", offset={}", format_number(mapping.offset)));
    }
    if let Some(steps) = mapping.input_quantization_steps {
        text.push_str(&format!(", input_quantization_steps={steps}"));
    }
    text.push(')');
    text
}

fn serialize_automation_mapping(mapping: Option<&AutomationValueMapping>, out: &mut String) {
    if let Some(mapping) = mapping {
        out.push(' ');
        out.push_str(&format_automation_mapping(mapping));
    }
}

fn serialize_gain_automation(
    clips: &[GainAutomation],
    properties: Option<&ProjectProperties>,
    out: &mut String,
) {
    for clip in clips {
        let mode = match clip.interpolation {
            GainInterpolation::Step => "step",
            GainInterpolation::Linear => "linear",
            GainInterpolation::Segments => "segments",
        };
        let points = clip
            .points
            .iter()
            .map(|p| {
                let mut text = format!(
                    "{}={}",
                    format_automation_position(&p.position, clip.ppq, properties),
                    format_param_value(&p.value)
                );
                if clip.interpolation == GainInterpolation::Segments {
                    if p.curve != Curve::Linear {
                        write_automation_curve(&mut text, p.curve);
                    }
                    if let Some(k) = p.curvature {
                        text.push_str(&format!(" curvature={}", format_number(k)));
                    }
                    if let Some(tension) = p.tension {
                        text.push_str(&format!(" tension={}", format_number(tension)));
                    }
                }
                text
            })
            .collect::<Vec<_>>();
        let mut attributes = String::new();
        if let Some(row) = clip.playlist_lane {
            attributes.push_str(&format!(" playlist_lane={row}"));
        }
        if clip.preserve_discontinuities {
            attributes.push_str(" discontinuities");
        }
        serialize_automation_mapping(clip.value_mapping.as_ref(), &mut attributes);
        out.push_str(&format!(
            "  gain_automation: {}{} [{} - {}]{} {{{}}}\n",
            mode,
            if clip.ppq == oc_device_schema::automation_curves::DEFAULT_GAIN_PPQ {
                String::new()
            } else {
                format!(" ppq={}", clip.ppq)
            },
            format_automation_position(&clip.time_range.start, clip.ppq, properties),
            format_automation_position(&clip.time_range.end, clip.ppq, properties),
            attributes,
            points.join(", ")
        ));
    }
}

fn serialize_master(master: &Master, properties: Option<&ProjectProperties>, out: &mut String) {
    let mut props = Vec::new();
    if master.volume_db != 0.0 {
        props.push(format!("vol: {}dB", format_signed(master.volume_db)));
    }
    if let Some(loudness) = master.loudness_target {
        props.push(format!("loudness: {}LUFS", format_signed(loudness)));
    }
    out.push_str("@master");
    if !props.is_empty() {
        out.push_str(&format!(" | {}", props.join(", ")));
    }
    out.push('\n');
    if !master.effects.is_empty() {
        serialize_effects(&master.effects, out);
    }
    serialize_input_routes(&master.input_routes, out);
    for lane in &master.automation {
        serialize_automation(lane, properties, out);
    }
    serialize_gain_automation(&master.gain_automation, properties, out);
}

fn serialize_section_inner(
    section: &Section,
    properties: Option<&ProjectProperties>,
    out: &mut String,
) {
    out.push_str(&format!(
        "@section {} [{} - {}]",
        format_name(&section.name),
        format_position(
            &section.time_range.start,
            PositionContext::Project,
            properties
        ),
        format_position(
            &section.time_range.end,
            PositionContext::Project,
            properties
        )
    ));
    let mut props = Vec::new();
    if let Some(rep) = section.repeat {
        props.push(format!("repeat: {rep}"));
    }
    if let Some(label) = &section.label {
        props.push(format!("label: \"{}\"", escape_quotes(label)));
    }
    if let Some(flag) = &section.flags {
        props.push(format!("flags: {}", flag.as_token()));
    }
    if !props.is_empty() {
        out.push_str(&format!(" | {}", props.join(", ")));
    }
    out.push('\n');
}

// ============================================================================
// Formatting helpers
// ============================================================================

/// Bare when the grammar accepts it, otherwise a quoted literal.
fn format_name(name: &str) -> String {
    let mut chars = name.chars();
    let bare = chars
        .next()
        .map(|c| c.is_ascii_alphabetic() || c == '_' || c == '/')
        .unwrap_or(false)
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '/');
    if bare {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "'"))
    }
}

pub(crate) fn picture_clock_property(clock: &crate::timecode::PictureClock) -> String {
    format!(
        "picture_clock: {{rate: \"{}\", origin: \"{}\"}}",
        clock.rate.as_str(),
        escape_quotes(&clock.origin)
    )
}

fn escape_quotes(value: &str) -> String {
    value.replace('"', "'")
}

fn format_pitch(p: &Pitch) -> String {
    p.to_text()
}

fn format_duration(d: &Duration) -> String {
    if let Some(exact) = &d.exact {
        if let Some(authored) = &exact.authored {
            return authored.clone();
        }
        return format_canonical_length(exact.quarters);
    }
    let mut s = match d.base {
        BaseDuration::Whole => "w".to_string(),
        BaseDuration::Half => "h".to_string(),
        BaseDuration::Quarter => "q".to_string(),
        BaseDuration::Eighth => "8th".to_string(),
        BaseDuration::Sixteenth => "16th".to_string(),
        BaseDuration::ThirtySecond => "32nd".to_string(),
        BaseDuration::SixtyFourth => "64th".to_string(),
    };
    match d.dots {
        1 => s.push('.'),
        2 => s.push_str(".."),
        _ => {}
    }
    if d.triplet {
        s.push('t');
    }
    if let Some((n, m)) = d.tuplet {
        s.push_str(&format!("{}:{}", n, m));
    }
    for tie in &d.ties {
        s.push('~');
        s.push_str(match tie {
            BaseDuration::Whole => "w",
            BaseDuration::Half => "h",
            BaseDuration::Quarter => "q",
            BaseDuration::Eighth => "8th",
            BaseDuration::Sixteenth => "16th",
            BaseDuration::ThirtySecond => "32nd",
            BaseDuration::SixtyFourth => "64th",
        });
    }
    s
}

pub(crate) fn format_dynamics(d: &Dynamics) -> &'static str {
    match d {
        Dynamics::PPP => "ppp",
        Dynamics::PP => "pp",
        Dynamics::P => "p",
        Dynamics::MP => "mp",
        Dynamics::MF => "mf",
        Dynamics::F => "f",
        Dynamics::FF => "ff",
        Dynamics::FFF => "fff",
    }
}

fn format_articulation(a: &Articulation) -> &'static str {
    a.as_token()
}

fn format_drum_articulation(a: &DrumArticulation) -> &'static str {
    match a {
        DrumArticulation::Closed => "closed",
        DrumArticulation::Open => "open",
        DrumArticulation::HalfOpen => "half_open",
        DrumArticulation::GhostNote => "ghost_note",
        DrumArticulation::Flam => "flam",
        DrumArticulation::Roll => "roll",
        DrumArticulation::RimShot => "rim_shot",
        DrumArticulation::CrossStick => "cross_stick",
    }
}

fn format_effect_type(e: &EffectType) -> String {
    match e {
        EffectType::Plugin(id) => {
            format!(
                "plugin({})",
                serde_json::to_string(id).expect("string serialization")
            )
        }
        _ => e.lane_name().into(),
    }
}

fn format_position(
    position: &Position,
    context: PositionContext,
    properties: Option<&ProjectProperties>,
) -> String {
    position.canonical_text(context, properties)
}

/// Note events canonicalize clean plain decimal spellings (`0.0` -> `0`) while
/// preserving authored unit-bearing forms and warned decimal spellings.
fn format_note_position(position: &Position) -> String {
    let mut canonical = position.clone();
    canonical.authored = None;
    if let Some(authored) = position.authored_text() {
        let decimal_spelling = authored
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.');
        if !decimal_spelling {
            return authored.to_string();
        }
        let places = authored
            .split_once('.')
            .map_or(0, |(_, fraction)| fraction.len());
        let denominator = position
            .exact()
            .map_or(1, |exact| exact.musical.denominator());
        if places <= 4 && denominator <= crate::units::MAX_DENOMINATOR {
            let shortened = canonical.canonical_text(PositionContext::Clip, None);
            if shortened
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.')
            {
                return shortened;
            }
        }
        return authored.to_string();
    }
    canonical.canonical_text(PositionContext::Clip, None)
}

fn format_automation_position(
    position: &Position,
    ppq: u32,
    properties: Option<&ProjectProperties>,
) -> String {
    if position.authored_text().is_some() || position.exact().is_some() {
        return format_position(position, PositionContext::Project, properties);
    }
    if position.subdivision == 0 {
        return format!("{}:{}", position.bar, position.beat);
    }
    let meters = ExactMeterMap::from_properties(properties);
    let total = if ppq != 0 {
        meters
            .anchor_quarters(position.bar, position.beat, 0)
            .and_then(|anchor| {
                crate::units::Rational::new(i128::from(position.subdivision), i128::from(ppq))
                    .map_err(|error| error.to_string())
                    .and_then(|ticks| anchor.checked_add(ticks).map_err(|error| error.to_string()))
            })
    } else {
        meters.anchor_quarters(position.bar, position.beat, position.subdivision)
    };
    match total {
        Ok(quarters) => {
            Position::from_quarters(quarters).canonical_text(PositionContext::Project, properties)
        }
        Err(_) => format!("{}:{}", position.bar, position.beat),
    }
}

fn format_clip_f64(beat: f64) -> String {
    if beat.is_finite()
        && beat >= 0.0
        && let Some(rational) =
            crate::units::Rational::from_f64_bounded(beat, crate::units::MAX_PARSE_DENOMINATOR)
    {
        return Position::from_quarters(rational).canonical_text(PositionContext::Clip, None);
    }
    format_number_float(beat)
}

fn format_canonical_length(quarters: crate::units::Rational) -> String {
    if quarters.denominator() == 1 {
        let n = quarters.numerator();
        match n {
            1 => "q".to_string(),
            2 => "h".to_string(),
            4 => "w".to_string(),
            _ => format!("{n}q"),
        }
    } else {
        format!("{}/{}q", quarters.numerator(), quarters.denominator())
    }
}

pub(crate) fn format_key(k: &KeySignature) -> String {
    let mode = match k.mode {
        KeyMode::Major => "major",
        KeyMode::Minor => "minor",
    };
    format!("{}{} {}", k.root.as_str(), k.accidental.as_str(), mode)
}

fn format_effect_value(value: &ParamValue) -> String {
    if let ParamValue::String(text) = value {
        let bare = !text.is_empty()
            && !text
                .chars()
                .any(|character| character.is_whitespace() || matches!(character, ',' | '"'))
            && matches!(
                crate::parser::parse_effect_value(text),
                ParamValue::String(_)
            );
        if !bare {
            return serde_json::to_string(text).expect("a string serializes as JSON");
        }
    }
    format_param_value(value)
}

fn format_param_value(v: &ParamValue) -> String {
    match v {
        ParamValue::Number(n) => format_number(*n),
        ParamValue::Db(n) => format!("{}dB", format_signed(*n)),
        ParamValue::Percentage(n) => format!("{}%", format_number(*n)),
        ParamValue::Frequency(n) => format!("{}Hz", format_number(*n)),
        ParamValue::Cents(n) => format!("{}ct", format_number(*n)),
        ParamValue::Time(n) => {
            if *n < 1.0 {
                format!("{}ms", format_number(*n * 1000.0))
            } else {
                format!("{}s", format_number(*n))
            }
        }
        ParamValue::String(s) => s.clone(),
        ParamValue::Bool(b) => b.to_string(),
        ParamValue::Array(values) => format!(
            "[{}]",
            values
                .iter()
                .map(|value| format_number(*value))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn format_map_value(value: &ParamValue) -> String {
    match value {
        ParamValue::String(text) => format!("\"{}\"", text),
        _ => format_param_value(value),
    }
}

fn write_automation_curve(text: &mut String, curve: Curve) {
    if let Curve::Bezier(handles) = curve {
        let [x1, y1, x2, y2] = handles.coordinates();
        text.push_str(&format!(" curve=bezier({x1}, {y1}, {x2}, {y2})"));
    } else {
        text.push_str(" curve=");
        text.push_str(curve.keyword());
    }
}

fn format_number(n: f64) -> String {
    n.to_string()
}

fn format_number_float(n: f64) -> String {
    // Display uses the shortest decimal that roundtrips to the original f64.
    // Fixed two-decimal formatting moves fractional beat positions on save.
    n.to_string()
}

fn format_signed(n: f64) -> String {
    if n >= 0.0 {
        format_number(n)
    } else {
        format!("-{}", format_number(n.abs()))
    }
}

fn serialize_pattern_def(pattern: &PatternDef, out: &mut String) {
    out.push_str(&format!("@pattern {}", format_name(&pattern.name)));
    let mut inline_props = Vec::new();
    if let Some(preset) = &pattern.preset {
        inline_props.push(format!("preset: {}", format_name(preset)));
    }
    inline_props.push(format!("instrument: {}", pattern.instrument.as_path()));
    if let Some(ref color) = pattern.color {
        inline_props.push(format!("color: \"{}\"", color));
    }
    if let Some(t) = pattern.transpose {
        inline_props.push(format!("transpose: {t}st"));
    }
    if let Some(s) = pattern.swing {
        inline_props.push(format!("swing: {}%", format_number(s)));
    }
    if let Some(bars) = pattern.bars {
        inline_props.push(format!("bars: {}", format_number(bars)));
    }
    if let Some(engine) = &pattern.engine {
        inline_props.push(format!("engine: {}", engine));
    }
    out.push_str(&format!(" | {}\n", inline_props.join(", ")));

    if !pattern.effects.is_empty() {
        serialize_effects(&pattern.effects, out);
    }

    if !pattern.events.is_empty()
        || !pattern.pedals.is_empty()
        || !pattern.hairpins.is_empty()
        || !pattern.controllers.is_empty()
    {
        out.push_str("  events:\n");
        serialize_pedal_events(&pattern.pedals, out);
        serialize_pattern_hairpins(&pattern.hairpins, out);
        serialize_event_stream(&pattern.events, &pattern.controllers, out);
    }

    if !pattern.hits.is_empty() {
        out.push_str("  hits:\n");
        for hit in &pattern.hits {
            out.push_str(&format!(
                "    {} {}:{}",
                hit.drum, hit.position.beat, hit.position.subdivision
            ));
            if let Some(dyn_val) = &hit.dynamics {
                out.push_str(&format!(" {}", format_dynamics(dyn_val)));
            }
            if let Some(vel) = hit.velocity {
                out.push_str(&format!(" v={}", vel));
            }
            if let Some(channel) = hit.channel {
                out.push_str(&format!(" ch={channel}"));
            }
            if let Some(art) = &hit.articulation {
                out.push_str(&format!(" articulation={}", format_drum_articulation(art)));
            }
            // A hit may carry an `articulation=` that names no known token; it
            // stays a generic modifier, so it must round-trip like any other.
            serialize_hit_modifiers(hit, out);
            out.push('\n');
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn track_local_hit_roundtrip_retains_user_authored_typed_velocity_without_fallback() {
        let source = "@project\n  tempo: 120\n@track drums | instrument: drums/acoustic_kit\n  @pattern groove [1:1 - 2:1]\n    snare 1:0 mf v=37\n";
        let project = crate::parse(source).unwrap();
        let hit = &project.tracks[0].patterns[0].hits[0];
        assert_eq!(hit.velocity, Some(37));
        assert!(hit.modifiers.iter().all(|(key, _)| key != "velocity"));
        let serialized = super::serialize(&project);
        assert!(serialized.contains("v=37"), "{serialized}");
        let reparsed = crate::parse(&serialized).unwrap();
        assert_eq!(reparsed.tracks[0].patterns[0].hits[0], *hit);
    }

    use super::*;
    use crate::parser;

    const PITCHED_CLIP: &str = "@ocp \"0.1.0\"\n@project \"Pitch\"\n  tempo: 120\n@audio_clip hit [1:1 - 3:1] | track: tape\n  file: \"hit.wav\"\n  pitch: -7.5st\n@track tape | instrument: audio/clip\n";

    #[test]
    fn audio_clip_pitch_roundtrips_and_zero_is_omitted() {
        let project = parser::parse(PITCHED_CLIP).unwrap();
        assert_eq!(project.audio_clip(0).unwrap().pitch, -7.5);
        let serialized = serialize(&project);
        assert!(serialized.contains("pitch: -7.5st"), "{serialized}");
        assert_eq!(parser::parse(&serialized).unwrap(), project);

        let signed = PITCHED_CLIP.replace("pitch: -7.5", "pitch: +5");
        let raised = parser::parse(&signed).unwrap();
        assert_eq!(raised.audio_clip(0).unwrap().pitch, 5.0);
        assert!(serialize(&raised).contains("pitch: 5st"), "{signed}");

        let mut unity = project;
        unity.audio_clip_mut(0).unwrap().pitch = 0.0;
        assert!(!serialize(&unity).contains("pitch:"));
    }

    #[test]
    fn a_document_naming_an_unknown_version_keeps_its_header() {
        let source = "@ocp \"0.9.0\"\n@project \"Later\"\n  tempo: 120\n  time_signature: 4/4\n@track keys | instrument: piano/acoustic_grand\n";
        let project = parser::parse(source).unwrap();
        assert_eq!(project.ocp_version.as_deref(), Some("0.9.0"));

        let output = serialize(&project);
        assert!(output.starts_with("@ocp \"0.9.0\"\n"), "{output}");
        assert_eq!(parser::parse(&output).unwrap(), project);
    }

    #[test]
    fn audio_clip_polarity_reverse_and_crossfade_round_trip() {
        let source = "@project\n  tempo: 120\n@audio_clip take [1:1 - 2:1] | track: tape, file: \"take.wav\", invert: true, reverse: true, crossfade: 0.01s\n@track tape | instrument: audio/clip\n";
        let project = parser::parse(source).unwrap();
        let clip = project.audio_clip(0).unwrap();
        assert!(clip.invert);
        assert!(clip.reverse);
        assert_eq!(clip.crossfade_seconds, 0.010);
        let output = serialize(&project);
        assert!(output.contains("invert: true"), "{output}");
        assert!(output.contains("reverse: true"), "{output}");
        assert!(output.contains("crossfade: 0.01s"), "{output}");
        assert_eq!(parser::parse(&output).unwrap(), project);

        assert!(!output.contains("gain_envelope_interpolation"));
        let linear_source = source.replace(
            "crossfade: 0.01s",
            "crossfade: 0.01s, gain_envelope_interpolation: linear_amplitude",
        );
        let linear_source = linear_source.replacen(
            "@track tape",
            "  gain_envelope:\n    @0s 0dB\n    @1s -6dB\n\n@track tape",
            1,
        );
        let linear = parser::parse(&linear_source).unwrap();
        assert_eq!(
            linear.audio_clip(0).unwrap().gain_envelope_interpolation,
            ClipGainInterpolation::LinearAmplitude
        );
        let linear_output = serialize(&linear);
        assert!(linear_output.contains("gain_envelope_interpolation: linear_amplitude"));
        assert_eq!(parser::parse(&linear_output).unwrap(), linear);

        let plain = parser::parse(
            "@project\n@audio_clip take [1:1 - 2:1] | track: tape\n  file: \"take.wav\"\n@track tape | instrument: audio/clip\n",
        )
        .unwrap();
        let plain_output = serialize(&plain);
        assert!(!plain_output.contains("invert:"), "{plain_output}");
        assert!(!plain_output.contains("reverse:"), "{plain_output}");
        assert!(!plain_output.contains("crossfade:"), "{plain_output}");
    }

    #[test]
    fn audio_clip_gain_envelope_round_trips_and_empty_is_omitted() {
        let source = "@project\n  tempo: 120\n@audio_clip take [1:1 - 2:1] | track: tape\n  file: \"take.wav\"\n  gain_envelope:\n    @0s 0dB\n    @0.5s -6dB\n    @1s 0dB\n@track tape | instrument: audio/clip\n";
        let project = parser::parse(source).unwrap();
        let clip = project.audio_clip(0).unwrap();
        assert_eq!(clip.gain_envelope.len(), 3);
        assert_eq!(
            clip.gain_envelope
                .iter()
                .map(|point| (point.position, point.gain_db))
                .collect::<Vec<_>>(),
            vec![(0.0, 0.0), (0.5, -6.0), (1.0, 0.0)]
        );
        let output = serialize(&project);
        assert!(
            output.contains("  gain_envelope:\n    @0s 0dB\n    @0.5s -6dB\n    @1s 0dB"),
            "{output}"
        );
        assert_eq!(parser::parse(&output).unwrap(), project);

        let plain = parser::parse(
            "@project\n@audio_clip take [1:1 - 2:1] | track: tape\n  file: \"take.wav\"\n@track tape | instrument: audio/clip\n",
        )
        .unwrap();
        assert!(plain.audio_clip(0).unwrap().gain_envelope.is_empty());
        assert!(!serialize(&plain).contains("gain_envelope"), "{plain:?}");
    }

    #[test]
    fn audio_clip_gain_envelope_accepts_signed_and_whole_positions() {
        let source = "@project\n  tempo: 120\n@audio_clip take [1:1 - 2:1] | track: tape\n  file: \"take.wav\"\n  gain_envelope:\n    @0s +3dB\n    @1s -12.5dB\n@track tape | instrument: audio/clip\n";
        let project = parser::parse(source).unwrap();
        let clip = project.audio_clip(0).unwrap();
        assert_eq!(clip.gain_envelope.len(), 2);
        assert_eq!(clip.gain_envelope[0].gain_db, 3.0);
        assert_eq!(clip.gain_envelope[1].position, 1.0);
        assert_eq!(clip.gain_envelope[1].gain_db, -12.5);
        let output = serialize(&project);
        assert!(
            output.contains("  gain_envelope:\n    @0s 3dB\n    @1s -12.5dB"),
            "{output}"
        );
        assert_eq!(parser::parse(&output).unwrap(), project);
    }

    #[test]
    fn send_linear_gain_and_legacy_percent_are_exact() {
        let source = "@project\n  tempo: 120\n@track keys | instrument: piano/acoustic_grand\n  mix: | send(space: 25%)\n@bus space\n  routes: [master]\n";
        let mut project = parser::parse(source).unwrap();
        assert_eq!(project.tracks[0].mix.sends[0].amount, 0.25);
        assert!(serialize(&project).contains("send(space: 25%)"));
        for value in [0.0, 1.0, 0.16326715976401, 0.1, 0.9999999999999999] {
            project.tracks[0].mix.sends[0].amount = value;
            let restored = parser::parse(&serialize(&project)).unwrap();
            assert_eq!(project, restored);
        }
        let linear = parser::parse(&source.replace("25%", "0.16326715976401")).unwrap();
        assert_eq!(linear.tracks[0].mix.sends[0].amount, 0.16326715976401);
        assert!(serialize(&linear).contains("send(space: 0.16326715976401)"));
    }

    #[test]
    fn master_volume_roundtrips_and_unity_is_omitted() {
        let text = "@project\n@master\n  volume: -6dB\n  loudness: -14LUFS\n";
        let original = parser::parse(text).unwrap();
        let serialized = serialize(&original);
        assert!(serialized.contains("vol: -6dB"), "{serialized}");
        assert!(serialized.contains("loudness: -14LUFS"), "{serialized}");
        assert!(!serialized.contains("volume:"), "{serialized}");
        let reopened = parser::parse(&serialized).unwrap();
        assert_eq!(original, reopened);
        let mut unity = original;
        unity.master.as_mut().unwrap().volume_db = 0.0;
        assert!(!serialize(&unity).contains("vol:"));
    }

    #[test]
    fn array_param_values_roundtrip_through_text() {
        let text = "@project\n  tempo: 120\n@preset p\n  source: builtin\n  plugin: \"builtin.open_synth\"\n  params: { lfo.shape.x: [0, 0.5, 1], lfo.shape.y: [0.25, 1, 0.25], lfo.shape.curve: [0.5, 0.5, 0.5] }\n";
        let original = parser::parse(text).unwrap();
        assert_eq!(
            original.presets[0].params[0].1,
            crate::ast::ParamValue::Array(vec![0.0, 0.5, 1.0])
        );
        let serialized = serialize(&original);
        assert!(
            serialized.contains("lfo.shape.x: [0, 0.5, 1]"),
            "{serialized}"
        );
        let reopened = parser::parse(&serialized).unwrap();
        assert_eq!(original, reopened);
    }

    #[test]
    fn parameter_map_state_paths_roundtrip() {
        let text = "@project\n  tempo: 120\n@preset p\n  source: builtin\n  plugin: \"builtin.open_synth\"\n  params: {open_synth_state_file: \"states/Custom Voice.json\"}\n@track t | preset: p\n  engine_params: {open_synth_state_file: \"states/Alternate.json\"}\n";
        let original = parser::parse(text).unwrap();
        let reopened = parser::parse(&serialize(&original)).unwrap();
        assert_eq!(
            serde_json::to_value(original).unwrap(),
            serde_json::to_value(reopened).unwrap()
        );
    }

    #[test]
    fn full_featured_project_state_roundtrip() {
        // Score serialization preserves event metadata independently of clip lowering.
        let original = parser::parse(
            r#"@project "Performance"
  tempo: 110
  time_signature: 4/4
  key: Bb minor
@preset keys
  source: soundfont
  program: 4
@track keys | preset: keys, instrument: piano/electric_piano
  mix: | vol: -12dB, pan: 0.2, send(hall: 25%)
  @phrase verse [1:1 - 5:1]
    Bb3 q mp
    Db4 q mp articulation=legato
    Eb4 h mf expression={dynamics: mf->mp}
    F4 q mf vibrato={rate: 5Hz, depth: 20ct}
    Eb4 q mp text="Turn" v=95
    Db4 h mp muted=true
@bus hall
  routes: [master]
  effects:
    - reverb: mix=100%
@master
  effects:
    - limiter: ceiling=-1dB
"#,
        )
        .unwrap();
        crate::validate(&original).unwrap();
        let reopened = parser::parse(&serialize(&original)).unwrap();
        crate::validate(&reopened).unwrap();
        for (left, right) in original.tracks.iter().zip(&reopened.tracks) {
            for (a, b) in left.phrases.iter().zip(&right.phrases) {
                for (index, (x, y)) in a.events.iter().zip(&b.events).enumerate() {
                    assert_eq!(
                        serde_json::to_value(x).unwrap(),
                        serde_json::to_value(y).unwrap(),
                        "{} / {} / {}",
                        left.name,
                        a.name,
                        index
                    );
                }
            }
        }
        fn compare(a: &serde_json::Value, b: &serde_json::Value, path: String) {
            match (a, b) {
                (serde_json::Value::Object(x), serde_json::Value::Object(y)) => {
                    assert_eq!(x.len(), y.len(), "{path}");
                    for (key, value) in x {
                        compare(value, &y[key], format!("{path}/{key}"));
                    }
                }
                (serde_json::Value::Array(x), serde_json::Value::Array(y)) => {
                    assert_eq!(x.len(), y.len(), "{path}");
                    for (i, (x, y)) in x.iter().zip(y).enumerate() {
                        compare(x, y, format!("{path}/{i}"));
                    }
                }
                _ => assert_eq!(a, b, "{path}"),
            }
        }
        compare(
            &serde_json::to_value(original).unwrap(),
            &serde_json::to_value(reopened).unwrap(),
            String::new(),
        );
    }

    #[test]
    fn test_round_trip_minimal() {
        let source = r#"@project "Test"
  tempo: 120
  time_signature: 4/4
  key: C major

@track piano | instrument: piano/acoustic_grand
  @phrase intro [1:1 - 4:4]
    C4 q mf
    E4 q mf articulation=legato
    G4 h f
"#;
        let ast = parser::parse(source).unwrap();
        let output = serialize(&ast);
        // Parse the output again
        let ast2 = parser::parse(&output)
            .unwrap_or_else(|_| panic!("Failed to re-parse serialized output:\n{}", output));
        assert_eq!(ast.name, ast2.name);
        assert_eq!(ast.properties.tempo, ast2.properties.tempo);
        assert_eq!(ast.tracks.len(), ast2.tracks.len());
        assert_eq!(
            ast.tracks[0].phrases[0].events.len(),
            ast2.tracks[0].phrases[0].events.len()
        );
    }

    #[test]
    fn test_round_trip_chord_explicit_positions() {
        // Chords with @start_beat should survive round-trip
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase chord [1:1 - 1:4]\n    @0.0 C4 q mf\n    @0.0 E4 q mf\n    @0.0 G4 q mf\n";
        let ast = parser::parse(source).expect("Failed to parse");
        let output = serialize(&ast);
        let ast2 = parser::parse(&output).expect("Failed to re-parse serialized output");
        let events = &ast2.tracks[0].phrases[0].events;
        assert_eq!(events.len(), 3, "should have 3 chord notes");
        for e in events {
            assert!(
                (e.start_beat - 0.0).abs() < 0.001,
                "chord notes should all be at 0.0"
            );
        }
    }

    #[test]
    fn test_round_trip_sequential_stays_sequential() {
        // Sequential notes should NOT get @beat prefix on round-trip
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase seq [1:1 - 2:4]\n    C4 q mf\n    D4 q mf\n    E4 h f\n";
        let ast = parser::parse(source).expect("Failed to parse");
        let output = serialize(&ast);
        // Output should be sequential (no @beat prefixes)
        assert!(
            !output.contains("@0"),
            "sequential output should not have @beat prefix, got:\n{}",
            output
        );
        let ast2 = parser::parse(&output).expect("Failed to re-parse");
        assert_eq!(ast2.tracks[0].phrases[0].events.len(), 3);
    }

    #[test]
    fn pedal_marks_are_visible_and_round_trip() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase ped [1:1 - 3:1]\n    @0 pedal down\n    C4 h mf\n    @2 pedal up\n    E4 h mf\n";
        let ast = parser::parse(source).expect("Failed to parse");
        let output = serialize(&ast);
        assert!(
            output.contains("    @0 pedal down\n") && output.contains("    @2 pedal up\n"),
            "the formatter dropped the pedal marks:\n{output}"
        );
        let again = parser::parse(&output).expect("Failed to re-parse serialized output");
        assert_eq!(
            again.tracks[0].phrases[0].pedals,
            ast.tracks[0].phrases[0].pedals
        );
        assert_eq!(serialize(&again), output, "the formatter is not idempotent");
    }

    #[test]
    fn a_pattern_keeps_its_pedal_marks_in_its_events_block() {
        let source = "@project\n@pattern riff | instrument: piano/acoustic_grand\n  events:\n    @0 pedal down\n    C4 q mf\n    @2 pedal up\n";
        let ast = parser::parse(source).expect("Failed to parse");
        let output = serialize(&ast);
        assert!(
            output.contains("  events:\n    @0 pedal down\n"),
            "the pattern lost its pedal:\n{output}"
        );
        let again = parser::parse(&output).expect("Failed to re-parse");
        assert_eq!(again.patterns[0].pedals.len(), 2);
    }

    #[test]
    fn test_round_trip_engine_params() {
        // engine_params should survive round-trip
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  engine_params: {frequency: 440, amplitude: 0.3}\n";
        let ast = parser::parse(source).expect("Failed to parse");
        let output = serialize(&ast);
        assert!(
            output.contains("engine_params"),
            "output should contain engine_params:\n{}",
            output
        );
        let ast2 = parser::parse(&output).expect("Failed to re-parse");
        let ep = ast2.tracks[0]
            .engine_params
            .as_ref()
            .expect("engine_params should survive round-trip");
        assert_eq!(ep.len(), 2);
    }

    #[test]
    fn plugin_identity_with_format_colon_or_path_round_trips_exactly() {
        for id in [
            "vst3.vst3:valhallasupermassive",
            "clap.Plugin With Spaces",
            "vst3.C:\\Plugins\\Voice\"A\".vst3",
        ] {
            let mut project =
                parser::parse("@project\n@track t | instrument: piano/acoustic_grand\n").unwrap();
            project.tracks[0].effects.push(Effect {
                label: None,
                effect_type: EffectType::Plugin(id.into()),
                params: vec![],
                bypass: false,
                sidechain_source: None,
            });
            let output = serialize(&project);
            let parsed = parser::parse(&output).unwrap();
            assert_eq!(
                parsed.tracks[0].effects[0].effect_type,
                EffectType::Plugin(id.into())
            );
        }
    }

    #[test]
    fn test_round_trip_plugin_effects() {
        // Plugin effects should survive round-trip
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - plugin(\"org.chowdsp.ChowMultiTool\")\n";
        let ast = parser::parse(source).expect("Failed to parse");
        let output = serialize(&ast);
        assert!(
            output.contains("plugin(\"org.chowdsp.ChowMultiTool\")"),
            "output should contain plugin effect:\n{}",
            output
        );
        let ast2 = parser::parse(&output).expect("Failed to re-parse");
        let effects = &ast2.tracks[0].effects;
        assert_eq!(effects.len(), 1);
        assert_eq!(
            effects[0].effect_type,
            crate::ast::EffectType::Plugin("org.chowdsp.ChowMultiTool".into())
        );
    }

    #[test]
    fn test_round_trip_track_with_instrument_and_preset() {
        // Track with both instrument AND preset should serialize both
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | preset: my_preset, instrument: piano/acoustic_grand\n";
        let ast = parser::parse(source).expect("Failed to parse");
        let output = serialize(&ast);
        assert!(
            output.contains("preset: my_preset"),
            "output should contain preset:\n{}",
            output
        );
        assert!(
            output.contains("instrument: piano/acoustic_grand"),
            "output should contain instrument:\n{}",
            output
        );
        let ast2 = parser::parse(&output).expect("Failed to re-parse");
        let track = &ast2.tracks[0];
        assert_eq!(track.preset, Some("my_preset".into()));
        assert_eq!(track.instrument.as_path(), "piano/acoustic_grand");
    }

    #[test]
    fn test_round_trip_pattern_full_time_range() {
        // Pattern time_range should serialize both start and end
        let source = "@project\n  tempo: 128\n  time_signature: 4/4\n\n@track drums | instrument: drums/acoustic_kit\n  @pattern beat [1:1 - 4:4], x4\n    kick 1:0 ff\n";
        let ast = parser::parse(source).expect("Failed to parse");
        let output = serialize(&ast);
        // A zero subdivision is omitted from project positions.
        assert!(
            output.contains("[1:1 - 4:4]"),
            "pattern time_range should have both start and end:\n{}",
            output
        );
        let ast2 = parser::parse(&output).expect("Failed to re-parse");
        let pattern = &ast2.tracks[0].patterns[0];
        assert!(pattern.time_range.is_some());
        let tr = pattern.time_range.clone().unwrap();
        assert_eq!(tr.start.bar, 1);
        assert_eq!(tr.end.bar, 4);
    }

    #[test]
    fn test_round_trip_version_header() {
        // Version header should survive round-trip
        let source = "@ocp \"0.1.0\"\n\n@project \"Test\"\n  tempo: 120\n  time_signature: 4/4\n";
        let ast = parser::parse(source).expect("Failed to parse");
        assert_eq!(ast.ocp_version, Some("0.1.0".to_string()));
        let output = serialize(&ast);
        assert!(
            output.starts_with("@ocp \"0.1.0\""),
            "output should start with version header:\n{}",
            output
        );
        let ast2 = parser::parse(&output).expect("Failed to re-parse");
        assert_eq!(ast2.ocp_version, Some("0.1.0".to_string()));
    }

    #[test]
    fn test_round_trip_pan_fractional() {
        // Fractional pan should survive serialization (not truncated to i32)
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  mix: | vol: -3dB, pan: 0.75\n";
        let ast = parser::parse(source).expect("Failed to parse");
        let pan_before = ast.tracks[0].mix.pan;
        assert!(
            (pan_before - 0.75).abs() < 0.01,
            "pan before should be ~0.75"
        );
        let output = serialize(&ast);
        let ast2 = parser::parse(&output).expect("Failed to re-parse");
        let pan_after = ast2.tracks[0].mix.pan;
        assert!(
            (pan_after - 0.75).abs() < 0.01,
            "pan should survive as ~0.75, got {}",
            pan_after
        );
    }

    #[test]
    fn explicit_track_output_roundtrips_and_legacy_defaults() {
        let source = "@project\n  tempo: 120\n@track keys | instrument: piano/acoustic_grand\n  mix: | output: fx\n@bus fx\n  routes: [master]\n";
        let ast = parser::parse(source).unwrap();
        assert_eq!(ast.tracks[0].mix.output.as_deref(), Some("fx"));
        let restored = parser::parse(&serialize(&ast)).unwrap();
        assert_eq!(ast, restored);
        let mut value = serde_json::to_value(&ast).unwrap();
        value["tracks"][0]["mix"]
            .as_object_mut()
            .unwrap()
            .remove("output");
        let legacy: Project = serde_json::from_value(value).unwrap();
        assert_eq!(legacy.tracks[0].mix.output, None);
    }

    #[test]
    fn test_round_trip_tempo_map() {
        let source = "@project\n  tempo: 120\n    @1:1 120\n    @17:1 140\n  time_signature: 4/4\n";
        let ast = parser::parse(source).expect("Failed to parse");
        assert_eq!(ast.properties.tempo_map.len(), 2);
        assert_eq!(ast.properties.tempo_map[0].bpm, 120.0);
        assert_eq!(ast.properties.tempo_map[1].bpm, 140.0);
        let output = serialize(&ast);
        assert!(
            output.contains("@17:1 140"),
            "output should write tempo point lines:\n{}",
            output
        );
        let ast2 = parser::parse(&output).expect("Failed to re-parse");
        assert_eq!(ast2.properties.tempo_map.len(), 2);
    }

    #[test]
    fn test_round_trip_time_sig_map() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n    @9:1 3/4\n    @17:1 4/4\n";
        let ast = parser::parse(source).expect("Failed to parse");
        assert_eq!(ast.properties.time_sig_map.len(), 2);
        assert_eq!(ast.properties.time_sig_map[0].numerator, 3);
        let output = serialize(&ast);
        let ast2 = parser::parse(&output).expect("Failed to re-parse");
        assert_eq!(ast2.properties.time_sig_map.len(), 2);
    }

    #[test]
    fn test_round_trip_preset_extends() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@preset bright_pad\n  source: soundfont\n  program: 89\n  extends: warm_pad\n  effects:\n    - dynamic_eq: band4_freq=10kHz, band4_gain=+3dB, band4_q=0.707, band4_type=high_shelf, band4_enabled=true\n";
        let ast = parser::parse(source).expect("Failed to parse");
        assert_eq!(ast.presets[0].extends, Some("warm_pad".to_string()));
        let output = serialize(&ast);
        assert!(
            output.contains("extends: warm_pad"),
            "output should contain extends:\n{}",
            output
        );
        let ast2 = parser::parse(&output).expect("Failed to re-parse");
        assert_eq!(ast2.presets[0].extends, Some("warm_pad".to_string()));
    }

    #[test]
    fn test_round_trip_muted_note() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 2:4]\n    C4 q mf\n    E4 q mf muted=true\n    F4 q mf\n";
        let ast = parser::parse(source).expect("Failed to parse");
        let events = &ast.tracks[0].phrases[0].events;
        assert_eq!(events.len(), 3);
        assert!(!events[0].muted);
        assert!(events[1].muted);
        assert!(!events[2].muted);
        let output = serialize(&ast);
        let ast2 = parser::parse(&output).expect("Failed to re-parse");
        assert!(ast2.tracks[0].phrases[0].events[1].muted);
    }

    #[test]
    fn gain_ppq_roundtrip_and_cross_resolution_overlap() {
        let source = "@project\n@master\n  gain_automation: linear ppq=48 [1:1 - 1:1+8th] {1:1=1, 1:1+1/16q=0}\n";
        let ast = parser::parse(source).unwrap();
        assert!(crate::validator::validate(&ast).is_ok());
        assert_eq!(parser::parse(&serialize(&ast)).unwrap(), ast);
        let overlap = format!("{source}  gain_automation: step [1:1+1/4q - 1:2] {{1:1+1/4q=1}}\n");
        assert!(crate::validator::validate(&parser::parse(&overlap).unwrap()).is_err());
        for resolution in ["0", "96001", "99999999999999999999999"] {
            assert!(
                crate::validator::validate(
                    &parser::parse(&source.replace("ppq=48", &format!("ppq={resolution}")))
                        .unwrap()
                )
                .is_err()
            );
        }
        let mut old =
            serde_json::to_value(&ast.master.as_ref().unwrap().gain_automation[0]).unwrap();
        old.as_object_mut().unwrap().remove("ppq");
        let restored: GainAutomation = serde_json::from_value(old).unwrap();
        assert_eq!(restored.ppq, 4);
    }

    #[test]
    fn gain_clips_roundtrip_validate_and_default_for_old_json() {
        let source = "@project\n  tempo: 120\n@bus group\n  routes: [master]\n  gain_automation: linear [1:1 - 2:1] {1:1=1, 1:4=0}\n@master\n  gain_automation: step [1:1 - 2:1] {1:1=0.5}\n";
        let ast = parser::parse(source).unwrap();
        assert!(crate::validator::validate(&ast).is_ok());
        assert_eq!(parser::parse(&serialize(&ast)).unwrap(), ast);
        let old_bus: Bus =
            serde_json::from_str(r#"{"name":"old","routes":[],"effects":[]}"#).unwrap();
        assert!(old_bus.gain_automation.is_empty());
        for (from, to) in [
            ("1:4=0", "1:4=99"),
            ("1:4=0", "1:1=0"),
            // A point on the range end is legal; one past it is not.
            ("1:4=0", "2:2=0"),
            ("1:4=0", "1:4=true"),
        ] {
            let bad = parser::parse(&source.replace(from, to)).unwrap();
            assert!(crate::validator::validate(&bad).is_err());
        }
        let mut bad = ast.clone();
        bad.properties.time_signature.numerator = 3;
        assert!(crate::validator::validate(&bad).is_err());
        let mut bad = ast.clone();
        let duplicate = bad.buses[0].gain_automation[0].clone();
        bad.buses[0].gain_automation.push(duplicate);
        assert!(crate::validator::validate(&bad).is_err());
    }

    #[test]
    fn names_with_spaces_round_trip() {
        let source = r#"@project "Spaces"
  tempo: 120
  time_signature: 4/4

@preset "Piano 1"
  source: builtin
  plugin: "builtin.open_synth"

@pattern "Beat 1" | instrument: drums/acoustic_kit
  hits:
    kick 1:0 mf

@track "Track 2" | instrument: piano/acoustic_grand, preset: "Piano 1"
  mix: | send("Reverb Bus": 25%)
  @phrase "melody 2" [1:1 - 5:1]
    C4 q mf
  clip: "Beat 1" [1:1 - 3:1]

@bus "Reverb Bus"
  routes: ["Track 2"]

@section "Main A" [1:1 - 5:1]
  label: "A"
"#;
        let ast = parser::parse(source).expect("quoted names must parse");
        assert_eq!(ast.tracks[0].name, "Track 2");
        assert_eq!(ast.tracks[0].patterns, vec![]);
        assert_eq!(ast.tracks[0].phrases[0].name, "melody 2");
        assert_eq!(ast.tracks[0].pattern_clip(0).unwrap().pattern, "Beat 1");
        assert_eq!(ast.presets[0].name, "Piano 1");
        assert_eq!(ast.buses[0].name, "Reverb Bus");
        assert_eq!(ast.buses[0].routes(), vec!["Track 2".to_string()]);
        assert_eq!(ast.sections[0].name, "Main A");
        assert_eq!(ast.tracks[0].mix.sends[0].target, "Reverb Bus");

        let output = serialize(&ast);
        assert!(
            output.contains("@track \"Track 2\""),
            "spaced names must be quoted:\n{output}"
        );
        let reopened = parser::parse(&output).expect("serialized names must re-parse");
        assert_eq!(reopened, ast);
    }

    #[test]
    fn test_round_trip_sidechain() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - compression: sidechain=kick, ratio=4:1\n";
        let ast = parser::parse(source).expect("Failed to parse");
        let effect = &ast.tracks[0].effects[0];
        assert_eq!(effect.sidechain_source, Some("kick".to_string()));
        let output = serialize(&ast);
        assert!(
            output.contains("sidechain"),
            "output should contain sidechain:\n{}",
            output
        );
        let ast2 = parser::parse(&output).expect("Failed to re-parse");
        let effect2 = &ast2.tracks[0].effects[0];
        assert_eq!(effect2.sidechain_source, Some("kick".to_string()));
    }

    #[test]
    fn bypass_round_trips_on_a_builtin_device() {
        // `compression` has no bypass parameter; the field is the only control.
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - compression: threshold=-20dB, bypass=true\n";
        let ast = parser::parse(source).expect("bypass parses on any device");
        let effect = &ast.tracks[0].effects[0];
        assert!(effect.bypass);
        assert!(
            effect.params.iter().all(|(name, _)| name != "bypass"),
            "bypass must not stay in the parameter list"
        );
        let output = serialize(&ast);
        assert_eq!(
            output, source,
            "bypass must keep its place among the inline attributes"
        );
        let reopened = parser::parse(&output).expect("serialized bypass re-parses");
        assert_eq!(ast, reopened);
        assert!(reopened.tracks[0].effects[0].bypass);
    }

    #[test]
    fn a_project_without_bypass_serialises_byte_identically() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - eq: low_freq=150Hz, low_gain=-2dB\n    - compression: ratio=4:1, threshold=-12dB\n    - reverb: decay=1.6s, mix=18%\n";
        let ast = parser::parse(source).expect("project parses");
        assert!(ast.tracks[0].effects.iter().all(|effect| !effect.bypass));
        let output = serialize(&ast);
        assert_eq!(
            output, source,
            "an unbypassed chain must write the same bytes as before"
        );
        assert!(!output.contains("bypass"), "{output}");
    }

    #[test]
    fn an_explicit_bypass_false_is_not_written() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - reverb: bypass=false, mix=18%\n";
        let ast = parser::parse(source).expect("bypass=false parses");
        assert!(!ast.tracks[0].effects[0].bypass);
        let output = serialize(&ast);
        assert!(!output.contains("bypass"), "{output}");
        assert!(output.contains("- reverb: mix=18%"), "{output}");
    }

    #[test]
    fn a_legacy_dynamic_eq_bypass_moves_to_the_effect_field() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - dynamic_eq: bypass=true, band1_enabled=true\n";
        let ast = parser::parse(source).expect("legacy dynamic_eq bypass parses");
        let effect = &ast.tracks[0].effects[0];
        assert!(
            effect.bypass,
            "the legacy parameter means the effect's own bypass"
        );
        assert!(
            effect.params.iter().all(|(name, _)| name != "bypass"),
            "one meaning: the parameter list keeps no bypass copy"
        );
        let output = serialize(&ast);
        assert!(
            output.contains("- dynamic_eq: band1_enabled=true, bypass=true"),
            "{output}"
        );
        let reopened = parser::parse(&output).expect("re-parse");
        assert_eq!(ast, reopened);
    }

    #[test]
    fn bypass_must_be_boolean() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - compression: bypass=1\n";
        let error = parser::parse(source).expect_err("a number is not a bypass");
        assert!(
            error.to_string().contains("bypass expects true or false"),
            "{error}"
        );
    }

    #[test]
    fn a_control_route_round_trips_byte_identically() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@control_source kick_env | from: track(kick), attack: 0ms, release: 100ms\n\n@track kick | instrument: drums/kick\n\n@track bass | instrument: synth/bass\n  effects:\n    - compression: threshold=-24dB, ratio=4:1\n  route: control kick_env -> compression\n";
        let ast = parser::parse(source).expect("control route parses");
        let route = &ast.tracks[1].input_routes[0];
        assert_eq!(route.kind, crate::ast::RouteKind::Control);
        assert_eq!(route.source, "kick_env");
        assert_eq!(route.target, "compression");
        let output = serialize(&ast);
        assert_eq!(output, source, "control route text must be stable");
        let reopened = parser::parse(&output).expect("re-parse");
        assert_eq!(ast, reopened);
        assert_eq!(output, serialize(&reopened));
    }

    #[test]
    fn a_route_without_a_kind_is_an_audio_route_and_writes_no_word() {
        let source = "@project\n@track kick | instrument: drums/kick\n\n@track bass | instrument: synth/bass\n  effects:\n    - compression: ratio=4:1\n  route: kick -> compression\n";
        let ast = parser::parse(source).expect("audio route parses");
        let route = &ast.tracks[1].input_routes[0];
        assert_eq!(route.kind, crate::ast::RouteKind::Audio);
        assert_eq!(route.source, "kick");
        let output = serialize(&ast);
        assert!(
            output.contains("route: kick -> compression"),
            "the default kind stays implicit:\n{output}"
        );
        assert!(!output.contains("route: audio"), "{output}");
        assert_eq!(ast, parser::parse(&output).unwrap());
    }

    #[test]
    fn a_source_named_like_a_kind_stays_unambiguous() {
        let source = "@project\n@track audio | instrument: drums/kick\n@track control | instrument: drums/kick\n@track bass | instrument: synth/bass\n  route: \"audio\" -> compression\n";
        // `audio`/`control` sources need quotes when written before an effect
        // target; the serializer must not emit an ambiguous bare word.
        let ast = parser::parse(source).unwrap();
        assert_eq!(ast.tracks[2].input_routes[0].source, "audio");
        let output = serialize(&ast);
        assert!(
            output.contains("route: \"audio\" -> compression"),
            "a name that is also a kind keyword is quoted:\n{output}"
        );
        assert_eq!(ast, parser::parse(&output).unwrap(), "{output}");
    }

    const KIT_SOURCE: &str = "@project\n  tempo: 120\n  time_signature: 4/4\n\
@kit basic\n\
  max_voices: 32\n\
  pad kick | note: 36, gain: -2dB, pan: 0, tune: 0, cents: 0, decay: 0.4s, release: 0.02s, reverse: false, one_shot: true, choke: 1\n\
  pad snare | note: 38\n\
  pad hat_closed | note: 42, choke: 2\n\
  layer kick | low: 1, high: 127, sample: \"samples/kick.wav\", gain: 0dB\n\
  layer snare | low: 1, high: 63, sample: \"samples/snare_soft_a.wav\", gain: 0dB\n\
  layer snare | low: 1, high: 63, sample: \"samples/snare_soft_b.wav\", gain: 0dB\n\
  layer snare | low: 64, high: 127, sample: \"samples/snare_hard.wav\", gain: -1dB\n\
@track drums | instrument: drumkit, preset: basic\n\
  @pattern beat [1:1 - 2:1]\n\
    kick 1:0 mf\n\
    snare 2:0 mf\n";

    #[test]
    fn kit_block_lowers_to_a_builtin_preset_and_round_trips() {
        let project = parser::parse(KIT_SOURCE).expect("kit source must parse");
        assert_eq!(project.presets.len(), 1);
        let kit = &project.presets[0];
        assert_eq!(kit.source.as_deref(), Some("builtin"));
        assert_eq!(kit.plugin.as_deref(), Some(crate::DRUMKIT_PLUGIN_ID));
        assert_eq!(
            project.tracks[0].instrument,
            crate::ast::InstrumentPath::new("drums", "drumkit")
        );
        crate::validate(&project).expect("kit must validate");

        let text = serialize(&project);
        assert!(text.contains("@kit basic"), "{text}");
        assert!(text.contains("pad kick | note: 36"), "{text}");
        assert!(
            text.contains("layer snare | low: 1, high: 63, sample: \"samples/snare_soft_b.wav\""),
            "{text}"
        );
        let reopened = parser::parse(&text).expect("formatted kit must re-parse");
        assert_eq!(
            serde_json::to_value(&project).unwrap(),
            serde_json::to_value(&reopened).unwrap()
        );
        // JSON export carries the kit as a builtin preset with pad params.
        let json = serde_json::to_value(&project).unwrap();
        let params = json["presets"][0]["params"].as_array().unwrap();
        assert!(params.iter().any(|entry| entry[0] == "pad.kick.note"));
        assert!(
            params
                .iter()
                .any(|entry| entry[0] == "layer.snare.2.sample")
        );
    }

    #[test]
    fn kit_layer_for_an_undeclared_pad_is_a_validation_error() {
        let source = "@project\n@kit broken\n  pad kick | note: 36\n  layer ghost | low: 1, high: 127, sample: \"ghost.wav\"\n";
        let project = parser::parse(source).unwrap();
        assert!(crate::validate(&project).is_err());
    }

    #[test]
    fn kit_inverted_velocity_range_is_a_validation_error() {
        let source = "@project\n@kit broken\n  pad snare | note: 38\n  layer snare | low: 90, high: 20, sample: \"snare.wav\"\n";
        let project = parser::parse(source).unwrap();
        assert!(crate::validate(&project).is_err());
    }

    fn vocal_tune_project() -> &'static str {
        r#"@project "Vocal tune"
  tempo: 120
  key: C major
@audio_clip lead [1:1 - 2:1] | track: vocal
  file: "lead.wav"
@audio_clip guide [1:1 - 2:1] | track: guide
  file: "guide.wav"
@vocal_tune lead_tune | clip: lead
  scale: A major
  snap: reference
  reference: guide
  cap: 60ct
  window: 40ct
  amount: 60%
  retune: 25ms
  formant: -150ct
  vibrato: scale
    @0.5s A4 amount=100% retune=10ms formant=-1ct vibrato=flatten
    @1.25s +2st amount=40% bypass=true
    @2s 5700ct vibrato=preserve
    @3s +25ct
    @4s 5@4
@track vocal | instrument: audio/clip
@track guide | instrument: audio/clip
"#
    }

    #[test]
    fn vocal_tune_parses_every_target_kind() {
        let project = parser::parse(vocal_tune_project()).unwrap();
        crate::validate(&project).unwrap();
        let tune = &project.properties.vocal_tunes[0];
        assert_eq!(tune.name, "lead_tune");
        assert_eq!(tune.clip.as_deref(), Some("lead"));
        assert!(tune.track.is_none());
        let scale = tune.scale.expect("scale");
        assert_eq!(scale.root, NoteName::A);
        assert_eq!(scale.mode, KeyMode::Major);
        assert_eq!(tune.snap, VocalSnapPolicy::Reference);
        assert_eq!(tune.reference.as_deref(), Some("guide"));
        assert_eq!(tune.snap_cap_cents, 60.0);
        assert_eq!(tune.snap_window_cents, 40.0);
        assert_eq!(tune.amount, 60.0);
        assert_eq!(tune.retune_seconds, 0.025);
        assert_eq!(tune.formant_cents, -150.0);
        assert_eq!(tune.vibrato, VocalVibratoMode::Scale);
        assert_eq!(tune.notes[0].at, 0.5);
        assert_eq!(tune.notes[0].target, Some(VocalTarget::Pitch(69)));
        assert_eq!(tune.notes[0].amount, Some(100.0));
        assert_eq!(tune.notes[0].retune_seconds, Some(0.01));
        assert_eq!(tune.notes[0].formant_cents, Some(-1.0));
        assert_eq!(tune.notes[0].vibrato, Some(VocalVibratoMode::Flatten));
        assert_eq!(tune.notes[1].target, Some(VocalTarget::Semitones(2.0)));
        assert!(tune.notes[1].bypass);
        assert_eq!(tune.notes[2].target, Some(VocalTarget::Cents(5_700.0)));
        assert_eq!(tune.notes[2].vibrato, Some(VocalVibratoMode::Preserve));
        assert_eq!(tune.notes[3].target, Some(VocalTarget::OffsetCents(25.0)));
        assert_eq!(
            tune.notes[4].target,
            Some(VocalTarget::Degree {
                degree: 5,
                octave: 4
            })
        );
    }

    #[test]
    fn vocal_tune_round_trips_through_text() {
        let project = parser::parse(vocal_tune_project()).unwrap();
        let text = serialize(&project);
        let reopened = parser::parse(&text).unwrap();
        assert_eq!(project, reopened);
        assert_eq!(text, serialize(&reopened), "fmt is not idempotent");
        assert!(
            text.lines().any(|line| line
                == "@vocal_tune lead_tune | clip: lead, scale: A major, snap: reference, reference: guide, cap: 60ct, window: 40ct, amount: 60%, formant: -150ct, vibrato: scale"),
            "{text}"
        );
        assert!(text.contains("@3s +25ct"), "{text}");
        assert!(text.contains("@4s 5@4"), "{text}");
        assert!(text.contains("vibrato=flatten"), "{text}");
        assert!(text.contains("vibrato=preserve"), "{text}");
        assert!(text.contains("bypass=true"), "{text}");
    }

    #[test]
    fn vocal_tune_timing_fields_round_trip() {
        let source = "@project\n  tempo: 120\n@audio_clip lead [1:1 - 2:1] | track: vocal\n  file: \"lead.wav\"\n@vocal_tune t | clip: lead\n  amount: 100%\n  max_move: 150ms\n    @0.5s start=-30ms length=1.08\n    @1.5s +25ct start=12ms\n@track vocal | instrument: audio/clip\n";
        let project = parser::parse(source).unwrap();
        crate::validate(&project).unwrap();
        let tune = &project.properties.vocal_tunes[0];
        assert_eq!(tune.max_move_seconds, 0.150);
        assert_eq!(tune.notes[0].start_seconds, Some(-0.030));
        assert_eq!(tune.notes[0].length, Some(1.08));
        assert_eq!(tune.notes[1].start_seconds, Some(0.012));
        assert_eq!(tune.notes[1].length, None);
        let text = serialize(&project);
        let reopened = parser::parse(&text).unwrap();
        assert_eq!(project, reopened);
        assert_eq!(text, serialize(&reopened), "fmt is not idempotent");
        assert!(text.contains("max_move: 150ms"), "{text}");
        assert!(text.contains("start=-30ms length=1.08"), "{text}");
        assert!(text.contains("start=12ms"), "{text}");
        // The default cap and missing fields are not written.
        let plain = "@project\n  tempo: 120\n@audio_clip lead [1:1 - 2:1] | track: vocal\n  file: \"lead.wav\"\n@vocal_tune t | clip: lead\n  amount: 100%\n@track vocal | instrument: audio/clip\n";
        let plain = serialize(&parser::parse(plain).unwrap());
        assert!(!plain.contains("max_move"), "{plain}");
        assert!(!plain.contains("start="), "{plain}");
        assert!(!plain.contains("length="), "{plain}");
    }

    #[test]
    fn vocal_tune_can_select_a_single_clip_track() {
        let source = "@project\n  tempo: 120\n  key: A major\n@audio_clip take [1:1 - 2:1] | track: lead\n  file: \"take.wav\"\n@vocal_tune tune | track: lead\n    @0s 1@4\n@track lead | instrument: audio/clip\n";
        let project = parser::parse(source).unwrap();
        crate::validate(&project).unwrap();
        let tune = &project.properties.vocal_tunes[0];
        assert_eq!(tune.track.as_deref(), Some("lead"));
        // `amount` defaults to 100% so a targeted note tunes fully.
        assert_eq!(tune.amount, 100.0);
        assert_eq!(tune.retune_seconds, 0.025);
        assert_eq!(tune.vibrato, VocalVibratoMode::Preserve);
        assert_eq!(tune.notes[0].at, 0.0);
        let reopened = parser::parse(&serialize(&project)).unwrap();
        assert_eq!(project, reopened);
    }

    #[test]
    fn vocal_snap_defaults_stay_out_of_the_text() {
        let source = "@project\n  tempo: 120\n  key: C major\n@audio_clip lead [1:1 - 2:1] | track: vocal\n  file: \"lead.wav\"\n@vocal_tune t | clip: lead\n  amount: 0%\n@track vocal | instrument: audio/clip\n";
        let project = parser::parse(source).unwrap();
        let tune = &project.properties.vocal_tunes[0];
        assert_eq!(tune.snap, VocalSnapPolicy::Auto);
        assert_eq!(tune.snap.resolved(false), VocalSnapPolicy::Scale);
        assert_eq!(tune.snap.resolved(true), VocalSnapPolicy::Reference);
        assert!(tune.reference.is_none());
        assert_eq!(tune.snap_cap_cents, 100.0);
        assert_eq!(tune.snap_window_cents, 35.0);
        let text = serialize(&project);
        for absent in ["snap:", "reference:", "cap:", "window:"] {
            assert!(!text.contains(absent), "{absent} in {text}");
        }
        assert_eq!(parser::parse(&text).unwrap(), project);

        // A non-default policy round-trips and is written out.
        let off = parser::parse(&source.replace(
            "@vocal_tune t | clip: lead\n",
            "@vocal_tune t | clip: lead\n  snap: off\n",
        ))
        .unwrap();
        assert_eq!(off.properties.vocal_tunes[0].snap, VocalSnapPolicy::Off);
        let text = serialize(&off);
        assert!(text.contains("snap: off"), "{text}");
        assert_eq!(parser::parse(&text).unwrap(), off);
    }

    #[test]
    fn vocal_tune_unknown_fields_name_the_accepted_set() {
        let field = "@project\n  tempo: 120\n@audio_clip lead [1:1 - 2:1] | track: vocal\n  file: \"lead.wav\"\n@vocal_tune t | clip: lead\n  swing: 50%\n@track vocal | instrument: audio/clip\n";
        let error = parser::parse(field).unwrap_err().to_string();
        assert!(
            error.contains("unknown @vocal_tune field 'swing'"),
            "{error}"
        );
        assert!(
            error.contains(
                "clip, track, scale, snap, reference, cap, window, max_move, amount, retune, formant or vibrato"
            ),
            "{error}"
        );

        let note = "@project\n  tempo: 120\n@audio_clip lead [1:1 - 2:1] | track: vocal\n  file: \"lead.wav\"\n@vocal_tune t | clip: lead\n    @0s A3 nudge=+12ms\n@track vocal | instrument: audio/clip\n";
        let error = parser::parse(note).unwrap_err().to_string();
        assert!(error.contains("unknown note field 'nudge'"), "{error}");
        assert!(
            error.contains("amount, retune, formant, start, length, vibrato or bypass"),
            "{error}"
        );

        let value = "@project\n  tempo: 120\n@audio_clip lead [1:1 - 2:1] | track: vocal\n  file: \"lead.wav\"\n@vocal_tune t | clip: lead\n    @0s A9\n@track vocal | instrument: audio/clip\n";
        let error = parser::parse(value).unwrap_err().to_string();
        assert!(error.contains("invalid tune target `A9`"), "{error}");
        assert!(error.contains("a pitch like A3"), "{error}");

        let vibrato = "@project\n  tempo: 120\n@audio_clip lead [1:1 - 2:1] | track: vocal\n  file: \"lead.wav\"\n@vocal_tune t | clip: lead\n    @0s vibrato=wobble\n@track vocal | instrument: audio/clip\n";
        let error = parser::parse(vibrato).unwrap_err().to_string();
        assert!(
            error.contains("invalid note field 'vibrato=wobble'"),
            "{error}"
        );
        assert!(error.contains("preserve, flatten or scale"), "{error}");
    }

    fn validation_text(project: &crate::ast::Project) -> String {
        crate::validate(project)
            .unwrap_err()
            .into_iter()
            .map(|error| error.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn vocal_harmony_project() -> &'static str {
        r#"@project "Vocal harmony"
  tempo: 120
  key: C major
@audio_clip lead [1:1 - 2:1] | track: vocal
  file: "lead.wav"
@vocal_tune lead_tune | clip: lead
  scale: C major
@vocal_harmony third | clip: lead
  interval: 2
  level: -6dB
  pan: -0.3
@track vocal | instrument: audio/clip
"#
    }

    #[test]
    fn vocal_harmony_parses_and_round_trips() {
        let project = parser::parse(vocal_harmony_project()).unwrap();
        crate::validate(&project).unwrap();
        let harmony = &project.properties.vocal_harmonies[0];
        assert_eq!(harmony.name, "third");
        assert_eq!(harmony.clip.as_deref(), Some("lead"));
        assert!(harmony.track.is_none());
        assert_eq!(harmony.interval, 2);
        assert_eq!(harmony.level_db, -6.0);
        assert_eq!(harmony.pan, -0.3);
        let text = serialize(&project);
        let reopened = parser::parse(&text).unwrap();
        assert_eq!(project, reopened);
        assert_eq!(text, serialize(&reopened), "fmt is not idempotent");
        assert!(
            text.lines().any(|line| line
                == "@vocal_harmony third | clip: lead, interval: 2, vol: -6dB, pan: -0.3"),
            "{text}"
        );
        assert!(!text.contains("level:"), "{text}");
    }

    #[test]
    fn vocal_harmony_defaults_stay_out_of_the_text() {
        let source = "@project\n  tempo: 120\n@audio_clip lead [1:1 - 2:1] | track: vocal\n  file: \"lead.wav\"\n@vocal_harmony h | clip: lead\n@track vocal | instrument: audio/clip\n";
        let project = parser::parse(source).unwrap();
        crate::validate(&project).unwrap();
        let harmony = &project.properties.vocal_harmonies[0];
        assert_eq!(harmony.interval, 2, "a third is the default interval");
        assert_eq!(harmony.level_db, -6.0);
        assert_eq!(harmony.pan, 0.0);
        let text = serialize(&project);
        // The default interval and level are written in the header; the neutral pan is not.
        assert!(!text.contains("pan:"), "{text}");
        assert!(text.contains("interval: 2"), "{text}");
        assert!(text.contains("vol: -6dB"), "{text}");
        assert_eq!(parser::parse(&text).unwrap(), project);
    }

    #[test]
    fn vocal_harmony_unknown_fields_name_the_accepted_set() {
        let field = "@project\n  tempo: 120\n@audio_clip lead [1:1 - 2:1] | track: vocal\n  file: \"lead.wav\"\n@vocal_harmony h | clip: lead\n  formant: -150ct\n@track vocal | instrument: audio/clip\n";
        let error = parser::parse(field).unwrap_err().to_string();
        assert!(
            error.contains("unknown @vocal_harmony field 'formant'"),
            "{error}"
        );
        assert!(
            error.contains("clip, track, interval, vol, pan (or level)"),
            "{error}"
        );
    }

    #[test]
    fn vocal_harmony_needs_a_real_clip() {
        let missing = "@project\n  tempo: 120\n@audio_clip lead [1:1 - 2:1] | track: vocal\n  file: \"lead.wav\"\n@vocal_harmony h | clip: ghost\n@track vocal | instrument: audio/clip\n";
        let text = validation_text(&parser::parse(missing).unwrap());
        assert!(
            text.contains("Unknown audio clip reference: 'ghost' (in vocal harmony 'h')"),
            "{text}"
        );
    }

    #[test]
    fn vocal_harmony_interval_is_bounded_and_not_unison() {
        for interval in ["13", "-13", "0"] {
            let source = format!(
                "@project\n  tempo: 120\n@audio_clip lead [1:1 - 2:1] | track: vocal\n  file: \"lead.wav\"\n@vocal_harmony h | clip: lead\n  interval: {interval}\n@track vocal | instrument: audio/clip\n"
            );
            let text = validation_text(&parser::parse(&source).unwrap());
            assert!(text.contains("vocal harmony 'h'.interval"), "{text}");
        }
        let wide = "@project\n  tempo: 120\n@audio_clip lead [1:1 - 2:1] | track: vocal\n  file: \"lead.wav\"\n@vocal_harmony h | clip: lead\n  interval: -12\n@track vocal | instrument: audio/clip\n";
        crate::validate(&parser::parse(wide).unwrap()).unwrap();
    }

    #[test]
    fn vocal_harmony_can_select_a_single_clip_track_and_is_unique_per_clip() {
        let source = "@project\n  tempo: 120\n  key: A major\n@audio_clip take [1:1 - 2:1] | track: lead\n  file: \"take.wav\"\n@vocal_harmony h | track: lead\n@track lead | instrument: audio/clip\n";
        let project = parser::parse(source).unwrap();
        crate::validate(&project).unwrap();
        let harmony = &project.properties.vocal_harmonies[0];
        assert_eq!(harmony.track.as_deref(), Some("lead"));
        let reopened = parser::parse(&serialize(&project)).unwrap();
        assert_eq!(project, reopened);

        let twice = source.replace(
            "@track lead",
            "@vocal_harmony second | clip: take\n@track lead",
        );
        let text = validation_text(&parser::parse(&twice).unwrap());
        assert!(text.contains("already has a vocal harmony"), "{text}");
    }

    #[test]
    fn score_without_vocal_blocks_round_trips_unchanged() {
        for source in [
            "@project\n@track keys | instrument: piano/acoustic_grand\n  @phrase a [1:1 - 2:1]\n    E4 w mf\n",
            "@project\n@audio_clip a [1:1 - 2:1] | track: voice\n  file: \"voice.wav\"\n@track voice | instrument: audio/clip\n",
        ] {
            let project = parser::parse(source).unwrap();
            assert!(
                project.properties.vocal_tunes.is_empty(),
                "{} gained a vocal tune",
                source
            );
            assert!(
                project.properties.vocal_harmonies.is_empty(),
                "{} gained a vocal harmony",
                source
            );
            let text = serialize(&project);
            assert!(
                !text.contains("@vocal_tune"),
                "{} formatted into a vocal tune",
                source
            );
            assert!(
                !text.contains("@vocal_harmony"),
                "{} formatted into a vocal harmony",
                source
            );
            let reopened = parser::parse(&text).unwrap();
            assert_eq!(project, reopened, "{}", source);
        }
    }

    #[test]
    fn export_settings_roundtrip_and_defaults_are_omitted() {
        let source = "@project \"exports\"\n  tempo: 120\n  time_signature: 4/4\n  export: {container: wav, wav: {depth: i24, dither: true}}\n";
        let project = parser::parse(source).unwrap();
        let export = project.properties.export.expect("export settings parsed");
        assert_eq!(export.container, ExportContainer::Wav);
        assert_eq!(export.wav.depth, SampleFormat::I24);
        assert!(export.wav.dither);
        let text = serialize(&project);
        assert!(
            text.contains("export: {container: wav, wav: {depth: i24, dither: true}}"),
            "{text}"
        );
        assert_eq!(parser::parse(&text).unwrap(), project);

        let plain = parser::parse("@project \"plain\"\n  tempo: 120\n").unwrap();
        assert!(plain.properties.export.is_none());
        assert!(!serialize(&plain).contains("export:"));
    }

    #[test]
    fn flac_export_settings_roundtrip_with_depth_and_level() {
        let source = "@project \"flac\"\n  tempo: 120\n  export: {container: flac, wav: {depth: i16, dither: false}, flac: {depth: i24, level: 8}}\n";
        let project = parser::parse(source).unwrap();
        let export = project.properties.export.expect("export settings parsed");
        assert_eq!(export.container, ExportContainer::Flac);
        assert_eq!(export.flac.depth, SampleFormat::I24);
        assert_eq!(export.flac.level, 8);
        let text = serialize(&project);
        assert!(text.contains("container: flac"), "{text}");
        assert!(text.contains("flac: {depth: i24, level: 8}"), "{text}");
        assert_eq!(parser::parse(&text).unwrap(), project);

        // A default FLAC block is omitted, so WAV projects keep their spelling.
        let wav = parser::parse("@project\n  export: {container: wav}\n").unwrap();
        assert!(!serialize(&wav).contains("flac:"));
    }

    #[test]
    fn mp3_export_settings_roundtrip_with_bitrate_and_vbr_quality() {
        let cbr =
            "@project \"mp3\"\n  tempo: 120\n  export: {container: mp3, mp3: {bitrate: 256}}\n";
        let project = parser::parse(cbr).unwrap();
        let export = project.properties.export.expect("export settings parsed");
        assert_eq!(export.container, ExportContainer::Mp3);
        assert_eq!(export.mp3.bitrate, 256);
        assert_eq!(export.mp3.vbr_quality, None);
        let text = serialize(&project);
        assert!(text.contains("container: mp3"), "{text}");
        assert!(text.contains("mp3: {bitrate: 256}"), "{text}");
        assert_eq!(parser::parse(&text).unwrap(), project);

        let vbr = "@project\n  export: {container: mp3, mp3: {bitrate: 192, vbr_quality: 2}}\n";
        let project = parser::parse(vbr).unwrap();
        let export = project.properties.export.expect("export settings parsed");
        assert_eq!(export.mp3.bitrate, 192);
        assert_eq!(export.mp3.vbr_quality, Some(2));
        let text = serialize(&project);
        assert!(
            text.contains("mp3: {bitrate: 192, vbr_quality: 2}"),
            "{text}"
        );
        assert_eq!(parser::parse(&text).unwrap(), project);

        // A default MP3 block never appears, so WAV and FLAC projects keep their
        // historical spelling.
        let wav = parser::parse("@project\n  export: {container: wav}\n").unwrap();
        assert!(!serialize(&wav).contains("mp3:"));
        let defaults = parser::parse("@project\n  export: {container: mp3}\n").unwrap();
        let export = defaults.properties.export.unwrap();
        assert_eq!(export.mp3.bitrate, DEFAULT_MP3_BITRATE_KBPS);
        assert_eq!(export.mp3.vbr_quality, None);
        assert!(!serialize(&defaults).contains("mp3:"));
    }

    #[test]
    fn export_sample_rate_roundtrips_and_is_omitted_when_unset() {
        let source = "@project \"rate\"\n  tempo: 120\n  export: {container: wav, wav: {depth: i16, dither: false}, sample_rate: 48000}\n";
        let project = parser::parse(source).unwrap();
        let export = project.properties.export.expect("export settings parsed");
        assert_eq!(export.sample_rate, Some(48_000));
        let text = serialize(&project);
        assert!(text.contains("sample_rate: 48000"), "{text}");
        assert_eq!(parser::parse(&text).unwrap(), project);

        // A project that declares no rate keeps the caller's choice, and
        // serialisation does not invent one.
        let plain = parser::parse("@project \"plain\"\n  export: {container: wav}\n").unwrap();
        assert_eq!(plain.properties.export.unwrap().sample_rate, None);
        assert!(!serialize(&plain).contains("sample_rate"));
    }

    #[test]
    fn the_flat_export_block_still_parses_and_serialises_as_the_container_form() {
        let source = "@project \"legacy\"\n  export: {format: i24, dither: true}\n";
        let project = parser::parse(source).unwrap();
        let export = project.properties.export.expect("legacy export parsed");
        assert_eq!(export.container, ExportContainer::Wav);
        assert_eq!(export.wav.depth, SampleFormat::I24);
        assert!(export.wav.dither);
        let text = serialize(&project);
        assert!(
            text.contains("export: {container: wav, wav: {depth: i24, dither: true}}"),
            "{text}"
        );
        assert_eq!(parser::parse(&text).unwrap(), project);

        // Each flat key also stands alone, as before.
        let only_format = parser::parse("@project\n  export: {format: f32}\n").unwrap();
        let export = only_format.properties.export.unwrap();
        assert_eq!(export.wav.depth, SampleFormat::F32);
        assert!(!export.wav.dither);
        let only_dither = parser::parse("@project\n  export: {dither: true}\n").unwrap();
        let export = only_dither.properties.export.unwrap();
        assert_eq!(export.wav.depth, SampleFormat::I16);
        assert!(export.wav.dither);
    }

    #[test]
    fn export_settings_default_to_sixteen_bit_without_dither() {
        let project = parser::parse("@project\n  export: {}\n").unwrap();
        let export = project.properties.export.expect("empty block is explicit");
        assert_eq!(export.container, ExportContainer::Wav);
        assert_eq!(export.wav.depth, SampleFormat::I16);
        assert!(!export.wav.dither);
    }

    #[test]
    fn solo_mode_roundtrips_and_the_default_is_omitted() {
        let source = "@project \"solo\"\n  tempo: 120\n  solo_mode: upstream\n";
        let project = parser::parse(source).unwrap();
        assert_eq!(project.properties.solo_mode, SoloMode::Upstream);
        let text = serialize(&project);
        assert!(text.contains("solo_mode: upstream"), "{text}");
        assert_eq!(parser::parse(&text).unwrap(), project);

        let plain = parser::parse("@project \"plain\"\n  tempo: 120\n").unwrap();
        assert_eq!(plain.properties.solo_mode, SoloMode::Both);
        assert!(!serialize(&plain).contains("solo_mode:"));
        assert_eq!(
            parser::parse(&serialize(&plain))
                .unwrap()
                .properties
                .solo_mode,
            SoloMode::Both
        );
    }

    #[test]
    fn resample_steps_roundtrip_for_render_and_live() {
        let source = "@project\n  export: {resample: 6}\n  live_resample: 3\n";
        let project = parser::parse(source).unwrap();
        assert_eq!(project.properties.export.unwrap().resample, Some(6));
        assert_eq!(project.properties.live_resample, Some(3));
        let text = serialize(&project);
        assert!(
            text.contains(
                "export: {container: wav, wav: {depth: i16, dither: false}, resample: 6}"
            )
        );
        assert!(text.contains("live_resample: 3"));
        assert_eq!(parser::parse(&text).unwrap(), project);
        let plain = parser::parse("@project\n").unwrap();
        assert!(plain.properties.live_resample.is_none());
        assert!(!serialize(&plain).contains("live_resample"));
    }

    // ---- Chord tokens ([G4 A4] q mf) and comma lists ----

    const CHORD_BODY: &str = "    [G4 A4] q mf\n    [C4 E4 G4] q. f articulation=legato\n    rest q\n    [B4 C5] h mp v=100\n";

    #[test]
    fn chord_tokens_serialize_as_the_canonical_comma_form() {
        let source = format!(
            "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 3:1]\n{CHORD_BODY}"
        );
        let ast = parser::parse(&source).unwrap();
        let text = serialize(&ast);
        assert!(text.contains("    G4 q mf, A4 q mf\n"), "{text}");
        assert!(
            text.contains(
                "    C4 q. f articulation=legato, E4 q. f articulation=legato, G4 q. f articulation=legato\n"
            ),
            "{text}"
        );
        assert!(
            text.contains("    B4 h mp v=100, C5 h mp v=100\n"),
            "{text}"
        );
        assert!(
            !text.lines().any(|line| line.trim_start().starts_with('[')),
            "{text}"
        );
        let reparsed = parser::parse(&text).unwrap();
        assert_eq!(reparsed, ast);
        assert_eq!(serialize(&reparsed), text);
    }

    #[test]
    fn chord_at_an_explicit_beat_keeps_the_beat_prefix() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 3:1]\n    @2 [C4 E4] q mf\n    D4 q mf\n";
        let ast = parser::parse(source).unwrap();
        let text = serialize(&ast);
        assert!(text.contains("    @2 C4 q mf, E4 q mf\n"), "{text}");
        assert!(text.contains("    D4 q mf\n"), "{text}");
        assert_eq!(parser::parse(&text).unwrap(), ast);
    }

    #[test]
    fn legacy_simultaneous_notes_serialize_as_the_canonical_comma_form() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 3:1]\n    @0.0 C4 q mf\n    @0.0 E4 q mf\n    @0.0 G4 q mf\n    D4 q mf\n";
        let ast = parser::parse(source).unwrap();
        let text = serialize(&ast);
        assert!(
            text.contains("    @0 C4 q mf, E4 q mf, G4 q mf\n"),
            "{text}"
        );
        assert!(text.contains("    D4 q mf\n"), "{text}");
        let reparsed = parser::parse(&text).unwrap();
        let starts: Vec<_> = reparsed.tracks[0].phrases[0]
            .events
            .iter()
            .map(|event| event.start_beat)
            .collect();
        assert_eq!(starts, vec![0.0, 0.0, 0.0, 1.0]);
        assert_eq!(serialize(&reparsed), text);
    }

    #[test]
    fn simultaneous_notes_with_different_dynamics_stay_separate() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 3:1]\n    @0.0 C4 q mf\n    @0.0 E4 q f\n";
        let ast = parser::parse(source).unwrap();
        let text = serialize(&ast);
        assert!(text.contains("    @0 C4 q mf\n"), "{text}");
        assert!(text.contains("    @0 E4 q f\n"), "{text}");
        assert!(!text.contains("C4 q mf, E4"), "{text}");
        assert_eq!(parser::parse(&text).unwrap(), ast);
    }

    #[test]
    fn simultaneous_duplicate_pitches_never_serialize_as_one_comma_list() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 3:1]\n    @0.0 C4 q mf\n    @0.0 C4 q mf\n    @0.0 E4 q mf\n";
        let ast = parser::parse(source).unwrap();
        let text = serialize(&ast);
        assert!(!text.contains("C4 q mf, C4"), "{text}");
        let reparsed = parser::parse(&text).unwrap();
        assert_eq!(reparsed, ast);
        assert_eq!(serialize(&reparsed), text);
    }

    #[test]
    fn comma_list_stays_a_comma_list() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 3:1]\n    @0.0 G4 q mf, G5 q mf\n    A4 q mf, B4 q mf\n";
        let ast = parser::parse(source).unwrap();
        let text = serialize(&ast);
        assert!(text.contains("    @0 G4 q mf, G5 q mf\n"), "{text}");
        assert!(text.contains("    A4 q mf, B4 q mf\n"), "{text}");
        assert_eq!(parser::parse(&text).unwrap(), ast);
        assert_eq!(serialize(&parser::parse(&text).unwrap()), text);
    }

    #[test]
    fn comma_members_that_differ_beyond_pitch_become_separate_lines() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 3:1]\n    @0.0 G4 q mf, G5 h mp articulation=legato\n";
        let ast = parser::parse(source).unwrap();
        let text = serialize(&ast);
        assert!(!text.contains("G4 q mf, G5"), "{text}");
        assert!(text.contains("    @0 G4 q mf\n"), "{text}");
        assert!(
            text.contains("    @0 G5 h mp articulation=legato\n"),
            "{text}"
        );
        assert_eq!(parser::parse(&text).unwrap(), ast);
        assert_eq!(serialize(&parser::parse(&text).unwrap()), text);
    }

    #[test]
    fn mixed_line_with_a_chord_member_expands_to_one_comma_list() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 3:1]\n    @0.0 [G4 G5] q mf, C4 q mf\n";
        let ast = parser::parse(source).unwrap();
        let text = serialize(&ast);
        assert!(
            text.contains("    @0 G4 q mf, G5 q mf, C4 q mf\n"),
            "{text}"
        );
        assert_eq!(parser::parse(&text).unwrap(), ast);
    }

    #[test]
    fn comma_formatting_is_stable_when_run_twice() {
        let source = "@project\n  tempo: 120\n  time_signature: 4/4\n\n@track t | instrument: piano/acoustic_grand\n  @phrase p [1:1 - 3:1]\n    @0.0 [G4 G5] q mf, C4 q mf\n    @2 A4 h mp, B4 h mp\n";
        let once = serialize(&parser::parse(source).unwrap());
        let twice = serialize(&parser::parse(&once).unwrap());
        assert_eq!(once, twice);
    }

    #[test]
    fn a_lane_carries_an_optional_span_and_a_mute_flag() {
        let source = "@project\n  tempo: 120\n@track t1 | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=1\n  automation: gain.factor [3:1 - 5:1] {4:1=0.5}\n@track t2 | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=1\n  automation: gain.factor muted {1:1=0.25}\n@bus b\n  routes: [master]\n  effects:\n    - gain: factor=1\n  automation: gain.factor [2:1 - 4:1] muted {3:1=0.75}\n@master\n  effects:\n    - gain: factor=1\n  automation: gain.factor {1:1=0.5}\n";
        let project = parser::parse(source).unwrap();
        let ranged = &project.tracks[0].automation_lane(0).unwrap();
        let muted = &project.tracks[1].automation_lane(0).unwrap();
        let both = &project.buses[0].automation[0];
        assert_eq!(
            ranged.time_range,
            Some(TimeRange {
                start: BarBeat::new(3, 1, 0),
                end: BarBeat::new(5, 1, 0),
            })
        );
        assert!(!ranged.muted);
        assert_eq!(muted.time_range, None);
        assert!(muted.muted);
        assert!(both.muted);
        assert_eq!(
            both.time_range,
            Some(TimeRange {
                start: BarBeat::new(2, 1, 0),
                end: BarBeat::new(4, 1, 0),
            })
        );
        assert!(!project.tracks[0].automation_lane(0).unwrap().muted);
        let legacy = &project.master.as_ref().unwrap().automation[0];
        assert_eq!(legacy.time_range, None);
        assert!(!legacy.muted);

        let text = serialize(&project);
        assert!(
            text.contains("  automation: gain.factor [3:1 - 5:1] {4:1=0.5}\n"),
            "{text}"
        );
        assert!(
            text.contains("  automation: gain.factor muted {1:1=0.25}\n"),
            "{text}"
        );
        assert!(
            text.contains("  automation: gain.factor [2:1 - 4:1] muted {3:1=0.75}\n"),
            "{text}"
        );
        // A lane without a span and without a mute keeps its old text byte for
        // byte, including the point list that follows the header.
        assert!(
            text.contains("  automation: gain.factor {1:1=0.5}\n"),
            "{text}"
        );
        assert_eq!(parser::parse(&text).unwrap(), project);
        assert_eq!(serialize(&parser::parse(&text).unwrap()), text);
    }

    #[test]
    fn a_legacy_lane_serializes_to_the_same_bytes_and_json() {
        let source = "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=1\n  automation: gain.factor mode=envelope smoothing=0s {1:1=0.5}\n";
        // `mode=envelope` and `smoothing=0s` are the defaults, so a legacy lane
        // written with them is the same lane as one without them.
        let project = parser::parse(source).unwrap();
        let lane = &project.tracks[0].automation_lane(0).unwrap();
        assert_eq!(
            serialize(&project),
            serialize(&parser::parse(
                "@project\n  tempo: 120\n@track t | instrument: piano/acoustic_grand\n  effects:\n    - gain: factor=1\n  automation: gain.factor {1:1=0.5}\n"
            )
            .unwrap())
        );
        // `None` and `false` are absent from the wire form, exactly as before
        // the fields existed.
        assert_eq!(
            serde_json::to_string(lane).unwrap(),
            r#"{"param":"gain.factor","ppq":0,"points":[{"position":{"bar":1,"beat":1,"subdivision":0},"value":{"Number":0.5}}]}"#
        );
        let old: AutomationLane =
            serde_json::from_str(r#"{"param":"gain.factor","ppq":0,"points":[]}"#).unwrap();
        assert_eq!(old.time_range, None);
        assert!(!old.muted);
    }
    #[test]
    fn authored_point_positions_follow_numeric_changes() {
        let source = "@project\n@audio_clip vox [1:1 - 5:1] | track: tape, file: \"vox.wav\"\n  gain_envelope:\n    @0s -3dB\n    @2s 0dB\n@vocal_tune lead | clip: vox\n  @0.480s A3 amount=100%\n@track tape | instrument: audio/clip\n";
        let mut project = parser::parse(source).unwrap();
        project.audio_clip_mut(0).unwrap().gain_envelope[1].position = 1.0;
        project.properties.vocal_tunes[0].notes[0].at = 1.5;
        let text = serialize(&project);
        assert!(text.contains("@1s 0dB"), "{text}");
        assert!(text.contains("@1.5s A3 amount=100%"), "{text}");
        assert!(!text.contains("@2s 0dB"), "{text}");
        assert!(!text.contains("@0.480s"), "{text}");
        let reopened = parser::parse(&text).unwrap();
        let reopened_points = &reopened.audio_clip(0).unwrap().gain_envelope;
        assert_eq!(reopened_points.len(), 2);
        assert_eq!(reopened_points[0].position, 0.0);
        assert_eq!(reopened_points[0].gain_db, -3.0);
        assert_eq!(reopened_points[1].position, 1.0);
        assert_eq!(reopened_points[1].gain_db, 0.0);
        let reopened_note = &reopened.properties.vocal_tunes[0].notes[0];
        assert!((reopened_note.at - 1.5).abs() < 1e-12);
        assert_eq!(
            reopened_note.target,
            project.properties.vocal_tunes[0].notes[0].target
        );

        let mut programmatic = parser::parse("@project\n@audio_clip vox [1:1 - 5:1] | track: tape, file: \"vox.wav\"\n@track tape | instrument: audio/clip\n").unwrap();
        programmatic.audio_clip_mut(0).unwrap().gain_envelope = vec![
            crate::ast::GainEnvelopePoint {
                position: 0.0,
                gain_db: 0.0,
                authored_position: None,
            },
            crate::ast::GainEnvelopePoint {
                position: 4.0,
                gain_db: -6.0,
                authored_position: None,
            },
        ];
        let first = serialize(&programmatic);
        assert!(first.contains("@0s 0dB\n    @4s -6dB"), "{first}");
        let reopened = parser::parse(&first).unwrap();
        assert_eq!(serialize(&reopened), first);
        let points = &reopened.audio_clip(0).unwrap().gain_envelope;
        assert_eq!(points[0].position, 0.0);
        assert_eq!(points[1].position, 4.0);
        assert_eq!(points[1].gain_db, -6.0);
    }
}
