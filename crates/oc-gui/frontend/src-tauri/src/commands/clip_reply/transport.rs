//! Compress large desktop deltas while leaving their admission stamps in view.

use std::io::{self, Write};

use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, write::GzEncoder};
use serde::{Serialize, Serializer, ser::SerializeMap};

use super::{Patch, ProjectSnapshot};

const THRESHOLD: usize = 32 * 1024;
const MAX_RAW_BYTES: usize = 32 * 1024 * 1024;
const MAX_PACKED_BYTES: usize = 8 * 1024 * 1024;

struct Bounded<W> {
    writer: W,
    written: usize,
    limit: usize,
}

impl<W: Write> Bounded<W> {
    fn new(writer: W, limit: usize) -> Self {
        Self {
            writer,
            written: 0,
            limit,
        }
    }
}

impl<W: Write> Write for Bounded<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.written {
            return Err(io::Error::other("large edit exceeds the compression limit"));
        }
        let written = self.writer.write(bytes)?;
        self.written += written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

#[derive(Serialize)]
struct Payload<'a> {
    project: &'a oc_dsl::ast::Project,
    #[serde(skip_serializing_if = "Option::is_none")]
    authored: Option<&'a crate::state::clip_document::ClipDocument>,
    dsl_source: &'a str,
    edit_patch: &'a Patch,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    clip_solo_tracks: &'a [oc_dsl::authored::TrackId],
}

#[derive(Serialize)]
struct Gzip {
    codec: &'static str,
    raw_bytes: usize,
    data: String,
}

pub(super) struct PackedReply<'a> {
    snapshot: &'a ProjectSnapshot,
    gzip: Gzip,
}

impl Serialize for PackedReply<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let ProjectSnapshot {
            edit_patch: _,
            document_start,
            save_epoch,
            content_epoch,
            workspace_epoch,
            workspace_scope,
            transaction_id,
            authored: _,
            clip_solo_tracks: _,
            project: _,
            dsl_source: _,
            file_path,
            dirty,
            track_count,
            revision,
            parameter_target_stamp,
            duration_seconds,
            restored_from,
            settled_transport,
            build_generation,
        } = self.snapshot;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("document_start", document_start)?;
        map.serialize_entry("save_epoch", save_epoch)?;
        map.serialize_entry("content_epoch", content_epoch)?;
        map.serialize_entry("workspace_epoch", workspace_epoch)?;
        if let Some(scope) = workspace_scope {
            map.serialize_entry("workspace_scope", scope)?;
        }
        map.serialize_entry("transaction_id", transaction_id)?;
        map.serialize_entry("file_path", file_path)?;
        map.serialize_entry("dirty", dirty)?;
        map.serialize_entry("track_count", track_count)?;
        map.serialize_entry("revision", revision)?;
        map.serialize_entry("parameter_target_stamp", parameter_target_stamp)?;
        map.serialize_entry("duration_seconds", duration_seconds)?;
        map.serialize_entry("restored_from", restored_from)?;
        map.serialize_entry("settled_transport", settled_transport)?;
        map.serialize_entry("build_generation", build_generation)?;
        map.serialize_entry("packed_edit", &self.gzip)?;
        map.end()
    }
}

