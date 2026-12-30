use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Semaphore;

type Publication = (Option<i32>, Vec<String>);
struct GatedPublisher {
    calls: AtomicUsize,
    blocked: usize,
    entered: Semaphore,
    release: Semaphore,
    delivered: Mutex<Vec<Publication>>,
}
impl GatedPublisher {
    fn new(blocked: usize) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            blocked,
            entered: Semaphore::new(0),
            release: Semaphore::new(0),
            delivered: Mutex::new(Vec::new()),
        }
    }
    async fn wait(&self) {
        self.entered.acquire().await.unwrap().forget();
    }
    fn resume(&self) {
        self.release.add_permits(1);
    }
    fn delivered(&self) -> Vec<Publication> {
        self.delivered.lock().unwrap().clone()
    }
}
#[tower_lsp::async_trait]
impl Publisher for GatedPublisher {
    async fn publish(&self, _: Url, diagnostics: Vec<Diagnostic>, version: Option<i32>) {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call == self.blocked {
            self.entered.add_permits(1);
            self.release.acquire().await.unwrap().forget();
        }
        self.delivered.lock().unwrap().push((
            version,
            diagnostics
                .into_iter()
                .map(|diagnostic| diagnostic.message)
                .collect(),
        ));
    }
}
async fn together(
    first: impl std::future::Future<Output = ()>,
    second: impl std::future::Future<Output = ()>,
) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(first, second);
    })
    .await
    .expect("controlled publication barriers must finish");
}
const URI: &str = "file:///owner.ocp";
const OLD: &str = "@project\n  tempo: 0\n";
const NEW: &str = "@project\n  tempo: 120\n";
fn open(backend: &Backend, version: i32) -> UpdateLease {
    backend
        .admit_document(URI, Admission::Open(DocumentVersion(version)))
        .unwrap()
}
fn change(backend: &Backend, version: i32) -> UpdateLease {
    backend
        .admit_document(URI, Admission::Change(DocumentVersion(version)))
        .unwrap()
}
fn analyze(backend: &Backend, lease: &UpdateLease, text: &str) -> Vec<Diagnostic> {
    backend
        .analyze_document(lease, text, Default::default())
        .unwrap()
}

#[tokio::test]
async fn document_owner_newer_edit_while_old_publication_waits_keeps_final_cache_and_notification()
{
    let (service, _socket) = LspService::new(Backend::new);
    let backend = service.inner();
    let publisher = GatedPublisher::new(1);
    let old = open(backend, 1);
    let diagnostics = analyze(backend, &old, OLD);
    together(
        backend.publish_document(old, diagnostics, &publisher),
        async {
            publisher.wait().await;
            let newer = change(backend, 2);
            assert!(!lock_documents(&backend.documents).cache.contains_key(URI));
            let diagnostics = analyze(backend, &newer, NEW);
            assert_eq!(lock_documents(&backend.documents).cache[URI].source, NEW);
            publisher.resume();
            backend
                .publish_document(newer, diagnostics, &publisher)
                .await;
        },
    )
    .await;
    let delivered = publisher.delivered();
    assert_eq!(
        delivered.iter().map(|item| item.0).collect::<Vec<_>>(),
        [None, Some(1), Some(2)]
    );
    assert!(!delivered[1].1.is_empty());
    assert!(delivered[2].1.is_empty());
    assert_eq!(lock_documents(&backend.documents).cache[URI].source, NEW);
}

