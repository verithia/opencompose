//! Compare editor snapshots with an independent reopen of the same source.
use oc_dsl::{
    authored::*,
    source_map::{ByteSpan, SourceLimits, Utf16Position, Utf16Range},
};

fn range(doc: &Document<'_>, start: usize, end: usize) -> Utf16Range {
    doc.source
        .utf16_range(ByteSpan::checked(doc.source.text, start, end).unwrap())
        .unwrap()
}

pub(super) fn same_as_reopen(doc: &Document<'_>, text: &str) {
    let full = parse_document(text).unwrap();
    assert_eq!(doc.source.text, text);
    assert_eq!(serialize(&doc.project), serialize(&full.project));
    assert_eq!(
        serde_json::to_vec(&doc.project).unwrap(),
        serde_json::to_vec(&full.project).unwrap()
    );
    assert_eq!(doc.lines, full.lines);
    assert_eq!(validate(doc), validate(&full));
    assert_eq!(doc.warnings, full.warnings);
    assert_eq!(doc.source.comments, full.source.comments);
    fn lines(a: &[Line<'_>], b: &[Line<'_>]) {
        assert_eq!(a.len(), b.len());
        for (a, b) in a.iter().zip(b) {
            assert_eq!(a.span, b.span);
            assert_eq!(a.text, b.text);
            lines(&a.children, &b.children);
        }
    }
    lines(&doc.source.blocks, &full.source.blocks);
    for span in full
        .source
        .blocks
        .iter()
        .map(|line| line.span)
        .chain(full.lines.iter().copied())
        .chain(full.source.comments.iter().copied())
        .chain(full.warnings.iter().map(|w| w.span))
    {
        assert_eq!(
            doc.source.utf16_range(span).unwrap(),
            full.source.utf16_range(span).unwrap()
        );
    }
}

/// Exercise each declaration in the authored round-trip corpus, including
/// aliases and expressions whose spelling table has project-wide ownership.
pub(super) fn check_blocks(text: &str) {
    let session = EditSession::open(text, SourceLimits::default()).unwrap();
    let doc = session.document();
    for block in &doc.source.blocks {
        let at = block.span.end();
        let mut edited = text.to_owned();
        edited.insert_str(at, " // 🎵");
        let result = session.reparse(&edited, range(doc, at, at)).unwrap();
        same_as_reopen(result.document(), &edited);
        assert_eq!(
            serialize(&result.document().project),
            serialize(&doc.project)
        );
    }
}

const MIXED: &str = "// 🎵\r\n@project \"test\"\r\n  time_signature: 3/4\r\n@track t\r\n  clip: c [1:1 - 2:1], name: a, x2\r\n@clip c\r\n  - lead | preset: p\r\n    @1/129q C4 q // middle\r\n@preset p | source: builtin\r\n@group g | members: [a]\r\n@marker m @1.23456 // last";

#[test]
fn changed_length_keeps_ids_comments_warnings_and_later_edits_current() {
    let initial = EditSession::open(MIXED, SourceLimits::default()).unwrap();
    let mut snapshots = vec![MIXED.to_owned()];
    let edits = [
        ("1/129q C4", "2/259q F#4"),
        ("middle", "🎼\r\n    // extended"),
        ("x2", "x3"),
        ("[a]", "[a], link: [range]"),
        ("1.23456", "3"),
        ("2/259q F#4", "1q G5"),
        ("🎼\r\n    // extended", "short"),
    ];
    for (before, after) in edits {
        snapshots.push(snapshots.last().unwrap().replacen(before, after, 1));
    }
    let mut session = initial;
    for (text, (before, _)) in snapshots.iter().skip(1).zip(edits) {
        let doc = session.document();
        let at = doc.source.text.find(before).unwrap();
        let next = session
            .reparse(text, range(doc, at, at + before.len()))
            .unwrap();
        let changed = next.reparsed_block().expect("single declaration");
        assert!(changed.start() <= at && changed.end() > at);
        assert!(changed.end() - changed.start() < text.len());
        same_as_reopen(next.document(), text);
        let full = parse_document(text).unwrap();
        for (byte, _) in text.char_indices() {
            assert_eq!(range(next.document(), byte, byte), range(&full, byte, byte));
        }
        session = next;
    }
}

