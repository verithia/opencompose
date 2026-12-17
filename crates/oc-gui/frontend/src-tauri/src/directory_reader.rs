//! Directory listings with a deadline.
//!
//! A directory read is a system call with no timeout. A folder the operating
//! system guards holds the call until the user answers a consent prompt, and
//! a folder a file provider has to fetch holds it until the fetch ends; either
//! may take minutes or never end. The scans read through a [`DirectoryReader`]
//! so a held folder costs that folder, not the whole scan, and so the caller
//! hears that a read is waiting while it waits.
//!
//! A read that outlives its budget keeps its answer channel until the system
//! call returns. The reader can move on without starting another read of
//! that same directory while the original call is still outstanding.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

const MAX_PENDING_READS: usize = 8;

/// How long the scans wait for one directory. Long enough for the user to
/// find and answer a consent prompt, short enough that a folder nobody will
/// answer for still lets the scan finish.
pub const DIRECTORY_BUDGET: Duration = Duration::from_secs(600);

/// How long a read waits before the caller is told it is waiting. A local
/// directory answers far sooner; a consent prompt or a provider fetch takes
/// longer.
pub const WAIT_NOTICE: Duration = Duration::from_millis(1500);

/// One directory's listing, as the reader thread produces it.
pub type ReadDirectory<T> = dyn Fn(&Path, usize) -> T + Send + Sync;

/// How one read is waited for.
pub struct Wait<'a> {
    pub budget: Duration,
    /// When the read has not answered after this long, `notice` runs once.
    pub notice_after: Duration,
    pub notice: &'a dyn Fn(),
}

/// Reads directories on a thread of its own, so a caller can put a deadline
/// on one listing call.
pub struct DirectoryReader<T> {
    pending: Vec<PendingRead<T>>,
    jobs: Option<mpsc::Sender<(PathBuf, usize)>>,
    answers: mpsc::Receiver<T>,
    read: Arc<ReadDirectory<T>>,
    name: &'static str,
}

struct PendingRead<T> {
    path: PathBuf,
    limit: usize,
    answer: mpsc::Receiver<T>,
}

impl<T: Send + 'static> DirectoryReader<T> {
    /// A reader whose thread is called `name` and lists with `read`.
    pub fn new(name: &'static str, read: Arc<ReadDirectory<T>>) -> Self {
        let (jobs, queue) = mpsc::channel::<(PathBuf, usize)>();
        let (answers, results) = mpsc::channel::<T>();
        let work = Arc::clone(&read);
        let _ = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                for (directory, limit) in queue {
                    if answers.send(work(&directory, limit)).is_err() {
                        break;
                    }
                }
            });
        Self {
            pending: Vec::new(),
            jobs: Some(jobs),
            answers: results,
            read,
            name,
        }
    }

    /// List `directory` within one wait budget. An unanswered earlier read
    /// of the same path returns immediately and cannot launch another prompt.
    pub fn list(&mut self, directory: &Path, limit: usize, wait: &Wait<'_>) -> Option<T> {
        if let Some(index) = self.pending.iter().position(|job| job.path == directory) {
            let result = match self.pending[index].answer.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return None,
                result => result,
            };
            if self.pending.swap_remove(index).limit == limit
                && let Ok(answer) = result
            {
                return Some(answer);
            }
        }
        if self.pending.len() >= MAX_PENDING_READS {
            self.pending
                .retain(|job| matches!(job.answer.try_recv(), Err(mpsc::TryRecvError::Empty)));
            if self.pending.len() >= MAX_PENDING_READS {
                return None;
            }
        }
        let sent = self
            .jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send((directory.to_path_buf(), limit)).is_ok());
        let result = if sent {
            wait_for_answer(&self.answers, wait, Instant::now())
        } else {
            Err(mpsc::RecvTimeoutError::Disconnected)
        };
        match result {
            Ok(answer) => Some(answer),
            Err(error) => {
                let fresh = Self::new(self.name, Arc::clone(&self.read));
                self.jobs = fresh.jobs;
                let answer = std::mem::replace(&mut self.answers, fresh.answers);
                if error == mpsc::RecvTimeoutError::Timeout {
                    self.pending.push(PendingRead {
                        path: directory.to_path_buf(),
                        limit,
                        answer,
                    });
                }
                None
            }
        }
    }
}

