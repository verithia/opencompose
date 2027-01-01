//! Print the selected pre-fader signal through the existing range renderer.
//! Internal main-port insert buses are part of the source. The lowering has
//! already cut the downstream routes and the authored master chain.
use super::*;
use oc_dsl::authored::lowering::contributions::{RowPrint, RowTaps};

pub fn row_print_tail_seconds(
    print: &RowPrint,
    rate: u32,
    plugins: &HashMap<String, ClapInstance>,
    root: Option<&Path>,
) -> Result<f64, String> {
    let mut tail = 0.0_f64;
    let RowPrint { score, taps } = print;
    match taps {
        RowTaps::Physical(tracks) => {
            for &index in tracks {
                tail = tail.max(bounce_tail_seconds(score, index, rate, plugins, root)?);
            }
        }
        RowTaps::Processed(inserts) => {
            let graph = AudioGraph::try_from_offline_view(
                crate::graph::GraphProject::mixer(score),
                rate,
                &[],
                root,
            )?;
            if graph.track_chains.len() != inserts.len() {
                return Err("Source and insert counts differ".into());
            }
            let duration = |chain| crate::graph::ChainTailSeconds::of(chain, rate).print_seconds();
            for (index, (chain, slot)) in graph.track_chains.iter().zip(inserts).enumerate() {
                let mut seconds =
                    bounce_release_seconds(score, index, rate, plugins, root) + duration(chain);
                if let Some(bus) = slot {
                    let node = score
                        .buses
                        .get(*bus)
                        .and_then(|b| graph.bus_chains.get(&b.name))
                        .ok_or("Missing insert bus")?;
                    seconds += duration(&node.chain);
                }
                tail = tail.max(seconds);
            }
        }
    }
    Ok(tail.min(MAX_BOUNCE_TAIL_SECONDS))
}

/// A short print can fall late in a long performance. Its tail can extend
/// the existing playback horizon, never request arbitrary extra silence.
pub(crate) struct PrintFloor(f64);

impl PrintFloor {
    pub(crate) fn seconds(self) -> f64 {
        self.0
    }

    fn resolve(print: &RowPrint, rate: u32, frames: &std::ops::Range<u64>) -> Result<Self, String> {
        if rate == 0 || frames.is_empty() {
            return Err("Invalid source print range".into());
        }
        if !print.taps.includes_port_inserts() {
            return Ok(Self(0.0));
        }
        let end = oc_dsl::arrangement::playback_floor_sample(&print.score, rate)?;
        let max_tail = (MAX_BOUNCE_TAIL_SECONDS * f64::from(rate)).ceil() as u64;
        let needed = frames.end.min(end.saturating_add(max_tail));
        // The timeline already reaches the written end. Leave requests
        // past the tail to the normal range renderer's zero padding.
        Ok(Self(if needed > end {
            needed as f64 / f64::from(rate)
        } else {
            0.0
        }))
    }
}

pub fn validate_row_print_range(
    print: &RowPrint,
    rate: u32,
    frames: std::ops::Range<u64>,
) -> Result<(), String> {
    PrintFloor::resolve(print, rate, &frames).map(drop)
}

