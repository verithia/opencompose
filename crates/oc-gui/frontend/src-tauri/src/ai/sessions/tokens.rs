//! The conversation size estimate shared by admission, compaction and the
//! token budget. One estimator owns the accounting of message text, tool
//! envelopes, reasoning and attachments.

use crate::ai::{
    Block, ProviderRequest, ToolSpec,
    media::{MediaData, MediaKind},
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The token side of a wire's budget, sized from the model's context window
/// with the same estimator the store's compaction uses.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TokenBudget {
    /// The model's input window. A wire measured above it is not sent.
    pub window: u64,
    /// Tokens every request carries beside the wire: the tool list.
    pub fixed: u64,
    /// Positions per second of audio, independent of the PCM sample rate.
    pub audio_rate: Option<u32>,
    /// Reported over estimated input of the last request, at least 1, so a
    /// provider whose tokenizer counts more than the estimate is measured by
    /// what it reported.
    pub scale: f64,
    /// Output tokens the model may write; held back from the trigger.
    pub max_output: u64,
    /// Tokens the compaction prompt costs; held back from the trigger.
    pub prompt_tokens: u64,
}

/// The highest scale a report may set; anything above is a broken report.
const MAX_SCALE: f64 = 4.0;

impl TokenBudget {
    /// `None` when the window is unknown (0 or 1).
    pub fn new(window: u64, fixed: u64) -> Option<Self> {
        (window > 1).then_some(Self {
            window,
            fixed,
            audio_rate: None,
            scale: 1.0,
            max_output: 0,
            prompt_tokens: 0,
        })
    }

    /// A saved conversation excludes the system rows which a live wire includes.
    pub(crate) fn with_overhead(mut self, extra: u64) -> Self {
        self.fixed = self.fixed.saturating_add(extra);
        self
    }

    /// The estimate before calibration: text, attachments and the fixed part.
    fn estimate(&self, wire: &[Value]) -> u64 {
        estimate_tokens(wire)
            .saturating_add(media_tokens_at_rate(wire, self.audio_rate))
            .saturating_add(self.fixed)
    }

    /// The wire's size in tokens: the estimate, or what the provider reported
    /// for the same wire when that is larger.
    pub fn measure(&self, wire: &[Value]) -> u64 {
        (self.estimate(wire) as f64 * self.scale).ceil() as u64
    }

    /// An upper bound, before rendering. Only charge rows that even a text
    /// fold must keep. The resolved request still accounts for the receipt,
    /// any remaining prose and the actual audio headers before dispatch.
    pub(crate) fn listening_room(&self, wire: &[Value], pending: &[Value], clips: usize) -> f64 {
        let pinned = wire
            .iter()
            .filter(|row| row["role"] == "system" || crate::ai::media::carries_media(row))
            .chain(pending);
        let used = pinned.fold(self.fixed, |count, row| {
            count
                .saturating_add(message_tokens(row))
                .saturating_add(media_tokens_at_rate(
                    std::slice::from_ref(row),
                    self.audio_rate,
                ))
        });
        // A pinned request may shrink the reply, but it must allow at least one
        // output position. Each excerpt rounds up independently.
        let input = (self.window.saturating_sub(1) as f64 / self.scale).floor() as u64;
        let per_clip = input.saturating_sub(used) / clips.max(1) as u64;
        per_clip as f64 / f64::from(self.audio_rate.unwrap_or(AUDIO_TOKENS_PER_SECOND).max(1))
    }

    pub(crate) fn delivered_seconds(row: &Value) -> Option<f64> {
        inline_wav_seconds(row["input_audio"]["data"].as_str()?)
    }

    /// Learns from a provider's reported input for exactly `wire`. A report
    /// below the estimate leaves the estimate in charge.
    pub fn calibrate(&mut self, wire: &[Value], reported: u64) {
        let estimate = self.estimate(wire).max(1);
        let scale = reported as f64 / estimate as f64;
        if scale.is_finite() {
            self.scale = scale.clamp(1.0, MAX_SCALE);
        }
    }

    /// The size above which a wire compacts, from the same function the store
    /// uses so admission and the loop never disagree.
    pub fn limit(&self) -> u64 {
        super::compaction_threshold(self.window, self.max_output, self.prompt_tokens)
    }

    /// Holds back the output the model may write and the compaction prompt, so
    /// the trigger leaves room for both.
    pub fn for_compaction(mut self, max_output: u64, prompt_tokens: u64) -> Self {
        self.max_output = max_output;
        self.prompt_tokens = prompt_tokens;
        self
    }