#[test]
fn semantic_findings_follow_edited_and_shifted_owners() {
    let original =
        "@track row\r\n  clip: lost [0 - 4]\r\n@clip c\r\n  - key | preset: absent\r\n    @0 C4 q";
    let longer = original.replace("lost", "missing_clip");
    let edited = longer.replace("absent", "missing_preset");
    let initial = EditSession::open(original, Default::default()).unwrap();
    let at = original.find("lost").unwrap();
    let first = initial
        .reparse(&longer, range(initial.document(), at, at + 4))
        .unwrap();
    let at = longer.find("absent").unwrap();
    let next = first
        .reparse(&edited, range(first.document(), at, at + 6))
        .unwrap();
    assert!(first.reparsed_block().is_some());
    assert!(next.reparsed_block().is_some());
    let broken = edited.replace("C4 q", "C4 0q");
    let at = edited.find("C4 q").unwrap();
    let error = next
        .reparse(&broken, range(next.document(), at, at + 4))
        .unwrap_err();
    assert_eq!(error, parse_document(&broken).unwrap_err());
    assert_eq!(error.subject.clip.as_deref(), Some("c"));
    assert_eq!(error.subject.entry.as_deref(), Some("key"));
    assert_eq!(error.span.text(&broken), Some("0q"));
    for (snapshot, text, clip, preset) in [
        (initial, original, "lost", "absent"),
        (first, &longer, "missing_clip", "absent"),
        (next, &edited, "missing_clip", "missing_preset"),
    ] {
        same_as_reopen(snapshot.document(), text);
        let findings = validate(snapshot.document());
        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0].code(), "authored.missing_clip");
        assert_eq!(
            findings[0].span.unwrap().text(text).unwrap(),
            format!("clip: {clip} [0 - 4]")
        );
        assert_eq!(findings[1].code(), "authored.missing_preset");
        assert_eq!(findings[1].span.unwrap().text(text), Some(preset));
    }
}

#[test]
fn structural_and_clock_changes_rebind_the_document_atomically() {
    let session = EditSession::open(MIXED, SourceLimits::default()).unwrap();
    for (old, new) in [
        ("3/4", "5/8"),
        ("C4 q", "C4 q\r\n    @2 E4 8th"),
        ("@clip c", "@clip renamed"),
        ("@preset p", "@bus room\r\n@preset p"),
        ("@clip c", "@clip x\r\n@clip c"),
        ("name: a", "name: other"),
        ("C4 q", "C4 0q"),
        ("last", "last\r\n@project"),
    ] {
        let text = MIXED.replacen(old, new, 1);
        let i = MIXED.find(old).unwrap();
        let actual = session.reparse(&text, range(session.document(), i, i + old.len()));
        match parse_document(&text) {
            Ok(_) => {
                let next = actual.unwrap();
                assert_eq!(next.reparsed_block(), None);
                same_as_reopen(next.document(), &text);
            }
            Err(e) => assert_eq!(actual.unwrap_err(), e),
        }
        same_as_reopen(session.document(), MIXED);
    }
    // Adding a wide length stays incremental; removing it falls back cleanly.
    let wide_text = MIXED.replacen("C4 q", "C4 1/1000q~1/1001q", 1);
    let wide_at = MIXED.find("C4 q").unwrap();
    let wide_session = session
        .reparse(&wide_text, range(session.document(), wide_at, wide_at + 4))
        .unwrap();
    assert!(wide_session.reparsed_block().is_some());
    same_as_reopen(wide_session.document(), &wide_text);
    let restored = wide_session
        .reparse(
            MIXED,
            range(
                wide_session.document(),
                wide_at,
                wide_at + "C4 1/1000q~1/1001q".len(),
            ),
        )
        .unwrap();
    assert_eq!(restored.reparsed_block(), None);
    same_as_reopen(restored.document(), MIXED);
    let stale = MIXED.replace("C4 q", "C4 0");
    let stale_start = MIXED.find("test").unwrap();
    let err = session
        .reparse(&stale, range(session.document(), stale_start, stale_start))
        .unwrap_err();
    assert_eq!(err, parse_document(&stale).unwrap_err());
}

