//! The JavaScript-shaped helpers the native tool families share. Moved with
//! the tools so their output matches the reference byte for byte.

/// A deep clone whose walk is iterative, so a value at a parser's depth bound
/// is copied without growing the caller's stack (moved from js_json's
/// `clone_deep`).
pub(crate) fn clone_deep(value: &serde_json::Value) -> serde_json::Value {
    enum Job<'a> {
        Value(&'a serde_json::Value),
        Array(usize),
        Object(Vec<&'a str>, usize),
    }
    let mut stack = vec![Job::Value(value)];
    let mut built: Vec<serde_json::Value> = Vec::new();
    while let Some(job) = stack.pop() {
        match job {
            Job::Value(serde_json::Value::Array(items)) => {
                stack.push(Job::Array(items.len()));
                stack.extend(items.iter().rev().map(Job::Value));
            }
            Job::Value(serde_json::Value::Object(map)) => {
                let keys: Vec<&str> = map.keys().map(String::as_str).collect();
                stack.push(Job::Object(keys, map.len()));
                stack.extend(map.values().rev().map(Job::Value));
            }
            Job::Value(other) => built.push(other.clone()),
            Job::Array(count) => {
                let start = built.len() - count;
                let items = built.split_off(start);
                built.push(serde_json::Value::Array(items));
            }
            Job::Object(keys, count) => {
                let start = built.len() - count;
                let values = built.split_off(start);
                let mut map = serde_json::Map::new();
                for (key, item) in keys.into_iter().zip(values) {
                    map.insert(key.to_owned(), item);
                }
                built.push(serde_json::Value::Object(map));
            }
        }
    }
    built.pop().unwrap_or(serde_json::Value::Null)
}