    /// The share a fold aims for, so the next rounds do not fold again at once.
    pub(crate) fn target(&self) -> u64 {
        (self.window as f64 * super::AUTO_COMPACT_TARGET_FRACTION) as u64
    }
}

/// An estimate, not a tokenizer: about four ASCII characters per token, one
/// token per non-ASCII character (CJK text tokenizes near one per character),
/// plus a small per-message overhead. Monotone in the messages it is given.
pub fn estimate_tokens(messages: &[Value]) -> u64 {
    messages.iter().map(message_tokens).sum()
}

fn message_tokens(message: &Value) -> u64 {
    let mut tokens = 4;
    if let Some(content) = message["content"].as_str() {
        tokens += text_tokens(content);
    }
    // Match the provider replay path. UI-only metadata and local audio
    // descriptors are filtered by the same helpers as turns_from_wire.
    if message["role"] == "assistant" {
        tokens += message.get("provider_state").map_or(0, value_tokens);
        tokens += crate::ai::message_extra(message)
            .as_ref()
            .map_or(0, value_tokens);
    } else if message["role"] == "tool" {
        tokens += text_tokens(message["tool_call_id"].as_str().unwrap_or_default());
    }
    if let Some(calls) = message["tool_calls"].as_array() {
        for call in calls {
            tokens += text_tokens(call["id"].as_str().unwrap_or_default());
            tokens += crate::ai::tool_call_extra(call)
                .as_ref()
                .map_or(0, value_tokens);
            tokens += text_tokens(call["function"]["name"].as_str().unwrap_or_default());
            tokens += text_tokens(call["function"]["arguments"].as_str().unwrap_or_default());
        }
    }
    // Reasoning is replayed to the provider, so it occupies the context too.
    if let Some(thinking) = message["thinking"].as_array() {
        for entry in thinking {
            tokens += text_tokens(entry["text"].as_str().unwrap_or_default());
            tokens += text_tokens(entry["signature"].as_str().unwrap_or_default());
            tokens += text_tokens(entry["redacted"].as_str().unwrap_or_default());
        }
    }
    tokens
}

/// Tokens of plain text under the conversation estimator, for callers that
/// size a prompt rather than a saved message.
pub fn estimate_text_tokens(text: &str) -> u64 {
    text_tokens(text)
}

fn text_tokens(text: &str) -> u64 {
    let mut units = 0u64;
    for character in text.chars() {
        units += if character.is_ascii() { 1 } else { 4 };
    }
    units.div_ceil(4)
}

/// Tokens of any serialized payload under the same rule as the conversation,
/// for parts of a request the store does not save, such as the tool list.
pub fn value_tokens(value: &Value) -> u64 {
    text_tokens(&value.to_string())
}

/// What one image costs a provider, about a full-resolution tile set. Images
/// carry no size the store can read, so every image counts the same.
pub const IMAGE_TOKENS: u64 = 1_600;
/// Audio input tokens per second of sound, a common provider rate.
const AUDIO_TOKENS_PER_SECOND: u32 = 32;
/// Bytes per second assumed for compressed audio whose duration is unknown.
const COMPRESSED_AUDIO_BYTES_PER_SECOND: u64 = 16_000;
/// Bytes per second of the 16-bit stereo 44.1 kHz WAV an inline clip carries.
const WAV_BYTES_PER_SECOND: u64 = 176_400;
const WAV_PREFIX_BASE64: usize = 8_192;

fn audio_tokens(seconds: f64, rate: u32) -> u64 {
    (seconds.max(0.0) * f64::from(rate)).ceil() as u64
}

fn bytes_to_seconds(mime: &str, bytes: u64) -> f64 {
    let bitrate = if mime == "audio/wav" {
        WAV_BYTES_PER_SECOND
    } else {
        COMPRESSED_AUDIO_BYTES_PER_SECOND
    };
    bytes as f64 / bitrate as f64
}

fn base64_bytes(data: &str) -> Option<u64> {
    if !data.len().is_multiple_of(4) {
        return None;
    }
    let padding = data
        .bytes()
        .rev()
        .take_while(|byte| *byte == b'=')
        .take(3)
        .count();
    (padding <= 2).then_some(data.len() as u64 / 4 * 3 - padding as u64)
}

