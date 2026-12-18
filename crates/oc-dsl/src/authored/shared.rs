//! Copy-on-write ownership for large authored declarations.
//!
//! A copied project shares every clip, track row, preset and bus with its
//! source. An edit copies only the declaration it changes, through
//! [`Shared::make_mut`]. Equality compares pointers first, so an unchanged
//! declaration costs one comparison. Serialization is transparent: the wire
//! and persisted forms are those of the inner value.
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{fmt, ops::Deref, sync::Arc};

pub struct Shared<T>(Arc<T>);

impl<T> Shared<T> {
    pub fn new(value: T) -> Self {
        Self(Arc::new(value))
    }

    /// Whether both handles refer to the same declaration. Equal values in
    /// separate allocations are not the same.
    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        Arc::ptr_eq(&a.0, &b.0)
    }
}

impl<T: Clone> Shared<T> {
    /// Mutable access. Copies the value first when another project shares it.
    pub fn make_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }

    /// The owned value, copied only when another project shares it.
    pub fn into_inner(self) -> T {
        Arc::unwrap_or_clone(self.0)
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Deref for Shared<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> AsRef<T> for Shared<T> {
    fn as_ref(&self) -> &T {
        &self.0
    }
}

impl<T> From<T> for Shared<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T: Default> Default for Shared<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: PartialEq> PartialEq for Shared<T> {
    fn eq(&self, other: &Self) -> bool {
        Self::ptr_eq(self, other) || *self.0 == *other.0
    }
}

// At a text boundary, compare the bytes without allocating a temporary
// handle. Two shared publications still take the pointer path above.
impl PartialEq<String> for Shared<String> {
    fn eq(&self, text: &String) -> bool {
        self.as_str() == text
    }
}

impl PartialEq<Shared<String>> for String {
    fn eq(&self, text: &Shared<String>) -> bool {
        self == text.as_str()
    }
}

impl PartialEq<&str> for Shared<String> {
    fn eq(&self, text: &&str) -> bool {
        self.as_str() == *text
    }
}

impl From<&str> for Shared<String> {
    fn from(text: &str) -> Self {
        Self::new(text.to_owned())
    }
}

impl AsRef<[u8]> for Shared<String> {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl<T: fmt::Display> fmt::Display for Shared<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<T: fmt::Debug> fmt::Debug for Shared<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<T: Serialize> Serialize for Shared<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Shared<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Self::new)
    }
}

#[cfg(feature = "json-schema")]
impl<T: schemars::JsonSchema> schemars::JsonSchema for Shared<T> {
    fn is_referenceable() -> bool {
        T::is_referenceable()
    }
    fn schema_name() -> String {
        T::schema_name()
    }
    fn json_schema(generator: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
        T::json_schema(generator)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_on_write_only_while_shared_and_serializes_transparently() {
        let mut a = Shared::new(vec![1, 2]);
        let b = a.clone();
        assert!(Shared::ptr_eq(&a, &b));
        a.make_mut().push(3);
        assert!(!Shared::ptr_eq(&a, &b));
        assert_eq!(*b, [1, 2]);
        let before = std::ptr::from_ref::<Vec<i32>>(&a);
        a.make_mut().push(4);
        assert_eq!(std::ptr::from_ref::<Vec<i32>>(&a), before);
        assert_eq!(Shared::new(vec![1, 2]), b);
        assert_ne!(a, b);
        assert_eq!(serde_json::to_string(&a).unwrap(), "[1,2,3,4]");
        let back: Shared<Vec<i32>> = serde_json::from_str("[1,2,3,4]").unwrap();
        assert_eq!(back, a);
        assert_eq!(format!("{a:?}"), "[1, 2, 3, 4]");
    }
}
