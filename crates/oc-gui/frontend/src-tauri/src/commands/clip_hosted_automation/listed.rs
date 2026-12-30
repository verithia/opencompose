//! Keep a listed insert parameter bound to the selector that exposes it.
use super::{HostedReceiver, Issue, ParameterIdentity, unavailable};
use crate::commands::plugin_host::{NativeControl, listed_automation_parameters};
use oc_dsl::{address::SchemaPath, automation::named_insert_automation_key};
use oc_host::PluginFormat;

pub(super) fn instrument_controls(
    controls: &[oc_host::params::ParamDescriptor],
    selected: Option<u32>,
) -> Vec<super::Capture> {
    listed_automation_parameters(controls, selected)
        .map(|row| super::Capture {
            control: super::Control {
                id: row.index,
                label: row.name.clone(),
            },
            value: row.normalized,
            stepped: row.steps.is_some_and(|steps| steps > 1),
        })
        .collect()
}

pub(super) enum InsertBinding<'a> {
    Native(HostedReceiver),
    Listed(&'a str),
}

impl<'a> InsertBinding<'a> {
    pub(super) fn parse(plugin: &'a str) -> Option<Self> {
        if let Some(receiver) = HostedReceiver::parse(plugin) {
            return Some(Self::Native(receiver));
        }
        let (format, selector) = oc_host::effect_plugin_selector(plugin);
        if selector.is_empty()
            || selector.trim() != selector
            || selector.chars().any(char::is_control)
        {
            return None;
        }
        matches!(
            format,
            Some(PluginFormat::Vst2 | PluginFormat::Au | PluginFormat::Lv2)
        )
        .then_some(Self::Listed(plugin))
    }

    pub(super) fn parameter(
        &self,
        id: u32,
        control: &NativeControl,
    ) -> Result<(ParameterIdentity, Option<HostedReceiver>), Issue> {
        match self {
            Self::Native(class) if class.score_key(id, &control.label) == control.key => Ok((
                ParameterIdentity::Hosted {
                    label: super::label(id, &control.label),
                    id,
                },
                Some(class.clone()),
            )),
            Self::Listed(plugin)
                if !control.label.trim().is_empty()
                    && control.key == named_insert_automation_key(plugin, &control.label) =>
            {
                let path = SchemaPath::new(vec![control.key.clone()]).map_err(|_| unavailable())?;
                Ok((ParameterIdentity::SchemaPath(path), None))
            }
            _ => Err(Issue::refusal(
                "clip.hosted_control",
                "The selected control does not belong to this plug-in insert.",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::clip_hosted_automation::{
        Address, Candidate, Capture, Control, LaneTarget, TimeRange, stage_automation,
    };
    use oc_dsl::{
        address::{EffectSelector, OutputSelector},
        position::Position,
    };

    #[test]
    fn listed_captures_hold_native_values_and_go_dormant_on_replacement() {
        for plugin in ["vst2.vst2:fixture", "au:aufx:gain:Acme", "lv2.urn:fixture"] {
            let source = format!(
                r#"@preset keys | source: builtin, plugin: "builtin.open_synth"
  effects:
    - unit | plugin("{plugin}"):
@clip melody
  - keys | preset: keys
    @0 C4 q
@track music
  clip: melody [1:1 - 2:1]
"#
            );
            let project = oc_dsl::authored::parse(&source).unwrap();
            let binding = InsertBinding::parse(plugin).unwrap();
            let label = "Input Gain".to_owned();
            let value = if plugin.starts_with("vst2.") {
                0.625
            } else {
                -12.5
            };
            let control = NativeControl {
                key: named_insert_automation_key(plugin, &label),
                label: label.clone(),
                stepped: false,
                value,
            };
            let (parameter, receiver) = binding.parameter(7, &control).unwrap();
            assert!(receiver.is_none());
            let next = stage_automation(
                project,
                &source,
                LaneTarget {
                    name: "unit".into(),
                    receiver,
                    address: Address::ClipOutputEffect {
                        clip: "melody".into(),
                        instrument: "keys".into(),
                        output: OutputSelector::Main,
                        effect: EffectSelector::Label("unit".into()),
                        parameter,
                    },
                },
                TimeRange {
                    start: Position::new(1, 1, 0),
                    end: Position::new(2, 1, 0),
                },
                Capture {
                    control: Control { id: 7, label },
                    value,
                    stepped: false,
                },
            )
            .unwrap();

            let lowered_key = format!("fx1.{}", control.key);
            let lane = next
                .prepared_score()
                .buses
                .iter()
                .flat_map(|bus| &bus.automation)
                .find(|lane| lane.param == lowered_key)
                .expect("the listed insert owns the lane");
            assert_eq!(lane.points[0].value.as_f64(), Some(value));
            assert!(next.source.contains("hold"));
            assert!(next.document.playback_gap.is_none());

            for replacement in ["plugin(\"lv2.urn:other\")", "gain"] {
                let replacement = next
                    .source
                    .replace(&format!("plugin(\"{plugin}\")"), replacement);
                let replaced = Candidate::parse(replacement).unwrap();
                assert!(replaced.document.playback_gap.is_none());
                assert_eq!(replaced.document.dormant_hosted_automation.len(), 1);
                assert!(
                    replaced
                        .prepared_score()
                        .buses
                        .iter()
                        .all(|bus| bus.automation.is_empty())
                );
            }
        }
    }

    #[test]
    fn listed_capture_requires_the_same_explicit_selector() {
        assert!(InsertBinding::parse("unqualified plugin name").is_none());
        assert!(InsertBinding::parse("lv2.").is_none());
        assert!(
            InsertBinding::parse("vst2.fixture")
                .unwrap()
                .parameter(
                    1,
                    &NativeControl {
                        key: named_insert_automation_key("vst2.other", "Gain"),
                        label: "Gain".into(),
                        stepped: false,
                        value: 0.5,
                    }
                )
                .is_err()
        );
    }
}
