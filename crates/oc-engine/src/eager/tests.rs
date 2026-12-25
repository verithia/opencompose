use super::*;
use std::sync::mpsc;

const RATE: u32 = 8_000;
const TIMEOUT: Duration = Duration::from_secs(5);
// The production process-wide permit deliberately prevents these tests from
// running their worker assertions at the same time.
static WORKER_TESTS: Mutex<()> = Mutex::new(());

fn serial_worker() -> std::sync::MutexGuard<'static, ()> {
    WORKER_TESTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn tone(revision: u64) -> EagerInput {
    instrument(revision, "builtin.test_tone", "")
}

fn instrument(revision: u64, plugin: &str, params: &str) -> EagerInput {
    let project = oc_dsl::parse(&format!(
        r#"@project
  tempo: 120
@preset tone
  source: builtin
  plugin: "{plugin}"
{params}
@track t | preset: tone, instrument: synth/lead_square
  @phrase long [1:1 - 13:1]
    C4 w mf
    @6 E4 w mf
    @12 G4 w mf
"#,
    ))
    .unwrap();
    EagerInput {
        revision,
        project: Arc::new(project),
        soundfont: "unused.sf2".into(),
        resource_root: None,
        sample_rate: RATE,
        pre_roll_seconds: 0.0,
    }
}

fn make_due(service: &EagerAuditions) {
    service
        .shared
        .state()
        .pending
        .as_mut()
        .expect("job")
        .ready_at = Instant::now();
    service.shared.wake.notify_all();
}

fn completion(service: &EagerAuditions, count: u64) -> EagerStats {
    let state = service.shared.state();
    let (state, _) = service
        .shared
        .wake
        .wait_timeout_while(state, TIMEOUT, |state| {
            let stats = state.stats;
            stats.published + stats.refused + stats.cancelled < count
        })
        .unwrap();
    let stats = state.stats;
    assert!(
        stats.published + stats.refused + stats.cancelled >= count,
        "{stats:?}"
    );
    stats
}

fn wait_for<T>(reason: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(value) = probe() {
            return value;
        }
        // Published data can still miss an individual nonblocking probe while
        // the worker checks its queue or wakes spuriously.
        assert!(Instant::now() < deadline, "{reason}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn latest_intent_coalesces_while_foreground_blocks_snapshot_capture() {
    let _test = serial_worker();
    let service = EagerAuditions::default();
    service.set_revision(1);
    let foreground = service.foreground();
    let (seen, rx) = mpsc::channel();
    let first = seen.clone();
    assert!(service.schedule_with(1, [0, 9, 0], move || {
        first.send(9).unwrap();
        None
    }));
    let latest = seen.clone();
    assert!(service.schedule_with(1, [0, 10, 0], move || {
        latest.send(10).unwrap();
        None
    }));
    assert!(service.schedule_with(1, [0, 10, 0], move || {
        seen.send(11).unwrap();
        None
    }));
    make_due(&service);
    assert_eq!(service.stats().started, 0);
    assert!(rx.try_recv().is_err());
    drop(foreground);
    assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), 10);
    let stats = completion(&service, 1);
    assert_eq!(
        (stats.queued, stats.coalesced, stats.started, stats.refused),
        (2, 1, 1, 1)
    );
}

#[test]
fn changing_revision_and_transport_cancel_active_jobs_before_publication() {
    let _test = serial_worker();
    let service = EagerAuditions::default();
    service.set_revision(1);
    let (entered, rx) = mpsc::channel();
    let (release, worker) = mpsc::channel();
    assert!(service.schedule_with(1, [0, 0, 0], move || {
        entered.send(()).unwrap();
        worker.recv_timeout(TIMEOUT).unwrap();
        Some((tone(1), EagerTarget::Cursor(0)))
    }));
    make_due(&service);
    rx.recv_timeout(TIMEOUT).unwrap();
    service.set_revision(2);
    assert!(!service.schedule(tone(1), 0));
    service.set_transport_active(true);
    assert!(service.schedule(tone(2), 0));
    release.send(()).unwrap();
    let stats = completion(&service, 1);
    assert_eq!((stats.cancelled, stats.started, stats.published), (1, 1, 0));
    service.cancel();
    service.set_transport_active(false);
    assert!(service.shared.state().pending.is_none());
}

