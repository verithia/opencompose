//! Directory listings with a deadline.
//!
//! A directory read is a system call with no timeout. A folder the operating
//! system guards holds the call until the user answers a consent prompt, and
//! a folder a file provider has to fetch holds it until the fetch ends; either
//! may take minutes or never end. The scans read through a [`DirectoryReader`]
//! so a held folder costs that folder, not the whole scan, and so the caller
//! hears that a read is waiting while it waits.
//!
//! Nothing cancels a system call that is waiting on the operating system. A
//! read that outlives its budget keeps one thread until the call returns; its
//! answer goes to a dropped channel, and the reader carries on with a new
//! thread.

use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Duration;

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
    jobs: Option<mpsc::Sender<(PathBuf, usize)>>,
    answers: mpsc::Receiver<T>,
    read: Arc<ReadDirectory<T>>,
    name: &'static str,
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
            jobs: Some(jobs),
            answers: results,
            read,
            name,
        }
    }

    /// List `directory`. `None` means the read is still outstanding after the
    /// budget; the reader has already moved on to a fresh thread.
    pub fn list(&mut self, directory: &Path, limit: usize, wait: &Wait<'_>) -> Option<T> {
        let sent = self
            .jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send((directory.to_path_buf(), limit)).is_ok());
        if !sent {
            self.restart();
            return None;
        }
        let first = wait.notice_after.min(wait.budget);
        let answer = match self.answers.recv_timeout(first) {
            Ok(answer) => Some(answer),
            Err(mpsc::RecvTimeoutError::Disconnected) => None,
            Err(mpsc::RecvTimeoutError::Timeout) if first == wait.budget => None,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                (wait.notice)();
                self.answers.recv_timeout(wait.budget - first).ok()
            }
        };
        if answer.is_none() {
            self.restart();
        }
        answer
    }

    /// Read on with a fresh thread, keeping what one directory is read with.
    fn restart(&mut self) {
        *self = Self::new(self.name, Arc::clone(&self.read));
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