pub(super) fn pack<'a>(snapshot: &'a ProjectSnapshot, patch: &Patch) -> Option<PackedReply<'a>> {
    let payload = Payload {
        project: &snapshot.project,
        authored: snapshot.authored.as_ref(),
        dsl_source: &snapshot.dsl_source,
        edit_patch: patch,
        clip_solo_tracks: &snapshot.clip_solo_tracks,
    };
    // Test the actual sparse representation, including disjoint source
    // spans and nested edits. Stop at the threshold without allocating.
    let mut probe = Bounded::new(io::sink(), THRESHOLD - 1);
    if serde_json::to_writer(&mut probe, &payload).is_ok() {
        return None;
    }
    let gzip = GzEncoder::new(
        Bounded::new(Vec::new(), MAX_PACKED_BYTES),
        Compression::fast(),
    );
    let mut raw = Bounded::new(io::BufWriter::new(gzip), MAX_RAW_BYTES);
    serde_json::to_writer(&mut raw, &payload).ok()?;
    let raw_bytes = raw.written;
    let compressed = raw.writer.into_inner().ok()?.finish().ok()?.writer;
    if raw_bytes < THRESHOLD || compressed.len().div_ceil(3) * 4 + 128 >= raw_bytes {
        return None;
    }
    Some(PackedReply {
        snapshot,
        gzip: Gzip {
            codec: "gzip",
            raw_bytes,
            data: STANDARD.encode(compressed),
        },
    })
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use flate2::read::GzDecoder;

    use super::*;
    use crate::{
        commands::{HistoryStep, install_clip_project, shared::DocumentBase, shared::snapshot},
        state::{AppState, UndoEdit, UndoScope, clip_document::Candidate},
    };

    #[test]
    fn large_undo_is_packed_inside_the_real_history_reply() {
        let source = "@project \"Undo\"\n";
        let long = source.to_owned() + &"// Repeat a source note in history.\n".repeat(2_048);
        let state = AppState::new();
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        let directory = tempfile::tempdir().unwrap();
        install_clip_project(
            &mut inner,
            directory.path().join("Undo.ocp"),
            Candidate::parse(long.clone()).unwrap(),
            true,
        )
        .unwrap();
        let base = DocumentBase::capture(&inner);
        let original = snapshot(&inner);
        inner
            .commit_playable_clip(
                Candidate::parse(source.into()).unwrap(),
                UndoEdit::new("Shorten source", UndoScope::Project),
                base.revision,
                None,
                PartialEq::eq,
            )
            .unwrap();

        let before = snapshot(&inner);
        let small = serde_json::to_value(super::super::EditReply::between(
            base,
            &original,
            before.clone(),
        ))
        .unwrap();
        assert!(small.get("packed_edit").is_none());
        assert!(small["edit_patch"].is_object());

        let source_ptr = inner.dsl_source.as_ptr();
        let (_, previous) = inner.undo_with_previous().unwrap();
        assert_eq!(source_ptr, previous.source.as_ptr());
        let mut publication = super::super::EditReply::published(
            DocumentBase::from_snapshot(&before),
            Some(&previous),
            &inner,
        );
        publication
            .snapshot
            .clip_solo_tracks
            .push(oc_dsl::authored::TrackId(42));
        let history = HistoryStep::Applied {
            snapshot: Box::new(publication),
            brief: None,
        };
        let wire = serde_json::to_value(history).unwrap();
        let reply = &wire["snapshot"];
        assert_eq!(reply["revision"], inner.revision);
        assert_eq!(reply["document_start"], inner.document_start);
        assert!(reply.get("project").is_none());
        assert!(reply.get("dsl_source").is_none());
        assert!(reply.get("edit_patch").is_none());
        let gzip = &reply["packed_edit"];
        assert_eq!(gzip["codec"], "gzip");
        let armored = gzip["data"].as_str().unwrap();
        let compressed = STANDARD.decode(armored).unwrap();
        let mut raw = Vec::new();
        GzDecoder::new(compressed.as_slice())
            .read_to_end(&mut raw)
            .unwrap();
        assert_eq!(gzip["raw_bytes"], raw.len());
        assert!(armored.len() + 128 < raw.len());
        let unpacked: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert!(unpacked.get("document_start").is_none());
        assert!(reply.get("clip_solo_tracks").is_none());
        assert_eq!(unpacked["clip_solo_tracks"][0], 42);
        assert!(unpacked.get("revision").is_none());
        let patch = &unpacked["edit_patch"];
        assert_eq!(patch["base"]["revision"], before.revision);
        let prefix = patch["prefix"].as_u64().unwrap() as usize;
        let suffix = patch["suffix"].as_u64().unwrap() as usize;
        let mut utf16 = before.dsl_source.encode_utf16().collect::<Vec<_>>();
        utf16.splice(
            prefix..utf16.len() - suffix,
            unpacked["dsl_source"].as_str().unwrap().encode_utf16(),
        );
        assert_eq!(String::from_utf16(&utf16).unwrap(), long);
    }

    #[test]
    fn bounded_writes_stop_without_allocating_past_the_limit() {
        let mut out = Bounded::new(Vec::new(), 4);
        out.write_all(b"ab").unwrap();
        assert!(out.write_all(b"cde").is_err());
        assert_eq!(out.written, 2);
        assert_eq!(out.writer, b"ab");
        out.write_all(b"cd").unwrap();
        assert!(out.write_all(b"e").is_err());
        assert_eq!(out.writer, b"abcd");
    }
}
