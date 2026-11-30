//! Which guarded folders may be read now.
//!
//! The first read of a guarded folder waits inside the system call until the
//! user answers the macOS prompt. Code that only wants to know what a folder
//! holds, such as the inventory's startup check or a settings page, must not
//! be that first read: it would hold its thread, often the main one, for as
//! long as the prompt stays open.
//!
//! The [`Gate`] asks once per folder, on a thread of its own, and every other
//! reader consults its answer. A guarded folder is read only once it is open;
//! until then it is skipped, and the listener hears when the answer arrives.
//! A scan the user starts may [`Gate::wait`] for the answer instead.
//!
//! Skipping a folder is only right where a panel can say why. The process's
//! [`gate`] therefore opens every folder until the application turns it on
//! with [`Gate::ask_in_background`]; a command-line tool or a render worker
//! reads its folders directly, as a process with nobody to tell must.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use serde::Serialize;

use super::{GuardedArea, Wait, guarded_area, is_refusal};

/// What a reader may do with a folder now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state", content = "area")]
pub enum Access {
    /// Not guarded, or the user allowed it: read it.
    Open,
    /// The user has not answered the prompt yet: skip it.
    Asking(GuardedArea),
    /// The user refused: skip it until the setting changes.
    Refused(GuardedArea),
}

/// The guarded location a folder lies in, if any.
pub type Classify = dyn Fn(&Path) -> Option<GuardedArea> + Send + Sync;
/// The read that asks: it returns once the user has answered.
pub type Probe = dyn Fn(&Path) -> std::io::Result<()> + Send + Sync;
/// Hears each answer, on the thread that asked.
pub type Listener = dyn Fn(&Path, Access) + Send + Sync;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Asking,
    Open,
    Refused,
}

impl Answer {
    fn access(self, area: GuardedArea) -> Access {
        match self {
            Answer::Asking => Access::Asking(area),
            Answer::Open => Access::Open,
            Answer::Refused => Access::Refused(area),
        }
    }
}

#[derive(Default)]
struct Shared {
    folders: HashMap<PathBuf, Answer>,
    listener: Option<Arc<Listener>>,
}

/// The answers the user gave for guarded folders, and the questions still open.
pub struct Gate {
    classify: Box<Classify>,
    probe: Arc<Probe>,
    shared: Arc<(Mutex<Shared>, Condvar)>,
    /// Off: every folder reads as open and nothing is asked.
    asking: AtomicBool,
}

impl Gate {
    /// A gate that asks about guarded folders from the start.
    pub fn new(classify: Box<Classify>, probe: Arc<Probe>) -> Self {
        Self {
            classify,
            probe,
            shared: Arc::default(),
            asking: AtomicBool::new(true),
        }
    }

    /// Ask about guarded folders in the background and skip them until the
    /// user allows them, instead of reading them directly.
    pub fn ask_in_background(&self) {
        self.asking.store(true, Ordering::Release);
    }

    /// The guarded location of `folder` when this gate decides about it.
    fn guarded(&self, folder: &Path) -> Option<GuardedArea> {
        if !self.asking.load(Ordering::Acquire) {
            return None;
        }
        (self.classify)(folder)
    }

    /// Hear every answer from now on. Replaces an earlier listener.
    pub fn set_listener(&self, listener: Arc<Listener>) {
        self.lock().listener = Some(listener);
    }

    /// Whether `folder` may be read now. Never waits: a guarded folder nobody
    /// has asked about yet is asked about in the background and skipped
    /// until the answer arrives.
    pub fn access(&self, folder: &Path) -> Access {
        let Some(area) = self.guarded(folder) else {
            return Access::Open;
        };
        let mut shared = self.lock();
        if let Some(answer) = shared.folders.get(folder) {
            return answer.access(area);
        }
        shared.folders.insert(folder.to_path_buf(), Answer::Asking);
        drop(shared);
        self.ask(folder, area);
        Access::Asking(area)
    }

    /// [`Gate::access`] is [`Access::Open`].
    pub fn is_open(&self, folder: &Path) -> bool {
        self.access(folder) == Access::Open
    }

    /// Ask about `folder` and wait up to `wait.budget` for the answer. A
    /// refusal is asked again: the user may have changed the setting since,
    /// and a refused read answers at once.
    pub fn wait(&self, folder: &Path, wait: &Wait<'_>) -> Access {
        let Some(area) = self.guarded(folder) else {
            return Access::Open;
        };
        let mut shared = self.lock();
        match shared.folders.get(folder) {
            Some(Answer::Open) => return Access::Open,
            Some(Answer::Asking) => {}
            Some(Answer::Refused) | None => {
                shared.folders.insert(folder.to_path_buf(), Answer::Asking);
                drop(shared);
                self.ask(folder, area);
                shared = self.lock();
            }
        }
        let started = Instant::now();
        let notice = wait.notice_after < wait.budget;
        let mut noticed = false;
        loop {
            match shared.folders.get(folder) {
                Some(Answer::Asking) => {}
                Some(answer) => return answer.access(area),
                // A failed spawn forgets the question; it is asked again later.
                None => return Access::Asking(area),
            }
            let elapsed = started.elapsed();
            // Noticed before the budget is checked: a wake-up that comes late
            // still tells the caller it waited.
            if notice && !noticed && elapsed >= wait.notice_after {
                noticed = true;
                drop(shared);
                (wait.notice)();
                shared = self.lock();
                continue;
            }
            if elapsed >= wait.budget {
                return Access::Asking(area);
            }
            let until = if notice && !noticed {
                wait.notice_after
            } else {
                wait.budget
            };
            let (_, answered) = &*self.shared;
            shared = answered
                .wait_timeout(shared, until - elapsed)
                .unwrap_or_else(|poison| poison.into_inner())
                .0;
        }
    }