#[test]
fn another_session_can_decline_speculation_without_waiting_for_the_active_worker() {
    let _test = serial_worker();
    let service = EagerAuditions::default();
    service.set_revision(1);
    let (entered, rx) = mpsc::channel();
    let (release, worker) = mpsc::channel();
    assert!(service.schedule_with(1, [0, 0, 0], move || {
        entered.send(()).unwrap();
        worker.recv_timeout(TIMEOUT).unwrap();
        None
    }));
    make_due(&service);
    rx.recv_timeout(TIMEOUT).unwrap();

    let other = EagerAuditions::default();
    other.set_revision(2);
    let (unexpected_snapshot, rx) = mpsc::channel();
    assert!(other.schedule_with(2, [0, 0, 0], move || {
        unexpected_snapshot.send(()).unwrap();
        None
    }));
    make_due(&other);
    assert_eq!(completion(&other, 1).refused, 1);
    assert!(rx.try_recv().is_err());

    service.clear();
    release.send(()).unwrap();
    assert_eq!(completion(&service, 1).cancelled, 1);
}

#[test]
fn prepared_master_supplies_listening_pcm_and_clear_releases_it() {
    let _test = serial_worker();
    assert_prepared_master(|| tone(1));
    assert_prepared_master(|| {
        instrument(
            1,
            "builtin.open_synth",
            "  params: {osc.a.waveform: 0, osc.b.level: 0, noise.level: 0, amp.release: 125ms}",
        )
    });
}

fn assert_prepared_master(input: impl Fn() -> EagerInput) {
    let service = EagerAuditions::default();
    service.set_revision(1);
    let cursor = u64::from(RATE);
    assert!(service.schedule(input(), cursor));
    make_due(&service);
    let stats = completion(&service, 1);
    assert_eq!(stats.published, 1, "{stats:?}");

    let mut input = input();
    let request = RangeRenderRequest {
        start_sample: u64::from(RATE),
        end_sample: u64::from(RATE) + 512,
        tracks: None,
        stems: false,
    };
    let foreground = service.foreground();
    let ready = service.shared.state().ready.clone().unwrap();
    let locked = ready.value.cache.lock().unwrap();
    assert!(service.try_read(&input, &request).is_none());
    drop(locked);
    drop(ready);
    let warm = wait_for("ready master", || service.try_read(&input, &request));
    let exact = RenderCache::new()
        .render_range(
            &input.project,
            &input.soundfont,
            input.sample_rate,
            &mut HashMap::new(),
            request.clone(),
        )
        .unwrap();
    assert!(warm.cache_hit);
    assert_eq!(warm.audio, exact.audio);
    assert!(warm.audio.iter().any(|sample| *sample != 0.0));
    let score = wait_for("prepared score", || service.prepared_score(1, RATE));
    assert!(Arc::ptr_eq(
        &score,
        &wait_for("reused prepared score", || service.prepared_score(1, RATE))
    ));
    assert!(service.prepared_score(1, RATE * 2).is_none());
    input.project = score;
    assert_eq!(
        wait_for("borrowed score can read prepared audio", || service
            .try_read(&input, &request))
        .audio,
        warm.audio
    );
    drop(foreground);

    service.set_revision(2);
    assert!(service.prepared_score(2, RATE).is_none());
    input.revision = 2;
    {
        let state = service.shared.state();
        let ready = &state.ready.as_ref().unwrap().value;
        let cache = ready.cache.lock().unwrap();
        assert!(!ready.accepts_score(state.document, &input, &cache));
    }
    assert!(
        service.try_read(&input, &request).is_none(),
        "a borrowed projection expires with its generation"
    );
    input.project = Arc::new(input.project.as_ref().clone());
    let requalified = wait_for("the DAG can still qualify unchanged audio", || {
        service.try_read(&input, &request)
    });
    assert_eq!(requalified.audio, warm.audio);
    service.set_revision(1);
    assert!(
        service.prepared_score(1, RATE).is_none(),
        "a recycled revision does not revive an old projection"
    );
    input.revision = 1;
    service.clear();
    service.set_revision(1);
    assert!(service.try_read(&input, &request).is_none());
}

