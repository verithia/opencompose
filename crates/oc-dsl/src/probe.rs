//! Debug-build counters for whole-document work on the editing path.
//!
//! Tests open a [`Scope`] and read how many full parses, semantic
//! validations, identity walks, deep copies and lowerings one operation ran.
//! Counting is independent of timing, so the assertions are exact. A scope
//! follows work onto another thread only through [`carry`]. Release builds
//! compile every recording call to nothing and always report zero, so
//! tests that read counts are ignored there.
//!
//! Never call into this module from the real-time audio path.

/// One kind of whole-document work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// A source parse, including parsing a declaration in isolation.
    Parse,
    /// A complete semantic validation pass.
    Validation,
    /// A complete session identity walk.
    IdentityWalk,
    /// A project copy. Declarations are shared until an edit changes them,
    /// so content copies appear as [`Stage::DefinitionCopy`].
    ProjectClone,
    /// A copy of one clip definition's content.
    DefinitionCopy,
    /// A complete lowering of the authored project to a playback score.
    Lowering,
    /// A consumer-built index over the whole document.
    DocumentIndex,
    /// A complete canonical rendering of the authored project as text.
    Render,
    /// One instrument performance built during lowering rather than reused.
    Fragment,
    /// One score track checked by score validation rather than reused.
    ScoreUnit,
    /// Actual source bytes passed to the reader, including fragments.
    ParsedBytes,
    /// A scheduler check of a clip without an authored length.
    InferredExtent,
    /// A post-routing check of note and wheel ownership.
    Ownership,
    /// One check of the sibling declarations outside a subtree mutation.
    RetainedOwners,
    /// One comparison against a session proof's complete declarations.
    SessionBase,
    /// One comparison of the clock shared by a generation of lowering fragments.
    LoweringClock,
    /// An instrument window collected to rebuild a performance.
    InstrumentWindow,
    /// An index of the receivers used to project active automation.
    AutomationTargets,
    /// One whole-score preset inheritance resolution.
    PresetResolution,
    /// One pass constructed by the authored scheduler.
    ScheduledPass,
    /// A bounded canonical render of a complete authored clip declaration.
    CanonicalClip,
    /// One placement resolved without previously checked row inputs.
    SchedulePlacement,
    /// One definition indexed for playback, independent of the number of uses.
    ScheduleDefinition,
}

#[cfg(debug_assertions)]
const STAGES: usize = 23;

/// Totals recorded by one [`Scope`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub parses: usize,
    pub validations: usize,
    pub identity_walks: usize,
    pub project_clones: usize,
    pub definition_copies: usize,
    pub lowerings: usize,
    pub document_indexes: usize,
    pub renders: usize,
    pub fragments: usize,
    pub score_units: usize,
}

#[cfg(debug_assertions)]
impl Counts {
    fn from_array(values: [usize; STAGES]) -> Self {
        let [
            parses,
            validations,
            identity_walks,
            project_clones,
            definition_copies,
            lowerings,
            document_indexes,
            renders,
            fragments,
            score_units,
            ..,
        ] = values;
        Self {
            parses,
            validations,
            identity_walks,
            project_clones,
            definition_copies,
            lowerings,
            document_indexes,
            renders,
            fragments,
            score_units,
        }
    }
}

/// Whether counts are recorded in this build.
pub const ENABLED: bool = cfg!(debug_assertions);