#[tokio::test]
async fn document_owner_close_during_publication_clears_last_and_never_recreates_cache() {
    let (service, _socket) = LspService::new(Backend::new);
    let backend = service.inner();
    let publisher = GatedPublisher::new(1);
    let old = open(backend, 1);
    let diagnostics = analyze(backend, &old, OLD);
    together(
        backend.publish_document(old, diagnostics, &publisher),
        async {
            publisher.wait().await;
            lock_documents(&backend.documents).close(URI);
            assert!(!lock_documents(&backend.documents).cache.contains_key(URI));
            publisher.resume();
            backend.publish_closed(URI, &publisher).await;
        },
    )
    .await;
    assert!(lock_documents(&backend.documents).cache.is_empty());
    assert!(
        backend
            .admit_document(URI, Admission::Change(DocumentVersion(2)))
            .is_none()
    );
    let delivered = publisher.delivered();
    assert_eq!(
        delivered.iter().map(|item| item.0).collect::<Vec<_>>(),
        [None, Some(1), None]
    );
    assert!(delivered.last().unwrap().1.is_empty());
}

#[tokio::test]
async fn document_owner_same_uri_same_version_reopen_resets_after_blocked_old_publication() {
    let (service, _socket) = LspService::new(Backend::new);
    let backend = service.inner();
    let publisher = GatedPublisher::new(1);
    let old = open(backend, 7);
    let diagnostics = analyze(backend, &old, OLD);
    together(
        backend.publish_document(old, diagnostics, &publisher),
        async {
            publisher.wait().await;
            lock_documents(&backend.documents).close(URI);
            let reopened = open(backend, 7);
            let diagnostics = analyze(backend, &reopened, NEW);
            publisher.resume();
            backend.publish_closed(URI, &publisher).await;
            backend
                .publish_document(reopened, diagnostics, &publisher)
                .await;
        },
    )
    .await;
    let delivered = publisher.delivered();
    assert_eq!(
        delivered.iter().map(|item| item.0).collect::<Vec<_>>(),
        [None, Some(7), None, Some(7)]
    );
    assert!(!delivered[1].1.is_empty());
    assert!(delivered.last().unwrap().1.is_empty());
    assert_eq!(lock_documents(&backend.documents).cache[URI].source, NEW);
}

#[tokio::test]
async fn document_owner_new_change_during_reopen_clear_supersedes_reopen_payload() {
    let (service, _socket) = LspService::new(Backend::new);
    let backend = service.inner();
    let publisher = GatedPublisher::new(2);
    let initial = open(backend, 3);
    backend
        .run_update(initial, OLD, Default::default(), &publisher)
        .await;
    lock_documents(&backend.documents).close(URI);
    let reopened = open(backend, 3);
    let diagnostics = analyze(backend, &reopened, OLD);
    together(
        backend.publish_document(reopened, diagnostics, &publisher),
        async {
            publisher.wait().await;
            let newer = change(backend, 4);
            let diagnostics = analyze(backend, &newer, NEW);
            publisher.resume();
            backend
                .publish_document(newer, diagnostics, &publisher)
                .await;
        },
    )
    .await;
    let delivered = publisher.delivered();
    assert_eq!(
        delivered.iter().map(|item| item.0).collect::<Vec<_>>(),
        [None, Some(3), None, Some(4)]
    );
    assert!(delivered.last().unwrap().1.is_empty());
    assert_eq!(lock_documents(&backend.documents).cache[URI].source, NEW);
}

#[tokio::test]
async fn document_owner_reversed_analysis_and_late_old_change_cannot_publish_or_commit() {
    let (service, _socket) = LspService::new(Backend::new);
    let backend = service.inner();
    let publisher = GatedPublisher::new(usize::MAX);
    let old = open(backend, 1);
    let newer = change(backend, 2);
    let diagnostics = analyze(backend, &newer, NEW);
    backend
        .publish_document(newer, diagnostics, &publisher)
        .await;
    assert!(
        backend
            .analyze_document(&old, OLD, Default::default())
            .is_none()
    );
    backend.publish_document(old, Vec::new(), &publisher).await;
    assert_eq!(
        publisher.delivered(),
        [(None, Vec::new()), (Some(2), Vec::new())]
    );
    assert_eq!(lock_documents(&backend.documents).cache[URI].source, NEW);
}

