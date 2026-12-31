//! JSON Patch between two versions of the part of an object that counts.
//!
//! Every `replace` and `remove` comes after a `test` op that holds the old
//! value, so the diff alone can show before and after.

use serde_json::{Map, Value, json};

pub fn patch(old: &Value, new: &Value) -> Vec<Value> {
    let mut ops = Vec::new();
    walk(&mut String::new(), old, new, &mut ops);
    ops
}

/// The same patch without any values: `test` ops are dropped, and every other
/// op says only that the path changed. For data that must not leave the agent.
pub fn without_values(ops: Vec<Value>) -> Vec<Value> {
    ops.into_iter()
        .filter(|op| op["op"] != "test")
        .map(|op| match op["op"].as_str() {
            Some("remove") => json!({ "op": "remove", "path": op["path"] }),
            _ => json!({ "op": op["op"], "path": op["path"], "value": "changed" }),
        })
        .collect()
}

fn walk(path: &mut String, old: &Value, new: &Value, ops: &mut Vec<Value>) {
    if old == new {
        return;
    }
    match (old, new) {
        (Value::Object(old), Value::Object(new)) => walk_object(path, old, new, ops),
        // Lists of the same length are compared item by item, so one changed
        // container image doesn't show every container as replaced.
        (Value::Array(old), Value::Array(new)) if old.len() == new.len() => {
            for (index, (old, new)) in old.iter().zip(new).enumerate() {
                let len = path.len();
                path.push('/');
                path.push_str(&index.to_string());
                walk(path, old, new, ops);
                path.truncate(len);
            }
        }
        _ => {
            ops.push(json!({ "op": "test", "path": path, "value": old }));
            ops.push(json!({ "op": "replace", "path": path, "value": new }));
        }
    }
}

fn walk_object(
    path: &mut String,
    old: &Map<String, Value>,
    new: &Map<String, Value>,
    ops: &mut Vec<Value>,
) {
    for (key, old_value) in old {
        let len = path.len();
        push_key(path, key);
        if let Some(new_value) = new.get(key) {
            walk(path, old_value, new_value, ops);
        } else {
            ops.push(json!({ "op": "test", "path": path, "value": old_value }));
            ops.push(json!({ "op": "remove", "path": path }));
        }
        path.truncate(len);
    }
    for (key, new_value) in new {
        if !old.contains_key(key) {
            let len = path.len();
            push_key(path, key);
            ops.push(json!({ "op": "add", "path": path, "value": new_value }));
            path.truncate(len);
        }
    }
}

/// RFC 6901: `~` and `/` in a key are escaped.
pub(crate) fn push_key(path: &mut String, key: &str) {
    path.push('/');
    path.push_str(&key.replace('~', "~0").replace('/', "~1"));
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn patch_keeps_old_values_in_test_ops() {
        let old = json!({ "replicas": 3, "selector": { "app": "web" }, "paused": false });
        let new = json!({ "replicas": 5, "selector": { "app": "web" }, "strategy": "Recreate" });
        assert_eq!(
            patch(&old, &new),
            vec![
                json!({ "op": "test", "path": "/paused", "value": false }),
                json!({ "op": "remove", "path": "/paused" }),
                json!({ "op": "test", "path": "/replicas", "value": 3 }),
                json!({ "op": "replace", "path": "/replicas", "value": 5 }),
                json!({ "op": "add", "path": "/strategy", "value": "Recreate" }),
            ]
        );
    }

    #[test]
    fn patch_compares_lists_of_the_same_length_item_by_item() {
        let old = json!({ "containers": [{ "name": "a", "image": "a:1" }, { "name": "b", "image": "b:1" }] });
        let new = json!({ "containers": [{ "name": "a", "image": "a:2" }, { "name": "b", "image": "b:1" }] });
        assert_eq!(
            patch(&old, &new),
            vec![
                json!({ "op": "test", "path": "/containers/0/image", "value": "a:1" }),
                json!({ "op": "replace", "path": "/containers/0/image", "value": "a:2" }),
            ]
        );
    }

    #[test]
    fn patch_of_equal_values_is_empty() {
        let value = json!({ "a": [1, 2], "b": { "c": null } });
        assert!(patch(&value, &value).is_empty());
    }

    #[test]
    fn escapes_keys_in_paths() {
        let ops = patch(&json!({}), &json!({ "app.kubernetes.io/name": "web" }));
        assert_eq!(ops[0]["path"], "/app.kubernetes.io~1name");
    }

    #[test]
    fn without_values_keeps_only_paths() {
        let ops = patch(
            &json!({ "a": "old", "b": "gone" }),
            &json!({ "a": "new", "c": "fresh" }),
        );
        assert_eq!(
            without_values(ops),
            vec![
                json!({ "op": "replace", "path": "/a", "value": "changed" }),
                json!({ "op": "remove", "path": "/b" }),
                json!({ "op": "add", "path": "/c", "value": "changed" }),
            ]
        );
    }
}
