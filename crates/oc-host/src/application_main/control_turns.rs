//! One plug-in preparation per turn of the GUI main loop.
//!
//! The GUI event loop runs everything queued for its main thread in one batch
//! before it returns to the system run loop, and the window's requests reach
//! the application only from that run loop. Preparations queued back to back
//! therefore run as one long hold, and every status request waits for all of
//! them. Here a control request is handed to the main thread only once the
//! previous one has finished and a short gap has passed, so the run loop
//! answers the window between two plug-in starts.
//!
//! A request that finds no preparation running and none waiting is dispatched
//! on the caller's thread exactly as before; only a burst is paced, by a lane
//! thread that lives while requests wait. Callers never block here.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::{ApplicationMainExecutor, ApplicationMainTask, MAX_PENDING_TASKS};

/// Long enough for the run loop to come round and deliver waiting window
/// requests; short next to a hosted instrument's own start-up.
pub(super) const CONTROL_TURN_GAP: Duration = Duration::from_millis(8);

/// How often a lane waiting on a preparation checks for a failed runtime,
/// whose undelivered preparation never reports that it finished.
const FAILURE_CHECK: Duration = Duration::from_millis(50);

pub(super) struct ControlTurns {
    gap: Duration,
    state: Mutex<TurnState>,
    changed: Condvar,
}

#[derive(Default)]
struct TurnState {
    in_flight: bool,
    finished_at: Option<Instant>,
    waiting: VecDeque<ApplicationMainTask>,
    lane_running: bool,
}

/// Marks the preparation finished when it has run, or when its task is
/// dropped without running (refused delivery, or a cancelled shutdown).
struct Turn(Arc<ControlTurns>);

impl Drop for Turn {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.in_flight = false;
        state.finished_at = Some(Instant::now());
        drop(state);
        self.0.changed.notify_all();
    }
}

/// What `submit` did with a request.
pub(super) enum Admission {
    /// Nothing was running or waiting: dispatch now, on the caller's thread.
    Now(ApplicationMainTask),
    /// Queued behind the preparation in progress.
    Queued,
}

