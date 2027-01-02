//! Stage synth parameter edits against the selected authored preset.
use super::{ClipDocument, Issue, missing};
use crate::commands::{MacroLearnResult, macro_learn_preset_params, randomized_preset_params};
use oc_dsl::{
    address::ParameterIdentity,
    authored::{Value, scan_source, serialize_preset_params},
};
use std::ops::Range;

type Patches = Vec<(Range<usize>, String)>;

pub(in crate::agent_tools::clips) fn randomize(
    document: &ClipDocument,
    source: &str,
    index: usize,
    seed: u64,
) -> Result<Patches, Issue> {
    let preset = document.project.presets.get(index).ok_or_else(missing)?;
    let params = randomized_preset_params(preset, seed)?;
    Ok(if params == preset.params {
        Vec::new()
    } else {
        vec![parameter_patch(document, source, index, &params)?]
    })
}

pub(in crate::agent_tools::clips) fn macro_learn(
    document: &ClipDocument,
    source: &str,
    index: usize,
    macro_index: usize,
    control: &str,
    root: Option<&std::path::Path>,
) -> Result<(Patches, MacroLearnResult), Issue> {
    let preset = document.project.presets.get(index).ok_or_else(missing)?;
    let learned = macro_learn_preset_params(preset, macro_index, control, root)?;
    let patches = match learned.params {
        Some(params) => vec![parameter_patch(document, source, index, &params)?],
        None => Vec::new(),
    };
    Ok((patches, learned.result))
}

fn parameter_patch(
    document: &ClipDocument,
    source: &str,
    index: usize,
    params: &[(ParameterIdentity, Value)],
) -> Result<(Range<usize>, String), Issue> {
    let reader = document
        .session
        .as_ref()
        .and_then(|session| session.readback(source))
        .ok_or_else(missing)?;
    let local = reader.project().presets.get(index).ok_or_else(missing)?;
    let live = document.project.presets.get(index).ok_or_else(missing)?;
    if local.name != live.name {
        return Err(missing());
    }
    let bytes = reader.subtree_range(local.id.0).ok_or_else(missing)?;
    let fragment = &source[bytes.clone()];
    let tree = scan_source(fragment)?;
    let [line] = tree.blocks.as_slice() else {
        return Err(missing());
    };
    let value = serialize_preset_params(&document.project, params)?;
    if let Some(range) = line.property_range("params") {
        return Ok((bytes.start + range.start..bytes.start + range.end, value));
    }

    // Insert after the physical header, including its comment. Preserve the
    // existing body indentation and the header's original line terminator.
    let end = bytes.start + line.span.end();
    let at = source[end..]
        .find(['\r', '\n'])
        .map_or(source.len(), |relative| end + relative);
    let newline = match &source[at..] {
        tail if tail.starts_with("\r\n") => "\r\n",
        tail if tail.starts_with('\r') => "\r",
        "" if source[..bytes.start].ends_with("\r\n") => "\r\n",
        "" if source[..bytes.start].ends_with('\r') => "\r",
        _ => "\n",
    };
    let indent = line.children.first().map_or("  ", |child| {
        fragment[..child.span.start()]
            .rsplit(['\r', '\n'])
            .next()
            .unwrap_or_default()
    });
    Ok((at..at, format!("{newline}{indent}params: {value}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        commands::MacroLearnStatus,
        state::clip_document::{Candidate, splice::render_splices},
    };

    #[test]
    fn seeded_randomization_changes_only_the_selected_inline_parameter_map() {
        let source = concat!(
            "@preset \"Lead, high\" | source: builtin, plugin: \"builtin.open_synth\", ",
            "params: {filter.cutoff: 2kHz}, bend_range: 12 // lead\r\n",
            "  effects:\r\n",
            "    - compression: ratio=2:1 // insert\r\n",
            "@preset other | source: builtin, plugin: \"builtin.open_synth\" // keep\r\n",
        );
        let base = Candidate::parse(source.into()).unwrap();
        let document = &base.document;
        let apply = |seed| randomize(document, source, 0, seed).unwrap();
        let patches = apply(u64::MAX);
        assert_eq!(patches, apply(u64::MAX));
        let [(range, _)] = patches.as_slice() else {
            panic!("expected one parameter edit");
        };
        assert_eq!(&source[range.clone()], "{filter.cutoff: 2kHz}");
        let after = render_splices(source, patches).unwrap();
        let next = Candidate::parse_edit(after, &document.project).unwrap();
        let project = &next.document.project;
        assert_eq!(project.presets[0].id, document.project.presets[0].id);
        assert_eq!(
            project.presets[0].effects,
            document.project.presets[0].effects
        );
        assert_eq!(project.presets[1], document.project.presets[1]);
    }

    #[test]
    fn macro_learn_inserts_then_clears_a_route_with_comments_and_newlines_intact() {
        let source = concat!(
            "@preset lead | source: builtin, plugin: \"builtin.open_synth\" // lead\r\n",
            "    effects:\r\n",
            "      - compression: ratio=2:1 // insert\r\n",
        );
        let base = Candidate::parse(source.into()).unwrap();
        let (patches, bound) =
            macro_learn(&base.document, source, 0, 8, "filter.cutoff", None).unwrap();
        assert_eq!(bound.status, MacroLearnStatus::Bound);
        assert_eq!(bound.slot, Some(1));
        let after = render_splices(source, patches).unwrap();
        assert!(after.contains("// lead\r\n    params: {mod.1.source:"));
        assert!(after.ends_with("      - compression: ratio=2:1 // insert\r\n"));
        let next = Candidate::parse_edit(after.clone(), &base.document.project).unwrap();
        let (patches, unbound) =
            macro_learn(&next.document, &after, 0, 8, "filter.cutoff", None).unwrap();
        assert_eq!(unbound.status, MacroLearnStatus::Unbound);
        assert_eq!(unbound.slot, bound.slot);
        let cleared = render_splices(&after, patches).unwrap();
        assert_eq!(
            cleared,
            source.replace("    effects:", "    params: {}\r\n    effects:")
        );
    }

    #[test]
    fn macro_learn_reports_unsupported_controls_without_writing() {
        let source = "@preset lead | source: builtin, plugin: \"builtin.open_synth\"";
        let base = Candidate::parse(source.into()).unwrap();
        let (patches, result) = macro_learn(&base.document, source, 0, 1, "missing", None).unwrap();
        assert!(patches.is_empty());
        assert_eq!(result.status, MacroLearnStatus::Unsupported);
        assert!(matches!(
            macro_learn(&base.document, source, 0, 9, "filter.cutoff", None),
            Err(issue) if issue.code == "clip.invalid_param"
        ));
        assert!(randomize(&base.document, source, 1, 0).is_err());
    }
}
