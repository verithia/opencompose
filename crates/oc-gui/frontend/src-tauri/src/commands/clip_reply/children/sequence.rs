//! Match moved events and instruments by authored ID. Unkeyed arrays
//! reuse exact values. A key is only a candidate for recursive comparison.
use super::{Change, Edit, HashMap, Slots, Value, change};

#[derive(PartialEq, Eq, Hash)]
enum Candidate<'a> {
    Id(u64),
    Exact(&'a Value),
}

fn candidate(value: &Value) -> Candidate<'_> {
    match value.get("id").and_then(Value::as_u64) {
        Some(id) => Candidate::Id(id),
        None => Candidate::Exact(value),
    }
}

pub(super) fn project(old: &[Value], mut new: Vec<Value>, start: usize, tail: usize) -> Change {
    let end = new.len() - tail;
    let old_end = old.len() - tail;
    let mut slots = Slots::unchanged(new.len());
    // Leave stationary events out of the index. A bulk edit of keyed notes
    // can descend positionally without hashing any of their performances.
    let mut matches = vec![None; end - start];
    let mut positions = HashMap::new();
    let mut next = vec![None; old_end - start];
    let mut consumed = vec![false; old_end - start];
    for i in (start..old_end).rev() {
        let key = candidate(&old[i]);
        if i < end && candidate(&new[i]) == key {
            consumed[i - start] = true;
            matches[i - start] = Some(i);
            continue;
        }
        // A single flat chain handles duplicate values without allocating
        // a separate vector per distinct row.
        next[i - start] = positions.insert(key, i);
    }
    for (matched, value) in matches.iter_mut().zip(&new[start..end]) {
        if matched.is_some() {
            continue;
        }
        let key = candidate(value);
        let from = positions.remove(&key);
        if let Some(i) = from {
            consumed[i - start] = true;
            if let Some(j) = next[i - start] {
                positions.insert(candidate(&old[j]), j);
            }
        }
        *matched = from;
    }
    // Unmatched rows may still share descendants. Every reuse reads from
    // a distinct slot of the stamped base, never from partially edited rows.
    let mut bases = (start..old_end).filter(|&i| !consumed[i - start]);
    let mut values = Vec::new();
    for (to, matched) in (start..end).zip(matches) {
        let Some(from) = matched.or_else(|| bases.next()) else {
            slots.changed.push(to);
            values.push(new[to].take());
            continue;
        };
        if old[from] == new[to] {
            slots.shift(from, to);
        } else {
            slots.edits.push(Edit(
                to,
                change(&old[from], new[to].take()),
                (from != to).then_some(from),
            ));
        }
    }
    if tail != 0 && old_end != end {
        slots.shifted.push((old_end, end, tail));
    }
    if slots.shifted.is_empty()
        && old.len() == new.len()
        && slots.edits.iter().all(|e| e.2.is_none())
    {
        return Change::Items {
            len: old.len(),
            put: slots
                .edits
                .into_iter()
                .map(|Edit(i, edit, _)| (i, edit))
                .collect(),
        };
    }
    Change::Order {
        len: old.len(),
        slots: Box::new(slots),
        values,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn moving_two_instruments_while_changing_both_gains_preserves_both_performances() {
        let a = json!({"id": 7, "gain": 1, "events": ["a".repeat(530_000)]});
        let b = json!({"id": 9, "gain": 1, "events": ["b".repeat(530_000)]});
        let old = json!([a, b]);
        let mut new = json!([b, a]);
        new[0]["gain"] = json!(3);
        new[1]["gain"] = json!(4);
        let wire = serde_json::to_value(change(&old, new)).unwrap();
        let edits = &wire["Order"]["slots"]["edits"];
        assert_eq!(edits[0][2], 1);
        assert_eq!(edits[1][2], 0);
        assert!(wire.to_string().len() < 256);
    }

    #[test]
    fn reorder_and_mixed_replacement_keep_the_large_intervening_performance() {
        let performance = json!({"notes": "🎶".repeat(270_000)});
        let old = json!([1, performance, 3, 4]);
        let moved = json!([performance, 3, 4, 1]);
        let mixed = json!([performance, 3, 5, 6, 7]);
        for after in [moved, mixed] {
            for (a, b) in [(&old, &after), (&after, &old)] {
                let edit = change(a, b.clone());
                let wire = serde_json::to_string(&edit).unwrap();
                assert!(wire.len() < 240, "{}", wire.len());
                assert!(!wire.contains("notes"));
                assert!(matches!(edit, Change::Order { .. }));
            }
        }
    }

    #[test]
    fn shifted_owner_carries_only_its_leaf_edit() {
        let old = [json!({"name":"pad","notes":"long".repeat(270_000),"gain":1})];
        let new = [
            json!({"name":"piano"}),
            json!({"name":"pad","notes":old[0]["notes"],"gain":2}),
        ];
        for (before, after) in [(&old[..], &new[..]), (&new[..], &old[..])] {
            let slots = Slots::nested(before, after, |v| v["name"].as_str().unwrap(), |_, _| true);
            let wire = serde_json::to_value(slots).unwrap();
            let from = before.len() - 1;
            assert_eq!(
                wire["edits"],
                json!([[after.len()-1, {"Fields": {"remove":[], "put":[["gain", {"Set": after.len()}]]}}, from]])
            );
        }
    }

    #[test]
    fn alternating_removals_beyond_splice_limit_never_inline_kept_rows() {
        let count = super::super::MAX_SPLICE_RANGES + 2;
        let many = Value::Array(
            (0..count)
                .flat_map(|_| [json!(0), json!({"retained":1})])
                .collect(),
        );
        let kept = Value::Array(vec![json!({"retained":1}); count]);
        for (a, b) in [(&many, &kept), (&kept, &many)] {
            let edit = change(a, b.clone());
            let wire = serde_json::to_string(&edit).unwrap();
            assert!(!wire.contains("retained"));
            assert!(wire.len() < count * 24);
        }
    }
}
