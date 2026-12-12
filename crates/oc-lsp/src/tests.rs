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
fn lsp_admission_failure_is_a_document_constraint_and_publishes_no_ast() {
    let limits = oc_dsl::source_map::SourceLimits {
        max_map_entries: 0,
        ..Default::default()
    };
    let (project, errors) = diagnostics::parse_with_limits("@project\n", limits);
    assert!(project.is_none());
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].location, diagnostics::LocationStatus::Document);
    assert_eq!(
        protocol_diagnostic(&errors[0]).data,
        Some(serde_json::json!({"source_location": "document"}))
    );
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
    let analysis = diagnostics::analyze_with_limits(&too_large, limits);
    assert!(matches!(
        analysis.cache,
        diagnostics::CacheAdmission::Rejected
    ));
    assert_eq!(analysis.errors.len(), 1);
    assert_eq!(
        analysis.errors[0].location,
        diagnostics::LocationStatus::Document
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
        ("@track \"🎶\" | instrument: piano", 0),
    ] {
        let (project, errors) = diagnostics::parse_and_diagnose(source);
        let doc = DocumentState {
            source: source.into(),
            project,
            errors,
        };
        let mut d = protocol_diagnostic(&doc.errors[0]);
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
