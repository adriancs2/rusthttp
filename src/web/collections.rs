//! `NameValueCollection`: ordered, case-insensitive, multi-value string map.

use std::ops::Index;

/// Ordered name/value pairs with case-insensitive lookup, like .NET's `NameValueCollection`.
///
/// Indexing never panics: `form["missing"]` returns `""`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NameValueCollection {
    items: Vec<(String, String)>,
}

impl NameValueCollection {
    pub fn new() -> Self {
        Self::default()
    }

    /// First value for `key`.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.items
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    /// All values for `key` (e.g. several checkboxes with the same name).
    pub fn get_values(&self, key: &str) -> Vec<&str> {
        self.items
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
            .collect()
    }

    pub fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub fn add(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.items.push((key.into(), value.into()));
    }

    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) {
        let key = key.into();
        self.remove(&key);
        self.items.push((key, value.into()));
    }

    pub fn remove(&mut self, key: &str) {
        self.items.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
    }

    /// Distinct keys in first-seen order.
    pub fn keys(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for (k, _) in &self.items {
            if !out.iter().any(|o| o.eq_ignore_ascii_case(k)) {
                out.push(k);
            }
        }
        out
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.items.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

impl Index<&str> for NameValueCollection {
    type Output = str;

    fn index(&self, key: &str) -> &str {
        self.get(key).unwrap_or("")
    }
}