#[tokio::test]
async fn document_owner_close_during_analysis_and_reopen_preserves_new_incarnation() {
    let (service, _socket) = LspService::new(Backend::new);
    let backend = service.inner();
    let publisher = GatedPublisher::new(usize::MAX);
    let old = open(backend, 5);
    lock_documents(&backend.documents).close(URI);
    let reopened = open(backend, 5);
    assert!(
        backend
            .analyze_document(&old, OLD, Default::default())
            .is_none()
    );
    backend
        .run_update(reopened, NEW, Default::default(), &publisher)
        .await;
    assert_eq!(
        publisher.delivered(),
        [(None, Vec::new()), (Some(5), Vec::new())]
    );
    assert_eq!(lock_documents(&backend.documents).cache[URI].source, NEW);
}

#[test]
fn document_owner_versions_are_strictly_monotonic_within_each_incarnation() {
    let mut documents = Documents::default();
    assert!(
        documents
            .admit(URI, Admission::Change(DocumentVersion(1)))
            .is_none()
    );
    documents
        .admit(URI, Admission::Open(DocumentVersion(i32::MAX)))
        .unwrap();
    assert!(
        documents
            .admit(URI, Admission::Change(DocumentVersion(i32::MAX)))
            .is_none()
    );
    assert!(
        documents
            .admit(URI, Admission::Change(DocumentVersion(i32::MIN)))
            .is_none()
    );
    documents.close(URI);
    assert!(documents.slots.is_empty());
    assert!(documents.cache.is_empty());
    assert!(
        documents
            .admit(URI, Admission::Open(DocumentVersion(i32::MIN)))
            .is_some()
    );
}

#[tokio::test]
async fn document_owner_rejected_newer_text_keeps_version_admission_without_stale_ast() {
    let (service, _socket) = LspService::new(Backend::new);
    let backend = service.inner();
    let publisher = GatedPublisher::new(usize::MAX);
    let old = open(backend, 1);
    analyze(backend, &old, NEW);
    let newer = change(backend, 2);
    let limits = oc_dsl::source_map::SourceLimits {
        document: oc_dsl::diff::compressed::CodecLimits {
            max_encoded_bytes: 32,
            max_decoded_bytes: 32,
        },
        ..Default::default()
    };
    let text = format!("@project \"{}\"\n", "x".repeat(40));
    backend.run_update(newer, &text, limits, &publisher).await;
    assert!(lock_documents(&backend.documents).cache.is_empty());
    assert!(
        backend
            .analyze_document(&old, NEW, Default::default())
            .is_none()
    );
    assert!(
        backend
            .admit_document(URI, Admission::Change(DocumentVersion(2)))
            .is_none()
    );
    let delivered = publisher.delivered();
    assert_eq!(
        delivered.iter().map(|item| item.0).collect::<Vec<_>>(),
        [None, Some(2)]
    );
    assert_eq!(delivered[1].1.len(), 1);
    let recovered = change(backend, 3);
    backend
        .run_update(recovered, NEW, Default::default(), &publisher)
        .await;
    assert_eq!(lock_documents(&backend.documents).cache[URI].source, NEW);
    assert_eq!(
        publisher.delivered().last().unwrap(),
        &(Some(3), Vec::new())
    );
}

