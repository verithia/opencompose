//! Bus-effect MIDI controls use the score graph's existing CC bindings.

use super::*;
use crate::address::{Address, EffectSelector};
use crate::automation::resolve_effect_selector;
use mixer::{NodeOwner, Nodes};

pub(super) fn project(
    links: &[ControlLink],
    nodes: &Nodes,
    score: &mut score::Project,
    budget: &mut Budget,
) -> Result<()> {
    budget.charge(links.len())?;
    let mut projected = Vec::with_capacity(links.len());
    for link in links {
        let unsupported = || gap(&link.name, PlaybackGap::UnsupportedControlLinkTarget);
        let LinkSource::MidiCc {
            controller,
            channel,
        } = link.from
        else {
            return Err(gap(&link.name, PlaybackGap::DeclaredControlSourceLink));
        };
        budget.payload(link.name.len())?;
        budget.charge(link.targets.len())?;
        let mut targets = Vec::with_capacity(link.targets.len());
        for target in &link.targets {
            let Address::BusEffect {
                bus,
                effect,
                parameter,
            } = &target.target
            else {
                return Err(unsupported());
            };
            if target.amount.is_some() {
                return Err(gap(&link.name, PlaybackGap::ControlLinkAmount));
            }
            if let Some((form, _)) = crate::validator::address_playback_gap(&target.target) {
                return Err(gap(&link.name, form));
            }
            if parameter.is_hosted() {
                return Err(unsupported());
            }
            let stage = nodes
                .inserts
                .get(&NodeOwner::Bus(bus.clone()))
                .ok_or_else(unsupported)?;
            let bus = &score.buses[*stage];
            let slot = resolve_effect_selector(&bus.effects, effect).map_err(|_| unsupported())?;
            if bus.effects[slot].effect_type.device_id().is_none() {
                return Err(unsupported());
            }
            let address = Address::BusEffect {
                bus: bus.name.clone(),
                effect: EffectSelector::Position(slot + 1),
                parameter: parameter.clone(),
            };
            let (track, param) = address.control_link_projection();
            budget.payload(track.len() + param.len() + address.canonical_text().len())?;
            // Score control links use integer milliseconds.
            let smoothing_ms = target
                .smoothing
                .map_or(0.0, |time| (time.to_f64() * 1000.0).round());
            if !(0.0..=f64::from(u32::MAX)).contains(&smoothing_ms) {
                return Err(unsupported());
            }
            targets.push(score::ControlLinkTarget {
                track,
                param,
                address: Some(address),
                formula: target.formula,
                amount: None,
                value_mapping: None,
                smoothing_ms: smoothing_ms as u32,
            });
        }
        projected.push(score::ControlLink {
            name: link.name.clone(),
            source: score::ControlLinkSource::MidiCc {
                channel: channel.get(),
                controller,
            },
            targets,
        });
    }
    score.properties.control_links = projected;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = r#"@project
  tempo: 110
@bus return
  effects:
    - bands | multiband: band_count=four_bands
@control_link sweep | from: cc(74, 2)
  -> target: bus(return).fx1.crossover_1, formula: linear
  -> target: bus(return).fx(bands).crossover_2, formula: midi_centered, smoothing: 12ms
  -> target: bus(return).fx1.crossover_3, formula: inverse
"#;

    #[test]
    fn authored_midi_cc_projects_to_validated_bus_crossover_controls() {
        let authored = crate::authored::parse(SOURCE).unwrap();
        let score = authored.lower().unwrap();
        let expected = crate::parse(SOURCE).unwrap();
        crate::validate(&expected).unwrap();
        let projected = &score.properties.control_links[0];
        let parsed = &expected.properties.control_links[0];
        assert_eq!(projected.source, parsed.source);
        assert_eq!(projected.targets.len(), 3);
        for (projected, parsed) in projected.targets.iter().zip(&parsed.targets) {
            assert_eq!(projected.formula, parsed.formula);
            assert_eq!(projected.smoothing_ms, parsed.smoothing_ms);
            assert_eq!(projected.track, "return");
            assert_eq!(
                projected.address.as_ref().unwrap().parameter_identity(),
                parsed.address.as_ref().unwrap().parameter_identity(),
            );
        }
        assert!(
            authored
                .lower_for(ScorePurpose::Midi)
                .unwrap()
                .properties
                .control_links
                .is_empty()
        );
    }

    #[test]
    fn authored_midi_cc_targets_the_insert_stage_on_split_buses() {
        let text = SOURCE.replace(
            "@bus return\n",
            "@bus return | routes: [master: {tap: pre_fx, name: dry}, master: {name: wet}]\n",
        );
        let score = crate::authored::parse(&text).unwrap().lower().unwrap();
        let target = &score.properties.control_links[0].targets[0];
        let input = score.buses.iter().find(|bus| bus.name == "return").unwrap();
        let inserted = score
            .buses
            .iter()
            .find(|bus| bus.name == target.track)
            .unwrap();
        assert!(input.effects.is_empty());
        assert_eq!(
            inserted.effects[0].effect_type,
            score::EffectType::Multiband
        );
        assert_eq!(target.param, "fx1.crossover_1");
        assert!(
            matches!(&target.address, Some(Address::BusEffect { bus, .. }) if bus == &inserted.name)
        );
    }

    #[test]
    fn authored_midi_cc_rejects_unimplemented_targets_and_amount() {
        for (text, expected) in [
            (
                SOURCE.replace(".fx1.crossover_1", ".vol"),
                PlaybackGap::UnsupportedControlLinkTarget,
            ),
            (
                SOURCE.replace("formula: linear", "formula: linear, amount: 50%"),
                PlaybackGap::ControlLinkAmount,
            ),
            (
                SOURCE
                    .replace("bands |", "\"bands.one\" |")
                    .replace("fx(bands)", "fx(\"bands.one\")"),
                PlaybackGap::EffectLabelProjection,
            ),
        ] {
            let error = crate::authored::parse(&text).unwrap().lower().unwrap_err();
            assert!(
                matches!(error, LowerError::NotYetPlayable { form, .. } if form == expected),
                "{error}"
            );
        }
    }
}
