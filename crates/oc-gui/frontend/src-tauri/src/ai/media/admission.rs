//! Size deliveries without decoding inline audio or reading the referenced files.
//! The provider checks the actual bytes again when it resolves the request.
use super::*;
use serde_json::Value;

pub(crate) fn carries_media(row: &Value) -> bool {
    row.get("input_audio").is_some()
        || row["media"]
            .as_array()
            .is_some_and(|parts| !parts.is_empty())
}

/// Preserve repeated deliveries, their labels and the boundaries of each pair.
/// Compare borrowed rows so an automatic fold never copies base64 payloads.
pub(crate) fn preserves_deliveries(before: &[Value], after: &[Value]) -> bool {
    before
        .iter()
        .filter(|row| carries_media(row))
        .eq(after.iter().filter(|row| carries_media(row)))
}

pub(crate) fn check_wire(
    entry: &AiProviderEntry,
    messages: &[Value],
) -> Result<usize, ProviderError> {
    measure(Some(entry), messages)
}

pub(crate) fn wire_bytes(messages: &[Value]) -> Result<usize, ProviderError> {
    measure(None, messages)
}

fn measure(entry: Option<&AiProviderEntry>, messages: &[Value]) -> Result<usize, ProviderError> {
    let mut total = InlineBudget::default();
    for row in messages {
        if let Some(parts) = row["media"].as_array() {
            for part in parts {
                let (kind, reference) = from_saved(part)?;
                if reference.local_reference {
                    continue;
                }
                if let Some(entry) = entry {
                    check_format(entry, kind, &reference.name)?;
                }
                total.charge(base64_len(reference.bytes))?;
            }
        }
        if let Some(part) = row.get("input_audio") {
            if let Some(entry) = entry {
                check_format(entry, MediaKind::Audio, "audition.wav")?;
            }
            let data = inline_data(part)?;
            total.charge(data.len())?;
        }
    }
    Ok(total.0)
}

#[derive(Default)]
pub(super) struct InlineBudget(usize);

impl InlineBudget {
    pub(super) fn charge(&mut self, encoded: usize) -> Result<(), ProviderError> {
        self.0 = self.0.saturating_add(encoded);
        if self.0 > MAX_REQUEST_INLINE_BYTES {
            return Err(ProviderError::config(format!(
                "Attachments exceed the {} inline request limit (base64). Use a shorter excerpt, compact the conversation explicitly or start a new session.",
                megabytes(MAX_REQUEST_INLINE_BYTES as u64)
            )));
        }
        Ok(())
    }
}

/// The composer can still notify the user about an attachment changed before
/// its first send. A previous listening result must refer to its original bytes.
pub(crate) fn verify_replay(
    messages: &[Value],
    notices: &[MediaNotice],
) -> Result<(), ProviderError> {
    // A tool reply can follow the latest human request without another
    // human message. That attachment has already been heard.
    let current = messages.iter().rposition(|row| row["role"] != "system");
    for (index, row) in messages.iter().enumerate() {
        let Some(parts) = row["media"].as_array() else {
            continue;
        };
        if Some(index) == current && row["role"] == "user" && !crate::ai::sessions::is_audition(row)
        {
            continue;
        }
        for part in parts {
            if part["kind"] == "audio"
                && part["local_reference"] != true
                && let Some(notice) = notices.iter().find(|notice| part["path"] == notice.path)
            {
                let issue = if notice.missing {
                    "is unavailable"
                } else {
                    "has changed"
                };
                return Err(ProviderError::config(format!(
                    "Earlier audio {} {issue}. Restore the original file, compact the conversation explicitly or start a new session.",
                    notice.name
                )));
            }
        }
    }
    Ok(())
}
