//! Resolve the delivery profile from the actual provider and model.
use super::{Catalog, CatalogModel, CatalogProvider};
use crate::{
    ai::limits::{self, Overrides, live_file::LiveFile},
    commands::AiProviderEntry,
    private_fs,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex},
};

const AUDIO_CATALOG: &str = "audio-catalog.json";

/// Audio input fields are independent until the final profile is resolved.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioInputFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formats: Option<Vec<String>>,
    /// The model's documented encoder cost, where the catalog knows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_second: Option<u32>,
}

impl AudioInputFields {
    pub(in crate::ai) fn validate(&self, path: &str) -> Result<(), String> {
        if self
            .channels
            .is_some_and(|channels| !(1..=2).contains(&channels))
        {
            return Err(format!("{path}.channels must be 1 or 2"));
        }
        if self
            .sample_rate
            .is_some_and(|rate| !(8_000..=48_000).contains(&rate))
        {
            return Err(format!(
                "{path}.sample_rate must be between 8000 and 48000 Hz"
            ));
        }
        if self
            .tokens_per_second
            .is_some_and(|rate| !(1..=10_000).contains(&rate))
        {
            return Err(format!(
                "{path}.tokens_per_second must be between 1 and 10000"
            ));
        }
        if let Some(formats) = &self.formats
            && (formats.is_empty()
                || formats.len() > 16
                || formats.iter().any(|format| {
                    format.is_empty()
                        || format.len() > 16
                        || !format
                            .bytes()
                            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
                }))
        {
            return Err(format!(
                "{path}.formats must list 1 to 16 lowercase container names"
            ));
        }
        Ok(())
    }

    pub(in crate::ai) fn apply(&mut self, newer: Option<&Self>) {
        if let Some(newer) = newer {
            self.channels = newer.channels.or(self.channels);
            self.sample_rate = newer.sample_rate.or(self.sample_rate);
            self.tokens_per_second = newer.tokens_per_second.or(self.tokens_per_second);
            if let Some(formats) = &newer.formats {
                self.formats = Some(formats.clone());
            }
        }
    }

    pub(super) fn resolved(self) -> AudioInput {
        AudioInput {
            channels: self.channels.unwrap_or(1),
            sample_rate: self.sample_rate.unwrap_or(AudioInput::DEFAULT_SAMPLE_RATE),
            formats: self
                .formats
                .unwrap_or_else(|| vec!["wav".into(), "mp3".into()]),
            tokens_per_second: self.tokens_per_second,
        }
    }
}

/// The complete input profile captured by a request for an audio-capable model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioInput {
    pub channels: u8,
    pub sample_rate: u32,
    pub formats: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_second: Option<u32>,
}

impl AudioInput {
    /// Also used when a terminal harness has not selected a model profile.
    pub const DEFAULT_SAMPLE_RATE: u32 = 48_000;
}

impl From<AudioInput> for AudioInputFields {
    fn from(input: AudioInput) -> Self {
        Self {
            channels: Some(input.channels),
            sample_rate: Some(input.sample_rate),
            formats: Some(input.formats),
            tokens_per_second: input.tokens_per_second,
        }
    }
}

/// A data-declared family matches a literal leading model ID fragment.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioFamily {
    prefixes: Vec<String>,
    audio_input: AudioInputFields,
}

fn matching_family<'a>(families: &'a [AudioFamily], model: &str) -> Option<&'a AudioInputFields> {
    families
        .iter()
        .flat_map(|family| family.prefixes.iter().map(move |prefix| (prefix, family)))
        .filter(|(prefix, _)| model.starts_with(prefix.as_str()))
        .max_by_key(|(prefix, _)| prefix.len())
        .map(|(_, family)| &family.audio_input)
}

