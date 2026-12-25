//! Admission for the PCM retained by whole-span render stages.

pub(crate) const BLOCK_FRAMES: usize = 8192;
pub(crate) const MAX_OFFLINE_PCM_BYTES: usize = 1024 * 1024 * 1024;

/// Limit a typed timeline witness by formatting length without allocating text.
/// The length bounds admission but does not establish equality.
pub(crate) struct MetadataBudget(pub(crate) usize);

impl std::fmt::Write for MetadataBudget {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        self.0 = self.0.checked_sub(text.len()).ok_or(std::fmt::Error)?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PcmBudget {
    used: usize,
    limit: usize,
}

impl Default for PcmBudget {
    fn default() -> Self {
        Self::with_limit(MAX_OFFLINE_PCM_BYTES)
    }
}

impl PcmBudget {
    pub(crate) fn with_limit(limit: usize) -> Self {
        Self { used: 0, limit }
    }

    pub(crate) fn stereo(&mut self, frames: usize, buffers: usize) -> Result<(), String> {
        self.charge(frames, buffers, size_of::<[f32; 2]>())
    }

    pub(crate) fn mono(&mut self, frames: usize, buffers: usize) -> Result<(), String> {
        self.charge(frames, buffers, size_of::<f32>())
    }

    fn charge(&mut self, frames: usize, buffers: usize, frame_bytes: usize) -> Result<(), String> {
        let used = frames
            .checked_mul(buffers)
            .and_then(|frames| frames.checked_mul(frame_bytes))
            .and_then(|bytes| self.used.checked_add(bytes))
            .filter(|bytes| *bytes <= self.limit)
            .ok_or_else(|| {
                "Offline render exceeds the 1 GiB PCM buffer budget. Shorten the render or reduce the number of active tracks or stem taps.".to_owned()
            })?;
        self.used = used;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_pcm_budget_counts_cumulative_buffers_and_rejects_overflow() {
        let frames = MAX_OFFLINE_PCM_BYTES / size_of::<[f32; 2]>();
        let mut budget = PcmBudget::default();
        budget.stereo(frames / 2, 1).unwrap();
        budget.mono(frames, 1).unwrap();
        assert!(budget.stereo(1, 1).is_err());
        assert!(PcmBudget::default().stereo(usize::MAX, 2).is_err());
    }
}
