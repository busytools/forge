// Eval fixture for the shipped agent benchmark: not production code.

use std::collections::HashSet;

pub fn duplicates(values: &[u32]) -> Vec<u32> {
    let mut seen = HashSet::with_capacity(values.len());
    let mut repeated = Vec::new();
    for value in values {
        if !seen.insert(*value) {
            repeated.push(*value);
        }
    }
    repeated
}
