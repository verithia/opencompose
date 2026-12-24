//! The playthrough dialog and the encoder share the same rate controls.
//! Targets describe encoder settings, not a promise about the size of an MP4.

use serde::{Deserialize, Serialize};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum VideoRate {
    Automatic,
    Quality { crf: u8 },
    Target { kbps: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Encoding {
    pub video: VideoRate,
    pub audio_kbps: u16,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct EncodingChoices {
    pub defaults: Encoding,
    pub quality_levels: &'static [u8],
    pub audio_kbps: &'static [u16],
    pub min_video_kbps: u32,
    pub max_video_kbps: u32,
    pub initial_video_kbps: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VideoEncoder {
    X264,
    VideoToolbox,
    Mpeg4,
}

impl VideoEncoder {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::X264 => "libx264",
            Self::VideoToolbox => "h264_videotoolbox",
            Self::Mpeg4 => "mpeg4",
        }
    }

    pub(super) fn detect(listing: &str) -> Option<Self> {
        // The FFmpeg table also lists encoders such as libx264rgb and
        // aac_at. Only the exact names can be used by the muxing command.
        let has = |name| {
            listing
                .lines()
                .any(|line| line.split_whitespace().nth(1) == Some(name))
        };
        if !has("aac") {
            return None;
        }
        [Self::X264, Self::VideoToolbox, Self::Mpeg4]
            .into_iter()
            .find(|encoder| has(encoder.name()))
    }

    pub(super) fn choices(self) -> EncodingChoices {
        const STANDARD: u8 = 20;
        let quality_levels: &[u8] = match self {
            Self::X264 => &[23, STANDARD, 17],
            _ => &[],
        };
        EncodingChoices {
            defaults: Encoding {
                video: if quality_levels.is_empty() {
                    VideoRate::Automatic
                } else {
                    VideoRate::Quality { crf: STANDARD }
                },
                audio_kbps: 192,
            },
            quality_levels,
            audio_kbps: &[128, 192, 256, 320],
            min_video_kbps: 250,
            max_video_kbps: 50_000,
            initial_video_kbps: 4_000,
        }
    }

    pub(super) fn configure(self, requested: Option<Encoding>) -> Result<Encoding, String> {
        let choices = self.choices();
        let encoding = requested.unwrap_or(choices.defaults);
        if !choices.audio_kbps.contains(&encoding.audio_kbps) {
            return Err(format!(
                "Unsupported AAC target of {} kbps",
                encoding.audio_kbps
            ));
        }
        let valid = match encoding.video {
            VideoRate::Automatic => choices.quality_levels.is_empty(),
            VideoRate::Quality { crf } => choices.quality_levels.contains(&crf),
            VideoRate::Target { kbps } => {
                (choices.min_video_kbps..=choices.max_video_kbps).contains(&kbps)
            }
        };
        if !valid {
            return Err(format!("Unsupported video rate for {}", self.name()));
        }
        Ok(encoding)
    }

    pub(super) fn apply(self, command: &mut Command, encoding: Encoding) {
        command.args(["-c:v", self.name()]);
        if self == Self::X264 {
            command.args(["-preset", "fast"]);
        }
        match encoding.video {
            VideoRate::Automatic => {}
            VideoRate::Quality { crf } => {
                command.arg("-crf").arg(crf.to_string());
            }
            VideoRate::Target { kbps } => {
                command.arg("-b:v").arg(format!("{kbps}k"));
            }
        }
        command
            .args(["-c:a", "aac", "-b:a"])
            .arg(format!("{}k", encoding.audio_kbps));
    }
}