    /// Read `folder` on a thread of its own and record the answer.
    fn ask(&self, folder: &Path, area: GuardedArea) {
        let shared = Arc::clone(&self.shared);
        let probe = Arc::clone(&self.probe);
        let path = folder.to_path_buf();
        let spawned = std::thread::Builder::new()
            .name("folder-access".into())
            .spawn(move || {
                let answer = match probe(&path) {
                    Err(error) if is_refusal(&error) => Answer::Refused,
                    // A missing or broken folder is not a question for the
                    // user; the readers report it as they always have.
                    _ => Answer::Open,
                };
                let (mutex, answered) = &*shared;
                let mut state = mutex.lock().unwrap_or_else(|poison| poison.into_inner());
                state.folders.insert(path.clone(), answer);
                let listener = state.listener.clone();
                drop(state);
                answered.notify_all();
                if let Some(listener) = listener {
                    listener(&path, answer.access(area));
                }
            });
        if let Err(error) = spawned {
            log::warn!("could not ask for access to {}: {error}", folder.display());
            self.lock().folders.remove(folder);
            self.shared.1.notify_all();
        }
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared
            .0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

/// The process's gate, reading the real file system. It opens every folder
/// until [`Gate::ask_in_background`] turns it on.
pub fn gate() -> &'static Gate {
    static GATE: OnceLock<Gate> = OnceLock::new();
    GATE.get_or_init(|| {
        let gate = Gate::new(
            Box::new(guarded_area),
            Arc::new(|folder: &Path| std::fs::read_dir(folder).map(drop)),
        );
        gate.asking.store(false, Ordering::Release);
        gate
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// A system prompt the test answers.
    #[derive(Default)]
    struct Prompt {
        answer: Mutex<Option<Result<(), ErrorKind>>>,
        answered: Condvar,
        asked: AtomicUsize,
    }

    impl Prompt {
        fn answer(&self, answer: Result<(), ErrorKind>) {
            *self.answer.lock().unwrap() = Some(answer);
            self.answered.notify_all();
        }

        fn read(&self) -> std::io::Result<()> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            let mut answer = self.answer.lock().unwrap();
            while answer.is_none() {
                answer = self.answered.wait(answer).unwrap();
            }
            answer.unwrap().map_err(std::io::Error::from)
        }

        fn asked(&self) -> usize {
            self.asked.load(Ordering::SeqCst)
        }
    }

    const GUARDED: &str = "/home/Documents/Plug-Ins";
    const PLAIN: &str = "/Library/Audio/Plug-Ins";

    fn gate(prompt: &Arc<Prompt>) -> Gate {
        let prompt = Arc::clone(prompt);
        Gate::new(
            Box::new(|folder: &Path| {
                (folder == Path::new(GUARDED)).then_some(GuardedArea::Documents)
            }),
            Arc::new(move |_: &Path| prompt.read()),
        )
    }

    fn quiet(budget: Duration) -> Wait<'static> {
        Wait {
            budget,
            notice_after: budget,
            notice: &|| {},
        }
    }

    fn settle(gate: &Gate, folder: &str) -> Access {
        gate.wait(Path::new(folder), &quiet(Duration::from_secs(5)))
    }

    #[test]
    fn an_unguarded_folder_is_open_without_asking() {
        let prompt = Arc::new(Prompt::default());
        let gate = gate(&prompt);
        assert_eq!(gate.access(Path::new(PLAIN)), Access::Open);
        assert_eq!(settle(&gate, PLAIN), Access::Open);
        assert_eq!(prompt.asked(), 0);
    }

    #[test]
    fn a_guarded_folder_is_asked_once_in_the_background_and_skipped_until_answered() {
        let prompt = Arc::new(Prompt::default());
        let gate = gate(&prompt);
        let heard = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&heard);
        gate.set_listener(Arc::new(move |folder: &Path, access| {
            log.lock().unwrap().push((folder.to_path_buf(), access));
        }));

        // Nobody has answered: the caller does not wait, and the folder is skipped.
        let asking = Access::Asking(GuardedArea::Documents);
        assert_eq!(gate.access(Path::new(GUARDED)), asking);
        assert!(!gate.is_open(Path::new(GUARDED)));
        let deadline = Instant::now() + Duration::from_secs(5);
        while prompt.asked() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            prompt.asked(),
            1,
            "one question, however often it is consulted"
        );
        assert!(heard.lock().unwrap().is_empty());

