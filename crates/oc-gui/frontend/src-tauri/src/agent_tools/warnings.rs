//! Warnings describe the candidate as a whole. Do not turn a small edit
//! into a copy of unrelated diagnostics on every agent round.
use crate::state::clip_document::Issue;
use serde::Serialize;
use serde_json::{Value, json};

const PAGE_BYTES: usize = 3072;
const PAGE_ROWS: usize = 8;

#[derive(Default, Serialize)]
pub(crate) struct WarningPage {
    warnings: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_warning_offset: Option<usize>,
}

impl WarningPage {
    pub fn issues(items: &[Issue], offset: usize) -> Self {
        Self::build(
            items,
            offset,
            |issue| json!({"code":issue.code,"span":issue.span,"oversized":true}),
        )
    }

    pub fn messages(items: &[String], offset: usize) -> Self {
        Self::build(items, offset, |_| {
            json!("Warning exceeds the preview limit.")
        })
    }

    /// Score warnings compare a proposal with the previous score. Revalidating
    /// after commit has a different baseline, so it cannot continue this page.
    pub fn score_edit(items: &[String]) -> Self {
        let mut page = Self::messages(items, 0);
        page.next_warning_offset = None;
        page
    }

    pub fn clip_edit(items: &[Issue]) -> Self {
        let mut page = Self::issues(items, 0);
        for row in &mut page.warnings {
            *row = if row["message"].is_string() {
                row["message"].take()
            } else {
                row["code"].take()
            };
        }
        page
    }

    fn build<T: Serialize>(items: &[T], offset: usize, oversized: impl Fn(&T) -> Value) -> Self {
        let mut page = Self::default();
        let mut scratch = [0u8; PAGE_BYTES];
        let start = offset.min(items.len());
        let mut remaining = PAGE_BYTES - 2;
        for item in items[start..].iter().take(PAGE_ROWS) {
            let mut writer = &mut scratch[..remaining];
            let row = if serde_json::to_writer(&mut writer, item).is_ok() {
                remaining = writer.len().saturating_sub(1);
                json!(item)
            } else if page.warnings.is_empty() {
                // Even one unusually large diagnostic must not stall paging.
                page.warnings.push(oversized(item));
                break;
            } else {
                break;
            };
            page.warnings.push(row);
        }
        let next = start + page.warnings.len();
        if next < items.len() || offset > 0 {
            page.warning_count = Some(items.len());
            page.next_warning_offset = (next < items.len()).then_some(next);
        }
        page
    }

    pub fn attach(self, reply: &mut Value) {
        if (!self.warnings.is_empty() || self.warning_count.is_some())
            && let Value::Object(fields) = json!(self)
        {
            reply.as_object_mut().expect("tool reply").extend(fields);
        }
    }

    pub fn preview(items: &[Issue]) -> Vec<String> {
        let page = Self::issues(items, 0);
        let mut messages: Vec<_> = page
            .warnings
            .iter()
            .map(|row| {
                row["message"]
                    .as_str()
                    .or_else(|| row["code"].as_str())
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect();
        if let Some(next) = page.next_warning_offset {
            messages.push(format!(
                "{} more warnings. Call project_validate with warning_offset {next}.",
                items.len() - next
            ));
        }
        messages
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warnings_page_by_encoded_bytes_and_advance_past_oversized_rows() {
        let mut issues = vec![Issue::refusal("large", "\n".repeat(10000))];
        issues
            .extend((1..3000).map(|i| Issue::refusal("code", format!("{i} {}", "\"".repeat(260)))));
        let mut offset = 0;
        loop {
            let page = WarningPage::issues(&issues, offset);
            assert!(serde_json::to_vec(&page.warnings).unwrap().len() <= PAGE_BYTES);
            assert_eq!(page.warning_count, Some(issues.len()));
            for row in page.warnings {
                if offset == 0 {
                    assert_eq!(row["oversized"], true);
                } else {
                    assert_eq!(row["message"], issues[offset].message);
                }
                offset += 1;
            }
            let Some(next) = page.next_warning_offset else {
                break;
            };
            assert_eq!(next, offset);
        }
        assert_eq!(offset, issues.len());
        assert!(
            WarningPage::preview(&issues)
                .last()
                .unwrap()
                .contains("2999 more")
        );
        let mut reply = json!({});
        WarningPage::messages(&vec!["message".to_owned(); 100], 0).attach(&mut reply);
        assert_eq!(reply["next_warning_offset"], PAGE_ROWS);
        assert_eq!(reply["warning_count"], 100);
        let mut score = json!({});
        WarningPage::score_edit(&vec!["message".to_owned(); 100]).attach(&mut score);
        assert_eq!(score["warning_count"], 100);
        assert!(score.get("next_warning_offset").is_none());
    }
}