#[cfg(debug_assertions)]
mod imp {
    use super::{Counts, STAGES, Stage};
    use std::{
        cell::RefCell,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    #[derive(Default)]
    struct Tally([AtomicUsize; STAGES]);

    thread_local! {
        static CURRENT: RefCell<Option<Arc<Tally>>> = const { RefCell::new(None) };
    }

    fn install(tally: Option<Arc<Tally>>) -> Option<Arc<Tally>> {
        CURRENT.with(|current| std::mem::replace(&mut *current.borrow_mut(), tally))
    }

    pub fn record(stage: Stage) {
        add(stage, 1);
    }
    pub fn add(stage: Stage, amount: usize) {
        CURRENT.with(|current| {
            if let Some(tally) = &*current.borrow() {
                tally.0[stage as usize].fetch_add(amount, Ordering::Relaxed);
            }
        });
    }

    /// Counts work on this thread, and on threads it is carried to, until dropped.
    pub struct Scope {
        tally: Arc<Tally>,
        previous: Option<Option<Arc<Tally>>>,
        // Restoring the previous scope must happen on the installing thread.
        _thread: std::marker::PhantomData<*const ()>,
    }

    impl Scope {
        pub fn new() -> Self {
            let tally = Arc::new(Tally::default());
            let previous = install(Some(Arc::clone(&tally)));
            Self {
                tally,
                previous: Some(previous),
                _thread: std::marker::PhantomData,
            }
        }

        pub fn parsed_bytes(&self) -> usize {
            self.work(Stage::ParsedBytes)
        }
        pub fn work(&self, stage: Stage) -> usize {
            self.tally.0[stage as usize].load(Ordering::Relaxed)
        }
        pub fn counts(&self) -> Counts {
            Counts::from_array(std::array::from_fn(|i| {
                self.tally.0[i].load(Ordering::Relaxed)
            }))
        }

        /// Return the totals so far and start again from zero.
        pub fn take(&self) -> Counts {
            Counts::from_array(std::array::from_fn(|i| {
                self.tally.0[i].swap(0, Ordering::Relaxed)
            }))
        }
    }

    impl Drop for Scope {
        fn drop(&mut self) {
            if let Some(previous) = self.previous.take() {
                install(previous);
            }
        }
    }

    /// The scope active where work was submitted.
    pub struct Carry(Option<Arc<Tally>>);

    pub fn carry() -> Carry {
        Carry(CURRENT.with(|current| current.borrow().clone()))
    }

    /// Stop counting on this thread until the guard drops.
    pub fn pause() -> Pause {
        Pause(Some(install(None)))
    }

    pub struct Pause(Option<Option<Arc<Tally>>>);

    impl Drop for Pause {
        fn drop(&mut self) {
            if let Some(previous) = self.0.take() {
                install(previous);
            }
        }
    }

    impl Carry {
        pub fn run<T>(self, work: impl FnOnce() -> T) -> T {
            struct Restore(Option<Option<Arc<Tally>>>);
            impl Drop for Restore {
                fn drop(&mut self) {
                    if let Some(previous) = self.0.take() {
                        install(previous);
                    }
                }
            }
            let _restore = Restore(Some(install(self.0)));
            work()
        }
    }
}

#[cfg(not(debug_assertions))]
mod imp {
    use super::{Counts, Stage};

    #[inline(always)]
    pub fn record(_: Stage) {}
    pub fn add(_: Stage, _: usize) {}

    pub struct Scope;

    impl Scope {
        pub fn new() -> Self {
            Self
        }
        pub fn parsed_bytes(&self) -> usize {
            0
        }
        pub fn work(&self, _: Stage) -> usize {
            0
        }
        pub fn counts(&self) -> Counts {
            Counts::default()
        }
        pub fn take(&self) -> Counts {
            Counts::default()
        }
    }

    pub struct Carry;

    pub struct Pause;

    #[inline(always)]
    pub fn pause() -> Pause {
        Pause
    }

    #[inline(always)]
    pub fn carry() -> Carry {
        Carry
    }

    impl Carry {
        #[inline(always)]
        pub fn run<T>(self, work: impl FnOnce() -> T) -> T {
            work()
        }
    }
}

pub(crate) use imp::add;
pub use imp::{Carry, Pause, Scope, carry, pause, record};

impl Default for Scope {
    fn default() -> Self {
        Self::new()
    }
}

/// Start counting on the current thread.
pub fn scope() -> Scope {
    Scope::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(not(debug_assertions), ignore = "probes count only in debug builds")]
    fn a_scope_counts_its_own_and_carried_work_only() {
        let project = crate::authored::parse("@clip c\n  - x | preset: p\n    @0 C4 q\n@preset p | source: builtin\n@track t\n  clip: c [0 - 1]").unwrap();
        let outer = scope();
        let mut copy = project.clone();
        // The copy shares its definitions until one is written.
        copy.clips[0].make_mut().color = Some("red".into());
        copy.clips[0].make_mut().color = Some("blue".into());
        let carried = carry();
        std::thread::spawn(move || carried.run(|| copy.checked_last_id().unwrap()))
            .join()
            .unwrap();
        std::thread::spawn(move || project.checked_last_id().unwrap())
            .join()
            .unwrap();
        {
            let inner = scope();
            crate::authored::parse("@clip d | length: 1q").unwrap();
            assert_eq!(inner.counts().parses, 1);
        }
        crate::authored::parse("@clip e | length: 1q").unwrap();
        let counts = outer.take();
        assert_eq!(
            counts,
            Counts {
                parses: 1,
                identity_walks: 1,
                project_clones: 1,
                definition_copies: 1,
                ..Counts::default()
            }
        );
        assert_eq!(outer.counts(), Counts::default());
    }
}
