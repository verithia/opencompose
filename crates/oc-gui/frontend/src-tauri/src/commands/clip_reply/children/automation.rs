//! Keep dense anchor arrays typed until a changed point needs its wire value.
use super::{Change, serialized, wire_eq};
use oc_dsl::{ast, authored};
use serde::Serialize;

const MAX_REFINED_ITEMS: usize = 64;

/// A bounded positional edit. Moved, inserted and dense edits can use the
/// generic diff, which also knows how to represent reordered payloads.
fn items<T>(
    old: &[T],
    new: &[T],
    mut refine: impl FnMut(&T, &T) -> Option<Option<Change>>,
) -> Option<Option<Change>> {
    if old.len() != new.len() {
        return None;
    }
    let mut put = Vec::new();
    for (index, (a, b)) in old.iter().zip(new).enumerate() {
        if let Some(edit) = refine(a, b)? {
            if put.len() == MAX_REFINED_ITEMS {
                return None;
            }
            put.push((index, edit));
        }
    }
    Some((!put.is_empty()).then_some(Change::Items {
        len: old.len(),
        put,
    }))
}

fn points<T: Serialize>(
    old: &[T],
    new: &[T],
    same: impl Fn(&T, &T) -> bool,
    budget: &mut usize,
) -> Option<Option<Change>> {
    items(old, new, |a, b| refine_point(a, b, &same, budget))
}

fn refine_point<T: Serialize>(
    a: &T,
    b: &T,
    same: impl Fn(&T, &T) -> bool,
    budget: &mut usize,
) -> Option<Option<Change>> {
    if same(a, b) {
        Some(None)
    } else {
        // Include comparisons whose type differs but wire value is equal.
        *budget = budget.checked_sub(1)?;
        serialized(a, b)
    }
}

/// Merge a typed child into the ordinary diff of the owner's metadata.
/// Both metadata values carry the same empty placeholder at this path.
fn attach(current: Option<Change>, path: &[&str], child: Option<Change>) -> Option<Option<Change>> {
    let Some(child) = child else {
        return Some(current);
    };
    let Some((&field, rest)) = path.split_first() else {
        return current.is_none().then_some(Some(child));
    };
    let (remove, mut put) = match current {
        Some(Change::Fields { remove, put }) => (remove, put),
        None => (Vec::new(), Vec::new()),
        _ => return None,
    };
    if remove.iter().any(|name| name == field) {
        return None;
    }
    let previous = put
        .iter()
        .position(|(name, _)| name == field)
        .map(|index| put.swap_remove(index).1);
    let nested = attach(previous, rest, Some(child))??;
    put.push((field.into(), nested));
    put.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Some(Some(Change::Fields { remove, put }))
}

fn level(a: &authored::Level, b: &authored::Level) -> bool {
    use authored::Level::*;
    match (a, b) {
        (Db(a), Db(b)) | (Percent(a), Percent(b)) => a.to_bits() == b.to_bits(),
        (Silence, Silence) => true,
        _ => false,
    }
}

fn authored_value(a: &authored::Value, b: &authored::Value) -> bool {
    use authored::Value::*;
    match (a, b) {
        (Number(a), Number(b))
        | (Hertz(a), Hertz(b))
        | (Kilohertz(a), Kilohertz(b))
        | (Semitones(a), Semitones(b))
        | (Cents(a), Cents(b))
        | (TruePeak(a), TruePeak(b)) => a.to_bits() == b.to_bits(),
        (Level(a), Level(b)) => level(a, b),
        (Bool(a), Bool(b)) => a == b,
        (Symbol(a), Symbol(b)) | (Text(a), Text(b)) => a == b,
        (Seconds(a), Seconds(b)) => a == b,
        (Ratio(an, ad), Ratio(bn, bd)) => {
            an.to_bits() == bn.to_bits() && ad.to_bits() == bd.to_bits()
        }
        (
            Band {
                gain: ag,
                frequency: af,
            },
            Band {
                gain: bg,
                frequency: bf,
            },
        ) => {
            use authored::BandFrequency::*;
            level(ag, bg)
                && match (af, bf) {
                    (Hertz(a), Hertz(b)) | (Kilohertz(a), Kilohertz(b)) => {
                        a.to_bits() == b.to_bits()
                    }
                    _ => false,
                }
        }
        _ => false,
    }
}

