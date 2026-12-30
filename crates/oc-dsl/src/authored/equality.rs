//! Compare authored fields that must retain their exact spelling.
use super::{
    AuthoredRoutes, AutomationPoint, BandFrequency, Bezier, ClipDefinition,
    ExplicitOutputConfiguration, InstrumentDefinition, Level, OutputMix, Placement,
    ProjectClockSpec, ProjectRange, Route, SampleClip, TrackRow, Value,
};

fn authored_value(a: &Value, b: &Value) -> bool {
    use Value::*;
    match (a, b) {
        (Number(a), Number(b))
        | (Hertz(a), Hertz(b))
        | (Kilohertz(a), Kilohertz(b))
        | (Semitones(a), Semitones(b))
        | (Cents(a), Cents(b))
        | (TruePeak(a), TruePeak(b)) => a.to_bits() == b.to_bits(),
        (Level(a), Level(b)) => same_level(Some(*a), Some(*b)),
        (Bool(a), Bool(b)) => a == b,
        (Symbol(a), Symbol(b)) | (Text(a), Text(b)) => a == b,
        (Seconds(a), Seconds(b)) => a == b,
        (Ratio(an, ad), Ratio(bn, bd)) => {
            an.to_bits() == bn.to_bits() && ad.to_bits() == bd.to_bits()
        }
        (
            Band {
                gain: ag,
                frequency: af,
            },
            Band {
                gain: bg,
                frequency: bf,
            },
        ) => {
            use BandFrequency::*;
            same_level(Some(*ag), Some(*bg))
                && match (af, bf) {
                    (Hertz(a), Hertz(b)) | (Kilohertz(a), Kilohertz(b)) => {
                        a.to_bits() == b.to_bits()
                    }
                    _ => false,
                }
        }
        _ => false,
    }
}

impl AutomationPoint {
    /// Compare every field the canonical point writer reads, including signed
    /// zero and exact coordinates. Parser and session IDs are independent.
    pub fn same_canonical_fields(&self, other: &Self) -> bool {
        let Self {
            id: _,
            position,
            value,
            curve,
            curvature,
            tension,
            bezier,
        } = self;
        (match (position, &other.position) {
            (Some(a), Some(b)) => a.same_spelling(b),
            (None, None) => true,
            _ => false,
        }) && authored_value(value, &other.value)
            && *curve == other.curve
            && curvature.map(f64::to_bits) == other.curvature.map(f64::to_bits)
            && tension.map(f64::to_bits) == other.tension.map(f64::to_bits)
            && bezier.map(|b| b.0.map(f64::to_bits)) == other.bezier.map(|b| b.0.map(f64::to_bits))
    }
}

impl ProjectRange {
    /// Compare both positions, including their authored spelling.
    pub fn same_spelling(&self, other: &Self) -> bool {
        self.start.same_spelling(&other.start) && self.end.same_spelling(&other.end)
    }
}

impl TrackRow {
    /// Compare the identity and header fields shared by the row's placements.
    pub fn same_header(&self, other: &Self) -> bool {
        let Self {
            id,
            name,
            color,
            muted,
            placements: _,
        } = self;
        *id == other.id && *name == other.name && *color == other.color && *muted == other.muted
    }
}

impl ClipDefinition {
    /// Compare the definition's identity and metadata independently of its content.
    pub fn same_header(&self, other: &Self) -> bool {
        let Self {
            id,
            name,
            color,
            authored_length,
            content: _,
        } = self;
        *id == other.id
            && *name == other.name
            && *color == other.color
            && *authored_length == other.authored_length
    }
}

