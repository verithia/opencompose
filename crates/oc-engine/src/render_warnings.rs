//! Non-fatal render diagnostics collected while a render pass runs.
//!
//! A warning means the render continued with a substitute: silence instead of
//! a plugin that could not be hosted, or a default patch instead of preset
//! state. A request can retain its own diagnostics through publication.
//! Unscoped callers still drain the process-wide buffer.
//!
//! A message that repeats — one silent drum hit per bar, one unsound pad per
//! hit — is recorded once and counted, so a drain reports one line per problem
//! with the number of occurrences instead of one line per hit.

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

#[derive(Debug)]
struct Warning {
    message: String,
    count: usize,
}

static WARNINGS: Mutex<Vec<Warning>> = Mutex::new(Vec::new());

/// Diagnostics for a single synchronous render and its associated host work.
/// Create a fresh handle per request. Clones share one non-draining sink.
#[derive(Clone, Debug, Default)]
pub struct RequestWarnings(Arc<Mutex<Vec<Warning>>>);

thread_local! {
    static CURRENT: RefCell<Option<RequestWarnings>> = const { RefCell::new(None) };
}

fn current() -> Option<RequestWarnings> {
    CURRENT.with_borrow(Clone::clone)
}

impl RequestWarnings {
    #[cfg(feature = "plugin-host")]
    pub(crate) fn current_or_new() -> Self {
        current().unwrap_or_default()
    }

    /// Bind only the synchronous work inside this call. Use a clone on
    /// another host thread, and re-enter after an async handoff. Never keep
    /// thread-local state installed while awaiting a future.
    pub fn run<T>(&self, work: impl FnOnce() -> T) -> T {
        struct Restore(Option<RequestWarnings>);
        impl Drop for Restore {
            fn drop(&mut self) {
                CURRENT.set(self.0.take());
            }
        }
        let _restore = Restore(CURRENT.replace(Some(self.clone())));
        work()
    }

    /// One line per distinct warning in this request. Reading cannot clear
    /// evidence that a later publication check needs to see.
    pub fn messages(&self) -> Vec<String> {
        lines(&self.0.lock().unwrap_or_else(|error| error.into_inner()))
    }

    pub fn is_empty(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty()
    }
}

/// Legacy renders only log offline service failures. A scoped pass must
/// retain the failure as well, even if every plugin returned valid PCM.
pub(crate) fn offline_failure(message: String) {
    log::warn!("{message}");
    if current().is_some() {
        push(message);
    }
}

/// Capture the caller's binding before spawning a full-render worker.
pub(crate) fn worker<T>(work: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let request = current();
    move || match request {
        Some(warnings) => warnings.run(work),
        None => work(),
    }
}

/// Serialises the tests that reset the process-wide buffer, so one test's
/// drain cannot empty another test's window.
#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

/// Count one occurrence of `message`, in first-occurrence order.
fn record(warnings: &mut Vec<Warning>, message: String) {
    if let Some(entry) = warnings.iter_mut().find(|entry| entry.message == message) {
        entry.count += 1;
        return;
    }
    warnings.push(Warning { message, count: 1 });
}

/// One line per warning; a repeated message carries its count.
fn lines(warnings: &[Warning]) -> Vec<String> {
    warnings
        .iter()
        .map(|entry| match entry.count {
            1 => entry.message.clone(),
            count => format!("{} ({count} occurrences)", entry.message),
        })
        .collect()
}

/// Record one occurrence of a warning.
///
/// Repeated messages increment a count within the same sink. Nothing is
/// logged here. The caller decides when to display the diagnostics.
pub fn push(warning: impl Into<String>) {
    let message = warning.into();
    let request = current();
    let sink = request.as_ref().map_or(&WARNINGS, |scope| &*scope.0);
    let mut warnings = sink.lock().unwrap_or_else(|error| error.into_inner());
    record(&mut warnings, message);
}

/// Reset the legacy process buffer only. Request-local messages are retained.
pub fn clear() {
    WARNINGS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
}

/// Take unscoped warnings from the legacy process buffer.
///
/// The list holds one line per distinct message, in first-occurrence order. A
/// message that fired more than once carries its count, for example
/// `... the hit is silent (256 occurrences)`.
pub fn take() -> Vec<String> {
    let mut warnings = WARNINGS.lock().unwrap_or_else(|error| error.into_inner());
    lines(&std::mem::take(&mut *warnings))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(messages: &[&str]) -> Vec<String> {
        let mut warnings = Vec::new();
        for message in messages {
            record(&mut warnings, (*message).to_string());
        }
        lines(&warnings)
    }

    #[test]
    fn a_repeated_warning_becomes_one_line_with_its_count() {
        let messages = vec!["drum hit 'crash' is silent"; 100];
        assert_eq!(
            collect(&messages),
            vec!["drum hit 'crash' is silent (100 occurrences)"]
        );
    }

    #[test]
    fn distinct_warnings_keep_separate_lines_in_first_occurrence_order() {
        assert_eq!(
            collect(&[
                "drum hit 'crash' is silent",
                "drum hit 'ride' is silent",
                "drum hit 'crash' is silent",
            ]),
            vec![
                "drum hit 'crash' is silent (2 occurrences)",
                "drum hit 'ride' is silent",
            ]
        );
    }

    #[test]
    fn a_warning_that_fired_once_keeps_its_plain_text() {
        assert_eq!(
            collect(&["AU preset 'keys' cannot render in process"]),
            vec!["AU preset 'keys' cannot render in process"]
        );
    }

    #[test]
    fn request_warnings_survive_overlapping_workers_and_legacy_drains() {
        use std::sync::Barrier;
        let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
        let ready = Barrier::new(3);
        let finish = Barrier::new(3);
        let jobs = [RequestWarnings::default(), RequestWarnings::default()];
        std::thread::scope(|threads| {
            for (job, name) in jobs.iter().zip(["first pass", "second pass"]) {
                let ready = &ready;
                let finish = &finish;
                let work = job.run(|| {
                    worker(move || {
                        push(name);
                        push("same patch");
                        ready.wait();
                        finish.wait();
                        push("same patch");
                    })
                });
                threads.spawn(work);
            }
            ready.wait();
            push("legacy diagnostic");
            let legacy = take();
            clear();
            finish.wait();
            assert!(legacy.iter().any(|line| line == "legacy diagnostic"));
            assert!(!legacy.iter().any(|line| line.contains("same patch")));
        });
        assert_eq!(
            jobs[0].messages(),
            ["first pass", "same patch (2 occurrences)"]
        );
        assert_eq!(
            jobs[1].messages(),
            ["second pass", "same patch (2 occurrences)"]
        );
        assert!(!jobs[0].is_empty());
    }

    #[test]
    fn request_warnings_restore_the_parent_and_reused_thread_after_unwind() {
        let outer = RequestWarnings::default();
        let inner = RequestWarnings::default();
        outer.run(|| {
            push("setup");
            let panic = std::panic::catch_unwind(|| {
                inner.run(|| {
                    push("child");
                    panic!("failed pass");
                });
            });
            assert!(panic.is_err());
            push("teardown");
        });
        assert!(current().is_none());
        assert_eq!(outer.messages(), ["setup", "teardown"]);
        assert_eq!(inner.messages(), ["child"]);
    }
}