fn authored_point(a: &authored::AutomationPoint, b: &authored::AutomationPoint) -> bool {
    let authored::AutomationPoint {
        id,
        position,
        value,
        curve,
        curvature,
        tension,
        bezier,
    } = a;
    *id == b.id
        && match (position, &b.position) {
            (Some(a), Some(b)) => a.same_spelling(b),
            (None, None) => true,
            _ => false,
        }
        && authored_value(value, &b.value)
        && *curve == b.curve
        && curvature.map(f64::to_bits) == b.curvature.map(f64::to_bits)
        && tension.map(f64::to_bits) == b.tension.map(f64::to_bits)
        && bezier.map(|b| b.0.map(f64::to_bits)) == b.bezier.map(|b| b.0.map(f64::to_bits))
}

fn score_point(a: &ast::AutomationPoint, b: &ast::AutomationPoint) -> bool {
    let ast::AutomationPoint {
        position,
        value,
        curve,
        curvature,
        tension,
    } = a;
    position.same_spelling(&b.position)
        && matches!((value, &b.value), (ast::ParamValue::Number(a), ast::ParamValue::Number(b)) if a.to_bits() == b.to_bits())
        && *curve == b.curve
        && curvature.map(f64::to_bits) == b.curvature.map(f64::to_bits)
        && tension.map(f64::to_bits) == b.tension.map(f64::to_bits)
}

fn clip_shell(
    clip: &authored::ClipDefinition,
    lane: &authored::AutomationClip,
) -> authored::ClipDefinition {
    let authored::ClipDefinition {
        id,
        name,
        color,
        authored_length,
        content: _,
    } = clip;
    let authored::AutomationClip {
        target,
        receiver,
        value_mapping,
        step,
        smoothing,
        hold,
        mode,
        lfo,
        amount,
        points: _,
    } = lane;
    authored::ClipDefinition {
        id: *id,
        name: name.clone(),
        color: color.clone(),
        authored_length: *authored_length,
        content: authored::ClipContent::Automation(Box::new(authored::AutomationClip {
            target: target.clone(),
            receiver: receiver.clone(),
            value_mapping: *value_mapping,
            step: *step,
            smoothing: *smoothing,
            hold: *hold,
            mode: *mode,
            lfo: *lfo,
            amount: amount.clone(),
            points: Vec::new(),
        })),
    }
}

/// The outer slot classifier already checks typed value equality. Check
/// exact point spellings and the remaining wire fields without building edits.
pub(in crate::commands::clip_reply) fn same_clip(
    a: &authored::ClipDefinition,
    b: &authored::ClipDefinition,
) -> bool {
    let (authored::ClipContent::Automation(left), authored::ClipContent::Automation(right)) =
        (&a.content, &b.content)
    else {
        return false;
    };
    left.points.len() == right.points.len()
        && left
            .points
            .iter()
            .zip(&right.points)
            .all(|(a, b)| authored_point(a, b))
        && match (
            serde_json::to_value(clip_shell(a, left)),
            serde_json::to_value(clip_shell(b, right)),
        ) {
            (Ok(a), Ok(b)) => wire_eq(&a, &b),
            _ => false,
        }
}

