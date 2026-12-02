//! Bounded, nonblocking publication of optional VST2 time information.
//!
//! Each native callback thread receives its own record. Publishing the next
//! processing slice never overwrites a pointer previously returned to a helper
//! thread. Slots are retained for the instance lifetime, with no callback-time
//! allocation or eviction; exhaustion makes the optional GET_TIME reply NULL.
//! Callback threads read the published slice side by side, so a reply is NULL
//! only for exhaustion, a publish in progress or an unpublished slice, never
//! because another thread asked at the same moment.

use super::abi::VstTimeInfo;
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

struct Slot {
    owner: AtomicU64,
    writing: AtomicBool,
    value: UnsafeCell<VstTimeInfo>,
}

pub(super) struct TimeInfoPublisher<const THREADS: usize = 64> {
    access: RecordAccess,
    available: AtomicBool,
    current: UnsafeCell<VstTimeInfo>,
    slots: [Slot; THREADS],
}

// SAFETY: The shared current record is written only under the publisher's
// exclusive access and read only under shared reader access, and the two never
// overlap. Output records are written only by their owning native thread while
// its slot permit is held; the unsafe callback API limits borrowed reads to that
// thread and excludes reads overlapping its next request. No slot is evicted.
unsafe impl<const THREADS: usize> Sync for TimeInfoPublisher<THREADS> {}

/// Who holds the shared current record: any number of readers, or the
/// publisher alone.
///
/// Several native threads can ask for the time at once, and each is owed the
/// published slice, so readers never exclude one another. A reader and the
/// publisher do exclude each other, and whichever finds the other there refuses
/// rather than waits: the audio thread must not wait on a plugin's helper
/// thread, and a callback must not wait on the audio thread.
///
/// The low bits count the readers inside and [`PUBLISHING`] marks the
/// publisher. A reader that meets the publisher backs its count out again, so
/// the count only ever holds threads that are inside a single read and stays
/// far below the marker bit.
struct RecordAccess(AtomicU32);

const PUBLISHING: u32 = 1 << 31;

/// Shared reader access to the current record, returned on drop.
struct Reading<'a>(&'a AtomicU32);
impl Drop for Reading<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// Exclusive publisher access to the current record, returned on drop.
struct Publishing<'a>(&'a AtomicU32);
impl Drop for Publishing<'_> {
    fn drop(&mut self) {
        // Subtracted rather than cleared: a reader that met the marker may
        // still be backing its own count out.
        self.0.fetch_sub(PUBLISHING, Ordering::Release);
    }
}

impl RecordAccess {
    const fn new() -> Self {
        Self(AtomicU32::new(0))
    }

    /// Join the readers, or refuse while the publisher writes.
    fn read(&self) -> Option<Reading<'_>> {
        let before = self.0.fetch_add(1, Ordering::Acquire);
        if before & PUBLISHING != 0 {
            self.0.fetch_sub(1, Ordering::Release);
            return None;
        }
        Some(Reading(&self.0))
    }

    /// Take the record alone, or refuse while anyone else holds it.
    fn publish(&self) -> Option<Publishing<'_>> {
        self.0
            .compare_exchange(0, PUBLISHING, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Publishing(&self.0))
    }
}

struct Permit<'a>(&'a AtomicBool);
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn try_permit(flag: &AtomicBool) -> Option<Permit<'_>> {
    flag.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .ok()
        .map(|_| Permit(flag))
}

impl<const THREADS: usize> TimeInfoPublisher<THREADS> {
    pub(super) fn new(sample_rate: u32) -> Self {
        let initial = VstTimeInfo {
            sample_rate: f64::from(sample_rate),
            ..VstTimeInfo::default()
        };
        Self {
            access: RecordAccess::new(),
            available: AtomicBool::new(sample_rate != 0),
            current: UnsafeCell::new(initial),
            slots: std::array::from_fn(|_| Slot {
                owner: AtomicU64::new(0),
                writing: AtomicBool::new(false),
                value: UnsafeCell::new(initial),
            }),
        }
    }

    /// One bounded attempt; refusal invalidates the previous processing slice.
    pub(super) fn publish(&self, value: VstTimeInfo) -> bool {
        self.available.store(false, Ordering::Release);
        if !value.sample_rate.is_finite()
            || value.sample_rate <= 0.0
            || !value.sample_pos.is_finite()
        {
            return false;
        }
        let Some(_publishing) = self.access.publish() else {
            return false;
        };
        // SAFETY: Exclusive access excludes every reader and any other
        // publisher of the current record; output slots are independent.
        unsafe { self.current.get().write(value) };
        self.available.store(true, Ordering::Release);
        true
    }

    pub(super) fn snapshot(&self) -> Option<VstTimeInfo> {
        if !self.available.load(Ordering::Acquire) {
            return None;
        }
        let _reading = self.access.read()?;
        // SAFETY: Reader access excludes the publisher, the only writer of the
        // current record; other readers only read it.
        let value = unsafe { self.current.get().read() };
        self.available.load(Ordering::Acquire).then_some(value)
    }

    /// Return an optional, read-only callback-thread borrow.
    ///
    /// # Safety
    /// The caller must keep this publisher alive while the plugin reads the
    /// result. The result may only be read on the calling native thread, with
    /// no reads overlapping that thread's next request or instance retirement.
    /// Plugins must not mutate the returned record or transfer its pointer to
    /// another thread. Other threads must make their own GET_TIME request.
    pub(super) unsafe fn callback_pointer(&self) -> *const VstTimeInfo {
        let Some(value) = self.snapshot() else {
            return std::ptr::null();
        };
        let Some(thread) = native_thread_id() else {
            return std::ptr::null();
        };
        for slot in &self.slots {
            let owner = slot.owner.load(Ordering::Acquire);
            if owner != thread
                && (owner != 0
                    || slot
                        .owner
                        .compare_exchange(0, thread, Ordering::AcqRel, Ordering::Acquire)
                        .is_err())
            {
                continue;
            }
            let Some(_permit) = try_permit(&slot.writing) else {
                return std::ptr::null();
            };
            // SAFETY: Native thread ownership is exclusive while the thread
            // lives, and the permit rejects reentrant slot writes. The caller's
            // contract excludes reads overlapping its next request. Dead-thread
            // ID reuse cannot overlap a permitted read by that dead thread.
            unsafe { slot.value.get().write(value) };
            return slot.value.get().cast_const();
        }
        std::ptr::null()
    }
}

pub(super) fn native_thread_id() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let mut id = 0;
        // SAFETY: A zero pthread requests the current thread; id is a writable
        // u64 output matching pthread_threadid_np's uint64_t ABI.
        let status = unsafe { libc::pthread_threadid_np(0, &mut id) };
        (status == 0 && id != 0).then_some(id)
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: gettid has no pointer inputs or ownership transfer.
        let id = unsafe { libc::gettid() };
        (id > 0).then_some(id as u64)
    }
    #[cfg(target_os = "windows")]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentThreadId() -> u32;
        }
        // SAFETY: The OS returns the calling thread's nonzero ID with no inputs.
        let id = unsafe { GetCurrentThreadId() };
        (id != 0).then_some(u64::from(id))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

#[cfg(test)]
#[path = "time_info_tests.rs"]
mod tests;
