//! Integration cases share one binary; use `cargo test -p oc-dsl --test all -- <filter>`.

#[path = "parse.rs"]
mod parse;

#[path = "semantics.rs"]
mod semantics;

#[path = "search.rs"]
mod search;

#[path = "source_map.rs"]
mod source_map;

#[path = "suite/effect_strings.rs"]
mod effect_strings;

#[path = "suite/controllers.rs"]
mod controllers;

#[path = "suite/midi_routes.rs"]
mod midi_routes;

#[path = "suite/positions.rs"]
mod positions;

#[path = "suite/block_form_project.rs"]
mod block_form_project;

#[path = "suite/block_form_sections.rs"]
mod block_form_sections;

#[path = "suite/block_form_presets.rs"]
mod block_form_presets;

#[path = "suite/block_form_effects.rs"]
mod block_form_effects;

#[path = "suite/block_form_tracks.rs"]
mod block_form_tracks;

#[path = "suite/block_form_clips.rs"]
mod block_form_clips;

#[path = "suite/block_form_controls.rs"]
mod block_form_controls;

#[path = "suite/block_form_tuning.rs"]
mod block_form_tuning;

#[path = "suite/block_form_bus_master.rs"]
mod block_form_bus_master;

#[path = "suite/block_form_distinctions.rs"]
mod block_form_distinctions;

#[path = "suite/corpus.rs"]
mod corpus;

#[path = "suite/authored.rs"]
mod authored;

#[path = "suite/authored_edits.rs"]
mod authored_edits;

#[path = "suite/authored_bounds.rs"]
mod authored_bounds;

#[path = "suite/clip_dormant.rs"]
mod clip_dormant;

#[path = "suite/clip_lowering.rs"]
mod clip_lowering;

#[path = "suite/clip_mapping.rs"]
mod clip_mapping;

#[path = "suite/clip_ops.rs"]
mod clip_ops;

#[path = "suite/clip_trim.rs"]
mod clip_trim;

#[path = "suite/clip_preview.rs"]
mod clip_preview;

#[path = "suite/routing_resolution.rs"]
mod routing_resolution;

#[path = "suite/validate_authored.rs"]
mod validate_authored;

#[path = "suite/source_identity.rs"]
mod source_identity;

#[path = "suite/clip_performance_timing.rs"]
mod clip_performance_timing;

#[path = "suite/incremental_parity.rs"]
mod incremental_parity;
