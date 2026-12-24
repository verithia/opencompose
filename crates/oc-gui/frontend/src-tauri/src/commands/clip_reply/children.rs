//! The slot diff chooses owners by typed identity. Descend only into owners
//! which actually changed. This also drops score-only bookkeeping (such as
//! pool order) that does not appear in the desktop representation.
use serde::Serialize;
use serde_json::Value;

use super::Slots;
use std::collections::HashMap;

pub(super) mod automation;
mod sequence;

/// Destination, recursive edit, optional displaced source in the immutable base.
#[derive(Debug, Clone, Serialize)]
pub(super) struct Edit(
    usize,
    Change,
    #[serde(skip_serializing_if = "Option::is_none")] Option<usize>,
);

impl Edit {
    pub(super) fn at(index: usize, change: Change) -> Self {
        Self(index, change, None)
    }
}

const MAX_SPLICE_RANGES: usize = 4096;

#[derive(Debug, Clone, Serialize)]
pub(super) enum Change {
    Set(Value),
    Fields {
        remove: Vec<String>,
        put: Vec<(String, Self)>,
    },
    Items {
        len: usize,
        put: Vec<(usize, Self)>,
    },
    Order {
        len: usize,
        slots: Box<Slots>,
        values: Vec<Value>,
    },
    Splice {
        len: usize,
        start: usize,
        remove: usize,
        insert: Vec<Value>,
    },
    SpliceRanges {
        len: usize,
        ranges: Vec<(usize, usize, Vec<Value>)>,
    },
}

// Extra runs express either insertions or deletions around the same retained
// subsequence. Walk each array once and bound the number of runs.
fn extra_ranges(longer: &[Value], shorter: &[Value]) -> Option<Vec<(usize, usize)>> {
    let mut ranges = Vec::new();
    let mut cursor = 0;
    let mut remaining = longer.len().checked_sub(shorter.len())?;
    for value in shorter {
        let count = longer[cursor..]
            .iter()
            .take(remaining.saturating_add(1))
            .position(|previous| wire_eq(previous, value))?;
        if count != 0 {
            if ranges.len() == MAX_SPLICE_RANGES {
                return None;
            }
            ranges.push((cursor, count));
            remaining -= count;
        }
        cursor += count + 1;
    }
    if remaining != 0 {
        if ranges.len() == MAX_SPLICE_RANGES {
            return None;
        }
        ranges.push((cursor, remaining));
    }
    Some(ranges)
}