pub(in crate::commands::clip_reply) fn clip(
    a: &authored::Shared<authored::ClipDefinition>,
    b: &authored::Shared<authored::ClipDefinition>,
) -> Option<Option<Change>> {
    let (authored::ClipContent::Automation(left), authored::ClipContent::Automation(right)) =
        (&a.content, &b.content)
    else {
        return None;
    };
    let mut budget = MAX_REFINED_ITEMS;
    let child = items(&left.points, &right.points, |a, b| {
        if a.id != b.id {
            return None;
        }
        refine_point(a, b, authored_point, &mut budget)
    })?;
    let metadata = serialized(&clip_shell(a, left), &clip_shell(b, right))?;
    attach(metadata, &["content", "Automation", "points"], child)
}

fn gain_shell(lane: &ast::GainAutomation) -> ast::GainAutomation {
    let ast::GainAutomation {
        playlist_lane,
        value_mapping,
        preserve_discontinuities,
        time_range,
        interpolation,
        ppq,
        points: _,
    } = lane;
    ast::GainAutomation {
        playlist_lane: *playlist_lane,
        value_mapping: *value_mapping,
        preserve_discontinuities: *preserve_discontinuities,
        time_range: time_range.clone(),
        interpolation: *interpolation,
        ppq: *ppq,
        points: Vec::new(),
    }
}

fn master_shell(master: &ast::Master) -> ast::Master {
    let ast::Master {
        effects,
        gain_automation: _,
        automation,
        loudness_target,
        volume_db,
        input_routes,
    } = master;
    ast::Master {
        effects: effects.clone(),
        gain_automation: Vec::new(),
        automation: automation.clone(),
        loudness_target: *loudness_target,
        volume_db: *volume_db,
        input_routes: input_routes.clone(),
    }
}