#[test]
fn clip_header_compares_identity_and_metadata_without_content() {
    let project = super::parse(r#"@clip hit | sample: "beat.wav""#).unwrap();
    let original = &*project.clips[0];
    let header_edits: [fn(&mut ClipDefinition); 4] = [
        |clip| clip.id = super::ClipId(clip.id.0 + 1),
        |clip| clip.name = "different".into(),
        |clip| clip.color = Some("#abcdef".into()),
        |clip| clip.authored_length = Some(crate::units::Rational::from_i128(1)),
    ];
    for edit in header_edits {
        let mut changed = (*original).clone();
        edit(&mut changed);
        assert!(!original.same_header(&changed));
        assert!(!changed.same_header(original));
    }
    let mut changed = (*original).clone();
    let super::ClipContent::Sample(sample) = &mut changed.content else {
        panic!("expected a sample");
    };
    sample.sample = "different.wav".into();
    assert_ne!(original.content, changed.content);
    assert!(original.same_header(&changed));
}

impl Placement {
    /// Compare the shared placement metadata, preserving signed zero.
    /// The caller compares the content, pass and mute state as appropriate.
    pub fn same_metadata_except_pass_and_mute(&self, other: &Self) -> bool {
        let Self {
            id,
            name,
            content: _,
            pass: _,
            offset,
            loop_length,
            fades,
            trim,
            take_group,
            take,
            stereo_offset,
            muted: _,
        } = self;
        let curve = |value: Option<Bezier>| value.map(|Bezier(v)| v.map(f64::to_bits));
        *id == other.id
            && *name == other.name
            && *offset == other.offset
            && *loop_length == other.loop_length
            && *fades == other.fades
            && curve(fades.fade_in_curve) == curve(other.fades.fade_in_curve)
            && curve(fades.fade_out_curve) == curve(other.fades.fade_out_curve)
            && same_level(*trim, other.trim)
            && *take_group == other.take_group
            && *take == other.take
            && *stereo_offset == other.stereo_offset
    }
}

impl InstrumentDefinition {
    /// Compare the authored header and mix, including the sign of zero.
    pub fn same_header(&self, other: &Self) -> bool {
        let Self {
            id,
            name,
            preset,
            midi_channel,
            transpose,
            events: _,
            main_mix,
        } = self;
        *id == other.id
            && *name == other.name
            && *preset == other.preset
            && *midi_channel == other.midi_channel
            && *transpose == other.transpose
            && match (main_mix, &other.main_mix) {
                (Some(a), Some(b)) => a.same_spelling(b),
                (None, None) => true,
                _ => false,
            }
    }
}

impl ExplicitOutputConfiguration {
    /// Compare the authored output and mix, including the sign of zero.
    pub fn same_spelling(&self, other: &Self) -> bool {
        let Self {
            id,
            instrument,
            selector,
            mix,
        } = self;
        *id == other.id
            && *instrument == other.instrument
            && *selector == other.selector
            && mix.same_spelling(&other.mix)
    }
}

impl OutputMix {
    /// Compare the authored mix and routes, including signed zero in levels and pan.
    pub fn same_spelling(&self, other: &Self) -> bool {
        let Self { gain, pan, routes } = self;
        same_level(*gain, other.gain)
            && same_optional_float(*pan, other.pan)
            && same_routes(routes, &other.routes, |a, b| {
                a.same_dependencies(b)
                    && same_level(a.level, b.level)
                    && same_optional_float(a.pan, b.pan)
            })
    }

    /// Return the changed mix header keys supported by the source splice.
    pub fn changed_fields(&self, other: &Self) -> impl Iterator<Item = &'static str> {
        [
            ("vol", !same_level(self.gain, other.gain)),
            ("pan", !same_optional_float(self.pan, other.pan)),
            (
                "routes",
                !same_routes(&self.routes, &other.routes, |a, b| {
                    a.same_dependencies(b)
                        && same_level(a.level, b.level)
                        && same_optional_float(a.pan, b.pan)
                }),
            ),
        ]
        .into_iter()
        .filter_map(|(key, changed)| changed.then_some(key))
    }
}

impl SampleClip {
    fn same_gain(&self, other: &Self) -> bool {
        same_level(self.gain, other.gain)
    }

    fn same_pitch(&self, other: &Self) -> bool {
        match (&self.pitch, &other.pitch) {
            (Some(a), Some(b)) => {
                same_float(a.semitones, b.semitones) && same_optional_float(a.cents, b.cents)
            }
            (None, None) => true,
            _ => false,
        }
    }

    /// Return the changed scalar playback keys supported by the sample source splice.
    /// Media, mix, envelopes, warp markers, and vocal settings are compared separately.
    pub fn changed_playback_fields(&self, other: &Self) -> impl Iterator<Item = &'static str> {
        [
            ("gain", !self.same_gain(other)),
            ("speed", !same_optional_float(self.speed, other.speed)),
            ("stretch", !same_optional_float(self.stretch, other.stretch)),
            ("pitch", !self.same_pitch(other)),
            ("reverse", self.reverse != other.reverse),
            ("keep_pitch", self.keep_pitch != other.keep_pitch),
            ("invert", self.invert != other.invert),
            (
                "source_tempo",
                !same_optional_float(self.source_tempo, other.source_tempo),
            ),
            ("tempo_follow", self.tempo_follow != other.tempo_follow),
            ("formant", !same_optional_float(self.formant, other.formant)),
            (
                "preserve_formants",
                self.preserve_formants != other.preserve_formants,
            ),
            (
                "bypass_processing",
                self.bypass_processing != other.bypass_processing,
            ),
        ]
        .into_iter()
        .filter_map(|(key, changed)| changed.then_some(key))
    }

    /// Compare the sample's media, mix, and processing settings.
    /// Keep the signed values in playback controls, gain points, and harmonies.
    pub fn same_spelling(&self, other: &Self) -> bool {
        self.changed_playback_fields(other).next().is_none()
            && self.stereo_balance == other.stereo_balance
            && self.sample == other.sample
            && self.source_range == other.source_range
            && self.mix.same_spelling(&other.mix)
            && self.gain_envelope.len() == other.gain_envelope.len()
            && self
                .gain_envelope
                .iter()
                .zip(&other.gain_envelope)
                .all(|(a, b)| a.at == b.at && same_level(Some(a.level), Some(b.level)))
            && self.warp == other.warp
            && self.tune == other.tune
            && self.harmonies.len() == other.harmonies.len()
            && self.harmonies.iter().zip(&other.harmonies).all(|(a, b)| {
                a.interval == b.interval
                    && same_level(a.vol, b.vol)
                    && same_optional_float(a.pan, b.pan)
            })
    }
}

