//! Typed arguments for render tools.

use schemars::JsonSchema;
use serde::Deserialize;

use crate::tool_registry::ToolId;
use crate::tool_registry::arguments::ToolArguments;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RenderCompatReportArgs {
    /// Include a page of individual sampler occurrences beginning at this offset.
    pub sampler_offset: Option<u32>,
}

impl ToolArguments for RenderCompatReportArgs {
    const ID: ToolId = ToolId::RenderCompatReport;
}

#[derive(Debug, Deserialize, JsonSchema)]
/// Export the whole mix, one file per track and bus, and stems.json into an existing directory, exactly like the toolbar's Export stems. Use it to hand stems to a mix engineer or to read every part's level at once; for one window of the song use render_range with stems instead. The directory must already exist. The set uses the project's export format at the app's current output sample rate (Preferences → Audio; this call cannot override either), and the mix is normalised to the project loudness target while the stems are not. Returns the manifest path, shared container, sample format, dither, sample rate and channels, and each file's absolute path, frames, peak, RMS and integrated LUFS; a render superseded by a newer one is refused.
pub struct RenderStemsArgs {
    #[schemars(description = "Existing directory to write the stem set into")]
    pub directory: String,
}

impl ToolArguments for RenderStemsArgs {
    const ID: ToolId = ToolId::RenderStems;
}

#[derive(Debug, Deserialize, JsonSchema)]
/// Render the project to a WAV file (faster than realtime). The sample depth and dither default to the project's export setting.
pub struct RenderOfflineArgs {
    #[schemars(description = "Output WAV path")]
    pub path: String,
    #[serde(rename = "preRoll")]
    #[schemars(
        description = "Wall-clock warm-up per plugin instance before rendering (0..600 s, default 0)"
    )]
    pub pre_roll: Option<f64>,
    #[serde(rename = "pre_roll")]
    #[schemars(description = "Deprecated alias for preRoll")]
    pub pre_roll_alias: Option<f64>,
    #[schemars(
        description = "WAV sample depth: i16, i24 or f32; omit to use the project export setting"
    )]
    pub sample_format: Option<String>,
    #[schemars(
        description = "TPDF dither at one LSB before integer quantisation; refused for f32; omit to use the project export setting"
    )]
    pub dither: Option<bool>,
}

impl ToolArguments for RenderOfflineArgs {
    const ID: ToolId = ToolId::RenderOffline;
    const FIELD_ORDER: &'static [&'static str] =
        &["path", "preRoll", "pre_roll", "sample_format", "dither"];
}

#[derive(Debug, Deserialize, JsonSchema)]
/// Render a time window in seconds or bars as an exact slice of the full render, served by the render cache. Use tracks to select zero-based positions in project order. In a clip project each position selects a visible row, including all its placements and instruments. Other rows are isolated from the mix while detector feeds are retained. WAV stems combine each visible track's source taps. Reused sample placements contribute only to their own row. Returns the master path and each stem path with frame count, sample rate and channels, at the app's current output sample rate (synchronized float stems use the project export rate when set) and pre-normalisation (a project loudness target applies to render_offline, not here). The result includes pre_encode peak and clipping evidence for the mix and each stem. For a full clip project mix, use stems and float_wav with no selectors to capture the mix and visible-row taps on the project clock. The result also includes manifest_path and manifest_sha256. To hear the window, use `audition_range`.
pub struct RenderRangeArgs {
    #[schemars(
        description = "Project time scope such as project.range(5:1,7:1), track(Keys).section(verse), bus(room).range(8s,10s) or placement(a).pass(2). For one performance or bus add .tap(source), .tap(fx1) or .tap(post_fx) before the range. Example placement(a).instrument(keys).out(out2).tap(post_fx). A verified unique output name can replace out2. Replaces explicit time and target fields."
    )]
    pub selector: Option<String>,
    #[schemars(description = "Output master WAV path")]
    pub path: String,
    #[schemars(description = "Range start in seconds; use with end")]
    pub start: Option<f64>,
    #[schemars(description = "Range end in seconds; at most 600 s after start")]
    pub end: Option<f64>,
    #[schemars(description = "One-indexed start bar; use with end_bar instead of seconds")]
    pub start_bar: Option<u32>,
    #[schemars(description = "Exclusive end bar; at most 600 s after start_bar")]
    pub end_bar: Option<u32>,
    #[schemars(
        description = "Optional zero-based track positions in project order. In clip projects these are the visible rows. Omit for the full mix"
    )]
    pub tracks: Option<Vec<usize>>,
    #[schemars(
        description = "Optional zero-based track positions to exclude from the mix (complementary to tracks; do not combine with tracks)"
    )]
    pub exclude_tracks: Option<Vec<usize>>,
    #[schemars(
        description = "Optional authored clip ID to isolate across its placements in a clip project"
    )]
    pub clip_id: Option<u64>,
    #[schemars(
        description = "Optional authored placement ID to isolate in a clip project; when start/end and start_bar/end_bar are omitted, renders the placement's full span"
    )]
    pub placement_id: Option<u64>,
    #[schemars(description = "Optional authored instrument ID to isolate in a clip project")]
    pub instrument_id: Option<u64>,
    #[schemars(description = "Optional authored explicit output ID to isolate in a clip project")]
    pub output_id: Option<u64>,
    #[schemars(
        description = "Bypass track, bus and master insert effects to render the dry signal. Default false"
    )]
    pub dry: Option<bool>,
    #[schemars(
        description = "Save 32-bit float WAV without changing project settings. Use a .wav path"
    )]
    pub float_wav: Option<bool>,
    #[schemars(
        description = "Write one WAV per selected visible track, combining its source taps. Reused sample placements contribute only to their own row. Default false"
    )]
    pub stems: Option<bool>,
    #[schemars(
        description = "Capture up to 16 distinct named post-fader bus outputs in the same full graph as the mix and rows. Requires stems and float_wav. Omit isolation selectors and dry.",
        length(min = 1, max = 16)
    )]
    pub capture_buses: Option<Vec<String>>,
    #[schemars(
        description = "Capture summed sidechain inputs by DSL destination, for example bus(room).fx1.sidechain1. Use full-mix stems and float_wav. Named bus and detector taps share 16 slots.",
        length(min = 1, max = 16)
    )]
    pub capture_detectors: Option<Vec<String>>,
    #[schemars(
        description = "Capture source and insert stages on the full graph, for example bus(room).tap(source), bus(room).tap(fx1) or placement(lead).instrument(voice).out(main).tap(post_fx). Requires stems and float_wav. Shares 16 slots with requested buses and detectors.",
        length(min = 1, max = 16)
    )]
    pub capture_stages: Option<Vec<String>>,

    #[serde(rename = "preRoll")]
    #[schemars(
        description = "Wall-clock warm-up per plugin instance before rendering (0..600 s, default 0)"
    )]
    pub pre_roll: Option<f64>,
    #[serde(rename = "pre_roll")]
    #[schemars(description = "Deprecated alias for preRoll")]
    pub pre_roll_alias: Option<f64>,
    #[schemars(
        description = "Render one bus's processed return instead of the master mix. The whole graph keeps running, so a track feeding a sidechain key still ducks the return. Do not combine with tracks"
    )]
    pub bus: Option<String>,
}