#[test]
fn an_explicit_interval_reuses_full_coverage_and_replaces_partial_coverage() {
    let _test = serial_worker();
    let service = EagerAuditions::default();
    service.set_revision(1);
    let rate = u64::from(RATE);
    let request = |start_sample, end_sample| RangeRenderRequest {
        start_sample,
        end_sample,
        tracks: None,
        stems: false,
    };
    assert!(service.schedule(tone(1), 10 * rate));
    make_due(&service);
    assert_eq!(completion(&service, 1).published, 1);

    let start = 10 * rate;
    let end = 14 * rate;
    let shorter = request(start, start + rate / 2);
    let longer = request(start, end);
    let input = tone(1);
    wait_for("short interval is prepared", || {
        service.try_read(&input, &shorter)
    });
    assert!(service.try_read(&tone(1), &longer).is_none());
    let schedule_range = || {
        assert!(service.schedule_with(1, [1, start, end], move || Some((
            tone(1),
            EagerTarget::Range {
                start_sample: start,
                end_sample: end
            },
        ))));
        make_due(&service);
    };
    schedule_range();
    let stats = completion(&service, 2);
    assert_eq!(stats.published, 2, "{stats:?}");
    wait_for("replaced window covers the long interval", || {
        service.try_read(&input, &longer)
    });
    wait_for("replaced window covers the short interval", || {
        service.try_read(&input, &shorter)
    });

    schedule_range();
    let state = service.shared.state();
    let (state, _) = service
        .shared
        .wake
        .wait_timeout_while(state, TIMEOUT, |state| {
            state.pending.is_some() || state.active.is_some()
        })
        .unwrap();
    assert_eq!(
        state.stats.coalesced, 1,
        "a covered interval needs no second render"
    );
    assert_eq!(state.stats.published, 2);
}

#[test]
fn bounded_preflight_rejects_unready_sources_and_runaway_input() {
    let mut input = tone(1);
    assert!(admit::project(&input));
    let range = admit::window(RATE, EagerTarget::Cursor(RATE.into())).expect("valid cursor");
    assert_eq!(range.start_sample, 6_000);
    assert_eq!(range.end_sample, 14_000);
    let opening = admit::window(RATE, EagerTarget::Cursor(0)).expect("valid opening cursor");
    assert_eq!((opening.start_sample, opening.end_sample), (0, 6_000));
    assert!(admit::window(RATE, EagerTarget::Cursor(u64::MAX)).is_none());
    assert!(admit::window(u32::MAX, EagerTarget::Cursor(0)).is_none());
    assert!(
        admit::window(
            RATE,
            EagerTarget::Range {
                start_sample: 0,
                end_sample: u64::from(RATE) * 4 + 1,
            }
        )
        .is_none()
    );

    input.pre_roll_seconds = 10.0;
    assert!(!admit::project(&input));
    input.pre_roll_seconds = 0.0;
    let project = Arc::make_mut(&mut input.project);
    let original = project.clone();
    project.presets[0].source = Some("clap".into());
    assert!(!admit::project(&input));
    *Arc::make_mut(&mut input.project) = original.clone();
    input.sample_rate = 48_000;
    Arc::make_mut(&mut input.project).presets[0].effects = vec![
        oc_dsl::ast::Effect {
            label: None,
            effect_type: oc_dsl::ast::EffectType::ReverbFdn,
            params: Vec::new(),
            bypass: false,
            sidechain_source: None,
        };
        20
    ];
    assert!(!admit::project(&input));
    *Arc::make_mut(&mut input.project) = original.clone();
    Arc::make_mut(&mut input.project).tracks = vec![original.tracks[0].clone(); 1024];
    assert!(!admit::project(&input));
}