pub fn render_row_print(
    print: &RowPrint,
    font: &Path,
    plugins: &mut HashMap<String, ClapInstance>,
    frames: std::ops::Range<u64>,
    options: RenderOptions<'_>,
) -> Result<Vec<f32>, String> {
    let RowPrint { score, taps } = print;
    match taps {
        RowTaps::Physical(tracks) => {
            render_post_fx_taps(score, font, plugins, tracks, frames, options)
        }
        RowTaps::Processed(_) => {
            let rate = options.sample_rate;
            let floor = PrintFloor::resolve(print, rate, &frames)?;
            let mut cache = print_cache(options)?;
            // Reinserted media starts at the placement, not at the beginning
            // of a file containing the graph's compensation lead-in.
            cache.set_range_origin(crate::render_cache::RangeOrigin::Project);
            cache.include_print_tail(floor);
            let rendered = cache.render_range(
                score,
                font,
                rate,
                plugins,
                crate::render_cache::RangeRenderRequest {
                    start_sample: frames.start,
                    end_sample: frames.end,
                    tracks: None,
                    stems: false,
                },
            )?;
            Ok(rendered.audio)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reinserted_print_has_no_pre_master_lead_in() {
        let doc = oc_dsl::authored::parse(
            r#"@project
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.1}
  effects:
    - limiter: lookahead=10ms
@clip notes
  - tone | preset: tone
    @0 C4 q mf
@track Music
  clip: notes [0 - 1]"#,
        )
        .unwrap();
        let print = doc
            .lower_with_contributions()
            .unwrap()
            .into_row_print(doc.tracks[0].id)
            .unwrap();
        let mut plugins = HashMap::new();
        let font = Path::new("");
        let rate = 48000;
        let (reference, timing, _) = crate::render_cache::RenderCache::new()
            .render_synchronized_range(
                &print.score,
                font,
                rate,
                &mut plugins,
                crate::render_cache::RangeRenderRequest {
                    start_sample: 0,
                    end_sample: 24000,
                    tracks: None,
                    stems: true,
                },
            )
            .unwrap();
        assert_eq!(timing.pre_master_alignment_frames, 480);
        assert!(reference.audio[..480].iter().any(|s| s.abs() > 0.001));
        for start in [0, 3217] {
            let take = render_row_print(
                &print,
                font,
                &mut plugins,
                start..24000,
                RenderOptions::new(rate, Default::default()),
            )
            .unwrap();
            assert!(
                take == reference.audio[2 * start as usize..],
                "shifted at {start}"
            );
        }
    }

    #[test]
    fn release_includes_only_the_printed_insert_tail_and_lookahead() {
        let source = r#"@project
  tempo: 120
@preset lead | source: builtin, plugin: "builtin.open_synth"
  params: {amp.release: 0.2s}
  effects:
    - limiter: ceiling=-1dB, lookahead=20ms, release=100ms
    - reverb: decay=2s, mix=30%
@bus room
  effects:
    - reverb: decay=4s, mix=25%
@clip notes
  - lead | preset: lead, routes: [room]
    @0 C4 q mf
@track Music
  clip: notes [0 - 1]"#;
        let doc = oc_dsl::authored::parse(source).unwrap();
        let print = doc
            .lower_with_contributions()
            .unwrap()
            .into_row_print(doc.tracks[0].id)
            .unwrap();
        let late = oc_dsl::authored::parse(&source.replace("[0 - 1]", "[1202 - 1203]")).unwrap();
        let late = late
            .lower_with_contributions()
            .unwrap()
            .into_row_print(late.tracks[0].id)
            .unwrap();
        let floor = |end| {
            PrintFloor::resolve(&late, 48000, &(601 * 48000..end))
                .unwrap()
                .seconds()
        };
        assert_eq!(floor(601 * 48000 + 12), 0.0);
        assert_eq!(floor(602 * 48000), 602.0);
        assert_eq!(floor(u64::MAX), 601.5 + MAX_BOUNCE_TAIL_SECONDS);
        let mut plugins = HashMap::new();
        let tail = row_print_tail_seconds(&print, 48000, &plugins, None).unwrap();
        assert!((tail - 2.22).abs() < 1e-6, "tail {tail}");
        let render = |plugins: &mut HashMap<_, _>, span| {
            render_row_print(
                &print,
                Path::new(""),
                plugins,
                span,
                RenderOptions::new(48000, Default::default()),
            )
            .unwrap()
        };
        let entire = render(&mut plugins, 0..130560);
        assert!(entire[96000..].iter().any(|s| s.abs() > 1e-6));
        let excerpt = render(&mut plugins, 12000..48000);
        assert_eq!(excerpt.len(), 72000);
        assert!(
            entire[24000..96000]
                .iter()
                .zip(excerpt)
                .all(|(a, b)| (a - b).abs() < 1e-6)
        );
    }
}
