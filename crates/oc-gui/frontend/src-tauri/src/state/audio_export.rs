//! Bounded admission and publication authority for desktop audio exports.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};

use oc_engine::render_cancel::CancelToken;

use super::AppState;

#[derive(Default)]
pub(super) struct AudioExports {
    closed: bool,
    next: u64,
    last_admitted: u64,
    pending: Option<Reservation>,
    preparing: Option<Reservation>,
    active: Option<Reservation>,
}

struct Reservation {
    id: u64,
    flag: Arc<AtomicBool>,
}

impl Reservation {
    fn token(&self) -> CancelToken {
        CancelToken::from_flag(Arc::clone(&self.flag))
    }
}

pub(crate) struct AudioExport {
    owner: Arc<Mutex<AudioExports>>,
    id: u64,
    flag: Arc<AtomicBool>,
    _foreground: oc_engine::eager::EagerForeground,
}

#[derive(Debug)]
pub(crate) enum ExportAdmission {
    Cancelled,
    Superseded,
}

fn lock(owner: &Mutex<AudioExports>) -> MutexGuard<'_, AudioExports> {
    owner.lock().unwrap_or_else(|error| error.into_inner())
}

impl AudioExports {
    fn next_reservation(&mut self) -> Result<Reservation, String> {
        if self.closed {
            return Err("The application is shutting down; audio export is closed".into());
        }
        self.next = self
            .next
            .checked_add(1)
            .ok_or("Audio export identities exhausted")?;
        Ok(Reservation {
            id: self.next,
            flag: Arc::new(AtomicBool::new(false)),
        })
    }
}

impl AppState {
    pub(crate) fn reserve_audio_export(&self) -> Result<String, String> {
        let mut exports = lock(&self.audio_exports);
        let reservation = exports.next_reservation()?;
        let id = reservation.id.to_string();
        exports.pending = Some(reservation);
        Ok(id)
    }

    pub(crate) fn claim_audio_export(&self, id: Option<&str>) -> Result<Arc<AudioExport>, String> {
        let mut exports = lock(&self.audio_exports);
        let reservation = if let Some(id) = id {
            let id = parse_id(id).ok_or("Invalid audio export identity")?;
            if exports
                .pending
                .as_ref()
                .is_none_or(|pending| pending.id != id)
            {
                return Err("Audio export request is no longer current".into());
            }
            let reservation = exports.pending.take().expect("checked reservation");
            if id <= exports.last_admitted
                || exports
                    .preparing
                    .as_ref()
                    .is_some_and(|preparing| preparing.id > id)
            {
                return Err("Audio export request is no longer current".into());
            }
            reservation
        } else {
            exports.next_reservation()?
        };
        let export = Arc::new(AudioExport {
            owner: Arc::clone(&self.audio_exports),
            id: reservation.id,
            flag: Arc::clone(&reservation.flag),
            _foreground: self.eager.foreground(),
        });
        exports.preparing = Some(reservation);
        Ok(export)
    }

    /// The legacy command prefers the admitted render. Keyed callers can only
    /// stop the job for which they hold a reservation.
    pub(crate) fn request_export_cancel(&self, id: Option<&str>) -> bool {
        let exports = lock(&self.audio_exports);
        let reservation = match id {
            Some(id) => {
                let Some(id) = parse_id(id) else { return false };
                [
                    exports.pending.as_ref(),
                    exports.preparing.as_ref(),
                    exports.active.as_ref(),
                ]
                .into_iter()
                .flatten()
                .find(|reservation| reservation.id == id)
            }
            None => exports
                .active
                .as_ref()
                .or(exports.preparing.as_ref())
                .or(exports.pending.as_ref()),
        };
        if let Some(reservation) = reservation {
            reservation.token().cancel();
            return true;
        }
        false
    }

    pub(crate) fn close_audio_exports(&self) {
        let mut exports = lock(&self.audio_exports);
        exports.closed = true;
        for reservation in [
            exports.pending.as_ref(),
            exports.preparing.as_ref(),
            exports.active.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            reservation.token().cancel();
        }
    }
}

