use super::*;

#[test]
fn poisoned_document_read_recovers_for_the_next_completion() {
    let source = "@preset p | source: ";
    let documents: Mutex<HashMap<String, DocumentState>> = Mutex::new(HashMap::from([(
        "file:///test.ocp".into(),
        DocumentState {
            source: source.into(),
            project: None,
            errors: Vec::new(),
        },
    )]));
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let guard = lock_documents(&documents);
            assert_eq!(guard["file:///test.ocp"].source, source);
            panic!("simulate a document reader panic");
        });
        assert!(reader.join().is_err());
    });
    assert!(documents.is_poisoned());
    {
        let guard = lock_documents(&documents);
        let document = &guard["file:///test.ocp"];
        let items = completion::complete(
            &document.source,
            &document.project,
            Position::new(0, source.encode_utf16().count() as u32),
        );
        assert!(items.iter().any(|item| item.label == "soundfont"));
    }
    assert!(!documents.is_poisoned());
    assert_eq!(lock_documents(&documents).len(), 1);
}

#[test]
fn advertises_utf16_and_push_diagnostics_only() {
    let capabilities = server_capabilities();
    assert_eq!(
        capabilities.position_encoding,
        Some(PositionEncodingKind::UTF16)
    );
    assert!(capabilities.diagnostic_provider.is_none());
    assert!(capabilities.completion_provider.is_some());
    assert!(capabilities.hover_provider.is_some());
}

#[test]
fn unicode_completion_does_not_poison_the_document_lock() {
    let source = "@preset \"中😀\" | source: ";
    let document = Mutex::new(source);
    {
        let source = document.lock().unwrap();
        let end = source.encode_utf16().count() as u32;
        let items = completion::complete(&source, &None, Position::new(0, end));
        assert!(items.iter().any(|item| item.label == "soundfont"));
        for character in 0..=end + 1 {
            completion::complete(&source, &None, Position::new(0, character));
            hover::hover_info(&source, &None, Position::new(0, character));
        }
        assert!(completion::complete(&source, &None, Position::new(0, 11)).is_empty());
        assert!(completion::complete(&source, &None, Position::new(u32::MAX, 0)).is_empty());
        assert!(hover::hover_info(&source, &None, Position::new(u32::MAX, 0)).is_none());
    }
    assert!(document.lock().is_ok());
}

#[test]
fn unicode_hover_resolves_the_token_after_multibyte_text() {
    let source = "@project \"中😀\" | tempo: 120";
    let character = source[..source.find("tempo").unwrap()]
        .encode_utf16()
        .count() as u32;
    let hover = hover::hover_info(source, &None, Position::new(0, character)).unwrap();
    let HoverContents::Markup(contents) = hover.contents else {
        panic!("expected markdown");
    };
    assert!(contents.value.starts_with("**tempo:**"));
    assert!(hover::hover_info(source, &None, Position::new(0, u32::MAX)).is_none());
    assert!(!completion::complete("@project\n", &None, Position::new(1, 0)).is_empty());
}

#[test]
fn syntax_diagnostic_columns_are_utf16_and_stay_within_the_line() {
    let source = "@project \"中😀\" ]\n";
    let (project, diagnostics) = diagnostics::parse_and_diagnose(source);
    assert!(project.is_none());
    assert_eq!(diagnostics.len(), 1);
    let start = source[..source.find(']').unwrap()].encode_utf16().count() as u32;
    assert_eq!(
        diagnostics[0].range,
        Range::new(Position::new(0, start), Position::new(0, start + 1))
    );
}