        prompt.answer(Ok(()));
        assert_eq!(settle(&gate, GUARDED), Access::Open);
        assert!(gate.is_open(Path::new(GUARDED)));
        assert_eq!(prompt.asked(), 1);
        assert_eq!(
            *heard.lock().unwrap(),
            vec![(PathBuf::from(GUARDED), Access::Open)]
        );
    }

    #[test]
    fn a_refusal_is_skipped_and_asked_again_only_by_a_wait() {
        let prompt = Arc::new(Prompt::default());
        prompt.answer(Err(ErrorKind::PermissionDenied));
        let gate = gate(&prompt);
        let refused = Access::Refused(GuardedArea::Documents);
        assert_eq!(settle(&gate, GUARDED), refused);
        assert_eq!(gate.access(Path::new(GUARDED)), refused);
        assert_eq!(prompt.asked(), 1);

        // The user allowed it in the settings, then scanned again.
        prompt.answer(Ok(()));
        assert_eq!(settle(&gate, GUARDED), Access::Open);
        assert_eq!(prompt.asked(), 2);
    }

    /// A process with no panel to explain a skipped folder reads it directly.
    #[test]
    fn a_gate_that_is_not_asking_opens_every_folder() {
        let prompt = Arc::new(Prompt::default());
        let gate = gate(&prompt);
        gate.asking.store(false, Ordering::Release);
        assert_eq!(gate.access(Path::new(GUARDED)), Access::Open);
        assert_eq!(settle(&gate, GUARDED), Access::Open);
        assert_eq!(prompt.asked(), 0);

        gate.ask_in_background();
        assert_eq!(
            gate.access(Path::new(GUARDED)),
            Access::Asking(GuardedArea::Documents)
        );
        prompt.answer(Ok(()));
    }

    #[test]
    fn a_missing_folder_is_not_a_question_for_the_user() {
        let prompt = Arc::new(Prompt::default());
        prompt.answer(Err(ErrorKind::NotFound));
        let gate = gate(&prompt);
        assert_eq!(settle(&gate, GUARDED), Access::Open);
    }

    #[test]
    fn a_wait_says_it_is_waiting_and_gives_up_at_its_budget() {
        let prompt = Arc::new(Prompt::default());
        let gate = gate(&prompt);
        let notices = AtomicUsize::new(0);
        let wait = Wait {
            budget: Duration::from_millis(120),
            notice_after: Duration::from_millis(20),
            notice: &|| {
                notices.fetch_add(1, Ordering::SeqCst);
            },
        };
        let started = Instant::now();
        assert_eq!(
            gate.wait(Path::new(GUARDED), &wait),
            Access::Asking(GuardedArea::Documents)
        );
        assert!(started.elapsed() >= Duration::from_millis(120));
        assert_eq!(notices.load(Ordering::SeqCst), 1);

        // The user answers after the scan moved on; the next wait sees it.
        prompt.answer(Ok(()));
        assert_eq!(settle(&gate, GUARDED), Access::Open);
        assert_eq!(prompt.asked(), 1, "the open question is not asked twice");
    }

    /// A loaded machine can wake the wait only after its budget; the caller
    /// still hears that it waited.
    #[test]
    fn a_wait_woken_after_its_budget_still_says_it_waited() {
        let prompt = Arc::new(Prompt::default());
        let gate = Arc::new(gate(&prompt));
        let notices = Arc::new(AtomicUsize::new(0));
        let waiter = {
            let gate = Arc::clone(&gate);
            let notices = Arc::clone(&notices);
            std::thread::spawn(move || {
                let wait = Wait {
                    budget: Duration::from_millis(60),
                    notice_after: Duration::from_millis(20),
                    notice: &|| {
                        notices.fetch_add(1, Ordering::SeqCst);
                    },
                };
                gate.wait(Path::new(GUARDED), &wait)
            })
        };
        std::thread::sleep(Duration::from_millis(5));
        // Hold the gate past the budget, as a busy scheduler would.
        let held = gate.lock();
        std::thread::sleep(Duration::from_millis(150));
        drop(held);
        assert_eq!(
            waiter.join().unwrap(),
            Access::Asking(GuardedArea::Documents)
        );
        assert_eq!(notices.load(Ordering::SeqCst), 1);
        prompt.answer(Ok(()));
    }

    #[test]
    fn a_wait_answered_in_time_returns_the_answer() {
        let prompt = Arc::new(Prompt::default());
        let gate = gate(&prompt);
        let answering = Arc::clone(&prompt);
        let answer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            answering.answer(Ok(()));
        });
        assert_eq!(settle(&gate, GUARDED), Access::Open);
        answer.join().unwrap();
    }
}