#[test]
fn utf16_rejects_split_surrogates_reversed_or_outside_offsets() {
    let session = EditSession::open(MIXED, SourceLimits::default()).unwrap();
    let at = |line, character| Utf16Position { line, character };
    for (start, end, byte) in [
        (at(0, 4), at(0, 5), 3),
        (at(0, 0), at(0, 4), 3),
        (at(0, 5), at(0, 3), 3),
        (at(0, 6), at(0, 6), 7),
        (at(u32::MAX, 0), at(u32::MAX, 0), MIXED.len()),
    ] {
        let err = session
            .reparse(MIXED, Utf16Range { start, end })
            .unwrap_err();
        assert_eq!(err.kind, DiagnosticKind::InvalidUtf16);
        assert_eq!(err.code(), "authored.invalid_utf16");
        assert_eq!(err.category(), validation::Category::Syntax);
        assert_eq!(err.severity(), validation::Severity::Error);
        assert!(err.hint().contains("UTF-16"));
        assert_eq!(err.span, ByteSpan::checked(MIXED, byte, byte).unwrap());
    }
}

#[test]
fn changed_blocks_share_original_node_map_and_edge_budgets() {
    let limits = SourceLimits {
        max_map_entries: 3,
        max_parse_nodes: 3,
        max_index_entries: 4,
        ..Default::default()
    };
    let old = "@project\n@bus first | routes: [master,master]\n@bus second | routes: [master]";
    let session = EditSession::open(old, limits).unwrap();
    for add in [", color: 1", " // more", "\n\n\n", ", routes: [master]"] {
        let mut text = old.to_owned();
        text.push_str(add);
        let err = session
            .reparse(&text, range(session.document(), old.len(), old.len()))
            .unwrap_err();
        assert_eq!(err, parse_with_limits(&text, limits).unwrap_err());
    }
    let at = old.len() - 1;
    let mut text = old.to_owned();
    text.insert_str(at, ",master");
    let err = session
        .reparse(&text, range(session.document(), at, at))
        .unwrap_err();
    assert_eq!(err.kind, DiagnosticKind::Limit);
    assert_eq!(err, parse_with_limits(&text, limits).unwrap_err());
}

#[test]
fn crlf_on_a_sparse_checkpoint_uses_the_line_end_before_cr() {
    let old = format!("@project\n//{}\r\n@track t", "x".repeat(61));
    let session = EditSession::open(&old, Default::default()).unwrap();
    let byte = old.find('\r').unwrap();
    let mut text = old.clone();
    text.insert_str(byte, " 🎵");
    let next = session
        .reparse(&text, range(session.document(), byte, byte))
        .unwrap();
    assert!(next.reparsed_block().is_some());
    same_as_reopen(next.document(), &text);
}

#[test]
fn incremental_hints_share_the_whole_document_budget() {
    let mut text = String::from("@marker m @1\n@clip c\n  - lead | preset: p\n");
    text.push_str(&"    @0 C4 1/129q\n".repeat(MAX_AUTHORING_WARNINGS));
    let session = EditSession::open(&text, Default::default()).unwrap();
    let at = text.find("@1\n").unwrap() + 2;
    let mut changed = text.clone();
    changed.insert_str(at, ".23456");
    let added = session
        .reparse(&changed, range(session.document(), at, at))
        .unwrap();
    same_as_reopen(added.document(), &changed);
    let summary = added.document().warnings.last().unwrap();
    assert_eq!(summary.kind, oc_dsl::ParseWarningKind::Omitted { count: 2 });
    assert_eq!(
        summary.span.start(),
        changed
            .match_indices("1/129q")
            .nth(MAX_AUTHORING_WARNINGS - 2)
            .unwrap()
            .0
    );
    let restored = added
        .reparse(&text, range(added.document(), at, at + 6))
        .unwrap();
    same_as_reopen(restored.document(), &text);
    assert_eq!(restored.document().warnings, session.document().warnings);
    assert_eq!(
        restored.document().warnings.last().unwrap().kind,
        oc_dsl::ParseWarningKind::UnitDenominator
    );
    assert_eq!(session.document().warnings.len(), MAX_AUTHORING_WARNINGS);
}

