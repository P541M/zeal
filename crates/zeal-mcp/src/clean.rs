//! Cleaning, redaction, truncation, and JSON Schema reduction for untrusted MCP server data.
//!
//! Every string leaving `zeal-mcp` (tool names, descriptions, schemas, tool results,
//! errors, status details, stderr snippets) passes through [`Cleaner`].

use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::fmt;
use zeal_protocol::redact_secrets;

/// Maximum characters kept in a tool call result before a visible truncation note.
pub const MAX_RESULT_CHARS: usize = 32_000;
/// Maximum characters kept in a tool description.
pub const MAX_DESCRIPTION_CHARS: usize = 1_024;
/// Maximum characters kept in an error or status detail string.
pub const MAX_DETAIL_CHARS: usize = 512;
/// Maximum characters kept in a raw tool name from a server.
pub const MAX_TOOL_NAME_CHARS: usize = 256;
/// Maximum nesting depth kept when reducing a tool input schema.
pub const MAX_SCHEMA_DEPTH: usize = 8;
/// Maximum serialized byte size of a reduced tool input schema.
pub const MAX_SCHEMA_BYTES: usize = 8 * 1024;
/// Minimum length of a resolved secret value to scrub by literal match.
const MIN_SECRET_LEN: usize = 6;

const ALLOWED_SCHEMA_KEYS: &[&str] = &[
    "type",
    "properties",
    "required",
    "items",
    "enum",
    "description",
    "anyOf",
    "minimum",
    "maximum",
    "default",
];

const VALID_SCHEMA_TYPES: &[&str] = &[
    "string", "number", "integer", "boolean", "object", "array", "null",
];

/// Format characters that have no glyph or change the order of the text around them.
const fn is_invisible(ch: char) -> bool {
    matches!(
        ch,
        '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}

/// Sanitizes untrusted text and schemas coming from one MCP server.
///
/// Implements [`fmt::Debug`] manually so resolved secret values are never printed.
#[derive(Clone, Default)]
pub struct Cleaner {
    secrets: Vec<String>,
}

impl fmt::Debug for Cleaner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cleaner")
            .field("secrets_count", &self.secrets.len())
            .finish()
    }
}

impl Cleaner {
    /// Creates a cleaner that scrubs the given secret values (length >= 6) in addition
    /// to Zeal's standard `redact_secrets` patterns.
    #[must_use]
    pub fn new(secrets: Vec<String>) -> Self {
        // Text is searched after control characters are removed, so look for the values in
        // the same form, and for a token without its `Bearer` or `Basic` prefix.
        let mut secrets: Vec<String> = secrets
            .into_iter()
            .flat_map(|secret| {
                let multiline = strip_control_multiline(&secret).trim().to_string();
                let single_line = strip_control_single_line(&secret);
                let token = single_line
                    .split_once(' ')
                    .filter(|(scheme, _)| {
                        ["bearer", "basic", "token"].contains(&scheme.to_ascii_lowercase().as_str())
                    })
                    .map(|(_, token)| token.trim().to_string());
                [Some(secret), Some(multiline), Some(single_line), token]
            })
            .flatten()
            .collect();
        secrets.retain(|s| s.len() >= MIN_SECRET_LEN);
        // Replace longer secrets first so a shorter substring cannot partially mask a longer one.
        secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        secrets.dedup();
        Self { secrets }
    }

    /// Replaces this server's secret values and applies `redact_secrets`.
    #[must_use]
    pub fn scrub_secrets(&self, input: &str) -> String {
        let mut out = input.to_string();
        for secret in &self.secrets {
            if out.contains(secret.as_str()) {
                out = out.replace(secret.as_str(), "[REDACTED]");
            }
        }
        redact_secrets(&out)
    }

    /// Cleans a tool result: strips control and invisible chars first, then scrubs secrets,
    /// and cuts at [`MAX_RESULT_CHARS`] with a visible truncation notice.
    #[must_use]
    pub fn clean_result(&self, input: &str) -> String {
        let stripped = strip_control_multiline(input);
        let scrubbed = self.scrub_secrets(&stripped);
        truncate_chars_with_note(&scrubbed, MAX_RESULT_CHARS, "\n...[truncated]")
    }

