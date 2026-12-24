//! Read-only reuse of verified market pulls in the current project.

use super::*;

const SELECTOR: &str = "project";

pub(crate) fn selected(request: &SearchArgs) -> bool {
    request
        .providers
        .iter()
        .map(String::as_str)
        .chain(request.provider.as_deref())
        .any(|id| id.trim().eq_ignore_ascii_case(SELECTOR))
}

pub(crate) fn search(
    state: &AppState,
    request: &SearchArgs,
    workspace: Option<&Path>,
) -> Result<Value, SampleError> {
    if !only_provider(request, SELECTOR) {
        return Err(SampleError::refused(
            "project_sample_provider",
            "Search the project on its own with providers containing only project.",
        ));
    }
    if request.providers.len() + usize::from(request.provider.is_some()) > MAX_MARKET_SELECTORS
        || request.kind.is_some()
        || request.min_seconds.is_some()
        || request.max_seconds.is_some()
        || request.channels.is_some()
        || !request.tags.is_empty()
        || request.commercial_ok
        || request
            .cursor
            .as_deref()
            .is_some_and(|cursor| !cursor.trim().is_empty())
    {
        return Err(SampleError::refused(
            "project_sample_filters",
            "For project sample history, use query, offset and limit. Each result includes its original license.",
        ));
    }
    let (project, document) = {
        let inner = state.lock_inner();
        (ProjectMedia::capture(&inner), inner.document_start)
    };
    let root = project
        .canonical_destination_root()
        .map_err(|_| DefaultSampleDirectory::unavailable())?
        .ok_or_else(|| {
            SampleError::refused("project_unsaved", "Save the project to browse its samples.")
        })?;
    if workspace.is_some_and(|workspace| !root.starts_with(workspace)) {
        return Err(DefaultSampleDirectory::unavailable());
    }
    let dir = root.join(SAMPLES_SUBDIR);
    let directory = DefaultSampleDirectory::capture(&dir)?;
    let check_directory = || directory.check(&dir);
    let normalized = SampleQuery {
        text: request.query.clone(),
        ..SampleQuery::default()
    }
    .normalized();
    let words: Vec<_> = normalized
        .text
        .to_lowercase()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let limit = request.limit.clamp(1, oc_sample::store::MAX_HISTORY_PAGE);
    let page = SampleStore::new(dir.clone()).history_page(
        request.offset,
        limit,
        |receipt| {
            let text =
                format!("{} {} {}", receipt.name, receipt.provider, receipt.id).to_lowercase();
            words.iter().all(|word| text.contains(word.as_str()))
        },
        check_directory,
    )?;
    let inner = state.lock_inner();
    if inner.file_path != project.path || inner.document_start != document {
        return Err(DefaultSampleDirectory::unavailable());
    }
    drop(inner);
    if project.canonical_destination_root().ok().flatten().as_ref() != Some(&root) {
        return Err(DefaultSampleDirectory::unavailable());
    }
    directory.check(&dir)?;
    let items: Vec<_> = page
        .receipts
        .into_iter()
        .map(|receipt| {
            json!({
                "id": receipt.file,
                "provider": SELECTOR,
                "source_provider": receipt.provider.chars().take(64).collect::<String>(),
                "source_id": receipt.id.chars().take(256).collect::<String>(),
                "name": receipt.name.chars().take(256).collect::<String>(),
                "media_path": format!("{SAMPLES_SUBDIR}/{}", receipt.file),
                "kind": receipt.kind,
                "quality": receipt.quality,
                "license": {
                    "id": receipt.license.id.chars().take(128).collect::<String>(),
                    "name": receipt.license.name.chars().take(256).collect::<String>(),
                    "attribution_required": receipt.license.attribution_required,
                    "share_alike": receipt.license.share_alike,
                    "non_commercial": receipt.license.non_commercial,
                    "no_derivatives": receipt.license.no_derivatives,
                },
                "attribution": receipt.attribution.chars().take(512).collect::<String>(),
                "sha256": receipt.sha256,
                "licence_accepted": receipt.licence_accepted,
                "already_present": true,
            })
        })
        .collect();
    Ok(json!({
        "status": "ok",
        "count": items.len(),
        "items": items,
        "offset": request.offset,
        "limit": limit,
        "next_offset": page.next_offset,
        "scan_truncated": page.scan_truncated,
        "next_step": "Use media_path directly in the project. The sample is already present.",
    }))
}