/// Read only the WAV header of a sent payload. Long metadata chunks fall back
/// to the recorded duration or the existing conservative byte estimate.
fn inline_wav_seconds(data: &str) -> Option<f64> {
    let bytes = base64_bytes(data)?;
    let prefix = data.as_bytes().get(..data.len().min(WAV_PREFIX_BASE64))?;
    let header = base64::engine::general_purpose::STANDARD
        .decode(prefix)
        .ok()?;
    let wave = hound::WavReader::new(std::io::Cursor::new(header)).ok()?;
    let spec = wave.spec();
    let frames = u64::from(wave.duration());
    let pcm_bytes = frames
        .checked_mul(u64::from(spec.channels))?
        .checked_mul(u64::from(spec.bits_per_sample.div_ceil(8)))?;
    (spec.sample_rate > 0 && pcm_bytes > 0 && pcm_bytes <= bytes)
        .then(|| frames as f64 / f64::from(spec.sample_rate))
}

fn finite_duration(duration: Option<f64>) -> Option<f64> {
    duration.filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
}

/// The attachments a request carries, estimated apart from the text because
/// their cost depends on their kind and length, not on their descriptor. A
/// disk-only reference is not sent and costs nothing.
#[cfg(test)]
pub fn media_tokens(messages: &[Value]) -> u64 {
    media_tokens_at_rate(messages, None)
}

fn media_tokens_at_rate(messages: &[Value], rate: Option<u32>) -> u64 {
    let audio = |seconds| audio_tokens(seconds, rate.unwrap_or(AUDIO_TOKENS_PER_SECOND));
    let mut tokens = 0u64;
    for message in messages {
        for entry in message["media"].as_array().into_iter().flatten() {
            if entry["local_reference"].as_bool() == Some(true) {
                continue;
            }
            let cost = match entry["kind"].as_str() {
                Some("image") => IMAGE_TOKENS,
                _ => audio(
                    finite_duration(entry["duration_secs"].as_f64()).unwrap_or_else(|| {
                        bytes_to_seconds(
                            entry["mime"].as_str().unwrap_or_default(),
                            entry["bytes"].as_u64().unwrap_or(0),
                        )
                    }),
                ),
            };
            tokens = tokens.saturating_add(cost);
        }
        if let Some(data) = message["input_audio"]["data"].as_str() {
            let seconds = inline_wav_seconds(data)
                .unwrap_or_else(|| bytes_to_seconds("audio/wav", base64_bytes(data).unwrap_or(0)));
            tokens = tokens.saturating_add(audio(seconds));
        }
    }
    tokens
}

/// Position estimates for one prepared request. These figures describe the
/// input the application offered and remain separate from reported usage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestInputEstimate {
    pub system: u64,
    pub conversation: u64,
    pub tools: u64,
    pub media: u64,
    pub total: u64,
}

pub(crate) fn tool_tokens(spec: &ToolSpec) -> u64 {
    value_tokens(&json!({
        "name": spec.name,
        "description": spec.description,
        "parameters": spec.parameters,
    }))
}

pub(crate) fn estimate_request(
    request: &ProviderRequest,
    declared_audio_rate: Option<u32>,
) -> RequestInputEstimate {
    let mut estimate = RequestInputEstimate {
        system: request.system.as_deref().map_or(0, text_tokens),
        tools: request.tools.iter().map(tool_tokens).sum(),
        ..Default::default()
    };
    let rate = declared_audio_rate.unwrap_or(AUDIO_TOKENS_PER_SECOND);
    for turn in &request.turns {
        estimate.conversation += 4
            + turn.extra.as_ref().map_or(0, value_tokens)
            + turn.continuity.as_ref().map_or(0, value_tokens);
        for block in &turn.blocks {
            estimate.conversation += match block {
                Block::Text(text) => text_tokens(text),
                Block::Thinking {
                    text,
                    signature,
                    redacted,
                } => {
                    text_tokens(text)
                        + signature.as_deref().map_or(0, text_tokens)
                        + redacted.as_deref().map_or(0, text_tokens)
                }
                Block::ToolUse {
                    id,
                    name,
                    input,
                    extra,
                } => {
                    text_tokens(id)
                        + text_tokens(name)
                        + value_tokens(input)
                        + extra.as_ref().map_or(0, value_tokens)
                }
                Block::ToolResult {
                    call_id,
                    name,
                    content,
                    ..
                } => text_tokens(call_id) + text_tokens(name) + text_tokens(content),
                Block::Media { kind, mime, data } => {
                    let source = data.source();
                    if !source.local_reference {
                        let tokens = match kind {
                            MediaKind::Image => IMAGE_TOKENS,
                            MediaKind::Audio => {
                                let actual = match data {
                                    MediaData::Inline { base64, .. } if mime == "audio/wav" => {
                                        inline_wav_seconds(base64)
                                    }
                                    _ => None,
                                };
                                let seconds = actual
                                    .or_else(|| finite_duration(source.duration_secs))
                                    .unwrap_or_else(|| bytes_to_seconds(mime, source.bytes));
                                audio_tokens(seconds, rate)
                            }
                        };
                        estimate.media = estimate.media.saturating_add(tokens);
                    }
                    0
                }
            };
        }
    }
    estimate.total = [
        estimate.system,
        estimate.conversation,
        estimate.tools,
        estimate.media,
    ]
    .into_iter()
    .fold(0, u64::saturating_add);
    estimate
}

