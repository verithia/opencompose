//! Tool receipts carry the revision captured by the command. Only the desktop
//! publication may carry the document or its patch.

use serde::Serialize;
use serde_json::Value;
use tauri::AppHandle;

use crate::agent_tools::tracks::TracksMixArgs;
use crate::commands::{self, shared::ProjectSnapshot};
use crate::state::AppStateInner;

use super::{ToolError, state, to_value};

pub(super) trait CommandReceipt {
    fn receipt(self) -> Value;
}

impl CommandReceipt for ProjectSnapshot {
    fn receipt(self) -> Value {
        serde_json::json!({
            "ok": true,
            "revision": self.revision,
            "content_epoch": self.content_epoch,
            "dirty": self.dirty,
            "track_count": self.track_count,
            "document_start": self.document_start,
            "save_epoch": self.save_epoch,
        })
    }
}

impl CommandReceipt for commands::PluginStateApplied {
    fn receipt(self) -> Value {
        let mut result = self.snapshot.receipt();
        result["preset"] = self.preset.into();
        result["format"] = self.format.into();
        result["param"] = self.param.into();
        result["bytes"] = self.bytes.into();
        result["sha256"] = self.sha256.into();
        result
    }
}

impl CommandReceipt for commands::PluginProgramSelection {
    fn receipt(self) -> Value {
        let mut result = self.snapshot.receipt();
        result["preset"] = self.preset.into();
        result["format"] = self.format.into();
        result["mechanism"] = self.mechanism.into();
        result["program"] = serde_json::json!(self.program);
        result["state_param"] = self.state_param.into();
        result["state_bytes"] = self.state_bytes.into();
        result["state_file"] = self.state_file.into();
        result
    }
}

pub(super) fn opened(mut snapshot: ProjectSnapshot) -> Result<Value, ToolError> {
    let path = snapshot.file_path.take();
    let mut result = snapshot.receipt();
    result["file_path"] = path.into();
    Ok(result)
}

pub(super) fn from_command(command: impl CommandReceipt) -> Result<Value, ToolError> {
    Ok(command.receipt())
}

#[derive(Serialize)]
struct AppliedTrackMix {
    index: usize,
    name: String,
    volume_db: f64,
    pan: f64,
}

#[derive(Serialize)]
struct TrackMixReceipt {
    applied: bool,
    revision: u64,
    content_epoch: u64,
    dirty: bool,
    track_count: usize,
    track: AppliedTrackMix,
}

fn apply_receipt(
    inner: &mut AppStateInner,
    args: &TracksMixArgs,
) -> Result<TrackMixReceipt, String> {
    commands::update_track_mix_inner(inner, args.index, args.volume_db, args.pan)?;
    let track = &inner.project.tracks[args.index];
    Ok(TrackMixReceipt {
        applied: true,
        revision: inner.revision,
        content_epoch: inner.content_epoch,
        dirty: inner.dirty,
        track_count: inner.project.tracks.len(),
        track: AppliedTrackMix {
            index: args.index,
            name: track.name.clone(),
            volume_db: track.mix.volume_db,
            pan: track.mix.pan,
        },
    })
}