#[test]
fn reusing_checked_blocks_does_not_mask_errors_in_both_directions() {
    let first = EditSession::open(MIXED, Default::default()).unwrap();
    let at = MIXED.find("test").unwrap();
    let changed = MIXED.replacen("test", "Early 🎵 edit", 1);
    let session = first
        .reparse(&changed, range(first.document(), at, at + 4))
        .unwrap();
    assert!(session.reparsed_block().is_some());
    let at = changed.find("C4 q").unwrap();
    let broken = changed.replacen("C4 q", "C4 0q", 1);
    let err = session
        .reparse(&broken, range(session.document(), at, at + 4))
        .unwrap_err();
    assert_eq!(err, parse_document(&broken).unwrap_err());
    assert_eq!(err.span.text(&broken), Some("0q"));
    let repaired = changed.replacen("C4 q", "G3 8th", 1);
    let next = session
        .reparse(&repaired, range(session.document(), at, at + 4))
        .unwrap();
    assert!(next.reparsed_block().is_some());
    same_as_reopen(next.document(), &repaired);
}

#[test]
fn meter_equivalent_in_four_four_can_change_elapsed_pass_lengths() {
    let old = "@project\n  tempo: 120\n    @2:1 90\n  time_signature: 3/4\n@clip c | length: 4q\n@track t\n  clip: c [0s - 2s], x2";
    let session = EditSession::open(old, Default::default()).unwrap();
    let at = old.find("2:1").unwrap();
    let text = old.replacen("2:1", "4q", 1);
    let changed = session
        .reparse(&text, range(session.document(), at, at + 3))
        .unwrap();
    assert_ne!(
        session.document().project.tracks[0].placements[0].loop_length,
        changed.document().project.tracks[0].placements[0].loop_length
    );
    same_as_reopen(changed.document(), &text);
}

#[test]
fn changing_line_breaks_never_extends_an_inline_comment() {
    let old = "@project // 🎵\r\n@track take\r\n  clip: c [0 - 1]";
    let short = old.replacen("\r\n", "\r", 1);
    let prior = EditSession::open(old, Default::default()).unwrap();
    let at = old.find('\r').unwrap();
    let changed = prior
        .reparse(&short, range(prior.document(), at, at + 2))
        .unwrap();
    assert!(changed.reparsed_block().is_some());
    same_as_reopen(changed.document(), &short);
    assert_eq!(changed.document().project.tracks.len(), 1);
    assert_eq!(
        changed.document().source.comments[0].text(&short),
        Some("// 🎵")
    );
    let back = changed
        .reparse(old, range(changed.document(), at, at + 1))
        .unwrap();
    assert!(back.reparsed_block().is_some());
    same_as_reopen(back.document(), old);
    same_as_reopen(prior.document(), old);
    let bad = "// 🎵\r@track bad\r  clip: c [0 - 1], loop: invalid";
    let err = parse_document(bad).unwrap_err();
    assert_eq!(err.kind, DiagnosticKind::Loop);
    assert_eq!(err.span.text(bad), Some("invalid"));
}

fn stable_within_budget(doc: &Document<'_>, total: usize) {
    let text = serialize(&doc.project);
    let reopened = parse_document(&text).unwrap();
    assert_eq!(doc.project, reopened.project);
    assert_eq!(serialize(&reopened.project), text);
    assert_eq!(reopened.warnings.len(), MAX_AUTHORING_WARNINGS);
    let count = total - (MAX_AUTHORING_WARNINGS - 1);
    assert_eq!(
        reopened.warnings.last().unwrap().kind,
        oc_dsl::ParseWarningKind::Omitted { count }
    );
}

