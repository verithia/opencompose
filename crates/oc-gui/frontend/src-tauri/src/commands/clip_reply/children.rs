//! The slot diff chooses owners by typed identity. Descend only into owners
//! which actually changed. This also drops score-only bookkeeping (such as
//! pool order) that does not appear in the desktop representation.
use serde::Serialize;
use serde_json::Value;

use super::Slots;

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
            .position(|previous| previous == value)?;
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

pub(super) fn change(before: &Value, after: Value) -> Change {
    match (before, after) {
        (Value::Object(a), Value::Object(b)) => {
            let remove = a.keys().filter(|k| !b.contains_key(*k)).cloned().collect();
            let put = b
                .into_iter()
                .filter_map(|(key, value)| {
                    let edit = match a.get(&key) {
                        Some(old) if old == &value => return None,
                        Some(old) => change(old, value),
                        None => Change::Set(value),
                    };
                    Some((key, edit))
                })
                .collect();
            Change::Fields { remove, put }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            let put = a
                .iter()
                .zip(b)
                .enumerate()
                .filter(|(_, (x, y))| x != &y)
                .map(|(i, (x, y))| (i, change(x, y)))
                .collect();
            Change::Items { len: a.len(), put }
        }
        (Value::Array(a), Value::Array(mut b)) => {
            let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
            let tail = a[start..]
                .iter()
                .rev()
                .zip(b[start..].iter().rev())
                .take_while(|(x, y)| x == y)
                .count();
            let old_middle = &a[start..a.len() - tail];
            let new_middle = &b[start..b.len() - tail];
            let removing = a.len() > b.len();
            let extra = if removing {
                extra_ranges(old_middle, new_middle)
            } else {
                extra_ranges(new_middle, old_middle)
            };
            if let Some(extra) = extra.filter(|runs| runs.len() > 1) {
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
                return Change::SpliceRanges {
                    len: a.len(),
                    ranges,
                };
            }
            let insert = b.drain(start..b.len() - tail).collect();
            Change::Splice {
                len: a.len(),
                start,
                remove: a.len() - start - tail,
                insert,
            }
        }
        (_, value) => Change::Set(value),
    }
}

impl Slots {
    pub(super) fn nested<'a, T: PartialEq + Serialize, K: Eq + std::hash::Hash>(
        old: &'a [T],
        new: &'a [T],
        key: impl Fn(&'a T) -> K,
        same_wire: impl Fn(&T, &T) -> bool,
    ) -> Self {
        let mut slots = Self::between(old, new, &key, same_wire);
        slots.changed.retain(|&i| {
            // A rename changes generated keys but leaves the notes and device
            // state intact. A positional diff is exact against the stamped base.
            // When the row count changes, keep inserted owners self-contained.
            let Some(previous) = old
                .get(i)
                .filter(|x| old.len() == new.len() || key(x) == key(&new[i]))
            else {
                return true;
            };
            let (Ok(a), Ok(b)) = (
                serde_json::to_value(previous),
                serde_json::to_value(&new[i]),
            ) else {
                return true;
            };
            if a != b {
                slots.edits.push((i, change(&a, b)));
            }
            false
        });
        slots
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
        let edited = change(&json!([1, 2, 3, 4]), json!([1, 20, 4]));
        assert!(matches!(
            edited,
            Change::Splice {
                len: 4,
                start: 1,
                remove: 2,
                insert,
            } if insert == vec![json!(20)]
        ));
        let before: Vec<_> = (0..=MAX_SPLICE_RANGES)
            .flat_map(|_| [json!(0), json!(1)])
            .collect();
        let after = vec![json!(1); MAX_SPLICE_RANGES + 1];
        assert!(extra_ranges(&before, &after).is_none());
    }
}
