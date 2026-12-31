//! `ConfigMap` values are replaced by keyed hashes as soon as they are read.
//!
//! A keyed hash (HMAC-SHA256, one key per install) shows that a value changed
//! without keeping it. A plain hash would not do: weak values such as short
//! passwords could be guessed back from it.

use std::fmt::Write as _;

use hmac::{Hmac, KeyInit, Mac};
use k8s_openapi::api::core::v1::ConfigMap;
use serde_json::{Map, Value, json};
use sha2::Sha256;

/// What every keyed hash starts with.
pub const HASH_PREFIX: &str = "hmac-sha256:";

/// Shortest key accepted, in bytes: the SHA-256 output size, as RFC 2104 advises.
pub const MIN_KEY_BYTES: usize = 32;

#[derive(Clone)]
pub struct Hasher {
    mac: Hmac<Sha256>,
}

// Written by hand so the key never reaches a log line.
impl std::fmt::Debug for Hasher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hasher(***)")
    }
}

impl Hasher {
    pub fn new(key: &[u8]) -> anyhow::Result<Self> {
        anyhow::ensure!(
            key.len() >= MIN_KEY_BYTES,
            "the HMAC key must be at least {MIN_KEY_BYTES} bytes; generate one with \
             `openssl rand -hex 32`"
        );
        let mac = Hmac::<Sha256>::new_from_slice(key)
            .map_err(|_| anyhow::anyhow!("the HMAC key could not be used"))?;
        Ok(Self { mac })
    }

    /// The hash of one value under its key, as `hmac-sha256:<hex>`. The key
    /// name is part of the input, so equal values under different keys differ.
    pub(crate) fn hash(&self, key: &str, value: &[u8]) -> String {
        let mut mac = self.mac.clone();
        mac.update(key.as_bytes());
        mac.update(&[0]);
        mac.update(value);
        let mut out = String::from(HASH_PREFIX);
        for byte in mac.finalize().into_bytes() {
            let _ = write!(out, "{byte:02x}");
        }
        out
    }

    /// `data` and `binaryData` with every value replaced by its hash.
    pub fn hash_values(&self, configmap: &ConfigMap) -> Value {
        let data: Map<String, Value> = configmap
            .data
            .iter()
            .flatten()
            .map(|(k, v)| (k.clone(), Value::String(self.hash(k, v.as_bytes()))))
            .collect();
        let binary: Map<String, Value> = configmap
            .binary_data
            .iter()
            .flatten()
            .map(|(k, v)| (k.clone(), Value::String(self.hash(k, &v.0))))
            .collect();
        json!({ "data": data, "binaryData": binary })
    }

    /// `value` with every leaf replaced by its hash under its JSON Pointer, so
    /// only its shape is left. Empty objects and lists stay as they are.
    pub fn hash_leaves(&self, value: &Value) -> Value {
        self.hash_at(&mut String::new(), value)
    }

    fn hash_at(&self, path: &mut String, value: &Value) -> Value {
        let at = |path: &mut String, segment: &str, value: &Value| {
            let len = path.len();
            crate::diff::push_key(path, segment);
            let hashed = self.hash_at(path, value);
            path.truncate(len);
            hashed
        };
        match value {
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), at(path, key, value)))
                    .collect(),
            ),
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .enumerate()
                    .map(|(index, value)| at(path, &index.to_string(), value))
                    .collect(),
            ),
            leaf => Value::String(self.hash(path, leaf.to_string().as_bytes())),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;

    use super::*;

    pub(crate) fn hasher() -> Hasher {
        Hasher::new(&[7; MIN_KEY_BYTES]).unwrap()
    }

    pub(crate) fn configmap(data: &[(&str, &str)]) -> ConfigMap {
        ConfigMap {
            data: Some(
                data.iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect::<BTreeMap<_, _>>(),
            ),
            ..ConfigMap::default()
        }
    }

    #[test]
    fn same_value_hashes_the_same_and_keys_differ() {
        let hashes = hasher().hash_values(&configmap(&[("a", "60s"), ("b", "60s")]));
        let again = hasher().hash_values(&configmap(&[("a", "60s")]));
        assert_eq!(hashes["data"]["a"], again["data"]["a"]);
        assert_ne!(hashes["data"]["a"], hashes["data"]["b"]);
        assert!(!hashes.to_string().contains("60s"));
    }

    #[test]
    fn hash_leaves_keeps_the_shape_and_no_value() {
        let values =
            json!({"db": {"password": "hunter2hunter2", "port": 5432}, "hosts": ["a"], "tls": {}});
        let hashed = hasher().hash_leaves(&values);
        assert_eq!(hashed["tls"], json!({}));
        assert!(
            hashed["hosts"][0]
                .as_str()
                .unwrap()
                .starts_with("hmac-sha256:")
        );
        let text = hashed.to_string();
        assert!(
            !text.contains("hunter2") && !text.contains("5432"),
            "{text}"
        );
        // The same value at another path hashes differently.
        let moved = hasher().hash_leaves(&json!({"db": {"user": "hunter2hunter2"}}));
        assert_ne!(moved["db"]["user"], hashed["db"]["password"]);
    }

    #[test]
    fn rejects_short_hmac_key() {
        let err = Hasher::new(b"short").unwrap_err();
        assert!(err.to_string().contains("at least 32 bytes"), "{err}");
    }

    #[test]
    fn debug_hides_the_key() {
        assert_eq!(format!("{:?}", hasher()), "Hasher(***)");
    }
}
