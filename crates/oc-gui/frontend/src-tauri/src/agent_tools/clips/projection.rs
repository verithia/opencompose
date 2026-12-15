//! Build clip inspection output under the transport's byte budget.
use super::{ClipDocument, ClipInput, DocumentBase, Issue, targets::TargetList};
use crate::agent_api::session::MAX_RESULT_BYTES;
use serde::Serialize;
use serde_json::Value;
use std::io::{self, Write};

pub(crate) const TOO_LARGE: &str = "clip.result_too_large";

#[derive(Serialize)]
struct Inspection<'a> {
    content_epoch: u64,
    revision: u64,
    workspace: &'static str,
    // Emit authored data first. An oversized document must not walk targets.
    authored: &'a ClipDocument,
    targets: TargetList<'a>,
    dirty: bool,
    track_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    base: Option<DocumentBase>,
}

pub(super) fn full(input: &ClipInput) -> Result<Value, Issue> {
    let inspection = Inspection {
        content_epoch: input.epoch,
        revision: input.revision,
        workspace: "clips",
        authored: &input.document,
        targets: TargetList(&input.document.project),
        dirty: input.dirty,
        track_count: input.document.project.tracks.len(),
        base: input.document_base(),
    };
    // The terminal envelope and receipt still need their own space.
    let mut json = BoundedJson::default();
    serde_json::to_writer(&mut json, &inspection).map_err(|error| {
        if error.io_error_kind() == Some(io::ErrorKind::FileTooLarge) {
            Issue::refusal(TOO_LARGE, "This project exceeds the full inspection limit. Use project_search or project_extract.")
        } else {
            Issue::refusal("clip.refused", error.to_string())
        }
    })?;
    serde_json::from_slice(&json.0)
        .map_err(|error| Issue::refusal("clip.refused", error.to_string()))
}

#[derive(Default)]
struct BoundedJson(Vec<u8>);

impl Write for BoundedJson {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        const LIMIT: usize = MAX_RESULT_BYTES - 4096;
        let needed = self
            .0
            .len()
            .checked_add(bytes.len())
            .filter(|size| *size <= LIMIT)
            .ok_or(io::ErrorKind::FileTooLarge)?;
        if needed > self.0.capacity() {
            let capacity = needed
                .max(self.0.capacity().saturating_mul(2))
                .clamp(8192, LIMIT);
            self.0
                .try_reserve_exact(capacity - self.0.len())
                .map_err(io::Error::other)?;
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