    /// Cleans a tool description: strips control/invisible chars to single line first,
    /// then scrubs secrets, and cuts at [`MAX_DESCRIPTION_CHARS`].
    #[must_use]
    pub fn clean_description(&self, input: &str) -> String {
        let stripped = strip_control_single_line(input);
        let scrubbed = self.scrub_secrets(&stripped);
        truncate_chars(&scrubbed, MAX_DESCRIPTION_CHARS)
    }

    /// Cleans an error message or status detail (keeps the start, bounded to [`MAX_DETAIL_CHARS`]).
    #[must_use]
    pub fn clean_detail(&self, input: &str) -> String {
        let stripped = strip_control_single_line(input);
        let scrubbed = self.scrub_secrets(&stripped);
        truncate_chars(&scrubbed, MAX_DETAIL_CHARS)
    }

    /// Cleans a stderr tail snippet, keeping the **end** (last [`MAX_DETAIL_CHARS`] characters)
    /// so the final error lines are preserved.
    #[must_use]
    pub fn clean_stderr_tail(&self, input: &str) -> String {
        let stripped = strip_control_single_line(input);
        let scrubbed = self.scrub_secrets(&stripped);
        tail_chars(&scrubbed, MAX_DETAIL_CHARS)
    }

    /// Cleans a tool name reported by a server.
    #[must_use]
    pub fn clean_tool_name(&self, input: &str) -> String {
        let stripped = strip_control_single_line(input);
        let scrubbed = self.scrub_secrets(&stripped);
        truncate_chars(&scrubbed, MAX_TOOL_NAME_CHARS)
    }

    /// Reduces a tool input schema to a fixed allowlist of JSON Schema keywords,
    /// max depth [`MAX_SCHEMA_DEPTH`], and max serialized size [`MAX_SCHEMA_BYTES`].
    ///
    /// The root is always `"type": "object"` with `"properties"` and without `"anyOf"`.
    #[must_use]
    pub fn reduce_schema(&self, schema: &Value) -> Value {
        let Some(obj) = schema.as_object() else {
            return empty_object_schema();
        };
        if let Some(root_type) = obj.get("type")
            && root_type.as_str() != Some("object")
        {
            return empty_object_schema();
        }
        let mut reduced = Value::Object(self.reduce_root(obj, true));
        if serialized_len(&reduced) <= MAX_SCHEMA_BYTES {
            return reduced;
        }
        // First fallback: drop descriptions to fit within 8 KB.
        reduced = Value::Object(self.reduce_root(obj, false));
        if serialized_len(&reduced) <= MAX_SCHEMA_BYTES {
            return reduced;
        }
        empty_object_schema()
    }

    fn reduce_root(&self, obj: &Map<String, Value>, keep_descriptions: bool) -> Map<String, Value> {
        let mut out = self.reduce_object(obj, 0, keep_descriptions);
        out.insert("type".to_string(), Value::String("object".to_string()));
        out.remove("anyOf");
        if !out.get("properties").is_some_and(Value::is_object) {
            out.insert("properties".to_string(), Value::Object(Map::new()));
        }
        filter_required_against_properties(&mut out);
        out
    }

