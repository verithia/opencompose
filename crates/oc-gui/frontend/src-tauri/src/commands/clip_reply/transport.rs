//! Compress large desktop deltas while leaving their admission stamps in view.

use std::io::{self, Read, Write};

use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de, ser::SerializeMap};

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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Gzip {
    codec: Codec,
    raw_bytes: usize,
    data: String,
}

#[derive(Serialize, Deserialize)]
enum Codec {
    #[serde(rename = "gzip")]
    Gzip,
}

type Splices = Vec<(usize, usize, String)>;

// Decode once at the IPC boundary, before acquiring the project lock. Both
// representations use the same limit and the same source admission checks.
pub(in crate::commands) fn decode_source_edits<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Splices, D::Error> {
    d.deserialize_any(SpliceReader)
}

struct SpliceReader;

impl<'de> de::Visitor<'de> for SpliceReader {
    type Value = Splices;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a source edit list or a bounded gzip payload")
    }

    fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Splices, A::Error> {
        let mut edits = Vec::new();
        while let Some(edit) = seq.next_element()? {
            if edits.len() == crate::state::clip_document::MAX_TEXT_EDITS {
                return Err(de::Error::custom("Too many source edits"));
            }
            edits.push(edit);
        }
        Ok(edits)
    }

    fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<Splices, A::Error> {
        let packed = Gzip::deserialize(de::value::MapAccessDeserializer::new(map))?;
        let raw = packed
            .unpack()
            .ok_or_else(|| de::Error::custom("Invalid packed source edits"))?;
        let mut input = serde_json::Deserializer::from_slice(&raw);
        // The body must be a list. Do not accept a second compression envelope.
        let edits = input.deserialize_seq(self).map_err(de::Error::custom)?;
        input.end().map_err(de::Error::custom)?;
        Ok(edits)
    }
}

impl Gzip {
    fn unpack(self) -> Option<Vec<u8>> {
        if !(THRESHOLD..=MAX_RAW_BYTES).contains(&self.raw_bytes)
            || self.data.len() > MAX_PACKED_BYTES.div_ceil(3) * 4
        {
            return None;
        }
        let bytes = STANDARD.decode(self.data).ok()?;
        if bytes.len() > MAX_PACKED_BYTES || !bytes.starts_with(&[31, 139, 8, 0]) {
            return None;
        }
        let mut gzip = GzDecoder::new(bytes.as_slice());
        let mut raw = Vec::new();
        gzip.by_ref()
            .take(self.raw_bytes as u64 + 1)
            .read_to_end(&mut raw)
            .ok()?;
        (raw.len() == self.raw_bytes && gzip.into_inner().is_empty()).then_some(raw)
    }
}

pub(super) struct PackedReply<'a> {
    snapshot: &'a ProjectSnapshot,
    gzip: Gzip,
    warnings: &'a [super::Issue],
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
            assumed_version,
            transaction_id,
            authored: _,
            clip_solo_tracks: _,
            project: _,
            resolved_clock,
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
        if let Some(version) = assumed_version {
            map.serialize_entry("assumed_version", version)?;
        }
        map.serialize_entry("transaction_id", transaction_id)?;
        map.serialize_entry("file_path", file_path)?;
        map.serialize_entry("dirty", dirty)?;
        map.serialize_entry("track_count", track_count)?;
        map.serialize_entry("revision", revision)?;
        map.serialize_entry("parameter_target_stamp", parameter_target_stamp)?;
        map.serialize_entry("duration_seconds", duration_seconds)?;
        map.serialize_entry("resolved_clock", resolved_clock)?;
        map.serialize_entry("restored_from", restored_from)?;
        map.serialize_entry("settled_transport", settled_transport)?;
        map.serialize_entry("build_generation", build_generation)?;
        map.serialize_entry("packed_edit", &self.gzip)?;
        if !self.warnings.is_empty() {
            map.serialize_entry("warnings", self.warnings)?;
        }
        map.end()
    }
}

pub(super) fn pack<'a>(
    snapshot: &'a ProjectSnapshot,
    patch: &Patch,
    warnings: &'a [super::Issue],
) -> Option<PackedReply<'a>> {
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
        warnings,
        gzip: Gzip {
            codec: Codec::Gzip,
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
    fn source_input_accepts_one_checked_member_and_bounds_both_encodings() {
        use serde_json::json;

        #[derive(Deserialize)]
        struct Input {
            #[serde(deserialize_with = "decode_source_edits")]
            edits: Splices,
        }
        let pack = |raw: &[u8]| {
            let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
            gzip.write_all(raw).unwrap();
            let data = STANDARD.encode(gzip.finish().unwrap());
            json!({"codec":"gzip", "raw_bytes":raw.len(), "data":data})
        };
        let decode = |edits| serde_json::from_value::<Input>(json!({ "edits": edits }));
        let edits = vec![(6usize, 1usize, "🎻".to_owned()); 5000];
        let raw = serde_json::to_vec(&edits).unwrap();
        let packed = pack(&raw);
        assert_eq!(decode(packed.clone()).unwrap().edits, edits);
        assert_eq!(decode(json!(edits)).unwrap().edits, edits);

        for (key, value) in [
            ("codec", json!("other")),
            ("data", json!("!!!!")),
            ("raw_bytes", json!(MAX_RAW_BYTES + 1)),
            ("raw_bytes", json!(raw.len() - 1)),
            ("raw_bytes", json!(raw.len() + 1)),
        ] {
            let mut invalid = packed.clone();
            invalid[key] = value;
            assert!(decode(invalid).is_err());
        }
        let mut trailing = packed.clone();
        let mut bytes = STANDARD.decode(packed["data"].as_str().unwrap()).unwrap();
        bytes.push(0);
        trailing["data"] = json!(STANDARD.encode(&bytes));
        assert!(decode(trailing).is_err());
        let excess = json!(vec![
            (0, 0, "");
            crate::state::clip_document::MAX_TEXT_EDITS + 1
        ]);
        assert!(decode(pack(&serde_json::to_vec(&excess).unwrap())).is_err());
        assert!(decode(excess).is_err());
    }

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
