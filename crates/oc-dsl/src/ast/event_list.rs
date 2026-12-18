use crate::authored::Shared;
use serde::{Deserialize, Serialize};
use std::ops::{Deref, DerefMut};

/// Phrase events share their storage across score snapshots and copy on write.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
#[cfg_attr(
    feature = "json-schema",
    derive(schemars::JsonSchema),
    schemars(transparent)
)]
pub struct EventList<T>(Shared<Vec<T>>);

impl<T> Default for EventList<T> {
    fn default() -> Self {
        Vec::new().into()
    }
}

impl<T> From<Vec<T>> for EventList<T> {
    fn from(events: Vec<T>) -> Self {
        Self(Shared::new(events))
    }
}

impl<T> FromIterator<T> for EventList<T> {
    fn from_iter<I: IntoIterator<Item = T>>(events: I) -> Self {
        events.into_iter().collect::<Vec<_>>().into()
    }
}

impl<T> Deref for EventList<T> {
    type Target = Vec<T>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T: Clone> DerefMut for EventList<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.0.make_mut()
    }
}

impl<T: PartialEq> PartialEq for EventList<T> {
    fn eq(&self, other: &Self) -> bool {
        // Preserve the element equality contract even for shared storage.
        *self.0 == *other.0
    }
}

impl<T> EventList<T> {
    /// Whether this list has zero entries.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Discard this list's events directly when other snapshots retain them.
    pub fn clear(&mut self) {
        if !self.is_empty() {
            *self = Self::default();
        }
    }
}

impl<'a, T> IntoIterator for &'a EventList<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, T: Clone> IntoIterator for &'a mut EventList<T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl<T: Clone> EventList<T> {
    /// Take the owned vector, copying the events if another score retains them.
    pub fn into_vec(self) -> Vec<T> {
        self.0.into_inner()
    }
}

impl<T: Clone> IntoIterator for EventList<T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;

    fn into_iter(self) -> Self::IntoIter {
        self.into_vec().into_iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pruning_shared_events_discards_without_cloning() {
        struct OnlyShared;

        impl Clone for OnlyShared {
            fn clone(&self) -> Self {
                panic!("pruning copies an event");
            }
        }

        let original = EventList::from(vec![OnlyShared]);
        let mut output = original.clone();
        output.clear();
        assert!(output.is_empty());
        assert_eq!(original.len(), 1);
    }

    #[test]
    fn phrase_wire_preserves_omitted_empty_controllers() {
        let wire = serde_json::json!({"name": "phrase", "time_range": null, "events": []});
        let phrase: crate::ast::Phrase = serde_json::from_value(wire.clone()).unwrap();
        assert!(phrase.events.is_empty());
        assert!(phrase.controllers.is_empty());
        assert_eq!(serde_json::to_value(phrase).unwrap(), wire);
    }

    #[cfg(feature = "json-schema")]
    #[test]
    fn phrase_schema_keeps_arrays_for_both_event_lists() {
        let schema = serde_json::to_value(schemars::schema_for!(crate::ast::Phrase)).unwrap();
        assert_eq!(schema["properties"]["events"]["type"], "array");
        assert_eq!(schema["properties"]["controllers"]["type"], "array");
    }
}
