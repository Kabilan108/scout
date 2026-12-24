//! What `/` and `f` match against names. Owner: C2. Qt source: NameMatcher in dirmodel.cpp.

use std::ops::Range;

/// A smartcase substring or, when the text has `*`, `?` or `[`, a glob for the whole name.
#[derive(Clone, Debug, Default)]
pub struct NameMatcher {
    pattern: String,
}

impl NameMatcher {
    pub fn new(pattern: &str) -> Self {
        Self {
            pattern: pattern.into(),
        }
    }
    pub fn pattern(&self) -> &str {
        &self.pattern
    }
    pub fn is_empty(&self) -> bool {
        self.pattern.is_empty()
    }
    pub fn is_glob(&self) -> bool {
        todo!("C2")
    }
    /// Byte range of the match in `name`: all of it for a glob. `None` without a match or a pattern.
    /// The golden data counts UTF-16 units.
    pub fn find(&self, _name: &str) -> Option<Range<usize>> {
        todo!("C2")
    }
}
