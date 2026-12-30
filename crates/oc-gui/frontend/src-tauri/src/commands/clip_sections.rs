//! Section boundaries and names use the same indexed declaration edits as the session.
use super::{
    clip_reply::EditReply,
    clip_scoped::{self, Base},
};
use crate::state::{
    AppState,
    clip_document::{Candidate, Issue, splice},
};
use oc_dsl::{
    authored::{self, FormOwner, ProjectRange, Section},
    position::{Position, PositionContext},
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipSectionRequest {
    base: Base,
    action: SectionAction,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Edge {
    Start,
    End,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum SectionAction {
    Add {
        name: String,
        start: String,
        end: String,
    },
    Rename {
        index: usize,
        name: String,
    },
    Resize {
        index: usize,
        edge: Edge,
        position: String,
    },
    Remove {
        index: usize,
    },
}

#[tauri::command]
pub async fn clip_edit_sections(
    request: ClipSectionRequest,
    state: tauri::State<'_, AppState>,
) -> Result<EditReply, Issue> {
    edit_sections(&state, request).await
}

async fn edit_sections(state: &AppState, request: ClipSectionRequest) -> Result<EditReply, Issue> {
    use SectionAction::*;
    let label = match &request.action {
        Add { .. } => "Add section",
        Rename { .. } => "Rename section",
        Resize { .. } => "Resize section",
        Remove { .. } => "Remove section",
    };
    clip_scoped::edit_staged(
        state,
        request.base,
        label,
        move |project, session, source, _| {
            let prior = session.and_then(|s| s.readback(source));
            let position = |text: &str| {
                Position::parse(text, PositionContext::Project, Some(&project.properties()))
                    .map_err(|e| Issue::refusal("clip.position", e.to_string()))
            };
            let checked_name = |text: &str, except: Option<usize>| {
                let name = text.trim();
                if name.is_empty() || name.chars().any(char::is_control) {
                    return Err(Issue::refusal("clip.section_name", "Enter a section name."));
                }
                if project
                    .sections
                    .iter()
                    .enumerate()
                    .any(|(i, s)| Some(i) != except && s.name == name)
                {
                    return Err(Issue::refusal(
                        "clip.section_exists",
                        "A section already has that name.",
                    ));
                }
                Ok(name.to_owned())
            };
            let section_range = |index| {
                prior
                    .and_then(|r| r.form_range(FormOwner::Section(index)))
                    .ok_or_else(clip_scoped::target)
            };
            let fields = |index| {
                let range = section_range(index)?;
                let tree = authored::scan_source(&source[range.clone()]).map_err(Issue::from)?;
                let tokens = tree
                    .blocks
                    .first()
                    .and_then(|l| l.section_fields())
                    .ok_or_else(clip_scoped::target)?;
                let section = project
                    .sections
                    .get(index)
                    .ok_or_else(clip_scoped::target)?;
                Ok::<_, Issue>((
                    section,
                    tokens.map(|t| range.start + t.start..range.start + t.end),
                ))
            };
            let patch = match request.action {
                Add { name, start, end } => {
                    let section = Section {
                        name: checked_name(&name, None)?,
                        pass: ProjectRange {
                            start: position(&start)?,
                            end: position(&end)?,
                        },
                        label: None,
                    };
                    let mut block = String::new();
                    let newline = splice::newline(source);
                    if !source.is_empty() && !source.ends_with('\n') {
                        block.push_str(newline);
                    }
                    splice::append_canonical_block(
                        &mut block,
                        &authored::serialize_section_header(&section),
                        newline,
                    )?;
                    (source.len()..source.len(), block)
                }
                Remove { index } => (section_range(index)?, String::new()),
                Rename { index, name } => {
                    let (section, [token, _, _]) = fields(index)?;
                    let name = checked_name(&name, Some(index))?;
                    if name == section.name {
                        return Ok(None);
                    }
                    (token, oc_dsl::address::format_address_name(&name))
                }
                Resize {
                    index,
                    edge,
                    position: at,
                } => {
                    let (section, [_, start, end]) = fields(index)?;
                    let (token, old) = match edge {
                        Edge::Start => (start, &section.pass.start),
                        Edge::End => (end, &section.pass.end),
                    };
                    let value = position(&at)?;
                    if &value == old {
                        return Ok(None);
                    }
                    (token, authored::serialize_project_position(&value))
                }
            };
            let (readback, ranges) =
                splice::batch_readback_with_ranges(source, prior, vec![patch], |_, _| {})?;
            let mut candidate = match readback {
                splice::BatchReadback::Indexed(reader) => {
                    Candidate::read_replacement(reader, &project, session.map(|s| &**s), |_| {
                        Ok(Vec::new())
                    })
                }
                splice::BatchReadback::Text(text) => {
                    Candidate::parse_batch(text, &project, |_| Ok(Vec::new()))
                }
            }?;
            candidate.retain_structural_ranges(prior, ranges);
            Ok(Some(candidate))
        },
        |_| Ok(()),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::install_clip_project;

    #[tokio::test]
    async fn sections_preserve_labels_comments_and_identity_across_undo() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new();
        let original = "@project \"Intro\"\r\n@section A [1:1 - 8/1q] // cue\r\n  label: \"First\" // keep\r\n@track Keys\r\n";
        {
            let mut inner = state.lock_inner();
            inner.audio.set_automatic_preload(false);
            let mut candidate = Candidate::parse(original.into()).unwrap();
            candidate.document.project.tracks[0].make_mut().id = authored::TrackId(900);
            install_clip_project(&mut inner, dir.path().join("Sheet.ocp"), candidate, true)
                .unwrap();
        }
        let request = |action| ClipSectionRequest {
            base: Base::capture(&state.lock_inner()),
            action,
        };
        use SectionAction::*;
        let stale = request(Remove { index: 0 });
        edit_sections(
            &state,
            request(Rename {
                index: 0,
                name: "Part A".into(),
            }),
        )
        .await
        .unwrap();
        assert!(
            state
                .lock_inner()
                .dsl_source
                .contains(r#"@section "Part A" [1:1 - 8/1q]"#)
        );
        assert!(edit_sections(&state, stale).await.is_err());
        for action in [
            Resize {
                index: 0,
                edge: Edge::End,
                position: "1:1".into(),
            },
            Add {
                name: "Part A".into(),
                start: "2:1".into(),
                end: "3:1".into(),
            },
        ] {
            assert!(edit_sections(&state, request(action)).await.is_err());
        }
        assert_eq!(state.lock_inner().undo.applied_level(), 1);
        edit_sections(
            &state,
            request(Resize {
                index: 0,
                edge: Edge::Start,
                position: "1/3q".into(),
            }),
        )
        .await
        .unwrap();
        edit_sections(
            &state,
            request(Add {
                name: "B".into(),
                start: "3:1".into(),
                end: "4:1".into(),
            }),
        )
        .await
        .unwrap();
        edit_sections(&state, request(Remove { index: 1 }))
            .await
            .unwrap();
        let mut inner = state.lock_inner();
        assert!(
            inner
                .dsl_source
                .contains("8/1q] // cue\r\n  label: \"First\" // keep\r\n@track Keys")
        );
        let p = &inner.authored.as_ref().unwrap().project;
        assert_eq!(p.tracks[0].id, authored::TrackId(900));
        assert_eq!(p.sections.len(), 1);
        assert_eq!(p.sections[0].name, "Part A");
        assert_eq!(
            p.sections[0]
                .pass
                .start
                .resolve_musical_exact(None)
                .unwrap()
                .to_string(),
            "1/3"
        );
        assert_eq!(inner.undo.applied_level(), 4);
        for _ in 0..4 {
            inner.undo_step().unwrap();
        }
        assert_eq!(inner.dsl_source.as_str(), original);
        inner.redo_step().unwrap();
        assert!(inner.dsl_source.contains("\"Part A\""));
    }
}
