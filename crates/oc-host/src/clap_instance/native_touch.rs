//! Bounded capture of parameter edits reported by an open CLAP editor.
use super::*;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

const MAX_INPUT_EVENTS: usize = 4096;
const MAX_HOST_WRITES: usize = 64;
const MAX_OUTPUT_EVENTS: usize = 128;

#[derive(Default)]
pub(super) struct NativeTouches {
    // The low bit marks an open session. Each successful open advances its token.
    editor: AtomicU64,
    sequence: AtomicU64,
    inventory_revision: AtomicU64,
    receipt_editor: AtomicU64,
    id: AtomicU32,
    value: AtomicU64,
}

impl NativeTouches {
    pub(super) fn open_editor(&self) {
        // The main owner serializes opens. A plug-in close callback can clear
        // the low bit independently, without changing the identity.
        self.editor.fetch_add(2, Ordering::AcqRel);
        self.editor.fetch_or(1, Ordering::AcqRel);
    }

    pub(super) fn close_editor(&self) {
        self.editor.fetch_and(!1, Ordering::AcqRel);
    }

    pub(super) fn invalidate(&self) {
        self.inventory_revision.fetch_add(1, Ordering::AcqRel);
        self.editor.fetch_add(2, Ordering::AcqRel);
    }

    pub(super) fn inventory_revision(&self) -> u64 {
        self.inventory_revision.load(Ordering::Acquire)
    }

    pub(super) fn editor_is_open(&self) -> bool {
        self.open_session().is_some()
    }

    fn open_session(&self) -> Option<u64> {
        let editor = self.editor.load(Ordering::Acquire);
        (editor & 1 != 0).then_some(editor)
    }

    /// The existing main/audio admission gives this receipt a single writer.
    fn publish(&self, editor: u64, id: u32, value: f64) {
        if self.open_session() != Some(editor) {
            return;
        }
        let sequence = self.sequence.load(Ordering::SeqCst);
        self.sequence
            .store(sequence.wrapping_add(1), Ordering::SeqCst);
        self.receipt_editor.store(editor, Ordering::SeqCst);
        self.id.store(id, Ordering::SeqCst);
        self.value.store(value.to_bits(), Ordering::SeqCst);
        self.sequence
            .store(sequence.wrapping_add(2), Ordering::SeqCst);
    }

    pub(super) fn latest(&self) -> Option<((u32, u32), f64)> {
        let open = self.open_session()?;
        for _ in 0..2 {
            let sequence = self.sequence.load(Ordering::SeqCst);
            if sequence == 0 || sequence & 1 != 0 {
                continue;
            }
            let editor = self.receipt_editor.load(Ordering::SeqCst);
            let id = self.id.load(Ordering::SeqCst);
            let value = f64::from_bits(self.value.load(Ordering::SeqCst));
            if sequence == self.sequence.load(Ordering::SeqCst)
                && Some(editor) == self.open_session()
                && editor == open
            {
                let generation = ((sequence / 2 - 1) % u64::from(u32::MAX) + 1) as u32;
                return Some(((generation, id), value));
            }
        }
        None
    }
}

enum Inventory<'a> {
    Process(&'a HashMap<u32, CachedParam>),
    Control(&'a [CachedParam]),
}

impl Inventory<'_> {
    fn lookup(&self, id: u32) -> Option<CachedParam> {
        match self {
            Self::Process(parameters) => parameters.get(&id).copied(),
            Self::Control(parameters) => parameters
                .binary_search_by_key(&id, |param| param.id)
                .ok()
                .map(|index| parameters[index]),
        }
        .filter(|parameter| parameter.flags & clap_sys::ext::params::CLAP_PARAM_IS_HIDDEN == 0)
    }
}

pub(super) struct NativeParamOutput<'a> {
    host: &'a ClapHostData,
    session: Option<u64>,
    inventory: Inventory<'a>,
    inventory_revision: u64,
    require_live: bool,
    host_writes: [u32; MAX_HOST_WRITES],
    writes: usize,
    outputs: usize,
    latest: Option<(u32, f64)>,
}

impl<'a> NativeParamOutput<'a> {
    fn new(
        host: &'a ClapHostData,
        inventory: Inventory<'a>,
        inventory_revision: u64,
        capture: bool,
        require_live: bool,
    ) -> Self {
        let session = if capture
            && !host.params_changed.load(Ordering::Acquire)
            && host.native_touches.inventory_revision() == inventory_revision
        {
            host.native_touches.open_session()
        } else {
            None
        };
        Self {
            host,
            session,
            inventory,
            inventory_revision,
            require_live,
            host_writes: [0; MAX_HOST_WRITES],
            writes: 0,
            outputs: 0,
            latest: None,
        }
    }