#[tokio::test]
async fn authoring_warnings_surface_only_when_an_edit_introduces_them() {
    let (service, _socket) = LspService::new(Backend::new);
    let backend = service.inner();
    let base = "@project\n@preset piano | source: soundfont, program: 0\n@clip p\n  - keys | preset: piano\n    @1/129q C4 q\n";
    let opened = open(backend, 1);
    let diagnostics = analyze(backend, &opened, base);
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity != Some(DiagnosticSeverity::WARNING)),
        "opening does not report existing authoring limits: {diagnostics:?}"
    );
    let with_new = "@project\n@preset piano | source: soundfont, program: 0\n@clip p\n  - keys | preset: piano\n    @1/129q C4 q\n    @0.005q D4 q\n";
    let changed = change(backend, 2);
    let diagnostics = analyze(backend, &changed, with_new);
    let warnings: Vec<_> = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Some(DiagnosticSeverity::WARNING))
        .collect();
    assert_eq!(warnings.len(), 1, "{diagnostics:?}");
    assert!(
        warnings[0].message.contains("a/bq"),
        "{}",
        warnings[0].message
    );
    let publisher = GatedPublisher::new(usize::MAX);
    backend
        .publish_document(changed, diagnostics, &publisher)
        .await;
    let unchanged = change(backend, 3);
    let diagnostics = analyze(backend, &unchanged, with_new);
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity != Some(DiagnosticSeverity::WARNING)),
        "an unchanged warning is not sent again: {diagnostics:?}"
    );
}

#[tokio::test]
async fn warning_baseline_survives_a_syntax_error() {
    let (service, _socket) = LspService::new(Backend::new);
    let backend = service.inner();
    let publisher = GatedPublisher::new(usize::MAX);
    let warned = "@project\n@preset piano | source: soundfont, program: 0\n@clip p\n  - keys | preset: piano\n    @1/129q C4 q\n";
    let opened = open(backend, 1);
    backend
        .run_update(opened, warned, Default::default(), &publisher)
        .await;
    let broken = change(backend, 2);
    backend
        .run_update(
            broken,
            "@project\n  tempo: [",
            Default::default(),
            &publisher,
        )
        .await;
    let fixed = change(backend, 3);
    backend
        .run_update(fixed, warned, Default::default(), &publisher)
        .await;
    let last = publisher.delivered().last().cloned().unwrap();
    assert_eq!(last.0, Some(3));
    assert!(
        last.1
            .iter()
            .all(|message| !message.starts_with("Authoring limit")),
        "the pre-existing warning is not reintroduced after a syntax error: {last:?}"
    );
}

#[tokio::test]
async fn edited_precision_summary_points_at_the_first_omitted_hint() {
    let (service, _socket) = LspService::new(Backend::new);
    let backend = service.inner();
    let publisher = GatedPublisher::new(usize::MAX);
    let cap = oc_dsl::authored::MAX_AUTHORING_WARNINGS;
    let base = format!(
        "@preset p | source: builtin\r@clip c\r  - d | preset: p\r{}",
        "    @0 C4 1/129q\r".repeat(cap - 1)
    );
    let opened = open(backend, 1);
    assert!(analyze(backend, &opened, &base).is_empty());
    let changed = change(backend, 2);
    let more = format!("{base}{}", "    @0 D4 1/129q\r".repeat(3));
    let diagnostics = analyze(backend, &changed, &more);
    assert_eq!(diagnostics.len(), 1);
    let summary = &diagnostics[0];
    let row = cap as u32 + 2;
    assert_eq!(
        summary.code,
        Some(NumberOrString::String("authored.omitted_warnings".into()))
    );
    assert_eq!(summary.severity, Some(DiagnosticSeverity::WARNING));
    assert_eq!(
        summary.range,
        Range::new(Position::new(row, 10), Position::new(row, 16))
    );
    assert_eq!(summary.message, "3 additional authoring warnings omitted.");
    backend
        .publish_document(changed, diagnostics, &publisher)
        .await;
    assert!(analyze(backend, &change(backend, 3), &base).is_empty());
}

