//! Derive a sample from selected physical taps without printing the row's
//! output mix. Both the file and the ordinary declaration splice must commit.
use super::{clip_local::DeclarationChange as Change, handoff::HandoffMedia, shared::ProjectMedia};
use crate::{
    project_ownership::FileStamp,
    state::{
        AppState,
        clip_document::{
            ClipDocument, Issue,
            selector::{PlacementInterval, ResolvedRoot, Selector},
        },
    },
};
use oc_dsl::{
    address::{OutputSelector, RouteDestination, RouteTap},
    authored::{
        self, ClipId, PlacementId,
        lowering::contributions::{PrintError, RowPrint, TapPoint},
        routing::PortCatalog,
    },
    position::Position,
    timing::ProjectClock,
    units::Rational,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

#[derive(serde::Serialize)]
pub(crate) struct Receipt {
    selected: Vec<PlacementId>,
    clip: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_track: Option<String>,
    tail_seconds: f64,
    sample_rate: u32,
    frames: u64,
    tap: String,
    includes_port_inserts: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    insert_bus: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remaining_inserts: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
}

pub(crate) struct Prepared {
    pub changes: Vec<Change>,
    pub media: Option<HandoffMedia>,
    pub receipt: Receipt,
}

fn refuse(message: impl ToString) -> Issue {
    Issue::refusal("clip.print", message.to_string())
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Consolidate,
    Bounce { cut_exactly: bool },
}

pub(crate) fn prepare(
    state: &AppState,
    document: &ClipDocument,
    media: &ProjectMedia,
    changes: &[Change],
    rate: u32,
    dry: bool,
) -> Result<Option<Prepared>, Issue> {
    let (selector, mode) = match changes {
        [Change::Consolidate { selector }] => (selector, Mode::Consolidate),
        [
            Change::Bounce {
                selector,
                cut_exactly,
            },
        ] => (
            selector,
            Mode::Bounce {
                cut_exactly: *cut_exactly,
            },
        ),
        _ => return Ok(None),
    };
    let project = &document.project;
    let (selector, tap) = Selector::parse_signal(selector)?;
    let point = match tap {
        Some(tap) if mode != Mode::Consolidate && tap.port.is_none() => tap.point,
        Some(_) => return Err(refuse("Only Bounce can choose a main output tap.")),
        None => TapPoint::PostFx,
    };
    let target = selector.resolve(document)?;
    let row = match target.root {
        ResolvedRoot::Track { row, .. } => row,
        ResolvedRoot::Placement {
            row, pass: None, ..
        } if target.instrument_id().is_none() && target.range.is_none() => row,
        _ => {
            return Err(refuse(
                "Choose a whole placement or one track, optionally with a range.",
            ));
        }
    };
    let mut intervals = target.placements()?;
    if !(1..=256).contains(&intervals.len()) || project.tracks[row].muted {
        return Err(refuse(
            "Choose 1 to 256 whole placements on an audible track.",
        ));
    }
    if point != TapPoint::PostFx && intervals.len() != 1 {
        return Err(refuse("Choose one whole placement for this earlier tap."));
    }
    intervals.sort_by_key(|p| (p.start, p.slot));
    let start = intervals[0].start;
    let end = intervals.iter().map(|p| p.end).max().unwrap();
    let selected: Vec<_> = intervals.iter().map(|p| p.placement).collect();
    let ids: HashSet<_> = selected.iter().copied().collect();
    if project
        .placement_groups
        .iter()
        .any(|g| g.members.iter().any(|m| ids.contains(m)))
    {
        return Err(refuse("Ungroup the selected placements before printing."));
    }
    let root = media
        .canonical_destination_root()
        .map_err(refuse)?
        .ok_or_else(|| refuse("Save the project before printing."))?;
    let Inputs {
        mut output,
        sources,
    } = inspect_inputs(project, &intervals, mode, point, &root)?;
    let render = PrintPlan::resolve(
        project,
        project.tracks[row].id,
        &selected,
        start..end,
        (mode, point),
        rate,
        &root,
    )?;
    let includes_port_inserts =
        point != TapPoint::Source && render.print.taps.includes_port_inserts();
    output.stereo_balance |= includes_port_inserts;
    let remaining_inserts = output.live_inserts.map(<[authored::Effect]>::len);
    let (staged, file, sha256) = if dry {
        (None, "media/print-preview.wav".to_owned(), None)
    } else {
        let (mut staged, file) = render.stage(state, media, &root, sources)?;
        let digest = staged
            .record_print(rate, render.frames, mode != Mode::Consolidate, &selected)
            .map_err(refuse)?;
        (Some(staged), file, Some(digest))
    };
    let Declarations {
        name,
        new_track,
        insert_bus,
        changes,
    } = declarations(project, &intervals, mode, output, &file, start..render.end)?;
    Ok(Some(Prepared {
        changes,
        media: staged,
        receipt: Receipt {
            selected,
            new_track,
            tail_seconds: render.tail_seconds,
            clip: name,
            sample_rate: rate,
            frames: render.frames,
            tap: match point {
                TapPoint::Source => "source".into(),
                TapPoint::AfterInsert(slot) => format!("fx{slot}"),
                TapPoint::PostFx => "post_fx_pre_fader".into(),
            },
            includes_port_inserts,
            insert_bus,
            remaining_inserts,
            file: (!dry).then_some(file),
            sha256,
        },
    }))
}

struct Inputs<'a> {
    output: PrintOutput<'a>,
    sources: Vec<(PathBuf, FileStamp)>,
}