pub(in crate::commands::clip_reply) fn master(
    a: &Option<ast::Master>,
    b: &Option<ast::Master>,
) -> Option<Option<Change>> {
    let (a, b) = (a.as_ref()?, b.as_ref()?);
    if a.gain_automation.is_empty() {
        return None;
    }
    let mut budget = MAX_REFINED_ITEMS;
    let lanes = items(&a.gain_automation, &b.gain_automation, |a, b| {
        let child = points(&a.points, &b.points, score_point, &mut budget)?;
        attach(
            serialized(&gain_shell(a), &gain_shell(b))?,
            &["points"],
            child,
        )
    })?;
    attach(
        serialized(&master_shell(a), &master_shell(b))?,
        &["gain_automation"],
        lanes,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parity<T: Serialize>(before: &T, after: &T, typed: Option<Option<Change>>) {
        let expected = serialized(before, after).unwrap();
        assert_eq!(
            serde_json::to_vec(&typed.unwrap()).unwrap(),
            serde_json::to_vec(&expected).unwrap()
        );
    }

    #[test]
    fn authored_automation_refines_values_spelling_and_sibling_metadata() {
        let project = authored::parse(
            "@master | vol: -1dB\n@clip gain | automation: master.vol, length: 2q\n  @0q -3dB\n  @1q -1dB",
        )
        .unwrap();
        let before = &project.clips[0];
        let mut after = before.clone();
        let updated = after.make_mut();
        updated.color = Some("blue".into());
        let authored::ClipContent::Automation(lane) = &mut updated.content else {
            panic!("expected automation");
        };
        lane.hold = true;
        lane.points[0].value = authored::Value::Level(authored::Level::Db(-0.0));
        lane.points[0].position.as_mut().unwrap().authored = Some("0/2q".into());
        parity(before, &after, clip(before, &after));

        let mut inverse = after.clone();
        let authored::ClipContent::Automation(lane) = &mut inverse.make_mut().content else {
            panic!("expected automation");
        };
        lane.points[0].value = authored::Value::Level(authored::Level::Db(0.0));
        parity(&after, &inverse, clip(&after, &inverse));
        assert!(clip(&after, &inverse).unwrap().is_some());

        let authored::ClipContent::Automation(lane) = &mut inverse.make_mut().content else {
            panic!("expected automation");
        };
        lane.points.pop();
        assert!(clip(&after, &inverse).is_none());
        assert!(serialized(&after, &inverse).unwrap().is_some());
    }

    #[test]
    fn dense_authored_ratio_and_band_retain_exact_points() {
        use authored::{BandFrequency, ClipContent, Level, PointId, Value};
        let project = authored::parse(
            "@master | vol: -1dB\n@clip gain | automation: master.vol, length: 2q\n  @0q -3dB",
        )
        .unwrap();
        let mut before = project.clips[0].clone();
        let ClipContent::Automation(lane) = &mut before.make_mut().content else {
            panic!("expected automation");
        };
        lane.points = (0..2 * MAX_REFINED_ITEMS)
            .map(|index| {
                let mut point = lane.points[0].clone();
                point.id = PointId(index as u64 + 10);
                point.value = if index % 2 == 0 {
                    Value::Ratio(4.0, 1.0)
                } else {
                    Value::Band {
                        gain: Level::Db(0.0),
                        frequency: BandFrequency::Hertz(200.0),
                    }
                };
                point
            })
            .collect();
        let mut after = before.clone();
        let ClipContent::Automation(lane) = &mut after.make_mut().content else {
            panic!("expected automation");
        };
        assert!(authored_point(&lane.points[0], &lane.points[0]));
        assert!(authored_point(&lane.points[1], &lane.points[1]));
        lane.points.last_mut().unwrap().value = Value::Band {
            gain: Level::Db(-0.0),
            frequency: BandFrequency::Hertz(200.0),
        };
        assert_eq!(before, after, "ordinary equality folds signed zero");
        assert!(!same_clip(&before, &after));
        parity(&before, &after, clip(&before, &after));
    }

    #[test]
    fn score_gain_refines_points_and_their_master_and_lane_siblings() {
        let project = authored::parse(
            "@master | vol: -1dB\n@clip gain | automation: master.vol, length: 2q\n  @0q -3dB\n  @1q -1dB\n@track controls\n  clip: gain [0q - 2q]",
        )
        .unwrap();
        let score = project.lower().unwrap();
        let before = score.master;
        let mut after = before.clone();
        let target = after.as_mut().unwrap();
        target.volume_db = -2.0;
        let lane = &mut target.gain_automation[0];
        lane.preserve_discontinuities = true;
        lane.points[1].curve = ast::Curve::Smooth;
        lane.points[1].tension = Some(-0.0);
        lane.points[1].value = ast::ParamValue::Number(0.25);
        parity(&before, &after, master(&before, &after));
        parity(&after, &before, master(&after, &before));

        after.as_mut().unwrap().gain_automation.clear();
        assert!(master(&before, &after).is_none());
        assert!(serialized(&before, &after).unwrap().is_some());
    }

    #[test]
    fn score_gain_lanes_share_the_point_conversion_budget() {
        let project = authored::parse(
            "@master | vol: -1dB\n@clip gain | automation: master.vol, length: q\n  @0q -3dB\n@track controls\n  clip: gain [0q - q]",
        )
        .unwrap();
        let mut before = project.lower().unwrap().master;
        let lanes = &mut before.as_mut().unwrap().gain_automation;
        let mut lane = lanes[0].clone();
        lane.points
            .resize(MAX_REFINED_ITEMS / 2 + 1, lane.points[0].clone());
        *lanes = vec![lane; 2];
        let mut after = before.clone();
        for lane in &mut after.as_mut().unwrap().gain_automation {
            for point in &mut lane.points {
                point.value = ast::ParamValue::Number(0.5);
            }
        }
        assert!(master(&before, &after).is_none());
        assert!(serialized(&before, &after).unwrap().is_some());
    }

    #[test]
    fn dense_automation_changes_keep_the_generic_layout_fallback() {
        let old = vec![1; MAX_REFINED_ITEMS + 1];
        let new = vec![2; old.len()];
        let mut budget = MAX_REFINED_ITEMS;
        assert!(points(&old, &new, PartialEq::eq, &mut budget).is_none());
    }
}