#[test]
fn canonical_fractions_reopen_after_editing_a_large_tuplet_score() {
    let mut text = String::from("@clip c\n  - lead | preset: p\n");
    let note = "    @0 C4 q129:1\n";
    text.push_str(&note.repeat(MAX_DIAGNOSTICS));
    let initial = EditSession::open(&text, Default::default()).unwrap();
    let added = format!("{text}{note}");
    let changed = initial
        .reparse(&added, range(initial.document(), text.len(), text.len()))
        .unwrap();
    let back = changed
        .reparse(&text, range(changed.document(), text.len(), added.len()))
        .unwrap();
    for (snapshot, total) in [
        (changed, MAX_DIAGNOSTICS + 1),
        (initial, MAX_DIAGNOSTICS),
        (back, MAX_DIAGNOSTICS),
    ] {
        assert!(snapshot.document().warnings.is_empty());
        stable_within_budget(snapshot.document(), total);
    }
}

#[test]
fn canonical_hints_leave_room_for_a_located_semantic_warning() {
    let mut text =
        String::from("@preset p | source: builtin\n@clip c | length: 2q\n  - lead | preset: p\n");
    text.push_str(&"    @2 C4 q129:1\n".repeat(MAX_DIAGNOSTICS + 1));
    let doc = parse_document(&text).unwrap();
    assert!(doc.warnings.is_empty());
    let saved = serialize(&doc.project);
    let reopened = parse_document(&saved).unwrap();
    assert_eq!(serialize(&reopened.project), saved);
    assert_eq!(reopened.warnings.len(), MAX_AUTHORING_WARNINGS);
    let summary = reopened.warnings.last().unwrap();
    assert_eq!(
        summary.kind,
        oc_dsl::ParseWarningKind::Omitted {
            count: MAX_DIAGNOSTICS - MAX_AUTHORING_WARNINGS + 2
        }
    );
    assert_eq!(summary.span.text(&saved), Some("1/129q"));
    for source in [&doc, &reopened] {
        let findings = validate(source);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].code(), "authored.short_length");
        assert_eq!(findings[0].severity(), validation::Severity::Warning);
        assert_eq!(
            findings[0].span.unwrap().text(source.source.text),
            Some("2q")
        );
    }
}

#[test]
fn semantic_overflow_after_summarized_hints_locates_the_first_excess() {
    use std::fmt::Write;
    let mut text = String::from("@preset p | source: builtin\n@clip c\n  - lead | preset: p\n");
    text.push_str(&"    @0 C4 1/129q\n".repeat(MAX_AUTHORING_WARNINGS + 1));
    text.push_str("@track row\n");
    for i in 0..MAX_DIAGNOSTICS - MAX_AUTHORING_WARNINGS {
        writeln!(text, "  clip: missing{i} [0 - 1]").unwrap();
    }
    let doc = parse_document(&text).unwrap();
    let findings = validate(&doc);
    assert_eq!(findings.len() + doc.warnings.len(), MAX_DIAGNOSTICS);
    assert!(findings.iter().all(|f| f.code() == "authored.missing_clip"));
    let extra = "clip: excess [0 - 1]";
    let changed = format!("{text}  {extra}");
    let full = parse_document(&changed).unwrap();
    let findings = validate(&full);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].code(), "authored.limit");
    assert_eq!(findings[0].span.unwrap().text(&changed), Some(extra));
}

#[test]
fn normalized_lengths_summarize_new_hints_on_reopen() {
    let mut prefix = String::new();
    for i in 0..MAX_DIAGNOSTICS {
        use std::fmt::Write;
        writeln!(prefix, "@marker m{i} @1.23456").unwrap();
    }
    for (body, extra) in [
        (
            "@clip c\n  - lead | preset: p\n    @0 rest q./127\n    @3/254q C4 q/125~q/127",
            3,
        ),
        (
            "@clip c | length: q/125+q/127\n@track t\n  clip: c [0 - 1], offset: q/125+q/127",
            2,
        ),
        (
            "@clip c | automation: master.vol, mode: lfo, period: q/125+q/127\n  @1 30%",
            1,
        ),
        ("@marker m @1/128th", 1),
        (
            "@project\n  tempo: 120\n@track t\n  clip: c [0s - 0.001s], x1",
            1,
        ),
    ] {
        let text = format!("{prefix}{body}");
        let doc = parse_document(&text).unwrap();
        assert_eq!(doc.warnings.len(), MAX_AUTHORING_WARNINGS);
        stable_within_budget(&doc, MAX_DIAGNOSTICS + extra);
    }
}