    fn reduce_object(
        &self,
        obj: &Map<String, Value>,
        depth: usize,
        keep_descriptions: bool,
    ) -> Map<String, Value> {
        let mut out = Map::new();
        if depth >= MAX_SCHEMA_DEPTH {
            return out;
        }

        for (key, val) in obj {
            if !ALLOWED_SCHEMA_KEYS.contains(&key.as_str()) {
                continue;
            }
            if depth == 0 && key == "anyOf" {
                continue;
            }
            match key.as_str() {
                "type" => match val {
                    Value::String(s) if VALID_SCHEMA_TYPES.contains(&s.as_str()) => {
                        out.insert(key.clone(), Value::String(s.clone()));
                    }
                    Value::Array(arr) => {
                        let types: Vec<Value> = arr
                            .iter()
                            .filter_map(Value::as_str)
                            .filter(|s| VALID_SCHEMA_TYPES.contains(s))
                            .map(|s| Value::String(s.to_string()))
                            .collect();
                        if !types.is_empty() {
                            out.insert(key.clone(), Value::Array(types));
                        }
                    }
                    _ => {}
                },
                "description" => {
                    if keep_descriptions && let Some(s) = val.as_str() {
                        out.insert(key.clone(), Value::String(self.clean_description(s)));
                    }
                }
                "required" => {
                    if let Some(arr) = val.as_array() {
                        let reqs: Vec<Value> = arr
                            .iter()
                            .filter_map(Value::as_str)
                            .map(|s| Value::String(self.clean_tool_name(s)))
                            .collect();
                        out.insert(key.clone(), Value::Array(reqs));
                    }
                }
                "properties" => {
                    if let Some(props) = val.as_object() {
                        let mut clean_props = Map::new();
                        for (prop_name, prop_val) in props {
                            if let Some(prop_obj) = prop_val.as_object() {
                                let cleaned_name = self.clean_tool_name(prop_name);
                                if !cleaned_name.is_empty() {
                                    clean_props.insert(
                                        cleaned_name,
                                        Value::Object(self.reduce_object(
                                            prop_obj,
                                            depth + 1,
                                            keep_descriptions,
                                        )),
                                    );
                                }
                            }
                        }
                        out.insert(key.clone(), Value::Object(clean_props));
                    }
                }
                "items" => {
                    if let Some(item_obj) = val.as_object() {
                        out.insert(
                            key.clone(),
                            Value::Object(self.reduce_object(
                                item_obj,
                                depth + 1,
                                keep_descriptions,
                            )),
                        );
                    }
                }
                "anyOf" => {
                    if let Some(arr) = val.as_array() {
                        let branches: Vec<Value> = arr
                            .iter()
                            .filter_map(Value::as_object)
                            .map(|o| {
                                Value::Object(self.reduce_object(o, depth + 1, keep_descriptions))
                            })
                            .collect();
                        if !branches.is_empty() {
                            out.insert(key.clone(), Value::Array(branches));
                        }
                    }
                }
                "enum" => {
                    if let Some(arr) = val.as_array() {
                        let vals: Vec<Value> = arr
                            .iter()
                            .filter_map(|v| self.clean_scalar_or_value(v, depth + 1))
                            .collect();
                        out.insert(key.clone(), Value::Array(vals));
                    }
                }
                "minimum" | "maximum" => {
                    if val.is_number() {
                        out.insert(key.clone(), val.clone());
                    }
                }
                "default" => {
                    if let Some(cleaned) = self.clean_scalar_or_value(val, depth + 1) {
                        out.insert(key.clone(), cleaned);
                    }
                }
                _ => {}
            }
        }
        filter_required_against_properties(&mut out);
        out
    }

    fn clean_scalar_or_value(&self, val: &Value, depth: usize) -> Option<Value> {
        if depth > MAX_SCHEMA_DEPTH {
            return None;
        }
        match val {
            Value::Null | Value::Bool(_) | Value::Number(_) => Some(val.clone()),
            Value::String(s) => Some(Value::String(self.clean_description(s))),
            Value::Array(arr) => {
                let items: Vec<Value> = arr
                    .iter()
                    .filter_map(|v| self.clean_scalar_or_value(v, depth + 1))
                    .collect();
                Some(Value::Array(items))
            }
            Value::Object(obj) => {
                let mut map = Map::new();
                for (k, v) in obj {
                    if let Some(cv) = self.clean_scalar_or_value(v, depth + 1) {
                        map.insert(self.clean_tool_name(k), cv);
                    }
                }
                Some(Value::Object(map))
            }
        }
    }
}

fn filter_required_against_properties(out: &mut Map<String, Value>) {
    let present: HashSet<String> = out
        .get("properties")
        .and_then(Value::as_object)
        .map(|props| props.keys().cloned().collect())
        .unwrap_or_default();

    if let Some(Value::Array(reqs)) = out.get_mut("required") {
        reqs.retain(|v| v.as_str().is_some_and(|s| present.contains(s)));
        if reqs.is_empty() {
            out.remove("required");
        }
    }
}

