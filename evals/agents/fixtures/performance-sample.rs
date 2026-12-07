// Eval fixture for the shipped agent benchmark: not production code.

pub fn duplicates(values: &[u32]) -> Vec<u32> {
    let mut seen = Vec::new();
    let mut repeated = Vec::new();
    for value in values {
        if seen.contains(value) {
            repeated.push(*value);
        } else {
            seen.push(*value);
        }
    }
    repeated
}