#[test]
fn inline_collections_are_charged_before_the_excess_member() {
    let limits = SourceLimits {
        max_parse_nodes: 4,
        ..Default::default()
    };
    let clip = "@clip c\n  - drums | preset: kit\n    @0 ";
    for body in ["C4 q", "k q", "[k k k k] q", "[C4 D4 E4 F4] q"] {
        assert!(parse_with_limits(&format!("{clip}{body}"), limits).is_ok());
    }
    for (source, excess) in [
        (format!("{clip}[k k k k k] q"), "k"),
        (format!("{clip}[C4 D4 E4 F4 A4] q"), "A4"),
        (format!("{clip}[k k] q expression={{a:1,b:2,c:3}}"), "c:3"),
        (
            format!("{clip}k q expression={{a:1,b:2,c:3,d:4,e:5}}"),
            "e:5",
        ),
        (
            "@preset p | source: builtin, params: {a:1,b:2,c:3,d:4,e:5}".to_owned(),
            "e:5",
        ),
        (
            "@bus b\n  effects:\n    - gain: a=1,b=2,c=3,d=4,e=5".to_owned(),
            "e=5",
        ),
        (
            "@preset p | source: builtin, params: {a.b.c.d.e:1}".to_owned(),
            "e",
        ),
        (
            "@clip c | automation: preset(p).a.b.c.d.e\n  @0 10%".to_owned(),
            "e",
        ),
    ] {
        let err = parse_with_limits(&source, limits).unwrap_err();
        assert_eq!(err.kind, DiagnosticKind::Limit, "{source}");
        assert_eq!(err.span.text(&source), Some(excess));
        if source.ends_with("k] q") {
            assert_eq!(err.span.start(), source.rfind("k]").unwrap());
        }
    }
}

#[test]
fn incremental_chord_budget_reserves_members_in_other_blocks() {
    let limits = SourceLimits {
        max_parse_nodes: 6,
        ..Default::default()
    };
    let source = "@clip a\n  - d | preset: k\n    @0 [one two]\n@clip b\n  - d | preset: k\n    @0 [three four five]";
    let session = EditSession::open(source, limits).unwrap();
    let at = source.find("two]").unwrap() + 3;
    let valid = source.replace("two]", "two six]");
    let filled = session
        .reparse(&valid, range(session.document(), at, at))
        .unwrap();
    assert!(filled.reparsed_block().is_some());
    same_as_reopen(filled.document(), &valid);
    for word in ["six", "five"] {
        let at = valid.find(word).unwrap() + word.len();
        let mut changed = valid.clone();
        changed.insert_str(at, " excess");
        let err = filled
            .reparse(&changed, range(filled.document(), at, at))
            .unwrap_err();
        assert_eq!(err, parse_with_limits(&changed, limits).unwrap_err());
        assert_eq!(err.kind, DiagnosticKind::Limit);
        assert_eq!(
            err.span.text(&changed),
            Some(if word == "six" { "five" } else { "excess" })
        );
    }
    // Remove one member from the second declaration and spend it in
    // the first. The second no longer owns the space it just released.
    let at = valid.find(" five").unwrap();
    let short = valid.replace(" five", "");
    let freed = filled
        .reparse(&short, range(filled.document(), at, at + 5))
        .unwrap();
    let at = short.find("six]").unwrap() + 3;
    let moved = short.replace("six]", "six seven]");
    let reused = freed
        .reparse(&moved, range(freed.document(), at, at))
        .unwrap();
    assert!(freed.reparsed_block().is_some() && reused.reparsed_block().is_some());
    same_as_reopen(reused.document(), &moved);
    let at = moved.find("four]").unwrap() + 4;
    let excess = moved.replace("four]", "four five]");
    let err = reused
        .reparse(&excess, range(reused.document(), at, at))
        .unwrap_err();
    assert_eq!(err, parse_with_limits(&excess, limits).unwrap_err());
    assert_eq!(err.span.text(&excess), Some("five"));
    same_as_reopen(session.document(), source);
    same_as_reopen(filled.document(), &valid);
}