#[test]
fn lsp_admission_failure_keeps_a_nonempty_span_and_publishes_no_ast() {
    let limits = oc_dsl::source_map::SourceLimits {
        max_map_entries: 0,
        ..Default::default()
    };
    let (project, errors) = diagnostics::parse_with_limits("@project\n", limits);
    assert!(project.is_none());
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].location, diagnostics::LocationStatus::Located);
    let expected = oc_dsl::authored::parse_with_limits("@project\n", limits)
        .err()
        .unwrap();
    assert_eq!(
        errors[0].range.start,
        position::location("@project\n", expected.span.start()).unwrap()
    );
    assert_eq!(
        errors[0].range.end,
        position::location("@project\n", expected.span.end()).unwrap()
    );
    let published = protocol_diagnostic(&errors[0], None);
    assert_eq!(
        published.code,
        Some(NumberOrString::String("authored.limit".into()))
    );
    let data = published.data.unwrap();
    assert_eq!(data["source_location"], "located");
    assert_eq!(data["category"], "capacity");
}

#[tokio::test]
async fn document_update_never_caches_byte_rejected_text_or_keeps_its_old_ast() {
    let (service, _socket) = LspService::new(Backend::new);
    let backend = service.inner();
    // An opaque cache key skips publication to an unconnected protocol client.
    let uri = "test-document";
    let small = "@project\n";
    let limits = oc_dsl::source_map::SourceLimits {
        document: oc_dsl::diff::compressed::CodecLimits {
            max_encoded_bytes: 32,
            max_decoded_bytes: 32,
        },
        ..Default::default()
    };
    backend
        .update_document_with_limits(uri, small, limits)
        .await;
    assert!(
        lock_documents(&backend.documents).cache[uri]
            .project
            .is_some()
    );
    let too_large = format!("@project \"{}\"\n", "x".repeat(40));
    let analysis = diagnostics::analyze_with_limits(&too_large, limits, None);
    assert!(matches!(
        analysis.cache,
        diagnostics::CacheAdmission::Rejected
    ));
    assert_eq!(analysis.errors.len(), 1);
    assert_eq!(
        analysis.errors[0].location,
        diagnostics::LocationStatus::Located
    );
    assert_eq!(
        analysis.errors[0].range,
        Range::new(Position::new(0, 32), Position::new(0, 33))
    );
    backend
        .update_document_with_limits(uri, &too_large, limits)
        .await;
    assert!(!lock_documents(&backend.documents).cache.contains_key(uri));
    backend
        .update_document_with_limits("new-document", &too_large, limits)
        .await;
    assert!(lock_documents(&backend.documents).cache.is_empty());
    backend
        .update_document_with_limits(uri, small, limits)
        .await;
    assert_eq!(lock_documents(&backend.documents).cache[uri].source, small);
}

#[tokio::test]
async fn document_update_retains_bounded_syntax_failure_text_without_a_stale_ast() {
    let (service, _socket) = LspService::new(Backend::new);
    let backend = service.inner();
    let uri = "test-document";
    let limits = oc_dsl::source_map::SourceLimits {
        document: oc_dsl::diff::compressed::CodecLimits {
            max_encoded_bytes: 32,
            max_decoded_bytes: 32,
        },
        ..Default::default()
    };
    backend
        .update_document_with_limits(uri, "@project\n", limits)
        .await;
    let malformed = "@project ]\n";
    backend
        .update_document_with_limits(uri, malformed, limits)
        .await;
    let documents = lock_documents(&backend.documents);
    let cached = &documents.cache[uri];
    assert_eq!(cached.source, malformed);
    assert!(cached.project.is_none());
    assert_eq!(cached.errors.len(), 1);
    assert_eq!(
        cached.errors[0].location,
        diagnostics::LocationStatus::Located
    );
}

