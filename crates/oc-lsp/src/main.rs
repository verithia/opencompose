//! OpenCompose LSP server — provides diagnostics, completion, and hover
//! for .ocp files. Used by VS Code and as the validation layer for AI tools.

use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;
use tower_lsp::{Client, LanguageServer, LspService, Server};

use oc_dsl::authored::Project;
mod context;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

mod completion;
mod diagnostics;
mod document_updates;
use document_updates::{Admission, DocumentVersion, Documents};
mod hover;
mod position;
#[cfg(test)]
mod tests;
mod validate;

struct Backend {
    client: Client,
    /// Cached AST per document URI.
    documents: Mutex<Documents>,
    publication: tokio::sync::Mutex<()>,
}

struct DocumentState {
    source: String,
    project: Option<Project>,
    #[allow(dead_code)]
    errors: Vec<DiagnosticInfo>,
}

#[derive(Clone)]
struct DiagnosticInfo {
    range: Range,
    code: &'static str,
    message: String,
    category: oc_dsl::authored::validation::Category,
    hint: String,
    related: Vec<Range>,
    details: serde_json::Value,
    replacement: Option<&'static str>,
    severity: DiagnosticSeverity,
    location: diagnostics::LocationStatus,
}

fn category(value: oc_dsl::authored::validation::Category) -> &'static str {
    use oc_dsl::authored::validation::Category::*;
    match value {
        Syntax => "syntax",
        Timing => "timing",
        Reference => "reference",
        Performance => "performance",
        Output => "output",
        Automation => "automation",
        Routing => "routing",
        Capacity => "capacity",
    }
}

fn protocol_diagnostic(info: &DiagnosticInfo, uri: Option<&Url>) -> Diagnostic {
    let related_information = uri.filter(|_| !info.related.is_empty()).map(|uri| {
        info.related
            .iter()
            .map(|&r| DiagnosticRelatedInformation {
                location: Location::new(uri.clone(), r),
                message: info.message.clone(),
            })
            .collect()
    });
    let mut data = info.details.clone();
    data["source_location"] = serde_json::json!(info.location);
    data["category"] = category(info.category).into();
    data["hint"] = info.hint.clone().into();
    Diagnostic {
        range: info.range,
        severity: Some(info.severity),
        code: Some(NumberOrString::String(info.code.into())),
        source: Some("opencompose".into()),
        message: if info.hint.is_empty() || info.message == info.hint {
            info.message.clone()
        } else {
            format!("{}\n{}", info.message, info.hint)
        },
        related_information,
        // LSP requires a range even when a check has no source subject. Keep
        // that transport anchor distinct from an actual document constraint.
        data: Some(data),
        ..Default::default()
    }
}

fn lock_documents<T>(documents: &Mutex<T>) -> MutexGuard<'_, T> {
    documents.lock().unwrap_or_else(|poisoned| {
        // Cached source/AST tuples are replaced as complete snapshots. Reader
        // callbacks do not mutate registry admission or snapshot fields, so an
        // interrupted reader leaves ownership and cached tuples intact.
        let guard = poisoned.into_inner();
        documents.clear_poison();
        guard
    })
}

fn server_capabilities() -> ServerCapabilities {
    ServerCapabilities {
        position_encoding: Some(PositionEncodingKind::UTF16),
        text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some(vec![
                "@".into(),
                ":".into(),
                "=".into(),
                " ".into(),
                ".".into(),
                "(".into(),
                ",".into(),
                "[".into(),
            ]),
            ..Default::default()
        }),
        code_action_provider: Some(CodeActionProviderCapability::Simple(true)),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        ..Default::default()
    }
}

#[tower_lsp::async_trait]
impl LanguageServer for Backend {
    async fn initialize(&self, _: InitializeParams) -> Result<InitializeResult> {
        Ok(InitializeResult {
            capabilities: server_capabilities(),
            ..Default::default()
        })
    }

    async fn initialized(&self, _: InitializedParams) {
        self.client
            .log_message(MessageType::INFO, "OpenCompose LSP initialized")
            .await;
    }

    async fn shutdown(&self) -> Result<()> {
        Ok(())
    }

    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        let uri = params.text_document.uri.to_string();
        let source = params.text_document.text;
        if let Some(lease) = self.admit_document(
            &uri,
            Admission::Open(DocumentVersion(params.text_document.version)),
        ) {
            self.run_update(lease.clone(), &source, Default::default(), &self.client)
                .await;
            let notice = lock_documents(&self.documents).open_notice(&lease);
            if let Some(message) = notice {
                self.client.log_message(MessageType::INFO, message).await;
            }
        }
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        let uri = params.text_document.uri.to_string();
        if let Some(change) = params.content_changes.into_iter().last()
            && let Some(lease) = self.admit_document(
                &uri,
                Admission::Change(DocumentVersion(params.text_document.version)),
            )
        {
            self.run_update(lease, &change.text, Default::default(), &self.client)
                .await;
        }
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        let uri = params.text_document.uri.to_string();
        lock_documents(&self.documents).close(&uri);
        self.publish_closed(&uri, &self.client).await;
    }

    async fn completion(&self, params: CompletionParams) -> Result<Option<CompletionResponse>> {
        let uri = params.text_document_position.text_document.uri.to_string();
        let pos = params.text_document_position.position;
        let docs = lock_documents(&self.documents);

        if let Some(doc) = docs.cache.get(&uri) {
            let items = completion::complete(&doc.source, &doc.project, pos);
            Ok(Some(CompletionResponse::Array(items)))
        } else {
            Ok(None)
        }
    }

    async fn code_action(&self, params: CodeActionParams) -> Result<Option<CodeActionResponse>> {
        let docs = lock_documents(&self.documents);
        let uri = params.text_document.uri;
        Ok(docs
            .cache
            .get(uri.as_str())
            .map(|doc| diagnostics::fixes(&uri, doc, &params.context.diagnostics)))
    }

    async fn hover(&self, params: HoverParams) -> Result<Option<Hover>> {
        let uri = params
            .text_document_position_params
            .text_document
            .uri
            .to_string();
        let pos = params.text_document_position_params.position;
        let docs = lock_documents(&self.documents);

        if let Some(doc) = docs.cache.get(&uri) {
            Ok(hover::hover_info(&doc.source, &doc.project, pos))
        } else {
            Ok(None)
        }
    }
}

impl Backend {
    fn new(client: Client) -> Self {
        Self {
            client,
            documents: Mutex::new(Documents::default()),
            publication: tokio::sync::Mutex::new(()),
        }
    }
    #[cfg(test)]
    async fn update_document_with_limits(
        &self,
        uri: &str,
        source: &str,
        limits: oc_dsl::source_map::SourceLimits,
    ) {
        let admission = lock_documents(&self.documents).next_test_admission(uri);
        if let Some(lease) = admission.and_then(|admission| self.admit_document(uri, admission)) {
            self.run_update(lease, source, limits, &self.client).await;
        }
    }
}

#[tokio::main]
async fn main() {
    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();

    let (service, socket) = LspService::new(Backend::new);

    Server::new(stdin, stdout, socket).serve(service).await;
}