struct PrintOutput<'a> {
    stereo_balance: bool,
    mix: authored::OutputMix,
    /// An insert output uses bus balance and distinct send taps even when the
    /// chosen cut leaves an empty suffix.
    live_inserts: Option<&'a [authored::Effect]>,
}

/// Stage no I/O until the full selection has passed the routing and device
/// checks. Many voices and repeated clips can point at the same file.
fn require_sample(paths: &mut HashSet<PathBuf>, root: &Path, name: &str) -> Result<(), Issue> {
    paths.insert(root.join(name));
    if paths.len() > crate::project_resources::MAX_FILES {
        return Err(refuse(format!(
            "Choose at most {} distinct sample files per print.",
            crate::project_resources::MAX_FILES,
        )));
    }
    Ok(())
}

/// Capture one stamp per input for the existing publication check.
/// Only the audio header is probed. Decoding stays with the render DAG.
fn inspect_sample(path: PathBuf) -> Result<(PathBuf, FileStamp), Issue> {
    let file = oc_audio::bounded_file::open_regular_no_follow(&path)
        .map_err(|_| refuse("A selected sample cannot be opened."))?;
    let stamp =
        FileStamp::read(&file).map_err(|_| refuse("A selected sample cannot be verified."))?;
    oc_engine::audio_clip::probe_audio(&path, file)
        .map_err(|_| refuse("A selected sample has no readable audio header."))?;
    Ok((path, stamp))
}

fn inspect_instrument(
    root: &Path,
    preset: &authored::PresetDefinition,
    sources: &mut HashSet<PathBuf>,
) -> Result<(), Issue> {
    use authored::{DeviceKind, PresetSource};
    use oc_dsl::media::InstrumentMedia;

    let plugin = match &preset.source {
        PresetSource::Kit { .. } => oc_synth::drumkit::PLUGIN_ID,
        PresetSource::Device {
            kind: DeviceKind::Builtin,
            plugin: Some(id),
            ..
        } => id.as_str(),
        _ => return Err(refuse("Choose a built-in instrument for this print.")),
    };
    let mut verified = Ok(());
    let media = oc_dsl::media::visit_preset_samples(preset, &mut |path| {
        if verified.is_ok() {
            verified = require_sample(sources, root, path);
        }
    });
    match (plugin, media) {
        (oc_synth::synth::PLUGIN_ID, InstrumentMedia::SelfContained)
        | (
            oc_synth::sampler::PLUGIN_ID | oc_synth::drumkit::PLUGIN_ID,
            InstrumentMedia::DirectSamples,
        ) => verified,
        _ => Err(refuse(
            "Choose self-contained OpenSynth, a direct sampler file or a drum kit with sample layers. External state and SFZ trees cannot be verified for this print.",
        )),
    }
}

