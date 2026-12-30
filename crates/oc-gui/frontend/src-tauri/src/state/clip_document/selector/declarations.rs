//! Resolve against installed lexical order and preserve ambiguity hints.
use super::super::declarations::Slots;
use super::{Issue, resolve::one};

pub(super) fn named<'a, T>(
    kind: &str,
    slots: Option<&Slots>,
    rows: &'a [T],
    name: &str,
    fields: impl Fn(&'a T) -> (&'a str, Option<u64>),
) -> Result<usize, Issue> {
    let matching = |i: usize| {
        let (key, id) = fields(&rows[i]);
        (key == name).then_some((i, id))
    };
    if let Some(slots) = slots {
        let start = slots.names.partition_point(|&i| fields(&rows[i]).0 < name);
        one(
            kind,
            slots.names[start..].iter().copied().map_while(matching),
        )
    } else {
        one(kind, (0..rows.len()).filter_map(matching))
    }
}