impl ControlTurns {
    pub(super) fn new(gap: Duration) -> Arc<Self> {
        Arc::new(Self {
            gap,
            state: Mutex::new(TurnState::default()),
            changed: Condvar::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, TurnState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Take the next turn now, or queue the request for the lane.
    pub(super) fn submit(
        self: &Arc<Self>,
        executor: &ApplicationMainExecutor,
        task: ApplicationMainTask,
    ) -> Result<Admission, (String, ApplicationMainTask)> {
        let mut state = self.lock();
        let rested = state
            .finished_at
            .is_none_or(|finished| finished.elapsed() >= self.gap);
        if !state.in_flight && state.waiting.is_empty() && rested {
            state.in_flight = true;
            drop(state);
            return Ok(Admission::Now(self.wrap(task)));
        }
        if state.waiting.len() >= MAX_PENDING_TASKS {
            return Err((
                "The CLAP main queue is full; retry after pending work finishes".into(),
                task,
            ));
        }
        state.waiting.push_back(task);
        if !state.lane_running {
            state.lane_running = true;
            drop(state);
            let turns = Arc::clone(self);
            let lane_executor = executor.clone();
            let spawned = std::thread::Builder::new()
                .name("oc-main-control-lane".into())
                .spawn(move || turns.run_lane(&lane_executor));
            if spawned.is_err() {
                // Without a lane the burst goes to the main thread unpaced.
                let waiting = {
                    let mut state = self.lock();
                    state.lane_running = false;
                    std::mem::take(&mut state.waiting)
                };
                for task in waiting {
                    if let Err((error, task)) = executor.dispatch(task) {
                        log::warn!("plug-in preparation could not reach the main thread: {error}");
                        drop(task);
                    }
                }
            }
        }
        Ok(Admission::Queued)
    }

    /// The task that runs on the main thread: it ends its turn when it has
    /// run or when it is dropped unrun.
    fn wrap(self: &Arc<Self>, task: ApplicationMainTask) -> ApplicationMainTask {
        let turn = Turn(Arc::clone(self));
        Box::new(move || {
            task();
            drop(turn);
        })
    }

    fn run_lane(self: Arc<Self>, executor: &ApplicationMainExecutor) {
        let mut state = self.lock();
        loop {
            if !executor.accepts_dispatch() {
                // The runtime cannot run them; their jobs see a cancellation.
                let waiting = std::mem::take(&mut state.waiting);
                state.lane_running = false;
                drop(state);
                drop(waiting);
                return;
            }
            if state.waiting.is_empty() {
                state.lane_running = false;
                return;
            }
            if state.in_flight {
                state = self
                    .changed
                    .wait_timeout(state, FAILURE_CHECK)
                    .unwrap_or_else(|error| error.into_inner())
                    .0;
                continue;
            }
            let since = state.finished_at.map_or(self.gap, |at| at.elapsed());
            if since < self.gap {
                state = self
                    .changed
                    .wait_timeout(state, self.gap - since)
                    .unwrap_or_else(|error| error.into_inner())
                    .0;
                continue;
            }
            let Some(task) = state.waiting.pop_front() else {
                continue;
            };
            state.in_flight = true;
            drop(state);
            // A refused delivery returns the wrapped task; dropping it here
            // ends the turn and cancels that request's job.
            if let Err((error, task)) = executor.dispatch(self.wrap(task)) {
                log::warn!("plug-in preparation could not reach the main thread: {error}");
                drop(task);
            }
            state = self.lock();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application_main::MainRuntime;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::mpsc;
    use std::thread;

    /// A GUI executor on a thread that drains its queue in batches, as the
    /// GUI event loop does, and counts its turns.
    struct BatchingMain {
        executor: ApplicationMainExecutor,
        turn: Arc<AtomicU64>,
        stop: Arc<AtomicBool>,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl BatchingMain {
        fn start() -> Self {
            let turn = Arc::new(AtomicU64::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let (ready_tx, ready_rx) = mpsc::channel();
            let main_turn = Arc::clone(&turn);
            let main_stop = Arc::clone(&stop);
            let thread = thread::spawn(move || {
                let (tx, rx) = mpsc::channel::<ApplicationMainTask>();
                let registry = OnceLock::new();
                let executor = ApplicationMainExecutor::install_current(
                    &registry,
                    move |task| tx.send(task).map_err(|_| "main loop closed".to_owned()),
                    Some(MainRuntime::Gui),
                )
                .unwrap();
                ready_tx.send(executor).unwrap();
                while !main_stop.load(Ordering::Acquire) {
                    main_turn.fetch_add(1, Ordering::AcqRel);
                    // Everything queued now runs before the loop comes round.
                    while let Ok(task) = rx.try_recv() {
                        task();
                    }
                    thread::sleep(Duration::from_millis(1));
                }
            });
            Self {
                executor: ready_rx.recv().unwrap(),
                turn,
                stop,
                thread: Some(thread),
            }
        }
    }

    impl Drop for BatchingMain {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    #[test]
    fn a_burst_of_preparations_takes_one_main_loop_turn_each() {
        let main = BatchingMain::start();
        let started = Arc::new(Mutex::new(Vec::new()));
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let released_in_time = Arc::new(AtomicBool::new(false));
        let jobs: Vec<_> = (0..3)
            .map(|index| {
                let turn = Arc::clone(&main.turn);
                let started = Arc::clone(&started);
                let release_rx = Arc::clone(&release_rx);
                let released_in_time = Arc::clone(&released_in_time);
                main.executor
                    .dispatch_control(move || {
                        started
                            .lock()
                            .unwrap()
                            .push((turn.load(Ordering::Acquire), Instant::now()));
                        if index == 0 {
                            // Held until every request is queued: queuing
                            // must not wait for the preparation ahead of it.
                            let released = release_rx
                                .lock()
                                .unwrap()
                                .recv_timeout(Duration::from_secs(5))
                                .is_ok();
                            released_in_time.store(released, Ordering::Release);
                        }
                        // A slow plug-in start.
                        thread::sleep(Duration::from_millis(20));
                        Ok(Instant::now())
                    })
                    .unwrap()
            })
            .collect();
        release_tx.send(()).unwrap();
        let finished: Vec<_> = jobs.into_iter().map(|job| job.wait().unwrap()).collect();
        assert!(released_in_time.load(Ordering::Acquire));
        let started = started.lock().unwrap().clone();
        assert_eq!(started.len(), 3);
        for pair in 0..2 {
            assert!(
                started[pair + 1].0 > started[pair].0,
                "preparations {pair} and {} ran in the same main-loop turn",
                pair + 1
            );
            assert!(started[pair + 1].1.duration_since(finished[pair]) >= CONTROL_TURN_GAP);
        }
    }

    #[test]
    fn a_window_request_queued_during_a_burst_runs_between_two_preparations() {
        let main = BatchingMain::start();
        let order = Arc::new(Mutex::new(Vec::new()));
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let jobs: Vec<_> = (0..2)
            .map(|index| {
                let order = Arc::clone(&order);
                let started = started_tx.clone();
                let release_rx = Arc::clone(&release_rx);
                main.executor
                    .dispatch_control(move || {
                        order.lock().unwrap().push(format!("plug-in {index}"));
                        if index == 0 {
                            started.send(()).unwrap();
                            let _ = release_rx
                                .lock()
                                .unwrap()
                                .recv_timeout(Duration::from_secs(5));
                        }
                        Ok(())
                    })
                    .unwrap()
            })
            .collect();
        started_rx.recv().unwrap();
        // A status request arrives while the first plug-in starts.
        let status = Arc::clone(&order);
        main.executor
            .dispatch(Box::new(move || {
                status.lock().unwrap().push("status".into())
            }))
            .map_err(|(error, _)| error)
            .unwrap();
        release_tx.send(()).unwrap();
        for job in jobs {
            job.wait().unwrap();
        }
        assert_eq!(
            *order.lock().unwrap(),
            ["plug-in 0", "status", "plug-in 1"],
            "the status request waited for the whole burst"
        );
    }

    #[test]
    fn a_dropped_request_waiting_in_the_lane_never_runs() {
        let main = BatchingMain::start();
        let ran = Arc::new(AtomicBool::new(false));
        let first = main
            .executor
            .dispatch_control(|| {
                thread::sleep(Duration::from_millis(30));
                Ok(())
            })
            .unwrap();
        let second_ran = Arc::clone(&ran);
        let second = main
            .executor
            .dispatch_control(move || {
                second_ran.store(true, Ordering::Release);
                Ok(())
            })
            .unwrap();
        drop(second);
        first.wait().unwrap();
        let third = main.executor.dispatch_control(|| Ok(())).unwrap();
        third.wait().unwrap();
        assert!(!ran.load(Ordering::Acquire));
    }
}
