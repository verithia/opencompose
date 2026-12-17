//! The slot diff chooses owners by typed identity. Descend only into owners
//! which actually changed. This also drops score-only bookkeeping (such as
//! pool order) that does not appear in the desktop representation.
use serde::Serialize;
use serde_json::Value;

use super::Slots;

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
}