fn inspect_inputs<'a>(
    project: &'a authored::Project,
    intervals: &[PlacementInterval],
    mode: Mode,
    point: TapPoint,
    root: &Path,
) -> Result<Inputs<'a>, Issue> {
    let mut common = None;
    let mut balance = None;
    let presets = std::cell::LazyCell::new(|| {
        project
            .presets
            .iter()
            .map(|p| (p.name.as_str(), p))
            .collect::<HashMap<_, _>>()
    });
    let mut accept_mix = |mix: &authored::OutputMix, stereo: bool| -> Result<(), Issue> {
        if balance.replace(stereo).is_some_and(|law| law != stereo) {
            return Err(refuse("Different pan laws require separate prints."));
        }
        if common.as_ref().is_some_and(|m| m != mix) {
            return Err(refuse(
                "Different output mixes or routes require separate prints.",
            ));
        }
        common.get_or_insert_with(|| mix.clone());
        Ok(())
    };
    let mut names = HashSet::new();
    let mut inspected = HashSet::new();
    let mut sources = HashSet::new();
    let mut live_inserts = None;
    for interval in intervals {
        let placement = &project.tracks[interval.row].placements[interval.slot];
        if placement.muted || placement.take_group.is_some() || placement.take.is_some() {
            return Err(refuse(
                "Printing requires audible placements without takes.",
            ));
        }
        let clip = interval
            .clip
            .get(project)
            .ok_or_else(|| refuse("Missing clip definition."))?;
        if !names.insert(clip.name.as_str()) {
            continue;
        }
        let sample = match &clip.content {
            authored::ClipContent::Sample(sample) => sample,
            authored::ClipContent::Instrument(part) if mode != Mode::Consolidate => {
                if !part.outputs.is_empty() {
                    return Err(refuse("Print explicit output ports separately."));
                }
                if point != TapPoint::PostFx && part.instruments.len() != 1 {
                    return Err(refuse(
                        "Choose a placement with one instrument for this earlier tap.",
                    ));
                }
                for inst in &part.instruments {
                    let preset = presets
                        .get(inst.preset.as_str())
                        .ok_or_else(|| refuse("Missing instrument preset."))?;
                    if inspected.insert(preset.id) {
                        inspect_instrument(root, preset, &mut sources)?;
                    }
                    if point != TapPoint::PostFx {
                        let catalog = PortCatalog::for_preset(preset, &Default::default());
                        let main = catalog
                            .resolve(preset.id, &OutputSelector::Main)
                            .map_err(refuse)?;
                        let chain = catalog.chain(preset, &main).unwrap_or_default();
                        let keep = point.insert_count(chain.len()).map_err(refuse)?;
                        live_inserts = (!chain.is_empty()).then_some(&chain[keep..]);
                    }
                    accept_mix(inst.main_mix.as_ref().unwrap_or(&Default::default()), false)?;
                }
                continue;
            }
            _ => {
                return Err(refuse(
                    "Consolidate only accepts samples. Bounce accepts samples and supported built-in instruments.",
                ));
            }
        };
        point.insert_count(0).map_err(refuse)?;
        accept_mix(&sample.mix, sample.stereo_balance)?;
        require_sample(&mut sources, root, &sample.sample)?;
    }
    let mix = common.ok_or_else(|| refuse("No output mix."))?;
    if matches!(point, TapPoint::AfterInsert(_))
        && mix
            .routes
            .effective()
            .iter()
            .any(|route| route.tap == Some(RouteTap::PreFx))
    {
        return Err(refuse(PrintError::DryRoute));
    }
    if project.definitions().any(|clip| match &clip.content {
        authored::ClipContent::Automation(a) => a
            .target
            .clip_name()
            .is_some_and(|name| names.contains(name)),
        _ => false,
    }) {
        return Err(refuse(
            "Cannot reroute automation that targets the selected clip.",
        ));
    }
    Ok(Inputs {
        output: PrintOutput {
            stereo_balance: balance.unwrap_or_default(),
            mix,
            live_inserts,
        },
        sources: sources
            .into_iter()
            .map(inspect_sample)
            .collect::<Result<_, _>>()?,
    })
}