#[test]
fn replay_accounts_for_continuity_and_keeps_local_fields_out() {
    let plain = json!({"role":"assistant","content":"look"});
    let mut replay = plain.clone();
    replay["message_meta"] = json!({"local":"a".repeat(8000)});
    let baseline = estimate_tokens(&[plain]);
    assert_eq!(estimate_tokens(std::slice::from_ref(&replay)), baseline);
    replay["provider_state"] = json!({"handle":"c".repeat(4000)});
    replay["thinking"] = json!([{"redacted":"a".repeat(4000)}]);
    replay["opaque"] = json!("x".repeat(4000));
    let wire = [replay];
    assert!(estimate_tokens(&wire) >= baseline + 3000);
}

#[test]
fn accounting_estimates_delivered_frames_and_the_actual_offered_tools() {
    use crate::ai::{Role, Turn, media::MediaRef};
    let mut wave = std::io::Cursor::new(Vec::new());
    let mut writer = hound::WavWriter::new(
        &mut wave,
        hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for _ in 0..8_000 {
        writer.write_sample(0_i16).unwrap();
    }
    writer.finalize().unwrap();
    let bytes = wave.into_inner();
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    assert_eq!(
        media_tokens(&[json!({"input_audio":{"format":"wav","data":encoded}})]),
        16
    );

    let mut request = ProviderRequest {
        system: Some("System template".into()),
        turns: vec![Turn {
            role: Role::User,
            blocks: vec![Block::Media {
                kind: MediaKind::Audio,
                mime: "audio/wav".into(),
                data: MediaData::Inline {
                    source: MediaRef {
                        name: "take.wav".into(),
                        path: String::new(),
                        mime: "audio/wav".into(),
                        bytes: bytes.len() as u64,
                        duration_secs: Some(120.0),
                        sha256: "a".repeat(64),
                        local_reference: false,
                    },
                    base64: encoded,
                },
            }],
            continuity: None,
            extra: None,
        }],
        tools: vec![ToolSpec {
            name: "inspect".into(),
            description: "Read one track".into(),
            parameters: json!({ "type": "object" }),
        }],
        max_tokens: 20,
        temperature: 0.0,
        thinking_level: "medium".into(),
        stream: true,
    };
    let estimate = estimate_request(&request, Some(64));
    assert_eq!(estimate.media, 32);
    assert_eq!(estimate.tools, tool_tokens(&request.tools[0]));
    assert_eq!(
        estimate.total,
        estimate.system + estimate.conversation + estimate.tools + estimate.media
    );
    request.tools.clear();
    assert_eq!(
        estimate_request(&request, Some(64)).total,
        estimate.total - estimate.tools
    );
}

#[test]
fn listening_room_keeps_media_and_reserves_a_reply_across_profile_changes() {
    let mut budget = TokenBudget::new(2000, 200).unwrap();
    budget.audio_rate = Some(100);
    let audio = json!({"role":"user","media":[{"kind":"audio","duration_secs":2.0}]});
    let wire = [
        json!({"role":"assistant","content":"old ".repeat(4096)}),
        audio.clone(),
    ];
    let pending = [audio];
    assert_eq!(budget.listening_room(&wire, &pending, 2), 6.95);
    budget.audio_rate = Some(200);
    assert_eq!(budget.listening_room(&wire, &pending, 2), 2.475);
    budget.scale = 2.0;
    assert_eq!(budget.listening_room(&wire, &pending, 2), 0.0);
}