#[tokio::test]
async fn combined_summary_stays_visible_on_open() {
    use oc_dsl::authored::MAX_DIAGNOSTICS;
    use std::fmt::Write;
    let (service, _socket) = LspService::new(Backend::new);
    let backend = service.inner();
    let mut text = String::from("@preset p | source: builtin\n");
    for i in 0..MAX_DIAGNOSTICS {
        writeln!(
            text,
            "@clip c{i} | length: q\n  - d | preset: p\n    @0 C4 1/129q\n    @0 D4 2q"
        )
        .unwrap();
    }
    let diagnostics = analyze(backend, &open(backend, 1), &text);
    assert_eq!(diagnostics.len(), MAX_DIAGNOSTICS);
    let summary = diagnostics.last().unwrap();
    assert_eq!(
        summary.code,
        Some(NumberOrString::String("authored.omitted_warnings".into()))
    );
    assert_eq!(
        summary.message,
        format!("{MAX_DIAGNOSTICS} authoring warnings and 1 semantic warning omitted.")
    );
}

#[tokio::test]
async fn changing_only_the_semantic_count_never_reintroduces_hints() {
    use oc_dsl::authored::{MAX_AUTHORING_WARNINGS, MAX_DIAGNOSTICS};
    use std::fmt::Write;
    let (service, _socket) = LspService::new(Backend::new);
    let backend = service.inner();
    let publisher = GatedPublisher::new(usize::MAX);
    let count = MAX_DIAGNOSTICS - MAX_AUTHORING_WARNINGS + 1;
    let mut text = String::from("@preset p | source: builtin\n");
    for i in 0..count {
        writeln!(
            text,
            "@clip c{i} | length: q\n  - d | preset: p\n    @0 C4 1/129q\n    @0 D4 2q"
        )
        .unwrap();
    }
    assert_eq!(analyze(backend, &open(backend, 1), &text).len(), count);
    let mut longer = text.clone();
    longer.insert(longer.rfind("length: q").unwrap() + "length: ".len(), '3');
    for (version, source, expected) in [(2, &longer, count - 1), (3, &text, count)] {
        let lease = change(backend, version);
        let diagnostics = analyze(backend, &lease, source);
        assert_eq!(diagnostics.len(), expected);
        assert!(
            diagnostics
                .iter()
                .all(|d| d.code == Some(NumberOrString::String("authored.short_length".into())))
        );
        backend
            .publish_document(lease, diagnostics, &publisher)
            .await;
    }
    // New hints beyond the display prefix should expose the summary once.
    text.push_str("    @0 F4 1/129q\n    @0 G4 1/129q\n");
    let diagnostics = analyze(backend, &change(backend, 4), &text);
    assert_eq!(diagnostics.len(), count + 1);
    assert_eq!(
        diagnostics.last().unwrap().message,
        "5 additional authoring warnings omitted."
    );
}

#[tokio::test]
async fn version_admission_survives_incomplete_edits_and_resets_on_reopen() {
    let (service, _socket) = LspService::new(Backend::new);
    let backend = service.inner();
    let text = format!("@ocp \"{}\"\n@project\n", oc_dsl::DSL_VERSION);
    let explicit = open(backend, 1);
    assert!(analyze(backend, &explicit, &text).is_empty());
    assert!(!analyze(backend, &change(backend, 2), "@ocp").is_empty());
    for (n, bad) in [(3, "@project\n"), (4, "@ocp \"9.9.9\"\n@project\n")] {
        let result = analyze(backend, &change(backend, n), bad);
        assert_eq!(result.len(), 1);
        assert_eq!(
            result[0].code,
            Some(NumberOrString::String("authored.version".into()))
        );
        assert!(
            lock_documents(&backend.documents).cache[URI]
                .project
                .is_none()
        );
    }
    assert!(analyze(backend, &change(backend, 5), &text).is_empty());
    let implicit = open(backend, 6);
    assert!(analyze(backend, &implicit, "@project\n").is_empty());
    assert!(
        lock_documents(&backend.documents)
            .open_notice(&implicit)
            .is_some()
    );
    let edited = change(backend, 7);
    assert!(analyze(backend, &edited, "@project\n").is_empty());
    let docs = lock_documents(&backend.documents);
    assert!(docs.open_notice(&implicit).is_none());
    assert!(docs.open_notice(&edited).is_none());
}