#[test]
fn authored_errors_and_warnings_match_the_reader() {
    for sep in ["\n", "\r\n"] {
        for lines in [
            ["@project", "@track \"😀\" | instrument: synth"],
            ["@project", "@control_link \"😀\" | from: cc(74, 256)"],
            ["@project", "@preset p | source: builtin, extends: \"😀\""],
            ["@clip c", "  - i | preset: p\n    @0 bend 1"],
        ] {
            let source = lines.join(sep);
            let error = oc_dsl::authored::parse(&source).unwrap_err();
            let (project, errors) = diagnostics::parse_and_diagnose(&source);
            assert!(project.is_none());
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].severity, DiagnosticSeverity::ERROR);
            assert_eq!(
                errors[0].range.start,
                position::location(&source, error.span.start()).unwrap()
            );
            assert_eq!(
                errors[0].range.end,
                position::location(&source, error.span.end()).unwrap()
            );
        }
    }
    let source =
        "@clip c\n  - i | preset: p\n    @0.005q C4 q\n@preset p | source: soundfont, program: 0\n";
    let (project, errors) = diagnostics::parse_and_diagnose(source);
    assert!(project.is_some());
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].severity, DiagnosticSeverity::WARNING);
    assert_eq!(
        errors[0].range,
        Range::new(Position::new(2, 5), Position::new(2, 11))
    );
}
#[test]
fn fixes_require_an_exact_rewrite_and_matching_diagnostic() {
    let uri = Url::parse("file:///test.ocp").unwrap();
    for (source, count) in [
        ("@track \"🎶\" | muted", 1),
        ("@track row | muted: false", 0),
        ("@track row | muted : true", 0),
        ("@track row\n  muted: false", 0),
        ("@track \"🎶\" | instrument: piano", 0),
    ] {
        let (project, errors) = diagnostics::parse_and_diagnose(source);
        let doc = DocumentState {
            source: source.into(),
            project,
            errors,
        };
        let mut d = protocol_diagnostic(&doc.errors[0], Some(&uri));
        let fixes = diagnostics::fixes(&uri, &doc, &[d.clone()]);
        assert_eq!(fixes.len(), count);
        if let Some(CodeActionOrCommand::CodeAction(action)) = fixes.first() {
            let edit = &action.edit.as_ref().unwrap().changes.as_ref().unwrap()[&uri][0];
            assert_eq!(edit.new_text, "mute");
            assert_eq!(edit.range, d.range);
        }
        d.code = None;
        assert!(diagnostics::fixes(&uri, &doc, &[d]).is_empty());
    }
}

#[test]
fn semantic_diagnostics_publish_related_utf16_ranges_and_catalogue_hints() {
    let uri = Url::parse("file:///writer.ocp").unwrap();
    let source = "@preset unused | source: soundfont\r\n@clip fade | automation: master.vol\r\n  @1 45%\r\n@track \"🎼\"\r\n  clip: fade [0 - 1], x2, name: \"🎹\"\r\n  clip: fade [1 - 3], name: \"🎸\"\r\n";
    let document = oc_dsl::authored::parse_document(source).unwrap();
    let findings = oc_dsl::authored::validate(&document);
    let (project, diagnostics) = diagnostics::parse_and_diagnose(source);
    assert!(project.is_some());
    assert_eq!(findings.len(), 1);
    assert_eq!(diagnostics.len(), findings.len());
    let warning = "@clip a | automation: master.vol, hold\n  @1 40%\n@clip b | automation: master.vol\n  @1 30%\n@track t\n  clip: a [0 - 1]\n  clip: b [2 - 3]\n";
    let (_, warnings) = diagnostics::parse_and_diagnose(warning);
    assert_eq!(warnings[0].code, "authored.hold_superseded");
    assert_eq!(warnings[0].severity, DiagnosticSeverity::WARNING);
    for f in findings {
        let info = diagnostics.iter().find(|d| d.code == f.code()).unwrap();
        let published = protocol_diagnostic(info, Some(&uri));
        let data = published.data.unwrap();
        assert_eq!(data["hint"], f.hint());
        assert_eq!(data["owner"], f.owner);
        assert_eq!(data["entry"], serde_json::json!(f.entry));
        assert_eq!(data["kind"], serde_json::json!(f.kind));
        assert!(published.message.contains(f.hint()));
        let expected = |span: oc_dsl::source_map::ByteSpan| {
            Range::new(
                position::location(source, span.start()).unwrap(),
                position::location(source, span.end()).unwrap(),
            )
        };
        assert_eq!(published.range, expected(f.span.unwrap()));
        if f.code() == "authored.automation_overlap" {
            assert_eq!(published.severity, Some(DiagnosticSeverity::ERROR));
            let related = published.related_information.unwrap();
            assert_eq!(related[0].location.uri, uri);
            assert_eq!(related[0].location.range, expected(f.related[0]));
        } else {
            assert_eq!(published.severity, Some(DiagnosticSeverity::WARNING));
        }
    }
}

