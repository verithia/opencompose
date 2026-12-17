//! Build clip inspection output under the transport's byte budget.
use super::{ClipDocument, ClipInput, DocumentBase, Issue, targets::TargetList};
use crate::agent_api::session::MAX_RESULT_BYTES;
use serde::Serialize;
use serde_json::{Value, ser::Formatter};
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
        content_epoch: input.stamp.epoch,
        revision: input.stamp.revision,
        workspace: "clips",
        authored: &input.document,
        targets: TargetList(&input.document.project),
        dirty: input.dirty,
        track_count: input.document.project.tracks.len(),
        base: input.document_base(),
    };
    // The terminal envelope and receipt still need their own space.
    let mut json = BoundedJson::default();
    inspection
        .serialize(&mut serde_json::Serializer::with_formatter(&mut json, ExactIntegers))
        .map_err(|error| match error.io_error_kind() {
            Some(io::ErrorKind::FileTooLarge) => Issue::refusal(
                TOO_LARGE,
                "This project exceeds the full inspection limit. Read project_get with view summary, then request a page or extract an owner.",
            ),
            Some(io::ErrorKind::InvalidData) => Issue::refusal(
                "clip.snapshot_range",
                "A value cannot be represented exactly in the full JSON snapshot. Use summary and target pages or request project_dsl for exact text.",
            ),
            _ => Issue::refusal("clip.refused", error.to_string()),
        })?;
    serde_json::from_slice(&json.0)
        .map_err(|error| Issue::refusal("clip.refused", error.to_string()))
}

// Value would read integers outside i64/u64 as floats. Reject them before
// the streaming encoder commits a rounded value to the inspection result.
struct ExactIntegers;

impl Formatter for ExactIntegers {
    fn write_i128<W: ?Sized + Write>(&mut self, writer: &mut W, value: i128) -> io::Result<()> {
        if let Ok(value) = i64::try_from(value) {
            self.write_i64(writer, value)
        } else if let Ok(value) = u64::try_from(value) {
            self.write_u64(writer, value)
        } else {
            Err(io::ErrorKind::InvalidData.into())
        }
    }

    fn write_u128<W: ?Sized + Write>(&mut self, writer: &mut W, value: u128) -> io::Result<()> {
        self.write_u64(
            writer,
            value.try_into().map_err(|_| io::ErrorKind::InvalidData)?,
        )
    }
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