    pub(super) fn for_process(
        host: &'a ClapHostData,
        parameters: &'a HashMap<u32, CachedParam>,
        revision: u64,
        input: &[ClapProcessEvent],
    ) -> Self {
        let mut capture = Self::new(
            host,
            Inventory::Process(parameters),
            revision,
            input.len() <= MAX_INPUT_EVENTS,
            true,
        );
        capture.exclude_host_writes(input.iter().filter_map(|event| match event {
            ClapProcessEvent::Param(event) => Some(event.param_id),
            _ => None,
        }));
        capture
    }

    pub(super) fn for_active_flush(
        host: &'a ClapHostData,
        parameters: &'a HashMap<u32, CachedParam>,
        revision: u64,
        requested: bool,
    ) -> Self {
        Self::new(
            host,
            Inventory::Process(parameters),
            revision,
            requested,
            false,
        )
    }

    pub(super) fn for_control_flush(
        host: &'a ClapHostData,
        parameters: &'a [CachedParam],
        revision: u64,
        input: &[clap_event_param_value],
        requested: bool,
    ) -> Self {
        let mut capture = Self::new(
            host,
            Inventory::Control(parameters),
            revision,
            requested && input.len() <= MAX_HOST_WRITES,
            false,
        );
        capture.exclude_host_writes(input.iter().map(|event| event.param_id));
        capture
    }

    fn exclude_host_writes(&mut self, ids: impl Iterator<Item = u32>) {
        if self.session.is_none() {
            return;
        }
        for id in ids {
            let Some(slot) = self.host_writes.get_mut(self.writes) else {
                self.session = None;
                return;
            };
            *slot = id;
            self.writes += 1;
        }
        self.host_writes[..self.writes].sort_unstable();
    }

    pub(super) fn events(&mut self) -> clap_output_events {
        if self.session.is_none() {
            return clap_output_events {
                ctx: ptr::null_mut(),
                try_push: Some(output_events_push),
            };
        }
        clap_output_events {
            ctx: (self as *mut Self).cast(),
            try_push: Some(accept_param_output),
        }
    }

    /// Commit only when the guarded call succeeded and the inventory is current.
    pub(super) fn commit(&self) -> Option<(u32, f64)> {
        let editor = self.session?;
        let (id, value) = self.latest?;
        if self.host.failure.failed()
            || self.host.params_changed.load(Ordering::Acquire)
            || self.host.native_touches.inventory_revision() != self.inventory_revision
            || self.host.native_touches.open_session() != Some(editor)
        {
            return None;
        }
        self.host.native_touches.publish(editor, id, value);
        Some((id, value))
    }
}

unsafe extern "C" fn accept_param_output(
    list: *const clap_output_events,
    event: *const clap_event_header,
) -> bool {
    // SAFETY: the host lends this exclusive scratch record through the synchronous call.
    let Some(output) = (unsafe { list.as_ref() })
        .and_then(|list| unsafe { list.ctx.cast::<NativeParamOutput<'_>>().as_mut() })
    else {
        return false;
    };
    clap_guard::callback_tracked(Some(&output.host.failure), false, || {
        if output.session.is_none() {
            return true;
        }
        if output.outputs == MAX_OUTPUT_EVENTS {
            // A later, uninspected event could be the latest touch.
            output.session = None;
            output.latest = None;
            return true;
        }
        output.outputs += 1;
        // SAFETY: CLAP provides the live event header for this callback.
        let Some(header) = (unsafe { event.as_ref() }) else {
            return false;
        };
        if header.space_id != CLAP_CORE_EVENT_SPACE_ID
            || header.type_ != CLAP_EVENT_PARAM_VALUE
            || header.size as usize != std::mem::size_of::<clap_event_param_value>()
            || header.flags & clap_sys::events::CLAP_EVENT_DONT_RECORD != 0
            || (output.require_live && header.flags & clap_sys::events::CLAP_EVENT_IS_LIVE == 0)
        {
            return true;
        }
        // SAFETY: the exact core tag and size identify the value-event ABI.
        let event = unsafe { &*event.cast::<clap_event_param_value>() };
        if event.note_id == -1
            && event.port_index == -1
            && event.channel == -1
            && event.key == -1
            && event.value.is_finite()
            && output.host_writes[..output.writes]
                .binary_search(&event.param_id)
                .is_err()
            && let Some(parameter) = output.inventory.lookup(event.param_id)
        {
            output.latest = Some((
                event.param_id,
                event.value.clamp(parameter.min, parameter.max),
            ));
        }
        true
    })
}