#[test]
fn sample_comparison_preserves_zero_in_gain_points_mix_and_formant() {
    let mut project = super::parse(
        "@clip hit | sample: \"beat.wav\"\n  gain_envelope:\n    @0s -0dB\n    @1s -6dB\n",
    )
    .unwrap();
    let super::ClipContent::Sample(before) = &mut project.clips[0].make_mut().content else {
        panic!("expected a sample");
    };
    before.mix.pan = Some(-0.0);
    before.formant = Some(-0.0);
    let edits: [fn(&mut SampleClip); 3] = [
        |sample| sample.gain_envelope[0].level = Level::Db(0.0),
        |sample| sample.mix.pan = Some(0.0),
        |sample| sample.formant = Some(0.0),
    ];
    for edit in edits {
        let mut after = before.as_ref().clone();
        edit(&mut after);
        assert_eq!(before.as_ref(), &after);
        assert!(!before.same_spelling(&after));
    }
}

impl Route {
    fn same_dependencies(&self, other: &Self) -> bool {
        let Self {
            destination,
            level: _,
            pan: _,
            tap,
            scope,
            layout,
            name,
        } = self;
        *destination == other.destination
            && *tap == other.tap
            && *scope == other.scope
            && *layout == other.layout
            && *name == other.name
    }
}

impl OutputMix {
    /// Gain, send levels and pan leave output and send selection, graph edges
    /// and automation bindings unchanged. Compare mixes on the same output.
    pub fn same_dependencies(&self, other: &Self) -> bool {
        same_routes(&self.routes, &other.routes, Route::same_dependencies)
    }
}

fn same_routes(
    a: &AuthoredRoutes,
    b: &AuthoredRoutes,
    same: impl Fn(&Route, &Route) -> bool,
) -> bool {
    match (a, b) {
        (AuthoredRoutes::Omitted, AuthoredRoutes::Omitted) => true,
        (AuthoredRoutes::Explicit(a), AuthoredRoutes::Explicit(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        _ => false,
    }
}

// Preserve ordinary equality's rejection of NaN while distinguishing signed zeros.
fn same_float(a: f64, b: f64) -> bool {
    a == b && a.to_bits() == b.to_bits()
}

fn same_optional_float(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => same_float(a, b),
        (None, None) => true,
        _ => false,
    }
}

pub(super) fn level_sign(level: Level) -> bool {
    match level {
        Level::Db(v) | Level::Percent(v) => v.is_sign_negative(),
        Level::Silence => false,
    }
}

fn same_level(a: Option<Level>, b: Option<Level>) -> bool {
    a == b && a.map(level_sign) == b.map(level_sign)
}

impl ProjectClockSpec {
    /// Compare the authored coordinates that determine timing under this meter.
    pub(super) fn same_spelling(&self, other: &Self) -> bool {
        let Self {
            tempo,
            time_signature,
            key,
            swing,
            swing_subdivision,
            tempo_map,
            time_sig_map,
            key_map,
        } = self;
        same_optional_float(*tempo, other.tempo)
            && *time_signature == other.time_signature
            && *key == other.key
            && same_optional_float(*swing, other.swing)
            && *swing_subdivision == other.swing_subdivision
            && tempo_map.len() == other.tempo_map.len()
            && tempo_map.iter().zip(&other.tempo_map).all(|(a, b)| {
                a.position.same_spelling(&b.position)
                    && same_float(a.offset_quarters, b.offset_quarters)
                    && same_float(a.bpm, b.bpm)
            })
            && time_sig_map.len() == other.time_sig_map.len()
            && time_sig_map.iter().zip(&other.time_sig_map).all(|(a, b)| {
                a.position.same_spelling(&b.position)
                    && a.numerator == b.numerator
                    && a.denominator == b.denominator
            })
            && key_map.len() == other.key_map.len()
            && key_map
                .iter()
                .zip(&other.key_map)
                .all(|(a, b)| a.position.same_spelling(&b.position) && a.key == b.key)
    }
}