fn wait_for_answer<T>(
    answers: &mpsc::Receiver<T>,
    wait: &Wait<'_>,
    started: Instant,
) -> Result<T, mpsc::RecvTimeoutError> {
    let first = wait.notice_after.min(wait.budget);
    match answers.recv_timeout(first.saturating_sub(started.elapsed())) {
        Err(mpsc::RecvTimeoutError::Timeout) if first < wait.budget => {
            // Deliver the notice even when the waiter wakes past its budget.
            (wait.notice)();
            match wait.budget.checked_sub(started.elapsed()) {
                Some(remaining) => answers.recv_timeout(remaining),
                None => Err(mpsc::RecvTimeoutError::Timeout),
            }
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn quiet(budget: Duration) -> Wait<'static> {
        Wait {
            budget,
            notice_after: budget,
            notice: &|| {},
        }
    }

    #[test]
    fn a_read_past_its_budget_is_abandoned_and_the_next_one_answers() {
        let stuck = PathBuf::from("/held");
        let read = Arc::new(move |directory: &Path, _limit: usize| {
            if directory == stuck {
                std::thread::sleep(Duration::from_secs(30));
            }
            directory.to_path_buf()
        });
        let mut reader = DirectoryReader::new("test-read", read);
        assert_eq!(
            reader.list(Path::new("/held"), 1, &quiet(Duration::from_millis(30))),
            None
        );
        assert_eq!(
            reader.list(Path::new("/free"), 1, &quiet(Duration::from_secs(5))),
            Some(PathBuf::from("/free"))
        );
    }

    #[test]
    fn a_read_that_waits_is_announced_once_and_still_answers() {
        let (answer, prompt) = mpsc::channel();
        let prompt = std::sync::Mutex::new(prompt);
        let read = Arc::new(move |directory: &Path, _limit: usize| {
            prompt
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            directory.to_path_buf()
        });
        let mut reader = DirectoryReader::new("test-read", read);
        let notices = AtomicUsize::new(0);
        let wait = Wait {
            budget: Duration::from_secs(5),
            notice_after: Duration::from_millis(10),
            notice: &|| {
                notices.fetch_add(1, Ordering::Relaxed);
                answer.send(()).unwrap();
            },
        };
        // A prompt the user answers in time: the read completes.
        assert_eq!(
            reader.list(Path::new("/prompted"), 1, &wait),
            Some(PathBuf::from("/prompted"))
        );
        assert_eq!(notices.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_waiter_woken_after_its_budget_reports_one_notice() {
        let (_answer, pending) = mpsc::channel::<()>();
        let notices = AtomicUsize::new(0);
        let wait = Wait {
            budget: Duration::from_millis(60),
            notice_after: Duration::from_millis(20),
            notice: &|| {
                notices.fetch_add(1, Ordering::Relaxed);
            },
        };
        let started = Instant::now() - Duration::from_millis(120);
        assert_eq!(
            wait_for_answer(&pending, &wait, started),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        assert_eq!(notices.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn retry_does_not_start_another_read_while_the_first_prompt_is_open() {
        let (answer, held) = mpsc::channel();
        let held = std::sync::Mutex::new(held);
        let calls = Arc::new(AtomicUsize::new(0));
        let read = {
            let calls = Arc::clone(&calls);
            Arc::new(move |_directory: &Path, _limit: usize| {
                calls.fetch_add(1, Ordering::Relaxed);
                held.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
            })
        };
        let mut reader = DirectoryReader::new("test-read", read);
        let folder = tempfile::tempdir().unwrap();
        let wait = quiet(Duration::from_millis(10));
        assert_eq!(reader.list(folder.path(), 1, &wait), None);
        assert_eq!(reader.list(folder.path(), 1, &wait), None);
        assert_eq!(reader.pending.len(), 1);
        answer.send(true).unwrap();
        let poll_started = Instant::now();
        let result = loop {
            if let Some(result) = reader.list(folder.path(), 1, &wait) {
                break result;
            }
            assert!(poll_started.elapsed() < Duration::from_secs(5));
            std::thread::yield_now();
        };
        assert!(result);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_read_that_answers_quickly_is_not_announced() {
        let read = Arc::new(|directory: &Path, _limit: usize| directory.to_path_buf());
        let mut reader = DirectoryReader::new("test-read", read);
        let wait = Wait {
            budget: Duration::from_secs(5),
            notice_after: Duration::from_secs(2),
            notice: &|| panic!("a quick read is not a wait"),
        };
        assert!(reader.list(Path::new("/quick"), 1, &wait).is_some());
    }
}
