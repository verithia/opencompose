//! Shared bounded state-file I/O, available without a native plugin backend.

pub use oc_audio::bounded_file::{
    BoundedRegularFile as StateFile, MAX_PLUGIN_STATE_BYTES, read_regular_state_file,
    read_state_bytes,
};

/// Content identity of the bytes admitted for a processor state.
pub fn state_digest(bytes: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).into()
}