/// JSON number equality folds the sign of floating-point zero.
pub(super) fn wire_eq(before: &Value, after: &Value) -> bool {
    match (before, after) {
        (Value::Number(a), Value::Number(b)) => {
            a == b && (!a.is_f64() || a.as_f64().map(f64::to_bits) == b.as_f64().map(f64::to_bits))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| wire_eq(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter().zip(b).all(|((key, a), (other_key, other_value))| {
                    let b = if key == other_key {
                        Some(other_value)
                    } else {
                        b.get(key)
                    };
                    b.is_some_and(|b| wire_eq(a, b))
                })
        }
        (a, b) => a == b,
    }
}

pub(super) fn change(before: &Value, after: Value) -> Option<Change> {
    match (before, after) {
        (Value::Object(a), Value::Object(mut b)) => {
            let mut aligned = a.len() == b.len();
            let mut previous = a.iter();
            let put: Vec<_> = b
                .iter_mut()
                .filter_map(|(key, value)| {
                    let old = if aligned
                        && let Some((old_key, old)) = previous.next()
                        && old_key == key
                    {
                        Some(old)
                    } else {
                        aligned = false;
                        a.get(key)
                    };
                    let value = value.take();
                    let edit = match old {
                        Some(old) => change(old, value)?,
                        None => Change::Set(value),
                    };
                    Some((key.clone(), edit))
                })
                .collect();
            let remove = if aligned {
                Vec::new()
            } else {
                a.keys().filter(|k| !b.contains_key(*k)).cloned().collect()
            };
            (!remove.is_empty() || !put.is_empty()).then_some(Change::Fields { remove, put })
        }
        (Value::Array(a), Value::Array(mut b)) => {
            let start = a.iter().zip(&b).take_while(|(x, y)| wire_eq(x, y)).count();
            if start == a.len() && start == b.len() {
                return None;
            }
            let tail = a[start..]
                .iter()
                .rev()
                .zip(b[start..].iter().rev())
                .take_while(|(x, y)| wire_eq(x, y))
                .count();
            let old_middle = &a[start..a.len() - tail];
            let end = b.len() - tail;
            let new_middle = &b[start..end];
            if old_middle.len() == new_middle.len() {
                if new_middle.len() > 1 {
                    return Some(sequence::project(a, b, start, tail));
                }
                let put = b
                    .drain(start..end)
                    .filter_map(|v| Some((start, change(&a[start], v)?)))
                    .collect();
                return Some(Change::Items { len: a.len(), put });
            }
            let removing = a.len() > b.len();
            let extra = if removing {
                extra_ranges(old_middle, new_middle)
            } else {
                extra_ranges(new_middle, old_middle)
            };
            let Some(extra) = extra else {
                return Some(sequence::project(a, b, start, tail));
            };
            if extra.len() > 1 {
                let mut inserted = 0;
                let ranges = extra
                    .into_iter()
                    .map(|(offset, count)| {
                        let at = start + offset;
                        if removing {
                            return (at, count, Vec::new());
                        }
                        let values = b[at..at + count].iter_mut().map(std::mem::take).collect();
                        let base = at - inserted;
                        inserted += count;
                        (base, 0, values)
                    })
                    .collect();
                return Some(Change::SpliceRanges {
                    len: a.len(),
                    ranges,
                });
            }
            let insert = b.drain(start..b.len() - tail).collect();
            Some(Change::Splice {
                len: a.len(),
                start,
                remove: a.len() - start - tail,
                insert,
            })
        }
        (before, after) => (!wire_eq(before, &after)).then_some(Change::Set(after)),
    }
}

/// The reference path for owners without a bounded typed refinement.
pub(super) fn serialized<T: Serialize>(before: &T, after: &T) -> Option<Option<Change>> {
    let a = serde_json::to_value(before).ok()?;
    let b = serde_json::to_value(after).ok()?;
    Some(change(&a, b))
}

impl Slots {
    pub(super) fn nested<'a, T: PartialEq + Serialize, K: Eq + std::hash::Hash>(
        old: &'a [T],
        new: &'a [T],
        key: impl Fn(&'a T) -> K,
        same_wire: impl Fn(&T, &T) -> bool,
    ) -> Self {
        Self::nested_refining(old, new, key, same_wire, serialized)
    }

    pub(super) fn nested_refining<'a, T: PartialEq + Serialize, K: Eq + std::hash::Hash>(
        old: &'a [T],
        new: &'a [T],
        key: impl Fn(&'a T) -> K,
        same_wire: impl Fn(&T, &T) -> bool,
        refine: impl Fn(&T, &T) -> Option<Option<Change>>,
    ) -> Self {
        Self::classify(old, new, key, same_wire, |slots, from, to| {
            slots.refine(old, new, from, to, &refine)
        })
    }

    /// Refine only the touched owners identified by a trusted receipt.
    pub(super) fn descend<'a, T: Serialize, K: Eq + std::hash::Hash>(
        &mut self,
        old: &'a [T],
        new: &'a [T],
        key: impl Fn(&'a T) -> K,
        refine: impl Fn(&T, &T) -> Option<Option<Change>>,
    ) {
        let mut positions = None;
        let mut changed = std::mem::take(&mut self.changed);
        changed.retain(|&to| {
            let from = Self::source(old, &new[to], to, &key, &mut positions);
            !self.refine(old, new, from, to, &refine)
        });
        self.changed = changed;
        self.shifted.sort_unstable_by_key(|run| run.1);
    }

    fn refine<T: Serialize>(
        &mut self,
        old: &[T],
        new: &[T],
        from: Option<usize>,
        to: usize,
        refine: &impl Fn(&T, &T) -> Option<Option<Change>>,
    ) -> bool {
        // A rename can change generated keys. When the length is unchanged,
        // the old row at this position can still serve as a base.
        let Some(from) = from.or_else(|| (old.len() == new.len()).then_some(to)) else {
            return false;
        };
        let Some(edit) = refine(&old[from], &new[to]) else {
            return false;
        };
        if let Some(edit) = edit {
            self.edits
                .push(Edit(to, edit, (from != to).then_some(from)));
        } else {
            self.shift(from, to);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn changed_moved_owners_serialize_each_side_once() {
        use std::cell::Cell;

        #[derive(PartialEq)]
        struct Row<'a> {
            id: usize,
            value: usize,
            conversions: &'a Cell<usize>,
        }

        impl Serialize for Row<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                self.conversions.set(self.conversions.get() + 1);
                (self.id, self.value).serialize(serializer)
            }
        }

        let old_count = Cell::new(0);
        let new_count = Cell::new(0);
        let old = [
            Row {
                id: 1,
                value: 9,
                conversions: &old_count,
            },
            Row {
                id: 2,
                value: 10,
                conversions: &old_count,
            },
        ];
        let new = [Row {
            id: 2,
            value: 11,
            conversions: &new_count,
        }];
        let slots = Slots::nested(&old, &new, |row| row.id, |_, _| true);
        assert_eq!((old_count.get(), new_count.get()), (1, 1));
        assert!(slots.changed.is_empty());
        assert_eq!(
            serde_json::to_value(slots).unwrap()["edits"],
            json!([[0, {"Items": {"len": 2, "put": [[1, {"Set": 11}]]}}, 1]])
        );
    }

    #[test]
    fn renaming_a_lowered_row_does_not_copy_its_performance() {
        let before = json!({"name":"a", "parts": [{"events": vec![42; 4000]}]});
        let mut after = before.clone();
        after["name"] = json!("b");
        let slots = Slots::nested(
            &[before],
            &[after],
            |v| v["name"].as_str().unwrap(),
            |_, _| true,
        );
        assert!(slots.changed.is_empty());
        let bytes = serde_json::to_string(&slots).unwrap();
        assert!(bytes.contains("name") && bytes.len() < 200);
    }

    #[test]
    fn edits_descend_to_the_changed_event_and_remove_absent_fields() {
        let mut before = json!({"color": "red", "parts": [{"events": vec![42; 4000]}]});
        before["parts"][0]["events"][713] = json!(41);
        let after = json!({"parts": [{"events": vec![42; 4000]}]});
        let slots = Slots::nested(&[before], &[after], |_| 1, |_, _| true);
        let bytes = serde_json::to_string(&slots).unwrap();
        assert!(slots.changed.is_empty());
        assert!(bytes.contains("713") && bytes.contains("color"));
        assert!(bytes.len() < 300);
    }

    #[test]
    fn deleting_and_restoring_distant_events_does_not_resend_retained_events() {
        let events: Vec<_> = (0..4_000)
            .map(|at| json!({"at": at, "pitch": 60}))
            .collect();
        let mut edited = events.clone();
        edited.remove(3_600);
        edited.remove(200);
        let before = json!({"parts": [{"events": events}]});
        let after = json!({"parts": [{"events": edited}]});
        for (old, new, expected) in [
            (
                &before,
                &after,
                r#""SpliceRanges":{"len":4000,"ranges":[[200,1,[]],[3600,1,[]]]}"#,
            ),
            (
                &after,
                &before,
                r#""SpliceRanges":{"len":3998,"ranges":[[200,0,[{"at":200,"pitch":60}]],[3599,0,[{"at":3600,"pitch":60}]]]}"#,
            ),
        ] {
            let slots = Slots::nested(
                std::slice::from_ref(old),
                std::slice::from_ref(new),
                |_| 1,
                |_, _| true,
            );
            assert!(slots.changed.is_empty());
            let bytes = serde_json::to_string(&slots).unwrap();
            assert!(bytes.contains(expected), "{bytes}");
            assert!(bytes.len() < 300, "{bytes}");
        }
    }

    #[test]
    fn sparse_splices_require_a_subsequence_and_bound_range_count() {
        let edited = change(&json!([1, 2, 3, 4]), json!([1, 20, 4])).unwrap();
        assert!(matches!(
            edited,
            Change::Order { len: 4, slots, values } if values.is_empty()
                && slots.shifted == [(3, 2, 1)] && slots.edits.len() == 1
        ));
        let before: Vec<_> = (0..=MAX_SPLICE_RANGES)
            .flat_map(|_| [json!(0), json!(1)])
            .collect();
        let after = vec![json!(1); MAX_SPLICE_RANGES + 1];
        assert!(extra_ranges(&before, &after).is_none());
    }

    #[test]
    fn surrounded_insertions_cannot_reuse_the_opposite_sign_of_zero() {
        let old = json!([{"pan": -0.0}, "tail"]);
        let new = json!([{"pan": 0.0}, "inserted", "tail"]);
        let delta = change(&old, new).unwrap();
        let wire = serde_json::to_string(&delta).unwrap();
        assert!(
            wire.contains(r#"["pan",{"Set":0.0}]"#) && wire.contains(r#""shifted":[[1,2,1]]"#),
            "{wire}"
        );
        assert!(!wire.contains("tail"), "{wire}");
    }

    #[test]
    fn object_diff_keeps_the_same_leaves_across_a_key_set_change() {
        let before = json!({"a": {"pan": -0.0, "keep": [1, 2]}, "b": "remove", "z": 4});
        let after = json!({"a": {"pan": 0.0, "keep": [1, 2]}, "c": "insert", "z": 4});
        let patch = serde_json::to_value(change(&before, after).unwrap()).unwrap();
        assert_eq!(patch["Fields"]["remove"], json!(["b"]));
        assert_eq!(patch["Fields"]["put"][1], json!(["c", {"Set": "insert"}]));
        assert!(
            patch["Fields"]["put"][0]
                .to_string()
                .contains(r#"["pan",{"Set":0.0}]"#)
        );
        assert!(!patch.to_string().contains("keep"));
    }
}