impl ToolArguments for RenderRangeArgs {
    const ID: ToolId = ToolId::RenderRange;
    const FIELD_ORDER: &'static [&'static str] = &[
        "selector",
        "path",
        "start",
        "end",
        "start_bar",
        "end_bar",
        "tracks",
        "exclude_tracks",
        "clip_id",
        "placement_id",
        "instrument_id",
        "output_id",
        "dry",
        "float_wav",
        "stems",
        "capture_buses",
        "capture_detectors",
        "capture_stages",
        "preRoll",
        "pre_roll",
    ];
}

#[derive(Debug, Deserialize, JsonSchema)]
/// Listen to a project time window as an inline WAV. The model input profile sets the inline rate and channel count. Without a rate, the default is 48 kHz. Set `channel` to mono for an equal-weight downmix, left or right for one side, or stereo for both if supported. Request 8000..48000 Hz with `clip_sample_rate`, subject to the model limit. Use tracks to select zero-based positions in project order. In a clip project you hear all placements and instruments on each selected visible row, with other rows isolated from the mix while detector feeds are retained. The inline clip is capped at 30 s and 2 MiB of base64. If truncated=true, continue from next_start_s. A temporary full-mix preview may warm up effects from a later point than the project start. The optional audition_start_s reports that mixer start. Supply path or use render_range for an exact render. full_render_format, inline_audio_format and source_render_format report their respective sample rates, channels, frame counts and spans. The pre_encode measurements describe that full-rate window and its saved format, even when the inline clip is truncated. A saved panel session may keep an operator copy subject to its archive format and storage limits.
pub struct AuditionRangeArgs {
    #[schemars(
        description = "Project time scope such as project.range(5:1,7:1), track(Keys).section(verse), bus(room).range(8s,10s) or placement(a).pass(2). For one performance or bus add .tap(source), .tap(fx1) or .tap(post_fx) before the range. Example placement(a).instrument(keys).out(out2).tap(post_fx). A verified unique output name can replace out2. Replaces explicit time and target fields."
    )]
    pub selector: Option<String>,
    #[schemars(
        description = "Output master WAV path; omit for a bounded scratch path the app may reclaim"
    )]
    pub path: Option<String>,
    #[schemars(description = "Range start in seconds; use with end")]
    pub start: Option<f64>,
    #[schemars(description = "Range end in seconds; at most 600 s after start")]
    pub end: Option<f64>,
    #[schemars(description = "One-indexed start bar; use with end_bar instead of seconds")]
    pub start_bar: Option<u32>,
    #[schemars(description = "Exclusive end bar; at most 600 s after start_bar")]
    pub end_bar: Option<u32>,
    #[schemars(
        description = "Optional zero-based track positions in project order. In clip projects these are the visible rows. Omit for the full mix"
    )]
    pub tracks: Option<Vec<usize>>,
    #[schemars(
        description = "Optional zero-based track positions to exclude from the mix (complementary to tracks; do not combine with tracks)"
    )]
    pub exclude_tracks: Option<Vec<usize>>,
    #[schemars(
        description = "Optional authored clip ID to isolate across its placements in a clip project"
    )]
    pub clip_id: Option<u64>,
    #[schemars(
        description = "Optional authored placement ID to isolate in a clip project; when start/end and start_bar/end_bar are omitted, auditions the placement's full span"
    )]
    pub placement_id: Option<u64>,
    #[schemars(description = "Optional authored instrument ID to isolate in a clip project")]
    pub instrument_id: Option<u64>,
    #[schemars(description = "Optional authored explicit output ID to isolate in a clip project")]
    pub output_id: Option<u64>,
    #[schemars(
        description = "Bypass track, bus and master insert effects to hear the dry signal. Default false"
    )]
    pub dry: Option<bool>,
    #[schemars(
        description = "Save the full-rate output as 32-bit float WAV. The inline listening format stays the same"
    )]
    pub float_wav: Option<bool>,
    #[serde(rename = "preRoll")]
    #[schemars(
        description = "Wall-clock warm-up per plugin instance before rendering (0..600 s, default 0)"
    )]
    pub pre_roll: Option<f64>,
    #[schemars(
        description = "Listen to one bus's processed return with the whole graph active. Do not combine with target or track selectors"
    )]
    pub bus: Option<String>,
    #[schemars(
        description = "Which side to hear: mono (downmix), left, right or stereo. Defaults to the model profile or mono without a profile."
    )]
    pub channel: Option<String>,
    #[schemars(
        description = "Inline clip rate in Hz, 8000..48000. Defaults to the model profile or 48000 without a profile."
    )]
    pub clip_sample_rate: Option<u32>,
}