#[test]
fn syntax_diagnostic_retains_the_entry_and_supplied_channel() {
    let source = "@clip line\n  - keys | preset: p, ch: 17\n    @0 C4 q\n";
    let error = oc_dsl::authored::parse(source).unwrap_err();
    let (_, errors) = diagnostics::parse_and_diagnose(source);
    let data = protocol_diagnostic(&errors[0], None).data.unwrap();
    assert_eq!(data["kind"], serde_json::json!(error.kind));
    assert_eq!(data["subject"], serde_json::json!(error.subject));
    assert_eq!(data["subject"]["entry"], "keys");
    assert_eq!(data["subject"]["supplied"], "17");
}

#[test]
fn mixed_newlines_keep_completion_hover_and_errors_on_the_same_row() {
    let source = "// 😀\r\n@preset piano | source: builtin\r@clip c\r  - i | preset: ";
    let items = completion::complete(source, &None, Position::new(3, 16));
    assert!(items.iter().any(|item| item.label == "piano"));
    let source = "// 😀\r@project \"中😀\" | tempo: 120";
    let hover = hover::hover_info(source, &None, Position::new(1, 19)).unwrap();
    assert_eq!(hover.range.unwrap().start, Position::new(1, 17));
    let bad = "// 😀\r\n\r@project \"中😀\" ]";
    let (_, diagnostics) = diagnostics::parse_and_diagnose(bad);
    let column = "@project \"中😀\" ".encode_utf16().count() as u32;
    assert_eq!(
        diagnostics[0].range,
        Range::new(Position::new(2, column), Position::new(2, column + 1))
    );
}

#[test]
fn precision_summary_leaves_room_for_all_short_length_diagnostics() {
    use oc_dsl::authored::{MAX_AUTHORING_WARNINGS, MAX_DIAGNOSTICS};
    use std::fmt::Write;
    let mut text = String::from("@preset p | source: builtin\n");
    let count = MAX_DIAGNOSTICS - MAX_AUTHORING_WARNINGS + 1;
    for i in 0..count {
        writeln!(
            text,
            "@clip c{i} | length: q\n  - d | preset: p\n    @0 C4 1/129q\n    @0 D4 2q"
        )
        .unwrap();
    }
    let (project, diagnostics) = diagnostics::parse_and_diagnose(&text);
    assert!(project.is_some());
    assert_eq!(diagnostics.len(), MAX_DIAGNOSTICS);
    assert!(
        diagnostics[..count]
            .iter()
            .all(|f| f.code == "authored.short_length")
    );
    let summary = diagnostics.last().unwrap();
    assert_eq!(summary.code, "authored.omitted_warnings");
    assert_eq!(summary.message, "3 additional authoring warnings omitted.");
    assert_eq!(
        summary.range.start,
        Position::new((MAX_AUTHORING_WARNINGS as u32 - 2) * 4 + 3, 10)
    );
}

#[test]
fn document_diagnostics_require_explicit_clip_references_and_onsets() {
    let canonical = "@preset p | source: soundfont, program: 0\n@clip melody\n  - keys | preset: p\n    @0 C4 q\n@track t\n  clip: melody [1:1 - 2:1]\n";
    let (project, diagnostics) = diagnostics::parse_and_diagnose(canonical);
    assert!(project.is_some());
    assert!(diagnostics.is_empty());
    for shorthand in [
        canonical.replace("@0 C4", "C4"),
        canonical.replace("@clip melody", "@clip melody | step: follow"),
        canonical.replace("clip: melody [", "@clip melody ["),
    ] {
        let (project, diagnostics) = diagnostics::parse_and_diagnose(&shorthand);
        assert!(project.is_none());
        assert_eq!(diagnostics[0].severity, DiagnosticSeverity::ERROR);
    }
}
