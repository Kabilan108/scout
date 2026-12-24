//! fzf-style matching. Owner: C2. Qt source: fuzzy.cpp.

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Match {
    pub score: i32,
    /// Character (not byte) indices in the candidate. The golden data counts UTF-16 units.
    pub positions: Vec<usize>,
}

pub fn fuzzy_match(_query: &str, _candidate: &str) -> Option<Match> {
    todo!("C2")
}