pub(super) fn validate_families(families: &[AudioFamily], path: &str) -> Result<(), String> {
    let mut prefixes = std::collections::BTreeSet::new();
    for (ordinal, family) in families.iter().enumerate() {
        let path = format!("{path}.{ordinal}");
        if family.prefixes.is_empty() {
            return Err(format!("{path}.prefixes must name a model family"));
        }
        for prefix in &family.prefixes {
            limits::validate_model_key(prefix)?;
            if !prefixes.insert(prefix) {
                return Err(format!("{path}.prefixes repeats {prefix}"));
            }
        }
        family
            .audio_input
            .validate(&format!("{path}.audio_input"))?;
    }
    Ok(())
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderUpdate {
    #[serde(default)]
    audio_input: Option<AudioInputFields>,
    #[serde(default)]
    audio_families: Vec<AudioFamily>,
    #[serde(default)]
    models: BTreeMap<String, AudioInputFields>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CatalogUpdate {
    #[serde(default)]
    audio_families: Vec<AudioFamily>,
    #[serde(default)]
    providers: BTreeMap<String, ProviderUpdate>,
}

impl CatalogUpdate {
    fn parse(text: &str) -> Result<Self, String> {
        let layer: Self = serde_json::from_str(text).map_err(|error| error.to_string())?;
        validate_families(&layer.audio_families, "audio_families")?;
        for (provider, update) in &layer.providers {
            limits::validate_provider_key(provider)?;
            let path = format!("providers.{provider}");
            if let Some(fields) = &update.audio_input {
                fields.validate(&format!("{path}.audio_input"))?;
            }
            validate_families(&update.audio_families, &format!("{path}.audio_families"))?;
            for (id, fields) in &update.models {
                limits::validate_model_key(id)?;
                fields.validate(&format!("{path}.models.{id}"))?;
            }
        }
        Ok(layer)
    }

    fn apply(
        &self,
        result: &mut AudioInputFields,
        provider: &str,
        model: &str,
        alias: Option<&str>,
    ) {
        if let Some(update) = self.providers.get(provider) {
            result.apply(update.audio_input.as_ref());
            result.apply(matching_family(&update.audio_families, model));
            result.apply(
                update
                    .models
                    .get(model)
                    .or_else(|| update.models.get(alias?)),
            );
        }
    }
}

static UPDATED: LazyLock<Mutex<LiveFile<CatalogUpdate>>> = LazyLock::new(Default::default);

pub(super) fn updated() -> CatalogUpdate {
    let path = private_fs::config_dir().join("ai").join(AUDIO_CATALOG);
    UPDATED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .refresh(&path, CatalogUpdate::parse)
        .clone()
}

pub(super) struct Registry<'a> {
    pub catalog: &'a Catalog,
    pub updated: &'a CatalogUpdate,
    pub overrides: &'a Overrides,
}

fn provider_card<'a>(provider: &'a CatalogProvider, model: &str) -> Option<&'a CatalogModel> {
    let lookup = |id: &str| {
        provider
            .models
            .iter()
            .find(|card| card.id == id)
            .or_else(|| {
                let alias = provider.aliases.get(id)?;
                provider.models.iter().find(|card| card.id == *alias)
            })
    };
    lookup(model).or_else(|| super::normalised_id(model).as_deref().and_then(lookup))
}