fn parse_id(id: &str) -> Option<u64> {
    if id.is_empty()
        || id.len() > 20
        || id.starts_with('0')
        || !id.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    id.parse().ok()
}

impl AudioExport {
    pub(crate) fn id(&self) -> String {
        self.id.to_string()
    }

    pub(crate) fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.flag)
    }

    pub(crate) fn token(&self) -> CancelToken {
        CancelToken::from_flag(self.flag())
    }

    /// Promote only the reservation that still owns setup. Failed preparation
    /// drops its lease and leaves the previous active render in place.
    pub(crate) fn admit(&self) -> Result<(), ExportAdmission> {
        let mut exports = lock(&self.owner);
        if self.token().is_cancelled() {
            return Err(ExportAdmission::Cancelled);
        }
        if exports
            .preparing
            .as_ref()
            .is_none_or(|preparing| preparing.id != self.id)
        {
            return Err(ExportAdmission::Superseded);
        }
        exports.active = exports.preparing.take();
        exports.last_admitted = self.id;
        Ok(())
    }

    /// Consuming publication authority and accepting Cancel use the same lock.
    /// Release the lock before renames so a late Cancel answers immediately.
    pub(crate) fn begin_publish(&self) -> Result<(), ExportAdmission> {
        let mut exports = lock(&self.owner);
        if self.token().is_cancelled() {
            return Err(ExportAdmission::Cancelled);
        }
        if exports
            .active
            .as_ref()
            .is_none_or(|active| active.id != self.id)
        {
            return Err(ExportAdmission::Superseded);
        }
        exports.active = None;
        Ok(())
    }
}

impl Drop for AudioExport {
    fn drop(&mut self) {
        let mut exports = lock(&self.owner);
        if exports
            .preparing
            .as_ref()
            .is_some_and(|preparing| preparing.id == self.id)
        {
            exports.preparing = None;
        }
        if exports
            .active
            .as_ref()
            .is_some_and(|active| active.id == self.id)
        {
            exports.active = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_export_reservation_and_failed_preparation_leave_active_authority_in_place() {
        let state = AppState::new();
        let active = state.claim_audio_export(None).unwrap();
        active.admit().unwrap();
        let pending = state.reserve_audio_export().unwrap();
        assert!(state.request_export_cancel(Some(&pending)));
        assert!(!active.token().is_cancelled());
        let preparing = state.claim_audio_export(Some(&pending)).unwrap();
        assert!(matches!(preparing.admit(), Err(ExportAdmission::Cancelled)));
        drop(preparing);
        assert!(!state.request_export_cancel(Some(&pending)));
        assert!(active.begin_publish().is_ok());
        assert!(!state.request_export_cancel(Some(&active.id())));
    }

    #[test]
    fn audio_export_pending_reservation_does_not_supersede_preparation() {
        let state = AppState::new();
        let preparing = state.claim_audio_export(None).unwrap();
        let pending = state.reserve_audio_export().unwrap();
        preparing.admit().unwrap();
        assert!(preparing.begin_publish().is_ok());
        assert!(state.claim_audio_export(Some(&pending)).is_ok());
    }

    #[test]
    fn audio_export_delayed_setup_cannot_publish_after_newer_admission() {
        let state = AppState::new();
        let old_id = state.reserve_audio_export().unwrap();
        let old = state.claim_audio_export(Some(&old_id)).unwrap();
        let new_id = state.reserve_audio_export().unwrap();
        assert!(state.request_export_cancel(Some(&old_id)));
        assert!(
            !state
                .claim_audio_export(Some(&new_id))
                .unwrap()
                .token()
                .is_cancelled()
        );

        let older = state.claim_audio_export(None).unwrap();
        let newer = state.claim_audio_export(None).unwrap();
        newer.admit().unwrap();
        assert!(matches!(older.admit(), Err(ExportAdmission::Superseded)));
        assert!(!state.request_export_cancel(Some(&older.id())));
        assert!(state.request_export_cancel(Some(&newer.id())));
        assert!(matches!(
            newer.begin_publish(),
            Err(ExportAdmission::Cancelled)
        ));
        assert!(old.token().is_cancelled());
    }
}
