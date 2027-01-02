//! Native instruments and sample playback: OpenSynth, the preset importer, the
//! sampler and the performance scheduler.
//!
//! The implementation lives in `oc-synth-core`, `oc-synth-fx` and
//! `oc-synth-import`; this crate keeps the long-standing module paths stable.

pub mod audio_region;
pub mod drumkit;
pub mod native_performance;
pub mod performance;

pub mod synth {
    //! OpenSynth engine surface.

    pub use oc_synth_core::synth::*;
    pub use oc_synth_import::{
        PROJECT_ASSET_KEYS, ProjectPatchAssets, anchor_project_patch_assets,
        apply_project_patch_params, has_relative_project_patch_assets, is_project_asset_key,
        load_project_patch, load_project_patch_assets, load_project_patch_assets_with_evidence,
        load_project_patch_with_fx_rack, project_patch_asset_paths, project_patch_assets,
        validate_project_mpe_params,
    };

    pub mod foreign_preset {
        //! Foreign preset import.

        pub use oc_synth_import::foreign_preset::*;
    }
}

pub use oc_synth_core::midi_event::{MidiEvent, MidiMessage};
pub use oc_synth_core::{midi_event, note_pitch_curve, sampler};