impl ToolArguments for AuditionRangeArgs {
    const ID: ToolId = ToolId::AuditionRange;
    const FIELD_ORDER: &'static [&'static str] = &[
        "selector",
        "path",
        "start",
        "end",
        "start_bar",
        "end_bar",
        "tracks",
        "exclude_tracks",
        "clip_id",
        "placement_id",
        "instrument_id",
        "output_id",
        "dry",
        "float_wav",
        "preRoll",
        "bus",
        "channel",
        "clip_sample_rate",
    ];
}

#[derive(Debug, Deserialize, JsonSchema)]
/// Hear a bounded window from an unprocessed clip source, an attached audio reference, or a saved arrangement render. Use exactly one of clip_index, clip_id (for clip-project sample clips), or an exact retained path from the current AI conversation. Times are relative to the source file, including for saved renders. Compare with audition_range for the current edited arrangement. Returns inline WAV and the actual source range heard. Does not write the project.
pub struct AuditionClipSourceArgs {
    #[schemars(description = "Zero-based clip index from audio_clips_list")]
    pub clip_index: Option<usize>,
    #[schemars(description = "Authored sample clip ID from project_get in a clip project")]
    pub clip_id: Option<u64>,
    #[schemars(
        description = "Exact absolute path of an attached local audio reference or saved arrangement render from the current AI conversation; omit when using clip_index or clip_id"
    )]
    pub path: Option<String>,
    #[schemars(description = "Nonnegative source time, default 0")]
    pub source_start_seconds: Option<f64>,
    #[schemars(description = "Duration greater than 0 and at most 30 seconds, default 8")]
    pub duration_seconds: Option<f64>,
    #[schemars(description = "Mono (default), left, right, or stereo")]
    pub channel: Option<String>,
    #[schemars(
        description = "Inline rate in Hz, 8000..48000. Defaults to the model profile or 48000 without a profile."
    )]
    pub clip_sample_rate: Option<u32>,
}

impl ToolArguments for AuditionClipSourceArgs {
    const ID: ToolId = ToolId::AuditionClipSource;
    const SELECTORS: &'static [&'static str] = &["clip_index", "clip_id", "path"];
    const FIELD_ORDER: &'static [&'static str] = &[
        "clip_index",
        "clip_id",
        "path",
        "source_start_seconds",
        "duration_seconds",
        "channel",
        "clip_sample_rate",
    ];
}

#[derive(Debug, Deserialize, JsonSchema)]
/// Import a workspace-contained audio file into the conversation's retained audio archive so audio_analyze, audio_compare, analyze_notes, audio_clip_transients, and audition_clip_source can inspect it safely.
pub struct AudioReferenceAttachArgs {
    #[schemars(
        description = "Workspace-relative or workspace-contained absolute path to a local audio file (.wav, .mp3, .flac, .ogg, .aiff)"
    )]
    pub path: String,
}

impl ToolArguments for AudioReferenceAttachArgs {
    const ID: ToolId = ToolId::AudioReferenceAttach;
    const FIELD_ORDER: &'static [&'static str] = &["path"];
}
