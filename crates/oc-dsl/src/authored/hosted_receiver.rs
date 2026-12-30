//! Canonical hosted class identity shared by authored bindings and plugin loading.
use super::{
    AutomationClip, DeviceKind, Effect, EffectType, Level, PresetDefinition, PresetSource, Value,
};
use crate::address::{Address, EffectSelector};
use serde::{Deserialize, Serialize};

/// A `vst3:cid:<hex>[#<bundle key>]` selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vst3ClassSelector {
    pub cid: [u8; 16],
    pub bundle: Option<String>,
}

pub fn parse_vst3_class_selector(selector: &str) -> Option<Vst3ClassSelector> {
    if !selector.get(..9)?.eq_ignore_ascii_case("vst3:cid:") {
        return None;
    }
    let rest = &selector[9..];
    let (text, bundle) = rest
        .split_once('#')
        .map_or((rest, None), |(text, bundle)| (text, Some(bundle)));
    if text.len() != 32
        || !text.bytes().all(|byte| byte.is_ascii_hexdigit())
        || bundle
            .is_some_and(|key| key.len() != 64 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return None;
    }
    let mut cid = [0; 16];
    for (index, byte) in cid.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(Vst3ClassSelector {
        cid,
        bundle: bundle.map(str::to_ascii_lowercase),
    })
}

/// The current native class must match before a saved control can write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum HostedReceiver {
    Vst3(Vst3ClassSelector),
    Clap(String),
}

impl HostedReceiver {
    pub fn parse(selector: &str) -> Option<Self> {
        if let Some(class) = parse_vst3_class_selector(selector) {
            return Some(Self::Vst3(class));
        }
        Self::clap(selector.strip_prefix("clap:")?)
    }

    pub fn for_device(format: &str, selector: &str) -> Option<Self> {
        match format {
            "vst3" => parse_vst3_class_selector(selector).map(Self::Vst3),
            "clap" => Self::clap(selector.strip_prefix("clap:").unwrap_or(selector)),
            _ => None,
        }
    }

    fn clap(id: &str) -> Option<Self> {
        (!id.is_empty() && id.trim() == id && !id.chars().any(char::is_control))
            .then(|| Self::Clap(id.to_owned()))
    }

    pub fn for_source(source: &PresetSource) -> Option<Self> {
        match source {
            PresetSource::Device {
                kind: kind @ (DeviceKind::Vst3 | DeviceKind::Clap),
                plugin: Some(selector),
                ..
            } => Self::for_device(kind.token(), selector),
            _ => None,
        }
    }

    pub fn canonical_selector(&self) -> String {
        use std::fmt::Write;
        match self {
            Self::Vst3(class) => {
                let mut text = String::from("vst3:cid:");
                for byte in class.cid {
                    write!(text, "{byte:02x}").expect("formatting into a string");
                }
                if let Some(bundle) = &class.bundle {
                    text.push('#');
                    text.push_str(bundle);
                }
                text
            }
            Self::Clap(id) => format!("clap:{id}"),
        }
    }

    pub fn score_key(&self, id: u32, label: &str) -> String {
        match self {
            Self::Vst3(class) => {
                let mut raw = class.cid.map(|byte| byte as i8);
                if cfg!(windows) {
                    // The factory uses native COM GUID layout on Windows.
                    raw[..4].reverse();
                    raw[4..6].reverse();
                    raw[6..8].reverse();
                }
                crate::automation::vst3_automation_key(raw, id, label)
            }
            Self::Clap(plugin) => crate::automation::clap_automation_key(plugin, id, label),
        }
    }
}

impl TryFrom<String> for HostedReceiver {
    type Error = &'static str;

    fn try_from(selector: String) -> Result<Self, Self::Error> {
        Self::parse(&selector).ok_or("expected a canonical VST3 or CLAP receiver")
    }
}

impl From<HostedReceiver> for String {
    fn from(receiver: HostedReceiver) -> Self {
        receiver.canonical_selector()
    }
}

/// One typed insert parameter on a known format. VST2 indices belong to the
/// exact authored insert selector and use the host's indexed parameter syntax.
pub(super) enum HostedInsertParameter<'a> {
    Native { receiver: HostedReceiver, id: u32 },
    Vst2 { selector: &'a str, index: i32 },
}

impl<'a> HostedInsertParameter<'a> {
    pub(super) fn resolve(device: &'a EffectType, id: u32) -> Option<Self> {
        let EffectType::Plugin(selector) = device else {
            return None;
        };
        if let Some((format, plugin)) = selector.split_once('.')
            && format.eq_ignore_ascii_case("vst2")
        {
            if plugin.is_empty() || plugin.trim() != plugin || plugin.chars().any(char::is_control)
            {
                return None;
            }
            return Some(Self::Vst2 {
                selector,
                index: i32::try_from(id).ok()?,
            });
        }
        HostedReceiver::parse(selector).map(|receiver| Self::Native { receiver, id })
    }

    pub(super) fn score_key(&self) -> String {
        match self {
            Self::Native { receiver, id } => receiver.score_key(*id, ""),
            Self::Vst2 { selector, index } => {
                crate::automation::named_insert_automation_key(selector, &format!("#{index}"))
            }
        }
    }
}

pub(super) fn normalized_automation_value(value: &Value) -> Option<f64> {
    let value = match value {
        Value::Number(value) => *value,
        Value::Level(Level::Percent(percent)) => percent / 100.0,
        _ => return None,
    };
    (0.0..=1.0).contains(&value).then_some(value)
}

/// Listed instruments expose names rather than stable native parameter IDs.
/// Include the format because different hosts may accept the same selector.
pub fn listed_instrument_selector(source: &PresetSource) -> Option<String> {
    let PresetSource::Device {
        kind,
        plugin: Some(selector),
        ..
    } = source
    else {
        return None;
    };
    listed_selector(kind.token(), selector)
}

pub(super) fn listed_selector(format: &str, selector: &str) -> Option<String> {
    (matches!(format, "vst2" | "lv2" | "au")
        && !selector.is_empty()
        && selector.trim() == selector
        && !selector.chars().any(char::is_control))
    .then(|| format!("{format}.{selector}"))
}

impl AutomationClip {
    pub(super) fn supports_hosted_playback(&self) -> bool {
        self.hold && self.lfo.is_none() && self.value_mapping.is_none()
    }

    pub(super) fn has_valid_receiver_target(&self) -> bool {
        self.receiver.is_none()
            || matches!(
                &self.target,
                Address::ClipParameter { parameter, .. } if parameter.is_hosted()
            )
            || matches!(
                &self.target,
                Address::ClipOutputEffect { parameter, effect: EffectSelector::Label(_), .. }
                | Address::BusEffect { parameter, effect: EffectSelector::Label(_), .. }
                | Address::MasterEffect { parameter, effect: EffectSelector::Label(_), .. }
                    if parameter.is_hosted()
            )
    }

    pub(super) fn accepts_receiver(&self, current: Option<HostedReceiver>) -> bool {
        self.receiver
            .as_ref()
            .is_none_or(|receiver| current.as_ref() == Some(receiver))
    }
}

pub fn main_effects(preset: &PresetDefinition) -> Option<&[Effect]> {
    let mut groups = preset
        .effects
        .iter()
        .filter(|group| group.selector.is_main_port());
    let group = groups.next()?;
    groups.next().is_none().then_some(&group.chain)
}
