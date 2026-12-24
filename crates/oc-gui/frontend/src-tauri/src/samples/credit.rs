//! Portable credit for audio adopted by the Samples panel.
use std::path::Path;

use oc_audio::bounded_file::BoundedRegularFile;
use oc_sample::{license::License, model::Quality, store::SampleReceipt};
use serde::{Deserialize, Serialize};

use crate::project_ownership::FileFingerprint;

const MAX_BYTES: usize = 64 * 1024;
const COMPANION_SUFFIX: &str = ".credits.json";

#[derive(Serialize, Deserialize)]
enum Schema {
    #[serde(rename = "opencompose.clip-sample.v1")]
    ClipSample,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Credit {
    schema: Schema,
    id: String,
    provider: String,
    name: String,
    license: License,
    attribution: String,
    source_url: String,
    quality: Quality,
    licence_accepted: bool,
    sha256: String,
}

impl Credit {
    fn matches(&self, audio: &FileFingerprint) -> bool {
        self.sha256 == audio.hex_digest()
    }
}

pub(crate) fn companion_path(audio: &Path) -> std::path::PathBuf {
    let mut companion = audio.as_os_str().to_owned();
    companion.push(COMPANION_SUFFIX);
    companion.into()
}

pub(crate) fn is_companion_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(COMPANION_SUFFIX))
        .is_some_and(|audio| oc_sample::store::is_sample_audio_path(Path::new(audio)))
}

pub(crate) fn encode(receipt: &SampleReceipt) -> Result<Vec<u8>, String> {
    let credit = Credit {
        schema: Schema::ClipSample,
        id: receipt.id.clone(),
        provider: receipt.provider.clone(),
        name: receipt.name.clone(),
        license: receipt.license.clone(),
        attribution: receipt.attribution.clone(),
        source_url: receipt.source_url.clone(),
        quality: receipt.quality,
        licence_accepted: receipt.licence_accepted,
        sha256: receipt.sha256.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&credit).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_BYTES {
        return Err("The sample credit exceeds the size limit.".into());
    }
    Ok(bytes)
}

pub(crate) fn matches_audio(bytes: &[u8], audio: &FileFingerprint) -> bool {
    parse(bytes).is_some_and(|credit| credit.matches(audio))
}

fn parse(bytes: &[u8]) -> Option<Credit> {
    if bytes.len() > MAX_BYTES {
        return None;
    }
    serde_json::from_slice(bytes).ok()
}

pub(crate) fn verify_market_credit(
    bytes: &[u8],
    audio_path: &Path,
    audio: &[u8],
) -> Result<(), String> {
    oc_sample::store::sidecar_matches_audio(bytes, audio_path, audio)
        .then_some(())
        .ok_or_else(|| "The market sample receipt does not match its audio. Restore the matching media and credit before relocating the project.".into())
}

/// Keep the exact bytes that qualify against the audio in the collection.
pub(crate) fn read_for_audio(
    path: &Path,
    audio_path: &Path,
    audio: &[u8],
    pulled: bool,
) -> Result<Option<Vec<u8>>, String> {
    let Some(bytes) = read_credit(path, pulled)? else {
        return Ok(None);
    };
    if pulled {
        verify_market_credit(&bytes, audio_path, audio)?;
        return Ok(Some(bytes));
    }
    let Some(credit) = parse(&bytes) else {
        return Ok(None);
    };
    let audio = FileFingerprint::of_bytes(None, audio);
    Ok(credit.matches(&audio).then_some(bytes))
}

pub(crate) fn read_credit(path: &Path, pulled: bool) -> Result<Option<Vec<u8>>, String> {
    use oc_audio::bounded_file::{FileAccess, ReadError};
    let file = match BoundedRegularFile::try_open_no_follow(
        path,
        if pulled {
            oc_sample::store::MAX_SIDECAR_BYTES
        } else {
            MAX_BYTES
        },
    ) {
        Ok(file) => file,
        Err(ReadError::Io(FileAccess::Missing, _)) => return Ok(None),
        Err(_) => return Err("Cannot open the sample credit within its size limit.".into()),
    };
    file.read()
        .map(Some)
        .map_err(|_| "Cannot read the sample credit.".into())
}
