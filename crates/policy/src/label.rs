use std::collections::BTreeSet;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Tag(String);

impl Tag {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A set of tags. The empty label is public data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label(BTreeSet<Tag>);

impl Label {
    pub fn public() -> Self {
        Self(BTreeSet::new())
    }

    pub fn new(tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self(tags.into_iter().map(|t| Tag(t.into())).collect())
    }

    pub fn is_subset(&self, other: &Label) -> bool {
        self.0.is_subset(&other.0)
    }

    /// Tags in ascending order.
    pub fn tags(&self) -> impl Iterator<Item = &Tag> {
        self.0.iter()
    }

    #[must_use]
    pub fn meet(&self, other: &Label) -> Label {
        Self(self.0.intersection(&other.0).cloned().collect())
    }
}

/// The tags in ascending order, comma-separated.
impl fmt::Display for Label {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tags: Vec<&str> = self.0.iter().map(Tag::as_str).collect();
        f.write_str(&tags.join(","))
    }
}