#[test]
fn saturated_master_budget_replaces_only_an_unborrowed_window() {
    let _test = serial_worker();
    let service = EagerAuditions::default();
    service.set_revision(1);
    assert!(service.schedule(tone(1), 0));
    make_due(&service);
    assert_eq!(completion(&service, 1).published, 1);
    let borrowed = service.shared.state().ready.clone().unwrap();
    let _other_slots: Vec<_> = (1..RESIDENT_SLOTS)
        .map(|_| Reservation::try_acquire(&RESIDENT_WINDOWS, RESIDENT_SLOTS).unwrap())
        .collect();
    let request = |start_sample| RangeRenderRequest {
        start_sample,
        end_sample: start_sample + 512,
        tracks: None,
        stems: false,
    };
    let later = u64::from(RATE);
    assert!(service.schedule(tone(1), later));
    make_due(&service);
    let stats = completion(&service, 2);
    assert_eq!(stats.last_refusal, Some(EagerRefusal::Retention));
    let input = tone(1);
    wait_for("borrowed master stays available", || {
        service.try_read(&input, &request(0))
    });
    assert!(service.try_read(&tone(1), &request(later)).is_none());
    drop(borrowed);
    assert!(service.schedule(tone(1), later));
    make_due(&service);
    assert_eq!(completion(&service, 3).published, 2);
    assert_eq!(RESIDENT_WINDOWS.load(Ordering::Relaxed), RESIDENT_SLOTS);
    assert!(service.try_read(&tone(1), &request(0)).is_none());
    wait_for("replacement master is available", || {
        service.try_read(&input, &request(later))
    });
}

#[test]
fn kit_handoff_consumes_stale_offers_and_bounds_replacements() {
    let _test = MEDIA_TESTS.lock().unwrap();
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("hit.flac"),
        include_bytes!("../../tests/fixtures/sampler/tone.flac"),
    )
    .unwrap();
    let score = oc_dsl::parse(
        r#"@project
  tempo: 120
@kit hits
  pad kick | note: C2
  layer kick | low: 1, high: 127, sample: "hit.flac"
@track drums | preset: hits, instrument: drums/drumkit
  @phrase first [1:1 - 2:1]
    C2 q
  @phrase later [8:1 - 9:1]
    C2 q
"#,
    )
    .unwrap();
    let render = |owner: &EagerAuditions, revision| {
        let mut cache = RenderCache::new();
        cache.set_resource_root(Some(temp.path().to_owned()));
        owner.capture_ready_media(revision, &mut cache);
        cache
            .render_audition_range(
                &score,
                std::path::Path::new("unused.sf2"),
                RATE,
                &mut HashMap::new(),
                RangeRenderRequest {
                    start_sample: 0,
                    end_sample: RATE.into(),
                    tracks: None,
                    stems: false,
                },
            )
            .unwrap();
        cache
    };

    let stale = EagerAuditions::default();
    stale.set_revision(1);
    let mut staged = render(&stale, 1);
    assert_eq!(RESIDENT_MEDIA_SNAPSHOTS.load(Ordering::Relaxed), 1);
    stale.set_revision(2);
    stale.remember_ready_media(&mut staged);
    assert!(stale.shared.state().media.is_none());
    assert!(staged.take_ready_foreground_media().is_none());
    assert_eq!(RESIDENT_MEDIA_SNAPSHOTS.load(Ordering::Relaxed), 0);

    let owners: Vec<_> = (0..MEDIA_SNAPSHOT_SLOTS)
        .map(|_| {
            let owner = EagerAuditions::default();
            owner.set_revision(1);
            let mut cache = render(&owner, 1);
            owner.remember_ready_media(&mut cache);
            assert!(owner.shared.state().media.is_some());
            assert!(cache.take_ready_foreground_media().is_none());
            owner
        })
        .collect();
    assert_eq!(
        RESIDENT_MEDIA_SNAPSHOTS.load(Ordering::Relaxed),
        MEDIA_SNAPSHOT_SLOTS
    );
    let owner = &owners[0];
    let borrowed = owner.shared.state().media.clone().unwrap();
    let mut declined = render(owner, 1);
    assert!(declined.take_ready_foreground_media().is_none());
    assert!(Arc::ptr_eq(
        owner.shared.state().media.as_ref().unwrap(),
        &borrowed
    ));
    drop(borrowed);

    let mut replacement = render(owner, 1);
    assert!(owner.shared.state().media.is_none());
    assert_eq!(
        RESIDENT_MEDIA_SNAPSHOTS.load(Ordering::Relaxed),
        MEDIA_SNAPSHOT_SLOTS
    );
    owner.remember_ready_media(&mut replacement);
    assert!(owner.shared.state().media.is_some());
    assert!(replacement.take_ready_foreground_media().is_none());
    drop(owners);
    assert_eq!(RESIDENT_MEDIA_SNAPSHOTS.load(Ordering::Relaxed), 0);
}