struct PrintPlan {
    print: RowPrint,
    first_frame: u64,
    end: Rational,
    frames: u64,
    tail_seconds: f64,
    rate: u32,
}

impl PrintPlan {
    fn resolve(
        project: &authored::Project,
        id: authored::TrackId,
        selected: &[PlacementId],
        range: std::ops::Range<Rational>,
        (mode, point): (Mode, TapPoint),
        rate: u32,
        root: &Path,
    ) -> Result<Self, Issue> {
        let std::ops::Range { start, end } = range;
        let clock = ProjectClock::new(&project.properties()).map_err(refuse)?;
        // Never launch hosted plug-ins to discover additional outputs for this print.
        let preview = authored::lowering::ResolvedPreview::resolve_targets_with(
            project,
            &[],
            selected,
            Default::default(),
            &Default::default(),
        )
        .map_err(refuse)?
        .ok_or_else(|| refuse("No selected audio."))?;
        let (_, export) = preview.lower_with_contributions().map_err(refuse)?;
        let print = export
            .ok_or_else(|| refuse("No audible source taps."))?
            .into_row_print_at(id, point)
            .map_err(refuse)?;
        let mut tail_seconds = if mode == (Mode::Bounce { cut_exactly: false }) {
            oc_engine::render::row_print_tail_seconds(&print, rate, &HashMap::new(), Some(root))
                .map_err(refuse)?
        } else {
            0.0
        };
        let end = if tail_seconds > 0.0 {
            let stop = clock.seconds_at_quarter(end.to_f64()).map_err(refuse)?;
            let quarter = clock
                .quarter_at_seconds(stop + tail_seconds)
                .map_err(refuse)?;
            let extended = oc_dsl::units::Rational::from_f64_bounded(quarter, 1_000_000)
                .ok_or_else(|| refuse("Unrepresentable release boundary."))?;
            tail_seconds = clock
                .seconds_at_quarter(extended.to_f64())
                .map_err(refuse)?
                - stop;
            extended
        } else {
            end
        };
        let first_frame = clock
            .sample_at_quarter(start.to_f64(), rate)
            .map_err(refuse)?;
        let frames = clock
            .sample_at_quarter(end.to_f64(), rate)
            .map_err(refuse)?
            .saturating_sub(first_frame);
        if frames == 0 || frames > crate::edit_history::AudioPrint::MAX_PCM_BYTES / 8 {
            return Err(refuse(
                "Choose a nonempty print up to 128 MiB of stereo float audio.",
            ));
        }
        oc_engine::render::validate_row_print_range(
            &print,
            rate,
            first_frame..first_frame + frames,
        )
        .map_err(refuse)?;
        Ok(Self {
            print,
            first_frame,
            end,
            frames,
            tail_seconds,
            rate,
        })
    }

    fn stage(
        &self,
        state: &AppState,
        media: &ProjectMedia,
        root: &Path,
        sources: Vec<(PathBuf, FileStamp)>,
    ) -> Result<(HandoffMedia, String), Issue> {
        let rate = self.rate;
        let job = state
            .native_jobs
            .register(Default::default())
            .map_err(refuse)?;
        let options = oc_engine::render::RenderOptions {
            resource_root: Some(root),
            cancel: Some(job.cancel_token()),
            ..oc_engine::render::RenderOptions::new(
                rate,
                crate::gui_settings::load().worker_options(),
            )
        };
        let pcm = oc_engine::render::render_row_print(
            &self.print,
            Path::new(""),
            &mut HashMap::new(),
            self.first_frame..self.first_frame + self.frames,
            options,
        )
        .map_err(refuse)?;
        if pcm.len() as u64 != self.frames * 2 || job.cancel_token().is_cancelled() {
            return Err(refuse("Audio print interrupted."));
        }
        HandoffMedia::print(media, &pcm, rate, sources).map_err(refuse)
    }
}

struct Declarations {
    name: String,
    new_track: Option<String>,
    insert_bus: Option<String>,
    changes: Vec<Change>,
}