impl Registry<'_> {
    pub(super) fn for_entry(&self, entry: &AiProviderEntry) -> Option<AudioInput> {
        let provider = super::endpoint_host(&entry.endpoint).and_then(|host| {
            let mut candidates = self.catalog.providers.iter().filter(|provider| {
                provider.wire == entry.wire()
                    && provider
                        .hosts
                        .iter()
                        .any(|value| value.eq_ignore_ascii_case(&host))
            });
            let first = candidates.next()?;
            if first.id == entry.id {
                Some(first)
            } else {
                candidates
                    .find(|provider| provider.id == entry.id)
                    .or(Some(first))
            }
        });
        // A proxy can carry a known text-only model. A broad endpoint flag
        // must not enable sending audio to it. Never borrow a different
        // provider's rate, formats or permission to send.
        let mut fallback = entry.capabilities.audio_in;
        if fallback && provider.is_none_or(|host| provider_card(host, &entry.model).is_none()) {
            fallback = self
                .catalog
                .providers
                .iter()
                .filter(|candidate| candidate.wire == entry.wire())
                .all(|candidate| {
                    provider_card(candidate, &entry.model).is_none_or(|model| model.inputs().audio)
                });
        }
        self.resolve(provider, &entry.id, &entry.model, fallback)
    }

    pub(super) fn for_model(
        &self,
        provider: &CatalogProvider,
        model: &CatalogModel,
    ) -> Option<AudioInput> {
        self.resolve(
            Some(provider),
            &provider.id,
            &model.id,
            model.inputs().audio,
        )
    }

    fn resolve(
        &self,
        provider: Option<&CatalogProvider>,
        saved_provider: &str,
        model: &str,
        fallback: bool,
    ) -> Option<AudioInput> {
        let known = provider.and_then(|provider| provider_card(provider, model));
        let alias = known
            .map(|card| card.id.as_str())
            .filter(|id| *id != model)
            .or_else(|| provider?.aliases.get(model).map(String::as_str));
        let mut supported = known.map_or(fallback, |card| card.inputs().audio);
        let mut fields = AudioInputFields::default();
        fields.apply(matching_family(&self.catalog.audio_families, model));
        if let Some(provider) = provider {
            fields.apply(provider.audio_input.as_ref());
            fields.apply(matching_family(&provider.audio_families, model));
        }
        fields.apply(known.and_then(|card| card.audio_input.as_ref()));
        fields.apply(matching_family(&self.updated.audio_families, model));
        let catalog_provider = provider.map(|provider| provider.id.as_str());
        for key in catalog_provider
            .filter(|key| *key != saved_provider)
            .into_iter()
            .chain([saved_provider])
        {
            self.updated.apply(&mut fields, key, model, alias);
        }
        for key in catalog_provider
            .filter(|key| *key != saved_provider)
            .into_iter()
            .chain([saved_provider])
        {
            fields.apply(self.overrides.provider_audio_input.get(key));
            if let Some(override_) = self
                .overrides
                .get(key, model)
                .or_else(|| self.overrides.get(key, alias?))
            {
                supported = override_.input.audio;
                fields.apply(override_.audio_input.as_ref());
            }
        }
        supported.then(|| fields.resolved())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{AiCapabilities, ProviderKind, Wire};

    fn fixture() -> Catalog {
        super::super::parse(r#"{
            "version":"test",
            "audio_families":[{"prefixes":["sample-"],"audio_input":{"sample_rate":12000}}],
            "providers":[
                {"id":"first","name":"First","wire":"openai-chat-completions","hosts":["first.test"],
                 "audio_input":{"channels":1,"formats":["wav","flac"]},
                 "aliases":{"old":"shared"},
                 "models":[{
                    "id":"shared","name":"First Model","context":1000,"max_output":100,"status":"active",
                    "audio_input":{"sample_rate":16000},
                    "capabilities":{"text":true,"audio_in":true}
                 }]},
                {"id":"second","name":"Second","wire":"openai-chat-completions","hosts":["second.test"],
                 "models":[{
                    "id":"shared","name":"Second Model","context":1000,"max_output":100,"status":"active",
                    "audio_input":{"sample_rate":44100},
                    "capabilities":{"text":true,"audio_in":true}
                 },{
                    "id":"silent","name":"Silent Model","context":1000,"max_output":100,"status":"active",
                    "capabilities":{"text":true,"audio_in":false}
                 }]}
            ]
        }"#).unwrap()
    }

    fn entry(host: &str, id: &str, model: &str) -> AiProviderEntry {
        AiProviderEntry {
            id: id.into(),
            name: id.into(),
            kind: ProviderKind::OpenAiChatCompletions,
            wire: Some(Wire::OpenAiChatCompletions),
            auth: Default::default(),
            auth_provider: None,
            oauth_allowed_hosts: vec![],
            endpoint: format!("https://{host}/chat/completions"),
            model: model.into(),
            models: vec![],
            context_length: 1000,
            max_tokens: 100,
            temperature: 0.3,
            thinking_level: "medium".into(),
            capabilities: AiCapabilities {
                audio_in: true,
                ..Default::default()
            },
        }
    }

    #[test]
    fn audio_is_resolved_within_the_actual_provider() {
        let catalog = fixture();
        let updated = CatalogUpdate::default();
        let overrides = Overrides::default();
        let profiles = Registry {
            catalog: &catalog,
            updated: &updated,
            overrides: &overrides,
        };
        for (host, saved_id, model, expected) in [
            ("first.test", "renamed", "shared", Some(16_000)),
            ("first.test", "renamed", "old", Some(16_000)),
            ("second.test", "first", "shared", Some(44_100)),
            ("second.test", "second", "old", Some(48_000)),
            ("second.test", "second", "silent", None),
            ("second.test", "second", "vendor/silent:latest", None),
            ("proxy.test", "first", "shared", Some(48_000)),
            ("proxy.test", "local", "sample-audio", Some(12_000)),
            ("proxy.test", "local", "silent", None),
            ("first.test", "local", "silent", None),
            ("proxy.test", "local", "vendor/silent:latest", None),
        ] {
            let profile = profiles.for_entry(&entry(host, saved_id, model));
            assert_eq!(
                profile.map(|profile| profile.sample_rate),
                expected,
                "{host} {model}"
            );
        }
    }

    #[test]
    fn audio_layers_override_individual_fields() {
        let catalog = fixture();
        let updated = CatalogUpdate::parse(
            r#"{"providers":{"first":{"models":{
            "shared":{"sample_rate":24000,"formats":["wav","ogg"]}
        }}}}"#,
        )
        .unwrap();
        let overrides = limits::parse(
            r#"{
            "provider_audio_input":{"saved":{"channels":2}},
            "providers":{"saved":{"shared":{
                "context":1000,"max_output":100,"input":{"text":true,"audio":true},
                "audio_input":{"sample_rate":32000}
            }}}
        }"#,
        )
        .unwrap();
        let registry = Registry {
            catalog: &catalog,
            updated: &updated,
            overrides: &overrides,
        };
        let profile = registry
            .for_entry(&entry("first.test", "saved", "shared"))
            .unwrap();
        assert_eq!(profile.channels, 2);
        assert_eq!(profile.sample_rate, 32_000);
        assert_eq!(profile.formats, ["wav", "ogg"]);
        let catalog_profile = registry
            .for_model(&catalog.providers[0], &catalog.providers[0].models[0])
            .unwrap();
        assert_eq!(catalog_profile.sample_rate, 24_000);
        assert_eq!(catalog_profile.channels, 1);
    }

    #[test]
    fn audio_catalog_reloads_valid_updates_and_keeps_the_last_valid_snapshot() {
        let path = oc_test_support::temp_path("opencompose-audio-profile", "audio-catalog.json");
        let catalog = fixture();
        let overrides = Overrides::default();
        let target = entry("first.test", "first", "shared");
        let mut local: LiveFile<CatalogUpdate> = LiveFile::default();
        let mut rate = || {
            Registry {
                catalog: &catalog,
                updated: local.refresh(&path, CatalogUpdate::parse),
                overrides: &overrides,
            }
            .for_entry(&target)
            .unwrap()
            .sample_rate
        };
        assert_eq!(rate(), 16_000);
        for (text, expected) in [
            (
                r#"{"providers":{"first":{"models":{"shared":{"sample_rate":22050}}}}}"#,
                22_050,
            ),
            (
                r#"{"providers":{"first":{"models":{"shared":{"sample_rate":80000}}}}}"#,
                22_050,
            ),
            (
                r#"{"providers":{"first":{"models":{"shared":{"sample_rate":44100}}}}}"#,
                44_100,
            ),
        ] {
            private_fs::write_atomic(&path, text.as_bytes()).unwrap();
            assert_eq!(rate(), expected);
        }
        std::fs::remove_file(&path).unwrap();
        assert_eq!(rate(), 16_000);
    }
}
