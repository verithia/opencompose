//! Bounded, read-only discovery from portable receipts. The latest-receipt
//! index is independent, so missing or corrupt indexes cannot hide old versions.

use super::*;

const MAX_DIRECTORY_ENTRIES: usize = 1024;
const MAX_VERIFICATION_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_HISTORY_PAGE: usize = 8;

#[derive(Default)]
pub struct HistoryPage {
    pub receipts: Vec<SampleReceipt>,
    pub next_offset: Option<usize>,
    pub scan_truncated: bool,
}

impl SampleStore {
    /// List verified audio and sidecar pairs without consulting or replacing
    /// the index. Offsets apply to receipts matching the caller's filters.
    pub fn history_page(
        &self,
        offset: usize,
        limit: usize,
        matches: impl Fn(&SampleReceipt) -> bool,
        check_directory: impl Fn() -> Result<(), SampleError>,
    ) -> Result<HistoryPage, SampleError> {
        check_directory()?;
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(HistoryPage::default());
            }
            Err(error) => return Err(store_io(error)),
        };
        let mut page = HistoryPage::default();
        let mut candidates = Vec::new();
        for (index, entry) in entries.take(MAX_DIRECTORY_ENTRIES + 1).enumerate() {
            if index == MAX_DIRECTORY_ENTRIES {
                page.scan_truncated = true;
                break;
            }
            let entry = entry.map_err(store_io)?;
            let path = entry.path();
            if entry.file_name() == INDEX_FILE || path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            check_directory()?;
            let Ok(receipt) = BoundedRegularFile::try_open_no_follow(&path, MAX_SIDECAR_BYTES)
            else {
                continue;
            };
            let Some(receipt) = receipt.read().ok().and_then(|bytes| decode_sidecar(&bytes)) else {
                continue;
            };
            // Ignore the historical absolute path. Only the sibling named by
            // this receipt can qualify for use in the current project.
            let audio = self.dir.join(&receipt.file);
            if sample_sidecar_path(&audio) == path && matches(&receipt) {
                candidates.push(receipt);
            }
        }
        candidates.sort_by(|left, right| {
            right
                .fetched_at
                .cmp(&left.fetched_at)
                .then(left.file.cmp(&right.file))
        });
        let limit = limit.clamp(1, MAX_HISTORY_PAGE);
        let mut verification_bytes = 0;
        for (index, mut receipt) in candidates.into_iter().enumerate().skip(offset) {
            if page.receipts.len() == limit
                || verification_bytes + receipt.bytes > MAX_VERIFICATION_BYTES
            {
                page.next_offset = Some(index);
                break;
            }
            check_directory()?;
            let audio = self.dir.join(&receipt.file);
            let Ok(file) = BoundedRegularFile::try_open_no_follow(&audio, receipt.bytes as usize)
            else {
                continue;
            };
            if file.metadata().len() != receipt.bytes {
                continue;
            }
            verification_bytes += receipt.bytes;
            let Ok((bytes, file)) = file.read_with_handle() else {
                continue;
            };
            if crate::store_format::audio_extension(&bytes).is_none()
                || !receipt
                    .sha256
                    .eq_ignore_ascii_case(&hex(&Sha256::digest(&bytes)))
                || !Handle::from_file(file)
                    .is_ok_and(|identity| still_names_file(&audio, &identity))
            {
                continue;
            }
            receipt.path = audio.display().to_string();
            page.receipts.push(receipt);
        }
        check_directory()?;
        Ok(page)
    }
}