#[must_use]
pub fn empty_object_schema() -> Value {
    json!({ "type": "object", "properties": {} })
}

fn serialized_len(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |v| v.len())
}

fn strip_control_multiline(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                continue;
            }
            out.push('\n');
        } else if c == '\n' || c == '\t' || (!c.is_control() && !is_invisible(c)) {
            out.push(c);
        }
    }
    out
}

fn strip_control_single_line(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = false;
    for c in input.chars() {
        if c == '\r' || c == '\n' || c == '\t' {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else if !c.is_control() && !is_invisible(c) {
            out.push(c);
            prev_space = c == ' ';
        }
    }
    out.trim().to_string()
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        return input.to_string();
    }
    input.chars().take(max_chars).collect()
}

fn tail_chars(input: &str, max_chars: usize) -> String {
    let total = input.chars().count();
    if total <= max_chars {
        return input.to_string();
    }
    input.chars().skip(total - max_chars).collect()
}

fn truncate_chars_with_note(input: &str, max_chars: usize, note: &str) -> String {
    if input.chars().count() <= max_chars {
        return input.to_string();
    }
    let mut out: String = input.chars().take(max_chars).collect();
    out.push_str(note);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_found_after_line_breaks_are_removed() {
        let cleaner = Cleaner::new(vec!["first-half\r\nsecond-half\n".to_string()]);
        let output = "got first-half\r\nsecond-half here";
        for cleaned in [
            cleaner.clean_result(output),
            cleaner.clean_detail(output),
            cleaner.clean_description(output),
        ] {
            assert_eq!(cleaned, "got [REDACTED] here");
        }
    }

    #[test]
    fn token_is_found_without_its_authorization_scheme() {
        let cleaner = Cleaner::new(vec!["Basic plainvalue123".to_string()]);
        assert_eq!(
            cleaner.clean_detail("rejected plainvalue123"),
            "rejected [REDACTED]"
        );
    }

    #[test]
    fn schemas_are_reduced() {
        let cleaner = Cleaner::new(vec!["secret-token-xyz".to_string()]);

        assert_eq!(
            cleaner.reduce_schema(&json!("not-an-object")),
            empty_object_schema()
        );
        assert_eq!(cleaner.reduce_schema(&json!(42)), empty_object_schema());

        let raw = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "$defs": { "x": { "type": "string" } },
            "properties": {
                "count": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "default": 10,
                    "description": "uses secret-token-xyz\x1b[31m",
                    "exclusiveMinimum": 0
                },
                "kind": {
                    "type": "string",
                    "enum": ["a", "b"],
                    "pattern": "^[ab]$"
                },
                "items_list": {
                    "type": "array",
                    "items": { "type": "string", "minLength": 1 }
                },
                "either": {
                    "anyOf": [
                        { "type": "string", "format": "uri" },
                        { "type": "number" }
                    ]
                }
            },
            "required": ["count"]
        });

        let reduced = cleaner.reduce_schema(&raw);
        assert!(reduced.get("$schema").is_none());
        assert!(reduced.get("additionalProperties").is_none());
        assert!(reduced.get("$defs").is_none());
        assert_eq!(reduced["type"], "object");
        assert_eq!(reduced["required"], json!(["count"]));
        assert_eq!(reduced["properties"]["count"]["minimum"], 1);
        assert_eq!(reduced["properties"]["count"]["maximum"], 100);
        assert_eq!(reduced["properties"]["count"]["default"], 10);
        assert!(
            reduced["properties"]["count"]
                .get("exclusiveMinimum")
                .is_none()
        );
        let desc = reduced["properties"]["count"]["description"]
            .as_str()
            .expect("description");
        assert!(!desc.contains("secret-token-xyz"));
        assert!(!desc.contains('\x1b'));
        assert!(reduced["properties"]["kind"].get("pattern").is_none());
        assert_eq!(reduced["properties"]["kind"]["enum"], json!(["a", "b"]));
        assert!(
            reduced["properties"]["items_list"]["items"]
                .get("minLength")
                .is_none()
        );
        assert!(
            reduced["properties"]["either"]["anyOf"][0]
                .get("format")
                .is_none()
        );

        let mut deep = json!({ "type": "string" });
        for _ in 0..12 {
            deep = json!({ "type": "object", "properties": { "nested": deep } });
        }
        let reduced_deep = cleaner.reduce_schema(&deep);
        let mut cur = &reduced_deep;
        let mut depth = 0;
        while let Some(next) = cur.pointer("/properties/nested") {
            cur = next;
            depth += 1;
        }
        assert!(depth <= MAX_SCHEMA_DEPTH, "depth {depth} exceeded limit");

        let mut huge_props = Map::new();
        for i in 0..500 {
            huge_props.insert(
                format!("prop_{i:04}"),
                json!({ "type": "string", "description": "x".repeat(50) }),
            );
        }
        let huge = json!({ "type": "object", "properties": huge_props });
        let reduced_huge = cleaner.reduce_schema(&huge);
        assert!(serialized_len(&reduced_huge) <= MAX_SCHEMA_BYTES);
    }

    #[test]
    fn descriptions_are_cut() {
        let cleaner = Cleaner::new(vec!["my-secret-value".to_string()]);
        let long = format!("line1\n\x07line2 my-secret-value {}", "word ".repeat(400));
        let cleaned = cleaner.clean_description(&long);
        assert_eq!(cleaned.chars().count(), MAX_DESCRIPTION_CHARS);
        assert!(!cleaned.contains('\n'));
        assert!(!cleaned.contains('\x07'));
        assert!(!cleaned.contains("my-secret-value"));
        assert!(cleaned.contains("[REDACTED]"));
    }

    #[test]
    fn results_are_cut_and_scrubbed() {
        let cleaner = Cleaner::new(vec!["short".to_string(), "long-secret-123".to_string()]);
        let big = format!(
            "ok short long-secret-123 sk-ant-1234567890abcdef {}",
            "z".repeat(MAX_RESULT_CHARS + 500)
        );
        let cleaned = cleaner.clean_result(&big);
        assert!(
            cleaned.contains("short"),
            "< 6 char value should not be scrubbed"
        );
        assert!(!cleaned.contains("long-secret-123"));
        assert!(!cleaned.contains("sk-ant-1234567890abcdef"));
        assert!(cleaned.ends_with("\n...[truncated]"));
    }

    #[test]
    fn cleaner_debug_never_prints_secrets() {
        let cleaner = Cleaner::new(vec!["ultra-secret-value".to_string()]);
        let dbg = format!("{cleaner:?}");
        assert!(!dbg.contains("ultra-secret-value"));
    }

    #[test]
    fn control_and_invisible_chars_removed_before_secret_redaction() {
        let cleaner = Cleaner::new(vec!["my-secret-token-123".to_string()]);
        let disguised = "my-sec\u{200b}ret-\x07token-123 and sk-ant-\u{202e}1234567890abcdef";
        let out = cleaner.clean_result(disguised);
        assert!(
            !out.contains("my-secret-token-123") && !out.contains("1234567890abcdef"),
            "disguised secret survived cleaning: {out}"
        );
        assert!(!out.contains('\u{200b}') && !out.contains('\u{202e}'));
    }

    #[test]
    fn schema_root_and_types_and_required_are_strict() {
        let cleaner = Cleaner::default();
        let raw = json!({
            "anyOf": [{ "type": "object" }],
            "properties": {
                "good": { "type": "string" },
                "bad_type": { "type": "bogus_type" }
            },
            "required": ["good", "missing_prop"]
        });
        let reduced = cleaner.reduce_schema(&raw);
        assert_eq!(reduced["type"], "object");
        assert!(reduced.get("anyOf").is_none());
        assert!(reduced["properties"]["bad_type"].get("type").is_none());
        assert_eq!(reduced["required"], json!(["good"]));

        let str_root = json!({ "type": "string" });
        assert_eq!(cleaner.reduce_schema(&str_root), empty_object_schema());
    }
}