fn declarations(
    project: &authored::Project,
    intervals: &[PlacementInterval],
    mode: Mode,
    output: PrintOutput<'_>,
    file: &str,
    range: std::ops::Range<Rational>,
) -> Result<Declarations, Issue> {
    let std::ops::Range { start, end } = range;
    let row = intervals[0].row;
    let names: HashSet<_> = project
        .definitions()
        .map(|d| d.name.as_str())
        .chain(project.tracks.iter().map(|t| t.name.as_str()))
        .collect();
    let name = super::sample_market::unique_name(
        if mode == Mode::Consolidate {
            "Consolidated"
        } else {
            "Bounce"
        },
        |name| names.contains(name),
    );
    let mut snippet = authored::Project::default();
    let mut changes = Vec::new();
    let (insert_bus, mix) = match output.live_inserts {
        None => (None, output.mix),
        Some(effects) => {
            let bus = super::sample_market::unique_name("Bounce inserts", |name| {
                project.buses.iter().any(|bus| bus.name == name)
            });
            // The print feeds a unity input. The suffix and original split
            // send stages belong to the same bus, in their authored order.
            snippet.buses.push(
                authored::Bus {
                    id: authored::BusId(4),
                    name: bus.clone(),
                    muted: false,
                    mix: output.mix,
                    effects: effects.to_vec(),
                }
                .into(),
            );
            changes.push(Change::Insert {
                after: None,
                declaration_base: None,
                dsl: authored::serialize_bus(&snippet, 0).map_err(Issue::from)?,
            });
            let route = authored::Route {
                destination: RouteDestination::Bus(bus.clone()),
                level: None,
                pan: None,
                tap: None,
                scope: None,
                layout: None,
                name: None,
            };
            (
                Some(bus),
                authored::OutputMix {
                    routes: authored::AuthoredRoutes::Explicit(vec![route]),
                    ..Default::default()
                },
            )
        }
    };
    let mut content = super::sample_add::sample_content(file.to_owned(), mix);
    if let authored::ClipContent::Sample(sample) = &mut content {
        sample.stereo_balance = output.stereo_balance || insert_bus.is_some();
    }
    snippet.clips.push(
        authored::ClipDefinition {
            id: ClipId(1),
            name: name.clone(),
            color: None,
            authored_length: None,
            content,
        }
        .into(),
    );
    let placement = super::clip_create::placement(
        PlacementId(2),
        authored::PlacedContent::Shared(authored::ClipReference {
            id: Some(ClipId(1)),
            name: name.clone(),
        }),
        authored::ProjectRange {
            start: Position::from_quarters(start),
            end: Position::from_quarters(end),
        },
    );
    changes.push(Change::Insert {
        after: None,
        declaration_base: None,
        dsl: authored::serialize_clip(&snippet, 0).map_err(Issue::from)?,
    });
    let new_track = if mode == Mode::Consolidate {
        let line = authored::serialize_placement(&snippet, &placement).map_err(Issue::from)?;
        changes.push(Change::Replace {
            make_unique: false,
            event_base: None,
            declaration_base: None,
            selector: format!("placement({})", intervals[0].placement.0),
            dsl: line.trim().to_owned(),
        });
        changes.extend(intervals.iter().skip(1).map(|p| Change::Remove {
            declaration_base: None,
            selector: format!("placement({})", p.placement.0),
        }));
        None
    } else {
        snippet.tracks.push(
            authored::TrackRow {
                id: authored::TrackId(3),
                name: name.clone(),
                color: project.tracks[row].color.clone(),
                muted: false,
                placements: vec![placement],
            }
            .into(),
        );
        changes.push(Change::Insert {
            after: None,
            declaration_base: None,
            dsl: authored::serialize_track(&snippet, 0).map_err(Issue::from)?,
        });
        for item in intervals {
            let mut original = project.tracks[row].placements[item.slot].clone();
            original.muted = true;
            let dsl = authored::serialize_placement(project, &original).map_err(Issue::from)?;
            changes.push(Change::Replace {
                make_unique: false,
                event_base: None,
                declaration_base: None,
                selector: format!("placement({})", item.placement.0),
                dsl: dsl.trim().to_owned(),
            });
        }
        Some(name.clone())
    };
    Ok(Declarations {
        name,
        new_track,
        insert_bus,
        changes,
    })
}