pub(super) fn tracks_mix(app: &AppHandle, args: TracksMixArgs) -> Result<Value, ToolError> {
    let state = state(app);
    let mut inner = state.lock_inner();
    to_value(apply_receipt(&mut inner, &args)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::shared::snapshot;
    use crate::state::AppState;
    use serde_json::json;

    fn state_with_score() -> AppState {
        let state = AppState::new();
        {
            let mut inner = state.lock_inner();
            inner.project = oc_dsl::parse(
                "@project\n@track lead | instrument: synth/lead_square\n  @phrase body [1:1 - 2:1]\n    C4 q\n",
            )
            .unwrap();
            inner.dsl_source = oc_dsl::serialize(&inner.project).into();
        }
        state
    }

    #[test]
    fn only_the_explicit_read_carries_the_document_even_for_nested_plugin_replies() {
        let state = state_with_score();
        let mut inner = state.lock_inner();
        inner.dsl_source = "unrelated content".repeat(100_000).into();
        let stamp = snapshot(&inner);
        let program = commands::PluginProgramSelection {
            snapshot: stamp.clone(),
            preset: "pad".into(),
            format: "VST3".into(),
            mechanism: "native_program_data".into(),
            program: None,
            state_param: "state".into(),
            state_bytes: 512,
            state_file: None,
        }
        .receipt();
        let applied = commands::PluginStateApplied {
            snapshot: stamp.clone(),
            preset: "pad".into(),
            format: "VST3".into(),
            param: "state".into(),
            bytes: 512,
            sha256: "digest".into(),
        }
        .receipt();
        assert_eq!(program["state_bytes"], 512);
        assert_eq!(applied["sha256"], "digest");
        for reply in [program, applied, stamp.receipt()] {
            assert_eq!(reply["revision"], inner.revision);
            assert_eq!(reply["content_epoch"], inner.content_epoch);
            assert!(reply.to_string().len() < 512);
            for key in [
                "project",
                "snapshot",
                "dsl_source",
                "authored",
                "edit_patch",
            ] {
                assert!(reply.get(key).is_none());
            }
        }
    }

    #[test]
    fn compact_mixer_reply_preserves_domain_edit_change_facts_and_snapshot_view() {
        let legacy = state_with_score();
        let compact = state_with_score();
        let mut old = legacy.lock_inner();
        let before = old.project.clone();
        commands::update_track_mix_inner(&mut old, 0, Some(-7.0), Some(0.25)).unwrap();
        let full = serde_json::to_value(snapshot(&old)).unwrap();
        let mut new = compact.lock_inner();
        let receipt = serde_json::to_value(
            apply_receipt(
                &mut new,
                &TracksMixArgs {
                    index: 0,
                    volume_db: Some(-7.0),
                    pan: Some(0.25),
                },
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(old.project, new.project);
        assert_eq!(old.dsl_source, new.dsl_source);
        let change = super::super::describe_edit(&before, &new.project);
        assert!(change.is_some());
        assert_eq!(change, super::super::describe_edit(&before, &old.project));
        assert_eq!(full["project"], serde_json::to_value(&new.project).unwrap());
        assert_eq!(full["dsl_source"], new.dsl_source.as_str());
        assert_eq!(receipt["revision"], full["revision"]);
        assert_eq!(receipt["dirty"], full["dirty"]);
        assert_eq!(receipt["track_count"], full["track_count"]);
        assert_eq!(receipt["applied"], true);
        assert_eq!(
            receipt["track"],
            json!({"index":0,"name":"lead","volume_db":-7.0,"pan":0.25})
        );
        assert!(receipt.get("project").is_none());
        assert!(receipt.get("dsl_source").is_none());
        assert!(receipt.to_string().len() < 256);
        assert!(crate::ai::agent_loop::host::publishes_revision(&Ok(
            crate::ai::agent_loop::Dispatched {
                value: receipt,
                changes: change,
                written: None,
                clip_edit: None,
            }
        )));
    }

    #[test]
    fn invalid_mixer_receipt_is_atomic() {
        for args in [
            TracksMixArgs {
                index: 2,
                volume_db: Some(-7.0),
                pan: None,
            },
            TracksMixArgs {
                index: 0,
                volume_db: Some(f64::NAN),
                pan: None,
            },
            TracksMixArgs {
                index: 0,
                volume_db: None,
                pan: Some(2.0),
            },
        ] {
            let state = state_with_score();
            let mut inner = state.lock_inner();
            let before = serde_json::to_value(snapshot(&inner)).unwrap();
            assert!(apply_receipt(&mut inner, &args).is_err());
            assert_eq!(serde_json::to_value(snapshot(&inner)).unwrap(), before);
        }
    }
}
