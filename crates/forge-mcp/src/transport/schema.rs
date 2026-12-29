//! Schema validation for external MCP list results and modern-era discovery
//! probes, and the JSON Schema validator for a modern tool's `outputSchema`.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde_json::{Map, Value, json};

use crate::config::{CLIENT_INFO, DISCOVER_PROBE_ID, DISCOVER_VERSION, SERVER_INFO_META};
use crate::control::staged_js_array_string;
use crate::host::Host;
use crate::list::ListFailureKind;
use crate::support::{
    ParseFailure, js_number, js_truthy, json_pretty, json_text, parse_json_frame_checked,
    parse_json_raw_checked,
};
use crate::transport::stdio::{
    Schema, annotations_schema, icon_schema, iso_datetime_with_offset_valid, meta_schema,
    schema_issues,
};
use crate::transport::stream::sse_event_data;
use crate::transport::{
    NegotiatedEra, Transport, report_json_parser_unavailable, report_json_too_deep,
};

/// The reference's `tools/list` reply parse, the reference SDK's
/// `ListToolsResultSchema` over `ToolSchema`: each entry must be an object
/// whose `inputSchema` is an object with a literal `type:"object"`, a
/// `properties` object when present and a string-array `required` when
/// present. A tool that fails the parse fails the WHOLE page - a plain tool
/// beside it included - and the caller retries. Each kept tool's
/// `inputSchema` is rebuilt in the reference's canonical key order (`type`,
/// `properties`, `required`, then the server's remaining keys in their own
/// order); nested schemas keep their order (measured 2026-12-09: a scrambled
/// `{required,description,properties,type}` emits
/// `{type,properties,required,description}` and a nested scrambled schema is
/// untouched).
pub(crate) fn parse_tools_page(list: &[Value]) -> Result<Vec<Value>, String> {
    let mut tools = Vec::with_capacity(list.len());
    for (index, entry) in list.iter().enumerate() {
        let path = |field: &str| format!("tools.{index}.{field}: Invalid input");
        let Some(object) = entry.as_object() else {
            return Err(format!("tools.{index}: Invalid input"));
        };
        if !object.get("name").is_some_and(Value::is_string) {
            return Err(path("name"));
        }
        if !object.get("title").is_none_or(Value::is_string) {
            return Err(path("title"));
        }
        if !icons_valid(object.get("icons")) {
            return Err(path("icons"));
        }
        if !object.get("description").is_none_or(Value::is_string) {
            return Err(path("description"));
        }
        if !object.get("outputSchema").is_none_or(output_schema_valid) {
            return Err(path("outputSchema"));
        }
        if !object.get("annotations").is_none_or(tool_annotations_valid) {
            return Err(path("annotations"));
        }
        if !object.get("execution").is_none_or(tool_execution_valid) {
            return Err(path("execution"));
        }
        if !object.get("_meta").is_none_or(Value::is_object) {
            return Err(path("_meta"));
        }
        let Some(schema) = object.get("inputSchema").and_then(Value::as_object) else {
            return Err(path("inputSchema"));
        };
        if schema.get("type").and_then(Value::as_str) != Some("object") {
            return Err(path("inputSchema.type"));
        }
        if let Some(properties) = schema.get("properties")
            && !properties.is_object()
        {
            return Err(path("inputSchema.properties"));
        }
        if let Some(required) = schema.get("required")
            && !required.as_array().is_some_and(|names| names.iter().all(Value::is_string))
        {
            return Err(path("inputSchema.required"));
        }
        let mut canonical = Map::new();
        canonical.insert("type".to_owned(), json!("object"));
        if let Some(properties) = schema.get("properties") {
            canonical.insert("properties".to_owned(), properties.clone());
        }
        if let Some(required) = schema.get("required") {
            canonical.insert("required".to_owned(), required.clone());
        }
        for (key, value) in schema {
            if !matches!(key.as_str(), "type" | "properties" | "required") {
                canonical.insert(key.clone(), value.clone());
            }
        }
        let mut tool = object.clone();
        tool.insert("inputSchema".to_owned(), Value::Object(canonical));
        tools.push(Value::Object(tool));
    }
    Ok(tools)
}

/// The reference's property-key rule (`TTn`): the normalizer keeps only
/// property names matching this, and the API validator rejects a schema whose
/// top-level `properties` carries any other key.
pub(crate) fn tool_property_key_ok(key: &str) -> bool {
    static PATTERN: OnceLock<Option<regex::Regex>> = OnceLock::new();
    PATTERN
        .get_or_init(|| regex::Regex::new(r"^[a-zA-Z0-9_.-]{1,64}$").ok())
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(key))
}

/// The reference's `yn`: a cached MCP gate is an array of server hostnames
/// (`"*"` matches every server) matched against the SERVER CONFIG's URL
/// hostname - exact or dot-suffix. A stdio server has no URL, so only
/// `"*"` fires there, and a gate naming the server's own config name matches
/// nothing (measured 2026-12-09).
pub(crate) fn tool_schema_gate_matches(host: &Host, gate: &str, transport: &Transport) -> bool {
    let Some(value) = host.settings().cached_growth_book_value(gate) else {
        return false;
    };
    let Some(hostnames) = value.as_array() else {
        return false;
    };
    gate_hostnames_match(hostnames, transport)
}

/// The matching half of `yn`, over a cached hostname array.
pub(crate) fn gate_hostnames_match(hostnames: &[Value], transport: &Transport) -> bool {
    if hostnames.is_empty() {
        return false;
    }
    if hostnames.iter().any(|entry| entry.as_str() == Some("*")) {
        return true;
    }
    let Some(url) = transport_config_url(transport) else {
        return false;
    };
    let Ok(url) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.to_lowercase();
    hostnames.iter().filter_map(Value::as_str).any(|entry| {
        if entry.is_empty() {
            return false;
        }
        let entry = entry.to_lowercase();
        host == entry || host.ends_with(&format!(".{entry}"))
    })
}

/// The URL a server's gate lookup reads, absent for the transports whose
/// config has none.
pub(crate) fn transport_config_url(transport: &Transport) -> Option<&str> {
    match transport {
        Transport::Sse { url, .. } | Transport::Http { url, .. } | Transport::Ws { url, .. } => {
            Some(url)
        }
        Transport::Stdio { .. } => None,
    }
}

/// The reference's top-level-combinator analysis (`HJr`).
pub(crate) enum RootCombinators {
    /// No `anyOf`/`oneOf`/`allOf` at the schema root.
    Unchanged,
    /// A root combinator whose value is not an array: unsendable.
    Drop,
    /// The flattened schema and the constraint note that prefixes the tool's
    /// description.
    Normalized { schema: Value, note: String },
}

/// The reference's normalizer (`HJr`): a root `anyOf`, `oneOf` or `allOf` is
/// flattened into one object schema - every branch's `properties` merged into
/// the root's (root properties first, then branch order, first key wins, only
/// `[a-zA-Z0-9_.-]{1,64}` names whose value is an object), `required` rebuilt
/// from the root and the `allOf` branches (an `anyOf`/`oneOf` branch's
/// `required` is not carried), and the root's `$defs`, `definitions`,
/// `$schema`, `additionalProperties`, `description` and `title` copied over.
/// Nothing recurses into a nested combinator (measured 2026-12-09).
pub(crate) fn analyze_root_combinators(schema: &Value) -> RootCombinators {
    let Some(root) = schema.as_object() else {
        return RootCombinators::Unchanged;
    };
    let combinators: Vec<String> = ["anyOf", "oneOf", "allOf"]
        .iter()
        .filter(|keyword| root.contains_key(**keyword))
        .map(|keyword| (*keyword).to_owned())
        .collect();
    if combinators.is_empty() {
        return RootCombinators::Unchanged;
    }
    let mut properties = Map::new();
    let merge = |source: &Map<String, Value>, properties: &mut Map<String, Value>| {
        for (key, value) in source {
            if tool_property_key_ok(key) && !properties.contains_key(key) && value.is_object() {
                properties.insert(key.clone(), value.clone());
            }
        }
    };
    if let Some(root_properties) = root.get("properties").and_then(Value::as_object) {
        merge(root_properties, &mut properties);
    }
    for combinator in &combinators {
        let Some(branches) = root.get(combinator).and_then(Value::as_array) else {
            return RootCombinators::Drop;
        };
        for branch in branches {
            if !branch.is_object() {
                continue;
            }
            let branch = resolve_schema_ref(branch, root);
            if let Some(branch_properties) = branch.get("properties").and_then(Value::as_object) {
                merge(branch_properties, &mut properties);
            }
        }
    }
    let mut required: Vec<String> = Vec::new();
    collect_required(schema, &properties, &mut required);
    if let Some(branches) = root.get("allOf").and_then(Value::as_array) {
        for branch in branches {
            if branch.is_object() {
                collect_required(resolve_schema_ref(branch, root), &properties, &mut required);
            }
        }
    }
    let mut normalized = Map::new();
    normalized.insert("type".to_owned(), json!("object"));
    normalized.insert("properties".to_owned(), Value::Object(properties));
    normalized.insert("required".to_owned(), json!(required));
    for key in ["$defs", "definitions", "$schema", "additionalProperties", "description", "title"] {
        if let Some(value) = root.get(key) {
            normalized.insert(key.to_owned(), value.clone());
        }
    }
    RootCombinators::Normalized {
        schema: Value::Object(normalized),
        note: constraint_note(&combinators, root),
    }
}

/// The reference's `za`: a `#/$defs/<name>` or `#/definitions/<name>` branch
/// reference resolves against the schema root, one level deep.
pub(crate) fn resolve_schema_ref<'a>(branch: &'a Value, root: &'a Map<String, Value>) -> &'a Value {
    let Some(reference) = branch.get("$ref").and_then(Value::as_str) else {
        return branch;
    };
    let Some(rest) = reference.strip_prefix("#/") else {
        return branch;
    };
    let mut parts = rest.splitn(2, '/');
    let Some(section) = parts.next() else {
        return branch;
    };
    let Some(name) = parts.next() else {
        return branch;
    };
    if name.is_empty() || name.contains('/') {
        return branch;
    }
    if section != "$defs" && section != "definitions" {
        return branch;
    }
    let Some(container) = root.get(section).and_then(Value::as_object) else {
        return branch;
    };
    container.get(name).filter(|value| value.is_object()).unwrap_or(branch)
}

/// The reference's `h`: a schema's `required` names that exist among the
/// merged properties, deduped in first-seen order.
pub(crate) fn collect_required(
    source: &Value,
    properties: &Map<String, Value>,
    required: &mut Vec<String>,
) {
    let Some(names) = source.get("required").and_then(Value::as_array) else {
        return;
    };
    for name in names {
        let Some(name) = name.as_str() else {
            continue;
        };
        if properties.contains_key(name) && !required.iter().any(|existing| existing == name) {
            required.push(name.to_owned());
        }
    }
}

/// The reference's `vU`: the constraint sentence the normalizer prefixes to a
/// kept tool's description (measured 2026-12-09 on the reference).
pub(crate) fn constraint_note(combinators: &[String], root: &Map<String, Value>) -> String {
    let any_or_one = combinators.iter().any(|keyword| keyword == "anyOf" || keyword == "oneOf");
    if !any_or_one {
        return "Input constraint: all listed parameters apply together (flattened from a JSON Schema allOf).".to_owned();
    }
    let keyword =
        if combinators.iter().any(|keyword| keyword == "oneOf") { "oneOf" } else { "anyOf" };
    let mut groups: Vec<String> = Vec::new();
    if let Some(branches) = root.get(keyword).and_then(Value::as_array) {
        for branch in branches {
            let branch = if branch.is_object() { resolve_schema_ref(branch, root) } else { branch };
            let Some(group) = branch_group_summary(branch) else {
                continue;
            };
            if !groups.contains(&group) {
                groups.push(group);
            }
        }
    }
    let lead = if keyword == "oneOf" {
        "Provide parameters for exactly one of"
    } else {
        "Provide parameters for at least one of"
    };
    if groups.is_empty() {
        return format!(
            "Input constraint: {lead} the documented parameter groups (flattened from a JSON Schema {keyword})."
        );
    }
    let listed = groups.iter().map(|group| format!("({group})")).collect::<Vec<_>>().join(" or ");
    format!("Input constraint: {lead}: {listed}.")
}

/// The reference's `RU`: a branch's `required` names, else its property
/// names, else nothing.
pub(crate) fn branch_group_summary(branch: &Value) -> Option<String> {
    if !branch.is_object() {
        return None;
    }
    if let Some(names) = branch.get("required").and_then(Value::as_array)
        && !names.is_empty()
        && names.iter().all(Value::is_string)
    {
        return Some(names.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "));
    }
    let properties = branch.get("properties").and_then(Value::as_object)?;
    if properties.is_empty() {
        return None;
    }
    Some(properties.keys().cloned().collect::<Vec<_>>().join(", "))
}

/// The reference's API schema rejection (`m`): the property-key check first,
/// then the draft 2020-12 meta-schema check. A schema declaring another
/// `$schema` is accepted unvalidated, and top-level null keyword values are
/// treated as absent (measured 2026-12-09).
pub(crate) enum ApiRejection {
    PropertyKey,
    Meta,
}

/// The reference's `s`: the only `$schema` the validator actually checks.
pub(crate) const DRAFT_2020_12_SCHEMA: &str = "https://json-schema.org/draft/2020-12/schema";
pub(crate) const DRAFT_2020_12_SCHEMA_HASH: &str = "https://json-schema.org/draft/2020-12/schema#";

/// The reference's API validator (`m`): a schema whose top-level `properties`
/// carries a key outside `TTn` is rejected on the property-key check; a schema
/// declaring another draft is accepted; otherwise the schema must satisfy the
/// draft 2020-12 meta-schema (measured boundary in the probe's api-shapes
/// matrix, 2026-12-09).
pub(crate) fn api_schema_rejection(schema: &Value) -> Option<ApiRejection> {
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        for key in properties.keys() {
            if !tool_property_key_ok(key) {
                return Some(ApiRejection::PropertyKey);
            }
        }
    }
    let Value::Object(object) = schema else {
        return None;
    };
    let mut stripped = object.clone();
    stripped.retain(|_, value| !value.is_null());
    if let Some(declared) = stripped.get("$schema") {
        let supported = declared
            .as_str()
            .is_some_and(|url| url == DRAFT_2020_12_SCHEMA || url == DRAFT_2020_12_SCHEMA_HASH);
        if !supported {
            return None;
        }
    }
    meta_schema_error(&Value::Object(stripped), "").map(|_| ApiRejection::Meta)
}

/// The draft 2020-12 meta-schema check: a boolean schema is valid, an object
/// schema is checked keyword by keyword with every subschema position
/// recursed into, and unknown keywords are allowed.
pub(crate) fn meta_schema_error(schema: &Value, path: &str) -> Option<String> {
    let Value::Object(object) = schema else {
        return match schema {
            Value::Bool(_) => None,
            _ => Some(format!("schema{path} must be object,boolean")),
        };
    };
    for (keyword, value) in object {
        if let Some(message) = meta_keyword_error(keyword, value, path) {
            return Some(message);
        }
    }
    None
}

/// The draft 2020-12 meta-schema's per-keyword constraints.
pub(crate) fn meta_keyword_error(keyword: &str, value: &Value, path: &str) -> Option<String> {
    match keyword {
        "$id" | "$schema" | "$ref" | "$dynamicRef" | "$recursiveRef" | "$comment" | "pattern"
        | "format" | "contentEncoding" | "contentMediaType" | "title" | "description" => {
            expect_string(keyword, value, path)
        }
        "$anchor" | "$dynamicAnchor" => {
            static ANCHOR: OnceLock<Option<regex::Regex>> = OnceLock::new();
            if !value.is_string() {
                return expect_string(keyword, value, path);
            }
            let pattern =
                ANCHOR.get_or_init(|| regex::Regex::new(r"^[A-Za-z_][-A-Za-z0-9._]*$").ok());
            let anchor = value.as_str().unwrap_or_default();
            if pattern.as_ref().is_some_and(|pattern| pattern.is_match(anchor)) {
                None
            } else {
                Some(format!(
                    "schema{path}/{keyword} must match pattern \"^[A-Za-z_][-A-Za-z0-9._]*$\""
                ))
            }
        }
        "uniqueItems" | "deprecated" | "readOnly" | "writeOnly" | "$recursiveAnchor" => {
            expect_bool(keyword, value, path)
        }
        "multipleOf" | "maximum" | "exclusiveMaximum" | "minimum" | "exclusiveMinimum" => {
            if let Some(message) = expect_number(keyword, value, path) {
                return Some(message);
            }
            if keyword == "multipleOf" && value.as_f64().is_some_and(|number| number <= 0.0) {
                return Some(format!("schema{path}/{keyword} must be > 0"));
            }
            None
        }
        "maxLength" | "minLength" | "maxItems" | "minItems" | "maxContains" | "minContains"
        | "maxProperties" | "minProperties" => expect_non_negative_integer(keyword, value, path),
        "type" => meta_type_error(value, path),
        "enum" => {
            let Some(entries) = value.as_array() else {
                return Some(format!("schema{path}/{keyword} must be array"));
            };
            if entries.is_empty() {
                return Some(format!("schema{path}/{keyword} must NOT have fewer than 1 items"));
            }
            None
        }
        "required" => expect_string_array(keyword, value, path, true),
        "examples" => {
            if value.is_array() {
                None
            } else {
                Some(format!("schema{path}/{keyword} must be array"))
            }
        }
        "$vocabulary" => {
            let Some(entries) = value.as_object() else {
                return Some(format!("schema{path}/{keyword} must be object"));
            };
            for (name, flag) in entries {
                if !flag.is_boolean() {
                    return Some(format!("schema{path}/{keyword}/{name} must be boolean"));
                }
            }
            None
        }
        "$defs" | "definitions" | "properties" | "patternProperties" | "dependentSchemas" => {
            let Some(entries) = value.as_object() else {
                return Some(format!("schema{path}/{keyword} must be object"));
            };
            for (name, subschema) in entries {
                if let Some(message) =
                    meta_schema_error(subschema, &format!("{path}/{keyword}/{name}"))
                {
                    return Some(message);
                }
            }
            None
        }
        "dependentRequired" => {
            let Some(entries) = value.as_object() else {
                return Some(format!("schema{path}/{keyword} must be object"));
            };
            for (name, names) in entries {
                if let Some(message) =
                    expect_string_array(&format!("{keyword}/{name}"), names, path, true)
                {
                    return Some(message);
                }
            }
            None
        }
        "dependencies" => {
            let Some(entries) = value.as_object() else {
                return Some(format!("schema{path}/{keyword} must be object"));
            };
            for (name, dependency) in entries {
                let message = if dependency.is_object() || dependency.is_boolean() {
                    meta_schema_error(dependency, &format!("{path}/{keyword}/{name}"))
                } else {
                    expect_string_array(&format!("{keyword}/{name}"), dependency, path, true)
                };
                if message.is_some() {
                    return message;
                }
            }
            None
        }
        "prefixItems" | "allOf" | "anyOf" | "oneOf" => {
            let Some(branches) = value.as_array() else {
                return Some(format!("schema{path}/{keyword} must be array"));
            };
            if branches.is_empty() {
                return Some(format!("schema{path}/{keyword} must NOT have fewer than 1 items"));
            }
            for (index, branch) in branches.iter().enumerate() {
                if let Some(message) =
                    meta_schema_error(branch, &format!("{path}/{keyword}/{index}"))
                {
                    return Some(message);
                }
            }
            None
        }
        "items"
        | "contains"
        | "additionalProperties"
        | "propertyNames"
        | "if"
        | "then"
        | "else"
        | "not"
        | "contentSchema"
        | "unevaluatedItems"
        | "unevaluatedProperties" => meta_schema_error(value, &format!("{path}/{keyword}")),
        _ => None,
    }
}

/// The draft 2020-12 `simpleTypes` enum.
pub(crate) const SIMPLE_TYPES: [&str; 7] =
    ["array", "boolean", "integer", "null", "number", "object", "string"];

pub(crate) fn meta_type_error(value: &Value, path: &str) -> Option<String> {
    let valid = match value {
        Value::String(name) => SIMPLE_TYPES.contains(&name.as_str()),
        Value::Array(entries) => {
            !entries.is_empty()
                && entries
                    .iter()
                    .all(|entry| entry.as_str().is_some_and(|name| SIMPLE_TYPES.contains(&name)))
                && {
                    let mut seen: Vec<&str> = Vec::new();
                    entries.iter().filter_map(Value::as_str).all(|name| {
                        if seen.contains(&name) {
                            false
                        } else {
                            seen.push(name);
                            true
                        }
                    })
                }
        }
        _ => false,
    };
    if valid {
        None
    } else {
        // Ajv reports the `simpleTypes` enum branch's message for every
        // failing `type` value (measured 2026-12-09).
        Some(format!("schema{path}/type must be equal to one of the allowed values"))
    }
}

pub(crate) fn expect_string(keyword: &str, value: &Value, path: &str) -> Option<String> {
    if value.is_string() { None } else { Some(format!("schema{path}/{keyword} must be string")) }
}

pub(crate) fn expect_bool(keyword: &str, value: &Value, path: &str) -> Option<String> {
    if value.is_boolean() { None } else { Some(format!("schema{path}/{keyword} must be boolean")) }
}

pub(crate) fn expect_number(keyword: &str, value: &Value, path: &str) -> Option<String> {
    if value.is_number() { None } else { Some(format!("schema{path}/{keyword} must be number")) }
}

pub(crate) fn expect_non_negative_integer(
    keyword: &str,
    value: &Value,
    path: &str,
) -> Option<String> {
    if value.as_u64().is_some()
        || value
            .as_f64()
            .is_some_and(|number| number.is_finite() && number >= 0.0 && number.fract() == 0.0)
    {
        None
    } else if value.is_number() {
        Some(format!("schema{path}/{keyword} must be >= 0"))
    } else {
        Some(format!("schema{path}/{keyword} must be integer"))
    }
}

pub(crate) fn expect_string_array(
    keyword: &str,
    value: &Value,
    path: &str,
    unique: bool,
) -> Option<String> {
    let Some(entries) = value.as_array() else {
        return Some(format!("schema{path}/{keyword} must be array"));
    };
    for (index, entry) in entries.iter().enumerate() {
        if !entry.is_string() {
            return Some(format!("schema{path}/{keyword}/{index} must be string"));
        }
    }
    if unique {
        for later in 1..entries.len() {
            for earlier in 0..later {
                if entries[earlier] == entries[later] {
                    return Some(format!(
                        "schema{path}/{keyword} must NOT have duplicate items (items ## {later} and {earlier} are identical)"
                    ));
                }
            }
        }
    }
    None
}

/// The reference's per-server tool verdicts (`Ppt`) over a connected server's
/// parsed tools: a tool with a top-level combinator is DROPPED by default
/// (`normalize_gated`) and kept with its flattened schema under the cached
/// `tengu_mcp_normalize_root_combinators` gate, its description prefixed with
/// the constraint note (measured 2026-12-09).
pub(crate) fn apply_tool_schema_gates(
    host: &Host,
    transport: &Transport,
    tools: Vec<Value>,
) -> Vec<Value> {
    let normalize_enabled =
        tool_schema_gate_matches(host, "tengu_mcp_normalize_root_combinators", transport);
    let api_validate_enabled =
        tool_schema_gate_matches(host, "tengu_mcp_drop_invalid_tool_schemas", transport);
    tools
        .into_iter()
        .filter_map(|tool| {
            let Some(schema) = tool.get("inputSchema") else {
                return Some(tool);
            };
            let normalized = match analyze_root_combinators(schema) {
                RootCombinators::Unchanged => None,
                RootCombinators::Drop => return None,
                RootCombinators::Normalized { schema, note } => {
                    if !normalize_enabled {
                        return None;
                    }
                    Some((schema, note))
                }
            };
            let effective = normalized.as_ref().map_or(schema, |(schema, _)| schema);
            // Kept when the API validator is off, as the reference keeps it.
            if api_schema_rejection(effective).is_some() && api_validate_enabled {
                return None;
            }
            match normalized {
                Some((schema, note)) => {
                    let mut tool = tool;
                    let description = tool.get("description").and_then(Value::as_str).unwrap_or("");
                    let description = if description.is_empty() {
                        note
                    } else {
                        format!("{note}\n\n{description}")
                    };
                    tool["description"] = Value::String(description);
                    tool["inputSchema"] = schema;
                    Some(tool)
                }
                None => Some(tool),
            }
        })
        .collect()
}

/// A list page's failure kind, which carries the reference's `an` retry
/// verdict for the listing ladders.
#[derive(Debug)]
pub(crate) struct ListPageFailure {
    pub(crate) kind: ListFailureKind,
    /// The error sentence a caller surfaces (a JSON-RPC error's message, a
    /// transport's own sentence, or the schema failure's
    /// `Invalid result for <method>: <path>: Invalid input`).
    pub(crate) message: Option<String>,
}

/// The reference v2 runtime's `an` for a JSON-RPC error: retryable unless the
/// code is one the client treats as terminal (RequestTimeout, MethodNotFound,
/// InvalidRequest, InvalidParams, UnsupportedProtocolVersion,
/// MissingRequiredClientCapability). `-32020` is not in that set (measured
/// 2026-12-23: the reference retries it on the 250/500/1000 ladder).
pub(crate) fn retryable_error_code(code: i64) -> bool {
    !matches!(code, -32001 | -32021 | -32022 | -32600 | -32601 | -32602)
}

impl ListPageFailure {
    pub(crate) fn retryable(&self) -> bool {
        self.kind.retryable()
    }

    pub(crate) fn sentence(self) -> String {
        self.message.unwrap_or_else(|| "tools/list failed the reply parse".to_owned())
    }
}

/// A modern connect's three listings: `None` while a list is still being
/// attempted, and the entries once it settled (empty when it gave up);
/// `resources_ok` is false when the resources listing gave up, so no memo is
/// kept and a later tool call refetches (the reference's `mn` deletes the
/// entry on any error).
pub(crate) struct ModernListings {
    pub(crate) tools: Option<Vec<Value>>,
    pub(crate) resources: Option<Vec<Value>>,
    pub(crate) resources_ok: bool,
    pub(crate) prompts: Option<Vec<Value>>,
}

impl ModernListings {
    pub(crate) fn pending(&self) -> bool {
        self.tools.is_none() || self.resources.is_none() || self.prompts.is_none()
    }
}

/// The reference's JSON-RPC message union (`gP = [Request, Notification,
/// Result, Error]`, each branch a `.strict()` zod object), rendered as zod
/// renders it: when a received message matches none of the four shapes, the
/// reference SDK's `ZodError.message` is `JSON.stringify(issues, null, 2)` and becomes
/// the transport's failure sentence (measured 2026-11-25 and 2026-11-26
/// against remote stubs: `{error:{code:-32603}}`, a numeric `message`, a
/// wrong or missing `jsonrpc`, a boolean `id` and a non-integer `code`). The
/// branch order and the per-branch issue order are the reference's:
/// `jsonrpc` first, then the branch's fields in schema order, then its
/// unrecognized keys; the error object's own unknown keys are stripped, not
/// flagged.
pub(crate) fn invalid_type(expected: &str, path: &[&str]) -> Value {
    json!({
        "expected": expected,
        "code": "invalid_type",
        "path": path,
        "message": "Invalid input",
    })
}

/// zod's `.int()` rejection: a number that is not a safe integer.
pub(crate) fn safe_int_issue(path: &[&str]) -> Value {
    json!({
        "expected": "int",
        "format": "safeint",
        "code": "invalid_type",
        "path": path,
        "message": "Invalid input",
    })
}

pub(crate) fn unrecognized_keys(keys: &[&String]) -> Value {
    json!({
        "code": "unrecognized_keys",
        "keys": keys,
        "path": [],
        "message": "Invalid input",
    })
}

/// `jsonrpc` is `z.literal("2.0")`: anything else, including an absent
/// member, is zod's `invalid_value`.
pub(crate) fn jsonrpc_issue() -> Value {
    json!({
        "code": "invalid_value",
        "values": ["2.0"],
        "path": ["jsonrpc"],
        "message": "Invalid input",
    })
}

pub(crate) fn is_safe_int(value: &Value) -> bool {
    value.as_f64().is_some_and(|number| {
        number.is_finite() && number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0
    })
}

/// `RequestIdSchema = z.union([string, int])`: its own nested union issue.
pub(crate) fn id_union_issue(value: Option<&Value>) -> Value {
    let string_arm = match value {
        Some(Value::String(_)) => Vec::new(),
        _ => vec![invalid_type("string", &[])],
    };
    let int_arm = match value {
        Some(value) if is_safe_int(value) => Vec::new(),
        Some(Value::Number(_)) => vec![safe_int_issue(&[])],
        _ => vec![invalid_type("number", &[])],
    };
    json!({
        "code": "invalid_union",
        "errors": [string_arm, int_arm],
        "path": ["id"],
        "message": "Invalid input",
    })
}

pub(crate) fn id_issues(object: &serde_json::Map<String, Value>, required: bool) -> Vec<Value> {
    match object.get("id") {
        Some(Value::String(_)) => Vec::new(),
        Some(value) if is_safe_int(value) => Vec::new(),
        Some(value) => vec![id_union_issue(Some(value))],
        None if required => vec![id_union_issue(None)],
        None => Vec::new(),
    }
}

pub(crate) fn unknown_keys(
    object: &serde_json::Map<String, Value>,
    allowed: &[&str],
    issues: &mut Vec<Value>,
) {
    let unknown: Vec<&String> =
        object.keys().filter(|key| !allowed.contains(&key.as_str())).collect();
    if !unknown.is_empty() {
        issues.push(unrecognized_keys(&unknown));
    }
}

/// The reference's `ServerCapabilitiesSchema`: the fields in schema order,
/// with `experimental`/`extensions` records whose values are themselves
/// records and loose objects elsewhere.
pub(crate) fn server_capabilities_schema() -> Schema {
    Schema::Object(vec![
        ("experimental", Schema::Optional(Box::new(Schema::RecordOf(Box::new(Schema::Record))))),
        ("logging", Schema::Optional(Box::new(Schema::Record))),
        ("completions", Schema::Optional(Box::new(Schema::Record))),
        (
            "prompts",
            Schema::Optional(Box::new(Schema::Object(vec![(
                "listChanged",
                Schema::Optional(Box::new(Schema::Boolean)),
            )]))),
        ),
        (
            "resources",
            Schema::Optional(Box::new(Schema::Object(vec![
                ("subscribe", Schema::Optional(Box::new(Schema::Boolean))),
                ("listChanged", Schema::Optional(Box::new(Schema::Boolean))),
            ]))),
        ),
        (
            "tools",
            Schema::Optional(Box::new(Schema::Object(vec![(
                "listChanged",
                Schema::Optional(Box::new(Schema::Boolean)),
            )]))),
        ),
        (
            "tasks",
            Schema::Optional(Box::new(Schema::Object(vec![
                ("list", Schema::Optional(Box::new(Schema::Record))),
                ("cancel", Schema::Optional(Box::new(Schema::Record))),
                (
                    "requests",
                    Schema::Optional(Box::new(Schema::Object(vec![(
                        "tools",
                        Schema::Optional(Box::new(Schema::Object(vec![(
                            "call",
                            Schema::Optional(Box::new(Schema::Record)),
                        )]))),
                    )]))),
                ),
            ]))),
        ),
        ("extensions", Schema::Optional(Box::new(Schema::RecordOf(Box::new(Schema::Record))))),
    ])
}

/// The reference's `ImplementationSchema` (`serverInfo`): base metadata plus
/// icons, version, websiteUrl and description in schema order.
pub(crate) fn implementation_schema() -> Schema {
    Schema::Object(vec![
        ("name", Schema::String),
        ("title", Schema::Optional(Box::new(Schema::String))),
        ("icons", Schema::Optional(Box::new(Schema::Array(Box::new(icon_schema()))))),
        ("version", Schema::String),
        ("websiteUrl", Schema::Optional(Box::new(Schema::String))),
        ("description", Schema::Optional(Box::new(Schema::String))),
    ])
}

/// The reference's `InitializeResultSchema`: `_meta`, `protocolVersion`,
/// `capabilities`, `serverInfo` and `instructions` in schema order; unknown
/// keys are accepted at every object.
pub(crate) fn initialize_result_schema() -> Schema {
    Schema::Object(vec![
        ("_meta", Schema::Optional(Box::new(meta_schema()))),
        ("protocolVersion", Schema::String),
        ("capabilities", server_capabilities_schema()),
        ("serverInfo", implementation_schema()),
        ("instructions", Schema::Optional(Box::new(Schema::String))),
    ])
}

/// The reference SDK's `InitializeResultSchema` failure sentence (measured
/// 2026-11-26 on a remote stub; the full schema re-measured 2026-12-27):
/// `Invalid result for initialize: <issues>`, the issues pretty-printed in
/// schema order with `crate::support::json_pretty`. `None` means the
/// result passes.
pub(crate) fn initialize_result_failure(result: &Value) -> Option<String> {
    let issues = schema_issues(&initialize_result_schema(), Some(result));
    if issues.is_empty() {
        return None;
    }
    let values: Vec<Value> = issues.into_iter().map(|issue| issue.value).collect();
    let pretty = json_pretty(&Value::Array(values)).unwrap_or_default();
    Some(format!("Invalid result for initialize: {pretty}"))
}

/// The DiscoverResult the wire schema accepts: an object whose
/// `supportedVersions` is an array of strings and whose `capabilities` is an
/// object; `instructions`, `resultType` and `_meta` keep their declared types
/// when present, and `ttlMs`/`cacheScope` are defaulted rather than rejected.
pub(crate) fn discover_result_valid(result: &Value) -> bool {
    result.is_object()
        && result
            .get("supportedVersions")
            .and_then(Value::as_array)
            .is_some_and(|versions| versions.iter().all(Value::is_string))
        && result.get("capabilities").is_some_and(Value::is_object)
        && result.get("instructions").is_none_or(Value::is_string)
        && result.get("resultType").is_none_or(Value::is_string)
        && result.get("_meta").is_none_or(Value::is_object)
}

/// One icon the reference's `IconSchema` accepts (`h` in
/// chunk-x6331nnc.js): `src` required, `mimeType`, `sizes` and `theme`
/// optional in their declared shapes, unknown keys stripped.
pub(crate) fn resource_icon_valid(icon: &Value) -> bool {
    let Some(object) = icon.as_object() else {
        return false;
    };
    if !object.get("src").is_some_and(Value::is_string)
        || !object.get("mimeType").is_none_or(Value::is_string)
        || !object.get("theme").is_none_or(|theme| matches!(theme.as_str(), Some("light" | "dark")))
    {
        return false;
    }
    object.get("sizes").is_none_or(|sizes| {
        sizes.as_array().is_some_and(|sizes| sizes.iter().all(Value::is_string))
    })
}

/// An optional `icons` member: when present, an array of `IconSchema`
/// objects (the tool, prompt and resource schemas share it).
pub(crate) fn icons_valid(value: Option<&Value>) -> bool {
    match value {
        None => true,
        Some(value) => value.as_array().is_some_and(|icons| icons.iter().all(resource_icon_valid)),
    }
}

/// One tool `annotations` member (`Ffn`/`D` in the reference): optional
/// `title` string and the four boolean hints; unknown keys are stripped.
pub(crate) fn tool_annotations_valid(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if !object.get("title").is_none_or(Value::is_string) {
        return false;
    }
    ["readOnlyHint", "destructiveHint", "idempotentHint", "openWorldHint"]
        .iter()
        .all(|key| object.get(*key).is_none_or(Value::is_boolean))
}

/// One `outputSchema` member (`ct({$schema: o().optional()})`): an object
/// whose optional `$schema` is a string; unknown keys are kept.
pub(crate) fn output_schema_valid(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    object.get("$schema").is_none_or(Value::is_string)
}

/// One legacy tool's `execution` member (`$fn`): optional `taskSupport` enum.
pub(crate) fn tool_execution_valid(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    object.get("taskSupport").is_none_or(|support| {
        matches!(support.as_str(), Some("required" | "optional" | "forbidden"))
    })
}

/// One prompt entry the reference's `PromptSchema` (`y5e`/`O`) accepts:
/// `name` required; `title`, `icons`, `description`, `arguments` and `_meta`
/// optional in their declared shapes; unknown keys are stripped.
pub(crate) fn prompt_entry_valid(entry: &Value) -> bool {
    let Some(object) = entry.as_object() else {
        return false;
    };
    if !object.get("name").is_some_and(Value::is_string)
        || !object.get("title").is_none_or(Value::is_string)
        || !icons_valid(object.get("icons"))
        || !object.get("description").is_none_or(Value::is_string)
    {
        return false;
    }
    if let Some(arguments) = object.get("arguments") {
        let Some(arguments) = arguments.as_array() else {
            return false;
        };
        for argument in arguments {
            let Some(argument) = argument.as_object() else {
                return false;
            };
            if !argument.get("name").is_some_and(Value::is_string)
                || !argument.get("description").is_none_or(Value::is_string)
                || !argument.get("required").is_none_or(Value::is_boolean)
            {
                return false;
            }
        }
    }
    object.get("_meta").is_none_or(Value::is_object)
}

/// One `annotations` object the reference's `AnnotationsSchema` accepts
/// (`Y` in chunk-x6331nnc.js): an optional audience of `user`/`assistant`, a
/// priority in [0, 1] and a `lastModified` ISO datetime with offset.
pub(crate) fn resource_annotations_valid(annotations: &Value) -> bool {
    let Some(object) = annotations.as_object() else {
        return false;
    };
    if !object.get("audience").is_none_or(|audience| {
        audience.as_array().is_some_and(|audience| {
            audience.iter().all(|role| matches!(role.as_str(), Some("user" | "assistant")))
        })
    }) {
        return false;
    }
    if !object
        .get("priority")
        .is_none_or(|priority| priority.as_f64().is_some_and(|value| (0.0..=1.0).contains(&value)))
    {
        return false;
    }
    object
        .get("lastModified")
        .is_none_or(|value| value.as_str().is_some_and(iso_datetime_with_offset_valid))
}

/// One `resources` entry the reference's `ResourceSchema` accepts (`re` in
/// chunk-x6331nnc.js): `uri` and `name` required strings, optional
/// `title`/`description`/`mimeType` strings, `size` a number, optional
/// `icons`/`annotations` in their declared shapes and `_meta` an object.
/// Unknown keys are stripped, not rejected.
pub(crate) fn resource_entry_valid(entry: &Value) -> bool {
    let Some(object) = entry.as_object() else {
        return false;
    };
    if !object.get("uri").is_some_and(Value::is_string)
        || !object.get("name").is_some_and(Value::is_string)
    {
        return false;
    }
    for key in ["title", "description", "mimeType"] {
        if !object.get(key).is_none_or(Value::is_string) {
            return false;
        }
    }
    if object.get("size").is_some_and(|size| !size.is_number()) {
        return false;
    }
    if object.get("icons").is_some_and(|icons| {
        !icons.as_array().is_some_and(|icons| icons.iter().all(resource_icon_valid))
    }) {
        return false;
    }
    if object.get("annotations").is_some_and(|annotations| !resource_annotations_valid(annotations))
    {
        return false;
    }
    if object.get("_meta").is_some_and(|meta| !meta.is_object()) {
        return false;
    }
    true
}

/// The reference's `ListResourcesResultSchema` (`be`/`bt` in
/// chunk-x6331nnc.js): a loose result object carrying a `resources` array of
/// entries and an optional string `nextCursor`, with an optional object
/// `_meta`. A page that fails it is the reference SDK's `InvalidResult` (a retryable
/// `Xo`), which the reference retries on the 250/500/1000 ladder (measured
/// 2026-12-23: missing `name`, a numeric `nextCursor`, a bad `size` or
/// `mimeType` each retried four times and left no resources).
pub(crate) fn resource_list_result_failure(result: &Value) -> Option<String> {
    let Some(object) = result.as_object() else {
        return Some("Invalid result for resources/list: Invalid input".to_owned());
    };
    if !object.get("_meta").is_none_or(Value::is_object) {
        return Some("Invalid result for resources/list: _meta: Invalid input".to_owned());
    }
    let Some(resources) = object.get("resources").and_then(Value::as_array) else {
        return Some("Invalid result for resources/list: resources: Invalid input".to_owned());
    };
    if let Some((index, _)) =
        resources.iter().enumerate().find(|(_, entry)| !resource_entry_valid(entry))
    {
        return Some(format!(
            "Invalid result for resources/list: resources.{index}: Invalid input"
        ));
    }
    if !object.get("nextCursor").is_none_or(Value::is_string) {
        return Some("Invalid result for resources/list: nextCursor: Invalid input".to_owned());
    }
    None
}

/// One modern-era tool entry (`Ge` in chunk-x6331nnc.js): `name` required,
/// `title`/`icons`/`description` optional, a loose `inputSchema` requiring
/// the literal `type: "object"` and an optional `$schema` string (its
/// `properties` and `required` members are not validated), an optional loose
/// `outputSchema`, `annotations` and `_meta` in their declared shapes.
/// Unknown fields, `execution` included, are ignored.
pub(crate) fn modern_tool_schema() -> Schema {
    Schema::Object(vec![
        ("name", Schema::String),
        ("title", Schema::Optional(Box::new(Schema::String))),
        ("icons", Schema::Optional(Box::new(Schema::Array(Box::new(icon_schema()))))),
        ("description", Schema::Optional(Box::new(Schema::String))),
        (
            "inputSchema",
            Schema::Object(vec![
                ("$schema", Schema::Optional(Box::new(Schema::String))),
                ("type", Schema::Literal("object")),
            ]),
        ),
        (
            "outputSchema",
            Schema::Optional(Box::new(Schema::Object(vec![(
                "$schema",
                Schema::Optional(Box::new(Schema::String)),
            )]))),
        ),
        (
            "annotations",
            Schema::Optional(Box::new(Schema::Object(vec![
                ("title", Schema::Optional(Box::new(Schema::String))),
                ("readOnlyHint", Schema::Optional(Box::new(Schema::Boolean))),
                ("destructiveHint", Schema::Optional(Box::new(Schema::Boolean))),
                ("idempotentHint", Schema::Optional(Box::new(Schema::Boolean))),
                ("openWorldHint", Schema::Optional(Box::new(Schema::Boolean))),
            ]))),
        ),
        ("_meta", Schema::Optional(Box::new(Schema::Record))),
    ])
}

/// One modern-era prompt entry (`O` in chunk-x6331nnc.js): `name` required;
/// `title`, `icons`, `description`, `arguments` (of `{name, description?,
/// required?}`) and `_meta` optional.
pub(crate) fn modern_prompt_schema() -> Schema {
    Schema::Object(vec![
        ("name", Schema::String),
        ("title", Schema::Optional(Box::new(Schema::String))),
        ("icons", Schema::Optional(Box::new(Schema::Array(Box::new(icon_schema()))))),
        ("description", Schema::Optional(Box::new(Schema::String))),
        (
            "arguments",
            Schema::Optional(Box::new(Schema::Array(Box::new(Schema::Object(vec![
                ("name", Schema::String),
                ("description", Schema::Optional(Box::new(Schema::String))),
                ("required", Schema::Optional(Box::new(Schema::Boolean))),
            ]))))),
        ),
        ("_meta", Schema::Optional(Box::new(Schema::Object(Vec::new())))),
    ])
}

/// One modern-era resource entry (`me` in chunk-x6331nnc.js): `name` and
/// `uri` required; `title`, `icons`, `description`, `mimeType`, `size`,
/// `annotations` and `_meta` optional.
pub(crate) fn modern_resource_schema() -> Schema {
    Schema::Object(vec![
        ("name", Schema::String),
        ("title", Schema::Optional(Box::new(Schema::String))),
        ("icons", Schema::Optional(Box::new(Schema::Array(Box::new(icon_schema()))))),
        ("uri", Schema::String),
        ("description", Schema::Optional(Box::new(Schema::String))),
        ("mimeType", Schema::Optional(Box::new(Schema::String))),
        ("size", Schema::Optional(Box::new(Schema::Number))),
        ("annotations", Schema::Optional(Box::new(annotations_schema()))),
        ("_meta", Schema::Optional(Box::new(Schema::Object(Vec::new())))),
    ])
}

/// The 2026-07-28 era's list result schemas (`_t`/`vt`/`bt` in the reference,
/// measured 2026-12-08): beside its array every list result REQUIRES `ttlMs`
/// (an integer >= 0) and `cacheScope` ("public" or "private"); `resultType`
/// is a string defaulting to `complete`, `_meta` an optional object and
/// `nextCursor` an optional string. A result the schema rejects is the
/// reference's retryable `InvalidResult`: its zod issue array, pretty-printed
/// inside the sentence (`Invalid result for tools/list: [...]`).
pub(crate) fn modern_list_result_failure(method: &str, result: &Value) -> Option<String> {
    let list = match method {
        "tools/list" => Schema::Array(Box::new(modern_tool_schema())),
        "prompts/list" => Schema::Array(Box::new(modern_prompt_schema())),
        _ => Schema::Array(Box::new(modern_resource_schema())),
    };
    let key = match method {
        "tools/list" => "tools",
        "prompts/list" => "prompts",
        _ => "resources",
    };
    let schema = Schema::Object(vec![
        ("_meta", Schema::Optional(Box::new(Schema::Object(Vec::new())))),
        ("resultType", Schema::Optional(Box::new(Schema::String))),
        ("ttlMs", Schema::NonNegativeInt),
        ("cacheScope", Schema::Enum(&["public", "private"])),
        (key, list),
        ("nextCursor", Schema::Optional(Box::new(Schema::String))),
    ]);
    let issues = schema_issues(&schema, Some(result));
    if issues.is_empty() {
        return None;
    }
    let values: Vec<Value> = issues.into_iter().map(|issue| issue.value).collect();
    let pretty = json_pretty(&Value::Array(values)).unwrap_or_default();
    Some(format!("Invalid result for {method}: {pretty}"))
}

/// The JSON-RPC error code a modern `tools/call` answers when its declared
/// tool header declarations are stale (`HeaderMismatch`, the reference's
/// `mt`): the client evicts and refetches `tools/list` and retries once.
pub(crate) const HEADER_MISMATCH_ERROR_CODE: i64 = -32020;

/// The modern `tools/call` output validator: the newest `tools/list` entry
/// whose `name` matches `tool` AND carries a JS-truthy `outputSchema` (the
/// reference builds the map oldest-to-newest, setting only when the tool's
/// `outputSchema` compiles to a validator, so a later entry without one does
/// not erase an earlier validator). Returns `Ok(None)` when no same-name
/// entry declares a truthy schema.
pub(crate) fn output_validator_for_tool(
    tools: &[Value],
    tool: &str,
) -> Result<Option<CompiledOutputSchema>, String> {
    let Some(schema) = tools
        .iter()
        .rev()
        .filter(|entry| entry.get("name").and_then(Value::as_str) == Some(tool))
        .filter_map(|entry| entry.get("outputSchema"))
        .find(|value| js_truthy(value))
    else {
        return Ok(None);
    };
    compile_output_schema(schema).map(Some).map_err(|message| {
        format!("Tool '{tool}' has an invalid outputSchema: {}", utf16_slice(&message, 200))
    })
}

/// The reference's post-call validation: an `isError` result skips it, a
/// non-error result must carry `structuredContent`, and that content must
/// satisfy the compiled schema.
pub(crate) fn validate_modern_tool_output(
    tool: &str,
    result: &Value,
    validator: Option<&CompiledOutputSchema>,
) -> Result<(), String> {
    let Some(validator) = validator else {
        return Ok(());
    };
    if result.get("isError").is_some_and(js_truthy) {
        return Ok(());
    }
    let Some(structured) = result.get("structuredContent") else {
        return Err(format!(
            "Tool {tool} has an output schema but did not return structured content"
        ));
    };
    if let Some(message) = validator.error_message(structured) {
        return Err(format!(
            "Structured content does not match the tool's output schema: {message}"
        ));
    }
    Ok(())
}

/// One compiled modern `outputSchema`: the schema tree plus every `pattern`
/// and `patternProperties` key compiled once at call time (the reference's
/// Ajv2020 validator: `strict: false`, `validateFormats: true`,
/// `validateSchema: false`, `allErrors: true`).
pub(crate) struct CompiledOutputSchema {
    schema: Value,
    patterns: BTreeMap<String, regress::Regex>,
}

impl CompiledOutputSchema {
    /// Ajv's `errorsText`: "data{instancePath} {message}" joined with ", ".
    pub(crate) fn error_message(&self, value: &Value) -> Option<String> {
        let mut errors = Vec::new();
        validate_schema_node(&self.schema, &self.patterns, value, "", &mut errors);
        if errors.is_empty() { None } else { Some(errors.join(", ")) }
    }
}

/// The JSON types a 2020-12 schema may name in `type`.
pub(crate) const JSON_SCHEMA_TYPES: [&str; 7] =
    ["string", "number", "integer", "boolean", "null", "object", "array"];

/// The rule keywords of each Ajv rule group, used to decide whether a
/// schema's single effective type defers its `type` error to that group's
/// position (`schemaHasRulesForType`).
pub(crate) const NUMBER_RULE_KEYWORDS: [&str; 6] =
    ["maximum", "minimum", "exclusiveMaximum", "exclusiveMinimum", "multipleOf", "format"];
pub(crate) const STRING_RULE_KEYWORDS: [&str; 4] = ["maxLength", "minLength", "pattern", "format"];
pub(crate) const ARRAY_RULE_KEYWORDS: [&str; 9] = [
    "maxItems",
    "minItems",
    "prefixItems",
    "items",
    "contains",
    "uniqueItems",
    "maxContains",
    "minContains",
    "unevaluatedItems",
];
pub(crate) const OBJECT_RULE_KEYWORDS: [&str; 11] = [
    "maxProperties",
    "minProperties",
    "required",
    "propertyNames",
    "additionalProperties",
    "dependencies",
    "properties",
    "patternProperties",
    "dependentRequired",
    "dependentSchemas",
    "unevaluatedProperties",
];

/// Every keyword Ajv treats as a rule when asking whether a schema is always
/// valid (`alwaysValidSchema`): annotations such as `title`, `default` or
/// `$id` do not make an `if`/`then`/`else` branch active.
pub(crate) const SCHEMA_RULE_KEYWORDS: [&str; 53] = [
    "$dynamicAnchor",
    "$dynamicRef",
    "$recursiveAnchor",
    "$recursiveRef",
    "$comment",
    "id",
    "$ref",
    "type",
    "nullable",
    "const",
    "enum",
    "not",
    "anyOf",
    "oneOf",
    "allOf",
    "if",
    "then",
    "else",
    "$defs",
    "definitions",
    "formatMaximum",
    "formatMinimum",
    "formatExclusiveMaximum",
    "formatExclusiveMinimum",
    "maximum",
    "minimum",
    "exclusiveMaximum",
    "exclusiveMinimum",
    "multipleOf",
    "format",
    "maxLength",
    "minLength",
    "pattern",
    "maxItems",
    "minItems",
    "prefixItems",
    "items",
    "contains",
    "uniqueItems",
    "maxContains",
    "minContains",
    "unevaluatedItems",
    "maxProperties",
    "minProperties",
    "required",
    "propertyNames",
    "additionalProperties",
    "dependencies",
    "properties",
    "patternProperties",
    "dependentRequired",
    "dependentSchemas",
    "unevaluatedProperties",
];

/// The dialects the reference's default validator accepts (`Xpt.getValidator`
/// strips one trailing `#` before comparing).
pub(crate) const JSON_SCHEMA_2020_12_SCHEMA: &str = "https://json-schema.org/draft/2020-12/schema";
pub(crate) const JSON_SCHEMA_2020_12_SCHEMA_HTTP: &str =
    "http://json-schema.org/draft/2020-12/schema";

/// The legacy dialects the reference's MCP validator wrapper accepts by
/// dropping `$schema` before delegating to the 2020-12 validator (`Kn`'s
/// `getValidator(e)` strips one trailing `#` before comparing).
pub(crate) const LEGACY_JSON_SCHEMA_DIALECTS: [&str; 10] = [
    "http://json-schema.org/draft-04/schema",
    "https://json-schema.org/draft-04/schema",
    "http://json-schema.org/draft-06/schema",
    "https://json-schema.org/draft-06/schema",
    "http://json-schema.org/draft-07/schema",
    "https://json-schema.org/draft-07/schema",
    "http://json-schema.org/draft/2019-09/schema",
    "https://json-schema.org/draft/2019-09/schema",
    "http://json-schema.org/schema",
    "https://json-schema.org/schema",
];

/// Compiles one modern tool's `outputSchema`: the reference's dialect check
/// first, then Ajv's keyword schemaType checks and subschema compiles in rule
/// group order (undefined, number, string, array, object). A legacy dialect
/// drops `$schema` from the effective schema before compiling and validating.
pub(crate) fn compile_output_schema(schema: &Value) -> Result<CompiledOutputSchema, String> {
    if !schema.is_object() {
        return Err("schema must be object or boolean".to_owned());
    }
    let mut effective = schema.clone();
    if let Some(declared) = schema.get("$schema").and_then(Value::as_str) {
        let stripped = declared.strip_suffix('#').unwrap_or(declared);
        if LEGACY_JSON_SCHEMA_DIALECTS.contains(&stripped) {
            if let Some(object) = effective.as_object_mut() {
                object.remove("$schema");
            }
        } else if stripped != JSON_SCHEMA_2020_12_SCHEMA
            && stripped != JSON_SCHEMA_2020_12_SCHEMA_HTTP
        {
            return Err(format!(
                "JSON Schema declares an unsupported dialect (\"$schema\": \"{}\"). The default validator supports JSON Schema 2020-12 only; pass a pre-configured Ajv instance to AjvJsonSchemaValidator(ajv) to validate other dialects.",
                utf16_slice(declared, 200)
            ));
        }
    }
    let mut patterns = BTreeMap::new();
    compile_schema_node(&effective, &mut patterns)?;
    Ok(CompiledOutputSchema { schema: effective, patterns })
}

/// JS `String.prototype.slice(0, n)`, measured in UTF-16 code units.
pub(crate) fn utf16_slice(text: &str, n: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().take(n).collect();
    String::from_utf16_lossy(&units)
}

/// Ajv's `validSchemaType` check for one keyword: the definition's accepted
/// JSON types, spelled in its error message in the definition's own order.
pub(crate) fn check_schema_type(
    schema: &Map<String, Value>,
    keyword: &str,
    expected: &[&str],
) -> Result<(), String> {
    let Some(value) = schema.get(keyword) else {
        return Ok(());
    };
    let valid = expected.iter().any(|kind| match *kind {
        "string" => value.is_string(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => false,
    });
    if valid {
        return Ok(());
    }
    let types = expected.iter().map(|kind| format!("\"{kind}\"")).collect::<Vec<_>>().join(",");
    Err(format!("{keyword} value must be [{types}]"))
}

/// Ajv's `getJSONTypes` over a schema's `type` value: an array's elements, a
/// truthy non-array as a one-element list, a falsy value as the empty list;
/// every element must name a JSON type.
pub(crate) fn json_schema_type_list(value: Option<&Value>) -> Result<Vec<String>, String> {
    let items: Vec<Value> = match value {
        Some(Value::Array(entries)) => entries.clone(),
        Some(other) if js_truthy(other) => vec![other.clone()],
        _ => Vec::new(),
    };
    if items.iter().all(|item| item.as_str().is_some_and(|name| JSON_SCHEMA_TYPES.contains(&name)))
    {
        return Ok(items.iter().filter_map(|item| item.as_str().map(str::to_owned)).collect());
    }
    let joined = staged_js_array_string(&items).unwrap_or_default();
    Err(format!("type must be JSONType or JSONType[]: {joined}"))
}

/// The typed rule group whose position carries the schema's `type` error,
/// when the schema's effective types name exactly one of the four typed
/// groups and the schema has at least one rule keyword for that group.
pub(crate) fn deferred_type_group(
    schema: &Map<String, Value>,
    types: &[&str],
) -> Option<&'static str> {
    let [only] = types else {
        return None;
    };
    let (group, keywords): (&'static str, &[&str]) = match *only {
        "number" => ("number", &NUMBER_RULE_KEYWORDS),
        "string" => ("string", &STRING_RULE_KEYWORDS),
        "array" => ("array", &ARRAY_RULE_KEYWORDS),
        "object" => ("object", &OBJECT_RULE_KEYWORDS),
        _ => return None,
    };
    keywords.iter().any(|keyword| schema.contains_key(*keyword)).then_some(group)
}

/// Ajv's `alwaysValidSchema` with strict mode off: a boolean schema keeps
/// its own validity, an object is always valid when none of its keys is a
/// rule keyword, and any other value (for example 42) reads as an empty
/// object. A JSON `null` calls `Object.keys(null)` and throws the bundled
/// engine's TypeError, so it is an error rather than an always-valid schema.
pub(crate) fn schema_always_valid(value: &Value) -> Result<bool, String> {
    match value {
        Value::Null => Err("null is not an object (evaluating 'Object.keys(S)')".to_owned()),
        Value::Bool(valid) => Ok(*valid),
        Value::Object(entries) => {
            Ok(!entries.keys().any(|key| SCHEMA_RULE_KEYWORDS.contains(&key.as_str())))
        }
        _ => Ok(true),
    }
}

/// Compiles one schema node in Ajv's keyword order: `getSchemaTypes` on
/// `type` + `nullable` runs before the rule groups, then each group checks
/// its keywords' schemaType and recurses into subschemas as it goes.
pub(crate) fn compile_schema_node(
    node: &Value,
    patterns: &mut BTreeMap<String, regress::Regex>,
) -> Result<(), String> {
    let schema = match node {
        Value::Object(schema) => schema,
        Value::Null => {
            return Err("null is not an object (evaluating 'Object.keys(S)')".to_owned());
        }
        // Boolean schemas carry no keywords, and a nested non-object,
        // non-boolean value (for example 42) is always-valid in Ajv.
        _ => return Ok(()),
    };
    compile_schema_type_keyword(schema)?;
    compile_undefined_keywords(schema, patterns)?;
    compile_number_keywords(schema)?;
    compile_string_keywords(schema, patterns)?;
    compile_array_keywords(schema, patterns)?;
    compile_object_keywords(schema, patterns)
}

/// Ajv's `getSchemaTypes` on `type` + `nullable`, which runs before any rule
/// group.
pub(crate) fn compile_schema_type_keyword(schema: &Map<String, Value>) -> Result<(), String> {
    let types = json_schema_type_list(schema.get("type"))?;
    if let Some(nullable) = schema.get("nullable") {
        if types.iter().any(|name| name == "null") {
            if nullable.as_bool() == Some(false) {
                return Err("type: null contradicts nullable: false".to_owned());
            }
        } else if types.is_empty() {
            return Err("\"nullable\" cannot be used without \"type\"".to_owned());
        }
    }
    Ok(())
}

pub(crate) fn compile_undefined_keywords(
    schema: &Map<String, Value>,
    patterns: &mut BTreeMap<String, regress::Regex>,
) -> Result<(), String> {
    check_schema_type(schema, "$dynamicAnchor", &["string"])?;
    check_schema_type(schema, "$dynamicRef", &["string"])?;
    check_schema_type(schema, "$recursiveAnchor", &["boolean"])?;
    check_schema_type(schema, "$recursiveRef", &["string"])?;
    check_schema_type(schema, "$ref", &["string"])?;
    // `type`'s schemaType rule: reachable only for a falsy non-string,
    // non-array value, which `getJSONTypes` accepted as an empty list.
    if let Some(type_value) = schema.get("type")
        && !type_value.is_string()
        && !type_value.is_array()
    {
        return Err("type value must be [\"string\",\"array\"]".to_owned());
    }
    // `const` accepts any value.
    check_schema_type(schema, "nullable", &["boolean"])?;
    if let Some(entries) = schema.get("enum") {
        check_schema_type(schema, "enum", &["array"])?;
        if entries.as_array().is_some_and(Vec::is_empty) {
            return Err("enum must have non-empty array".to_owned());
        }
    }
    check_schema_type(schema, "not", &["object", "boolean"])?;
    if let Some(value) = schema.get("not") {
        compile_schema_node(value, patterns)?;
    }
    for keyword in ["anyOf", "oneOf", "allOf"] {
        check_schema_type(schema, keyword, &["array"])?;
        if let Some(entries) = schema.get(keyword).and_then(Value::as_array) {
            for entry in entries {
                compile_schema_node(entry, patterns)?;
            }
        }
    }
    check_schema_type(schema, "if", &["object", "boolean"])?;
    if let Some(condition) = schema.get("if") {
        let then_active = match schema.get("then") {
            Some(value) => !schema_always_valid(value)?,
            None => false,
        };
        let else_active = match schema.get("else") {
            Some(value) => !schema_always_valid(value)?,
            None => false,
        };
        if then_active || else_active {
            compile_schema_node(condition, patterns)?;
            if then_active && let Some(branch) = schema.get("then") {
                compile_schema_node(branch, patterns)?;
            }
            if else_active && let Some(branch) = schema.get("else") {
                compile_schema_node(branch, patterns)?;
            }
        }
    }
    check_schema_type(schema, "then", &["object", "boolean"])?;
    check_schema_type(schema, "else", &["object", "boolean"])?;
    Ok(())
}

pub(crate) fn compile_number_keywords(schema: &Map<String, Value>) -> Result<(), String> {
    for keyword in ["maximum", "minimum", "exclusiveMaximum", "exclusiveMinimum", "multipleOf"] {
        check_schema_type(schema, keyword, &["number"])?;
    }
    // `format` belongs to both the number and string groups; the number
    // group is compiled first, so a bad `format` errors before string rules.
    check_schema_type(schema, "format", &["string"])
}

pub(crate) fn compile_string_keywords(
    schema: &Map<String, Value>,
    patterns: &mut BTreeMap<String, regress::Regex>,
) -> Result<(), String> {
    check_schema_type(schema, "maxLength", &["number"])?;
    check_schema_type(schema, "minLength", &["number"])?;
    check_schema_type(schema, "pattern", &["string"])?;
    if let Some(pattern) = schema.get("pattern").and_then(Value::as_str) {
        compile_pattern(pattern, patterns)?;
    }
    Ok(())
}

pub(crate) fn compile_array_keywords(
    schema: &Map<String, Value>,
    patterns: &mut BTreeMap<String, regress::Regex>,
) -> Result<(), String> {
    check_schema_type(schema, "maxItems", &["number"])?;
    check_schema_type(schema, "minItems", &["number"])?;
    check_schema_type(schema, "prefixItems", &["array"])?;
    if let Some(entries) = schema.get("prefixItems").and_then(Value::as_array) {
        for entry in entries {
            compile_schema_node(entry, patterns)?;
        }
    }
    check_schema_type(schema, "items", &["object", "boolean"])?;
    if let Some(items) = schema.get("items") {
        compile_schema_node(items, patterns)?;
    }
    check_schema_type(schema, "contains", &["object", "boolean"])?;
    if let Some(contains) = schema.get("contains") {
        compile_schema_node(contains, patterns)?;
    }
    check_schema_type(schema, "uniqueItems", &["boolean"])?;
    check_schema_type(schema, "maxContains", &["number"])?;
    check_schema_type(schema, "minContains", &["number"])?;
    check_schema_type(schema, "unevaluatedItems", &["boolean", "object"])?;
    if let Some(value) = schema.get("unevaluatedItems") {
        compile_schema_node(value, patterns)?;
    }
    Ok(())
}

pub(crate) fn compile_object_keywords(
    schema: &Map<String, Value>,
    patterns: &mut BTreeMap<String, regress::Regex>,
) -> Result<(), String> {
    check_schema_type(schema, "maxProperties", &["number"])?;
    check_schema_type(schema, "minProperties", &["number"])?;
    check_schema_type(schema, "required", &["array"])?;
    check_schema_type(schema, "propertyNames", &["object", "boolean"])?;
    if let Some(value) = schema.get("propertyNames") {
        compile_schema_node(value, patterns)?;
    }
    check_schema_type(schema, "additionalProperties", &["boolean", "object"])?;
    if let Some(value) = schema.get("additionalProperties") {
        compile_schema_node(value, patterns)?;
    }
    check_schema_type(schema, "dependencies", &["object"])?;
    if let Some(entries) = schema.get("dependencies").and_then(Value::as_object) {
        for key in entries.keys() {
            let Some(value) = entries.get(key) else {
                continue;
            };
            if !value.is_array() {
                compile_schema_node(value, patterns)?;
            }
        }
    }
    check_schema_type(schema, "properties", &["object"])?;
    if let Some(entries) = schema.get("properties").and_then(Value::as_object) {
        for key in entries.keys() {
            // Ajv's `allSchemaProperties` filters `__proto__` out of the
            // schema property maps before compiling their subschemas.
            if key == "__proto__" {
                continue;
            }
            let Some(value) = entries.get(key) else {
                continue;
            };
            compile_schema_node(value, patterns)?;
        }
    }
    check_schema_type(schema, "patternProperties", &["object"])?;
    if let Some(entries) = schema.get("patternProperties").and_then(Value::as_object) {
        for pattern in entries.keys() {
            if pattern == "__proto__" {
                continue;
            }
            let Some(value) = entries.get(pattern) else {
                continue;
            };
            compile_pattern(pattern, patterns)?;
            compile_schema_node(value, patterns)?;
        }
    }
    check_schema_type(schema, "dependentRequired", &["object"])?;
    if let Some(entries) = schema.get("dependentRequired").and_then(Value::as_object) {
        for key in entries.keys() {
            let Some(value) = entries.get(key) else {
                continue;
            };
            // The reference's Ajv `validatePropertyDeps` reads `y.length`
            // (skipping an empty list or string) and then `y.join(", ")`
            // while compiling dependentRequired, leaking the bundled JSC
            // TypeError sentences for values that are not lists.
            match value {
                Value::Array(_) => {}
                Value::String(text) if text.is_empty() => {}
                Value::Null => {
                    return Err("null is not an object (evaluating 'y.length')".to_owned());
                }
                _ => {
                    return Err(
                        "y.join is not a function. (In 'y.join(\", \")', 'y.join' is undefined)"
                            .to_owned(),
                    );
                }
            }
        }
    }
    check_schema_type(schema, "dependentSchemas", &["object"])?;
    if let Some(entries) = schema.get("dependentSchemas").and_then(Value::as_object) {
        for key in entries.keys() {
            let Some(value) = entries.get(key) else {
                continue;
            };
            compile_schema_node(value, patterns)?;
        }
    }
    check_schema_type(schema, "unevaluatedProperties", &["boolean", "object"])?;
    if let Some(value) = schema.get("unevaluatedProperties") {
        compile_schema_node(value, patterns)?;
    }
    Ok(())
}

/// Compiles one `pattern` or `patternProperties` key with JS's `u` flag and
/// caches it by source text: the reference's Ajv compiles each pattern once
/// and reports the JS engine's regex SyntaxError sentence on failure.
pub(crate) fn compile_pattern(
    pattern: &str,
    patterns: &mut BTreeMap<String, regress::Regex>,
) -> Result<(), String> {
    if patterns.contains_key(pattern) {
        return Ok(());
    }
    let regex = regress::Regex::with_flags(
        pattern,
        regress::Flags { unicode: true, ..regress::Flags::default() },
    )
    .map_err(|error| {
        format!("Invalid regular expression: {}", regex_error_reason(pattern, &error))
    })?;
    patterns.insert(pattern.to_owned(), regex);
    Ok(())
}

/// JavaScriptCore's SyntaxError reason for one regex compile failure: regress
/// words the cases differently, and the reference's bundled validator reports
/// the runtime's message.
pub(crate) fn regex_error_reason(pattern: &str, error: &regress::Error) -> String {
    let message = error.to_string();
    match message.as_str() {
        "Unbalanced parenthesis" => {
            if regex_has_unclosed_group(pattern) {
                "missing )".to_owned()
            } else {
                "unmatched parentheses".to_owned()
            }
        }
        "Unbalanced bracket" => "missing terminating ] for character class".to_owned(),
        "Invalid atom character" => {
            if pattern.contains(']') || pattern.contains('}') {
                "unmatched ] or } bracket for Unicode pattern".to_owned()
            } else if pattern.contains('{') {
                "incomplete {} quantifier for Unicode pattern".to_owned()
            } else {
                "nothing to repeat".to_owned()
            }
        }
        "Invalid quantifier" => {
            if regex_has_reversed_quantifier(pattern) {
                "numbers out of order in {} quantifier".to_owned()
            } else {
                "incomplete {} quantifier for Unicode pattern".to_owned()
            }
        }
        "Range values reversed, start char code is greater than end char code."
        | "Invalid character range" => "range out of order in character class".to_owned(),
        "Invalid token at named capture group identifier" => {
            if pattern.contains("(?<") {
                "invalid group specifier name".to_owned()
            } else {
                "unrecognized character after (?".to_owned()
            }
        }
        "Invalid group modifier" => {
            if regex_has_unclosed_group(pattern) {
                "missing )".to_owned()
            } else {
                "unrecognized character after (?)".to_owned()
            }
        }
        "Invalid named backreference syntax" | "Invalid character escape" => {
            "invalid escaped character for Unicode pattern".to_owned()
        }
        "Invalid unicode escape" => {
            if pattern.contains("\\u{") {
                "invalid Unicode code point \\u{} escape".to_owned()
            } else {
                "invalid Unicode \\u escape".to_owned()
            }
        }
        "Invalid character at property escape start" | "Invalid property name" => {
            "invalid property expression".to_owned()
        }
        _ if regex_ends_with_unescaped_backslash(pattern) => "\\ at end of pattern".to_owned(),
        _ => message,
    }
}

pub(crate) fn regex_has_reversed_quantifier(pattern: &str) -> bool {
    let mut rest = pattern;
    while let Some(open) = rest.find('{') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            rest = after_open;
            continue;
        };
        if let Some((minimum, maximum)) = after_open[..close].split_once(',')
            && let (Ok(minimum), Ok(maximum)) = (minimum.parse::<u64>(), maximum.parse::<u64>())
            && minimum > maximum
        {
            return true;
        }
        rest = &after_open[close + 1..];
    }
    false
}

pub(crate) fn regex_has_unclosed_group(pattern: &str) -> bool {
    let mut depth = 0_usize;
    let mut in_class = false;
    let mut chars = pattern.chars();
    while let Some(character) = chars.next() {
        match character {
            '\\' => {
                let _ = chars.next();
            }
            '[' if !in_class => in_class = true,
            ']' if in_class => in_class = false,
            '(' if !in_class => depth += 1,
            ')' if !in_class => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    depth > 0
}

pub(crate) fn regex_ends_with_unescaped_backslash(pattern: &str) -> bool {
    pattern.chars().rev().take_while(|character| *character == '\\').count() % 2 == 1
}

/// One JSON Pointer reference-token escape for Ajv's instancePath (`~` ->
/// `~0`, `/` -> `~1`).
pub(crate) fn escape_pointer_segment(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}

/// The JSON type names a compiled schema's `type` keyword declares.
pub(crate) fn declared_schema_types(value: &Value) -> Vec<&str> {
    match value {
        Value::Array(entries) => entries
            .iter()
            .filter_map(Value::as_str)
            .filter(|name| JSON_SCHEMA_TYPES.contains(name))
            .collect(),
        Value::String(name) if JSON_SCHEMA_TYPES.contains(&name.as_str()) => vec![name.as_str()],
        _ => Vec::new(),
    }
}

pub(crate) fn json_type_matches(type_name: &str, value: &Value) -> bool {
    match type_name {
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => {
            value.as_f64().is_some_and(|number| number.is_finite() && number.fract() == 0.0)
        }
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        _ => false,
    }
}

/// One node's Ajv validation over `value`: each error is rendered as
/// "data{path} {message}". Runtime residuals: `unevaluatedItems`,
/// `unevaluatedProperties`, `format`, and `$ref`/`$defs` resolution are not
/// enforced (compile-time shape checks still run, and `$defs` is never
/// compiled unless referenced, matching Ajv).
pub(crate) fn validate_schema_node(
    schema: &Value,
    patterns: &BTreeMap<String, regress::Regex>,
    value: &Value,
    path: &str,
    errors: &mut Vec<String>,
) {
    let schema = match schema {
        Value::Bool(false) => {
            errors.push(format!("data{path} boolean schema is false"));
            return;
        }
        Value::Object(schema) => schema,
        // A boolean true schema and a non-object, non-boolean nested schema
        // are always valid in Ajv with strict mode off.
        _ => return,
    };
    // Ajv computes the schema's effective types once and, when exactly one
    // typed group has rules, emits the `type` error at that group's position
    // instead of here (schemaHasRulesForType).
    let type_value = schema.get("type");
    let mut effective_types = type_value.map(declared_schema_types).unwrap_or_default();
    if type_value.is_some()
        && !effective_types.contains(&"null")
        && schema.get("nullable").and_then(Value::as_bool) == Some(true)
    {
        effective_types.push("null");
    }
    let type_matches = effective_types.is_empty()
        || effective_types.iter().any(|name| json_type_matches(name, value));
    let deferred_group =
        if type_matches { None } else { deferred_type_group(schema, &effective_types) };
    let type_error = type_value.map(|type_value| {
        let declared = match type_value {
            Value::String(text) => text.clone(),
            Value::Array(entries) => {
                entries.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(",")
            }
            _ => String::new(),
        };
        format!("data{path} must be {declared}")
    });
    if let Some(message) = &type_error
        && deferred_group.is_none()
        && !effective_types.is_empty()
        && !type_matches
    {
        errors.push(message.clone());
    }
    if let Some(constant) = schema.get("const")
        && !json_deep_equal(value, constant)
    {
        errors.push(format!("data{path} must be equal to constant"));
    }
    if let Some(entries) = schema.get("enum").and_then(Value::as_array)
        && !entries.iter().any(|allowed| json_deep_equal(value, allowed))
    {
        errors.push(format!("data{path} must be equal to one of the allowed values"));
    }
    if let Some(child) = schema.get("not") {
        let mut scratch = Vec::new();
        validate_schema_node(child, patterns, value, path, &mut scratch);
        if scratch.is_empty() {
            errors.push(format!("data{path} must NOT be valid"));
        }
    }
    if let Some(branches) = schema.get("anyOf").and_then(Value::as_array) {
        let mut branch_errors: Vec<Vec<String>> = Vec::with_capacity(branches.len());
        let mut any_valid = false;
        for branch in branches {
            let mut scratch = Vec::new();
            validate_schema_node(branch, patterns, value, path, &mut scratch);
            if scratch.is_empty() {
                any_valid = true;
            }
            branch_errors.push(scratch);
        }
        if !any_valid {
            for scratch in branch_errors {
                errors.extend(scratch);
            }
            errors.push(format!("data{path} must match a schema in anyOf"));
        }
    }
    if let Some(branches) = schema.get("oneOf").and_then(Value::as_array) {
        let mut branch_errors: Vec<Vec<String>> = Vec::with_capacity(branches.len());
        let mut passing = Vec::new();
        for (index, branch) in branches.iter().enumerate() {
            let mut scratch = Vec::new();
            validate_schema_node(branch, patterns, value, path, &mut scratch);
            if scratch.is_empty() {
                passing.push(index);
            }
            branch_errors.push(scratch);
        }
        if passing.len() != 1 {
            // The reference reports failing-branch errors up to the last
            // passing branch (all of them when none pass), then the oneOf
            // sentence.
            let last_passing = passing.last().copied();
            for (index, scratch) in branch_errors.into_iter().enumerate() {
                if last_passing.is_none_or(|last| index < last) {
                    errors.extend(scratch);
                }
            }
            errors.push(format!("data{path} must match exactly one schema in oneOf"));
        }
    }
    if let Some(branches) = schema.get("allOf").and_then(Value::as_array) {
        for branch in branches {
            validate_schema_node(branch, patterns, value, path, errors);
        }
    }
    if let Some(condition) = schema.get("if") {
        let mut scratch = Vec::new();
        validate_schema_node(condition, patterns, value, path, &mut scratch);
        let (keyword, branch) = if scratch.is_empty() {
            ("then", schema.get("then"))
        } else {
            ("else", schema.get("else"))
        };
        if let Some(branch) = branch {
            let mut branch_errors = Vec::new();
            validate_schema_node(branch, patterns, value, path, &mut branch_errors);
            if !branch_errors.is_empty() {
                errors.extend(branch_errors);
                errors.push(format!("data{path} must match \"{keyword}\" schema"));
            }
        }
    }
    if value.is_number()
        && let Some(number) = value.as_f64()
    {
        validate_number_keywords(schema, number, path, errors);
    } else if deferred_group == Some("number")
        && let Some(message) = &type_error
    {
        errors.push(message.clone());
    }
    if let Some(text) = value.as_str() {
        validate_string_keywords(schema, text, patterns, path, errors);
    } else if deferred_group == Some("string")
        && let Some(message) = &type_error
    {
        errors.push(message.clone());
    }
    if let Some(items) = value.as_array() {
        validate_array_keywords(schema, items, patterns, path, errors);
    } else if deferred_group == Some("array")
        && let Some(message) = &type_error
    {
        errors.push(message.clone());
    }
    if let Some(object) = value.as_object() {
        validate_object_keywords(schema, object, value, patterns, path, errors);
    } else if deferred_group == Some("object")
        && let Some(message) = &type_error
    {
        errors.push(message.clone());
    }
}

pub(crate) fn validate_number_keywords(
    schema: &Map<String, Value>,
    number: f64,
    path: &str,
    errors: &mut Vec<String>,
) {
    let limit = |keyword: &str| schema.get(keyword).and_then(Value::as_f64);
    if let Some(maximum) = limit("maximum")
        && number > maximum
    {
        errors.push(format!("data{path} must be <= {}", js_number(maximum)));
    }
    if let Some(minimum) = limit("minimum")
        && number < minimum
    {
        errors.push(format!("data{path} must be >= {}", js_number(minimum)));
    }
    if let Some(maximum) = limit("exclusiveMaximum")
        && number >= maximum
    {
        errors.push(format!("data{path} must be < {}", js_number(maximum)));
    }
    if let Some(minimum) = limit("exclusiveMinimum")
        && number <= minimum
    {
        errors.push(format!("data{path} must be > {}", js_number(minimum)));
    }
    if let Some(multiple) = limit("multipleOf") {
        let quotient = number / multiple;
        if multiple == 0.0 || quotient.fract() != 0.0 {
            errors.push(format!("data{path} must be multiple of {}", js_number(multiple)));
        }
    }
}

#[allow(
    clippy::cast_precision_loss,
    reason = "a string's character count is far below 2^53, so the f64 comparison with a JSON number is exact"
)]
pub(crate) fn validate_string_keywords(
    schema: &Map<String, Value>,
    text: &str,
    patterns: &BTreeMap<String, regress::Regex>,
    path: &str,
    errors: &mut Vec<String>,
) {
    // Ajv's `ucs2length` counts Unicode code points, so a surrogate pair
    // such as an emoji is one character.
    let length = text.chars().count() as f64;
    let limit = |keyword: &str| schema.get(keyword).and_then(Value::as_f64);
    if let Some(maximum) = limit("maxLength")
        && length > maximum
    {
        errors
            .push(format!("data{path} must NOT have more than {} characters", js_number(maximum)));
    }
    if let Some(minimum) = limit("minLength")
        && length < minimum
    {
        errors
            .push(format!("data{path} must NOT have fewer than {} characters", js_number(minimum)));
    }
    if let Some(pattern) = schema.get("pattern").and_then(Value::as_str)
        && patterns.get(pattern).is_some_and(|regex| regex.find(text).is_none())
    {
        errors.push(format!("data{path} must match pattern \"{pattern}\""));
    }
}

/// Ajv's `getSchemaTypes` over a `uniqueItems` schema's `items` subschema:
/// the declared `type` list plus `null` when `nullable` is true. A missing,
/// boolean or untyped items schema yields no types.
pub(crate) fn unique_items_schema_types(schema: &Map<String, Value>) -> Vec<&str> {
    let Some(items) = schema.get("items").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut types = items.get("type").map(declared_schema_types).unwrap_or_default();
    if items.get("nullable").and_then(Value::as_bool) == Some(true) && !types.contains(&"null") {
        types.push("null");
    }
    types
}

/// The `uniqueItems` fast-path seen-object key for one item: a string gets a
/// "_" suffix when the items schema declares more than one type, and every
/// other JSON value uses its JS `String(value)`.
pub(crate) fn unique_item_key(item: &Value, multi_typed: bool) -> String {
    match item {
        Value::String(text) if multi_typed => format!("{text}_"),
        Value::String(text) => text.clone(),
        Value::Bool(true) => "true".to_owned(),
        Value::Bool(false) => "false".to_owned(),
        Value::Null => "null".to_owned(),
        Value::Number(number) => {
            number.as_f64().map_or_else(|| number.to_string(), |value| js_number(value).to_string())
        }
        Value::Array(_) | Value::Object(_) => json_text(item),
    }
}

#[allow(
    clippy::cast_precision_loss,
    reason = "an array's length is far below 2^53, so the f64 comparison with a JSON number is exact"
)]
pub(crate) fn validate_array_keywords(
    schema: &Map<String, Value>,
    items: &[Value],
    patterns: &BTreeMap<String, regress::Regex>,
    path: &str,
    errors: &mut Vec<String>,
) {
    let length = items.len() as f64;
    let limit = |keyword: &str| schema.get(keyword).and_then(Value::as_f64);
    if let Some(maximum) = limit("maxItems")
        && length > maximum
    {
        errors.push(format!("data{path} must NOT have more than {} items", js_number(maximum)));
    }
    if let Some(minimum) = limit("minItems")
        && length < minimum
    {
        errors.push(format!("data{path} must NOT have fewer than {} items", js_number(minimum)));
    }
    let mut prefix_len = 0_usize;
    if let Some(prefix) = schema.get("prefixItems").and_then(Value::as_array) {
        prefix_len = prefix.len();
        for (index, (entry, subschema)) in items.iter().zip(prefix.iter()).enumerate() {
            let child_path = format!("{path}/{index}");
            validate_schema_node(subschema, patterns, entry, &child_path, errors);
        }
    }
    if let Some(subschema) = schema.get("items") {
        let bounded_by_prefix = subschema.as_bool() == Some(false)
            && schema.get("prefixItems").is_some_and(Value::is_array);
        if bounded_by_prefix {
            if items.len() > prefix_len {
                errors.push(format!("data{path} must NOT have more than {prefix_len} items"));
            }
        } else {
            for (index, entry) in items.iter().enumerate().skip(prefix_len) {
                let child_path = format!("{path}/{index}");
                validate_schema_node(subschema, patterns, entry, &child_path, errors);
            }
        }
    }
    if let Some(subschema) = schema.get("contains") {
        let minimum = limit("minContains").unwrap_or(1.0);
        let maximum = limit("maxContains");
        if !(maximum.is_none() && minimum == 0.0) {
            let mut valid_count = 0_f64;
            let mut item_errors = Vec::new();
            for (index, entry) in items.iter().enumerate() {
                let child_path = format!("{path}/{index}");
                let mut scratch = Vec::new();
                validate_schema_node(subschema, patterns, entry, &child_path, &mut scratch);
                if scratch.is_empty() {
                    valid_count += 1.0;
                    if let Some(maximum) = maximum {
                        if valid_count > maximum {
                            break;
                        }
                    } else if valid_count >= minimum {
                        break;
                    }
                } else {
                    item_errors.extend(scratch);
                }
            }
            let failed =
                valid_count < minimum || maximum.is_some_and(|maximum| valid_count > maximum);
            if failed {
                errors.extend(item_errors);
                match maximum {
                    Some(maximum) => errors.push(format!(
                        "data{path} must contain at least {} and no more than {} valid item(s)",
                        js_number(minimum),
                        js_number(maximum)
                    )),
                    None => errors.push(format!(
                        "data{path} must contain at least {} valid item(s)",
                        js_number(minimum)
                    )),
                }
            }
        }
    }
    if schema.get("uniqueItems").and_then(Value::as_bool) == Some(true) {
        let item_types = unique_items_schema_types(schema);
        if !item_types.is_empty()
            && !item_types.contains(&"object")
            && !item_types.contains(&"array")
        {
            // Ajv's typed fast path scans from the end with a seen-key index
            // object instead of deep-equal pairs.
            let mut seen: BTreeMap<String, usize> = BTreeMap::new();
            for (index, entry) in items.iter().enumerate().rev() {
                if !item_types.iter().any(|type_name| json_type_matches(type_name, entry)) {
                    continue;
                }
                let key = unique_item_key(entry, item_types.len() > 1);
                if let Some(higher) = seen.get(&key) {
                    errors.push(format!(
                        "data{path} must NOT have duplicate items (items ## {higher} and {index} are identical)"
                    ));
                    break;
                }
                seen.insert(key, index);
            }
        } else {
            'outer: for outer in (1..items.len()).rev() {
                let Some(outer_item) = items.get(outer) else {
                    continue;
                };
                for inner in (0..outer).rev() {
                    let Some(inner_item) = items.get(inner) else {
                        continue;
                    };
                    if json_deep_equal(outer_item, inner_item) {
                        errors.push(format!(
                            "data{path} must NOT have duplicate items (items ## {inner} and {outer} are identical)"
                        ));
                        break 'outer;
                    }
                }
            }
        }
    }
}

/// The own property names of JavaScript's `Object.prototype`: every plain
/// object inherits them, so Ajv's own-property-blind presence check
/// `data[prop] !== undefined` finds each one present on every JSON object.
pub(crate) const OBJECT_PROTOTYPE_MEMBERS: [&str; 12] = [
    "constructor",
    "__defineGetter__",
    "__defineSetter__",
    "hasOwnProperty",
    "__lookupGetter__",
    "__lookupSetter__",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toLocaleString",
    "toString",
    "valueOf",
    "__proto__",
];

pub(crate) fn object_prototype_member(name: &str) -> bool {
    OBJECT_PROTOTYPE_MEMBERS.contains(&name)
}

/// Ajv's property-presence check `data[prop] !== undefined`: an own key or
/// any `Object.prototype` member every plain object inherits.
pub(crate) fn property_present(object: &Map<String, Value>, name: &str) -> bool {
    object.contains_key(name) || object_prototype_member(name)
}

/// Validates one inherited `Object.prototype` function value against a
/// `properties` subschema. A JS function matches no JSON type: `type` fails
/// unless its effective list is empty, the number/string/array/object keyword
/// groups never apply, and `not`/`anyOf`/`oneOf`/`allOf`/`if` recurse on the
/// same function value.
pub(crate) fn validate_inherited_function(schema: &Value, path: &str, errors: &mut Vec<String>) {
    let schema = match schema {
        Value::Bool(false) => {
            errors.push(format!("data{path} boolean schema is false"));
            return;
        }
        Value::Object(schema) => schema,
        _ => return,
    };
    let type_value = schema.get("type");
    let mut effective_types = type_value.map(declared_schema_types).unwrap_or_default();
    if type_value.is_some()
        && !effective_types.contains(&"null")
        && schema.get("nullable").and_then(Value::as_bool) == Some(true)
    {
        effective_types.push("null");
    }
    let deferred_group = if effective_types.is_empty() {
        None
    } else {
        deferred_type_group(schema, &effective_types)
    };
    let type_error = type_value.map(|type_value| {
        let declared = match type_value {
            Value::String(text) => text.clone(),
            Value::Array(entries) => {
                entries.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(",")
            }
            _ => String::new(),
        };
        format!("data{path} must be {declared}")
    });
    if let Some(message) = &type_error
        && deferred_group.is_none()
        && !effective_types.is_empty()
    {
        errors.push(message.clone());
    }
    // A function equals no JSON constant or allowed enum value.
    if schema.get("const").is_some() {
        errors.push(format!("data{path} must be equal to constant"));
    }
    if schema.get("enum").is_some() {
        errors.push(format!("data{path} must be equal to one of the allowed values"));
    }
    if let Some(child) = schema.get("not") {
        let mut scratch = Vec::new();
        validate_inherited_function(child, path, &mut scratch);
        if scratch.is_empty() {
            errors.push(format!("data{path} must NOT be valid"));
        }
    }
    if let Some(branches) = schema.get("anyOf").and_then(Value::as_array) {
        let mut branch_errors: Vec<Vec<String>> = Vec::with_capacity(branches.len());
        let mut any_valid = false;
        for branch in branches {
            let mut scratch = Vec::new();
            validate_inherited_function(branch, path, &mut scratch);
            if scratch.is_empty() {
                any_valid = true;
            }
            branch_errors.push(scratch);
        }
        if !any_valid {
            for scratch in branch_errors {
                errors.extend(scratch);
            }
            errors.push(format!("data{path} must match a schema in anyOf"));
        }
    }
    if let Some(branches) = schema.get("oneOf").and_then(Value::as_array) {
        let mut branch_errors: Vec<Vec<String>> = Vec::with_capacity(branches.len());
        let mut passing = Vec::new();
        for (index, branch) in branches.iter().enumerate() {
            let mut scratch = Vec::new();
            validate_inherited_function(branch, path, &mut scratch);
            if scratch.is_empty() {
                passing.push(index);
            }
            branch_errors.push(scratch);
        }
        if passing.len() != 1 {
            let last_passing = passing.last().copied();
            for (index, scratch) in branch_errors.into_iter().enumerate() {
                if last_passing.is_none_or(|last| index < last) {
                    errors.extend(scratch);
                }
            }
            errors.push(format!("data{path} must match exactly one schema in oneOf"));
        }
    }
    if let Some(branches) = schema.get("allOf").and_then(Value::as_array) {
        for branch in branches {
            validate_inherited_function(branch, path, errors);
        }
    }
    if let Some(condition) = schema.get("if") {
        let mut scratch = Vec::new();
        validate_inherited_function(condition, path, &mut scratch);
        let (keyword, branch) = if scratch.is_empty() {
            ("then", schema.get("then"))
        } else {
            ("else", schema.get("else"))
        };
        if let Some(branch) = branch {
            let mut branch_errors = Vec::new();
            validate_inherited_function(branch, path, &mut branch_errors);
            if !branch_errors.is_empty() {
                errors.extend(branch_errors);
                errors.push(format!("data{path} must match \"{keyword}\" schema"));
            }
        }
    }
    if let Some(message) = &type_error
        && deferred_group.is_some()
    {
        errors.push(message.clone());
    }
}

#[allow(
    clippy::cast_precision_loss,
    reason = "an object's key count is far below 2^53, so the f64 comparison with a JSON number is exact"
)]
pub(crate) fn validate_object_keywords(
    schema: &Map<String, Value>,
    object: &Map<String, Value>,
    value: &Value,
    patterns: &BTreeMap<String, regress::Regex>,
    path: &str,
    errors: &mut Vec<String>,
) {
    let length = object.len() as f64;
    let limit = |keyword: &str| schema.get(keyword).and_then(Value::as_f64);
    if let Some(maximum) = limit("maxProperties")
        && length > maximum
    {
        errors
            .push(format!("data{path} must NOT have more than {} properties", js_number(maximum)));
    }
    if let Some(minimum) = limit("minProperties")
        && length < minimum
    {
        errors
            .push(format!("data{path} must NOT have fewer than {} properties", js_number(minimum)));
    }
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for entry in required {
            let Some(name) = entry.as_str() else {
                continue;
            };
            if !property_present(object, name) {
                errors.push(format!("data{path} must have required property '{name}'"));
            }
        }
    }
    if let Some(property_names) = schema.get("propertyNames") {
        for key in object.keys() {
            let key_value = Value::String(key.clone());
            let mut scratch = Vec::new();
            validate_schema_node(property_names, patterns, &key_value, path, &mut scratch);
            if !scratch.is_empty() {
                errors.extend(scratch);
                errors.push(format!("data{path} property name must be valid"));
            }
        }
    }
    if let Some(additional) = schema.get("additionalProperties") {
        let properties = schema.get("properties").and_then(Value::as_object);
        let pattern_entries = schema.get("patternProperties").and_then(Value::as_object);
        for key in object.keys() {
            let Some(entry) = object.get(key) else {
                continue;
            };
            // The `__proto__` key is filtered out of the schema maps, so it
            // is never a known property or pattern.
            let declared_property = key != "__proto__"
                && properties.is_some_and(|properties| properties.contains_key(key));
            let matched_pattern = pattern_entries.is_some_and(|entries| {
                entries.keys().any(|pattern| {
                    pattern != "__proto__"
                        && patterns.get(pattern).is_some_and(|regex| regex.find(key).is_some())
                })
            });
            if declared_property || matched_pattern {
                continue;
            }
            if additional.as_bool() == Some(false) {
                errors.push(format!("data{path} must NOT have additional properties"));
            } else if additional.is_object() {
                let child_path = format!("{path}/{}", escape_pointer_segment(key));
                validate_schema_node(additional, patterns, entry, &child_path, errors);
            }
        }
    }
    if let Some(entries) = schema.get("dependencies").and_then(Value::as_object) {
        for property in entries.keys() {
            let Some(dependency) = entries.get(property) else {
                continue;
            };
            if !property_present(object, property) {
                continue;
            }
            if let Some(names) = dependency.as_array() {
                push_missing_dependency_errors(object, property, names, path, errors);
            } else {
                validate_schema_node(dependency, patterns, value, path, errors);
            }
        }
    }
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        for name in properties.keys() {
            if name == "__proto__" {
                continue;
            }
            let Some(subschema) = properties.get(name) else {
                continue;
            };
            let child_path = format!("{path}/{}", escape_pointer_segment(name));
            if let Some(entry) = object.get(name) {
                validate_schema_node(subschema, patterns, entry, &child_path, errors);
            } else if object_prototype_member(name) {
                validate_inherited_function(subschema, &child_path, errors);
            }
        }
    }
    if let Some(entries) = schema.get("patternProperties").and_then(Value::as_object) {
        for pattern in entries.keys() {
            if pattern == "__proto__" {
                continue;
            }
            let Some(subschema) = entries.get(pattern) else {
                continue;
            };
            let Some(regex) = patterns.get(pattern) else {
                continue;
            };
            for key in object.keys() {
                let Some(entry) = object.get(key) else {
                    continue;
                };
                if regex.find(key).is_none() {
                    continue;
                }
                let child_path = format!("{path}/{}", escape_pointer_segment(key));
                validate_schema_node(subschema, patterns, entry, &child_path, errors);
            }
        }
    }
    if let Some(entries) = schema.get("dependentRequired").and_then(Value::as_object) {
        for property in entries.keys() {
            let Some(dependencies) = entries.get(property) else {
                continue;
            };
            if !property_present(object, property) {
                continue;
            }
            if let Some(dependencies) = dependencies.as_array() {
                push_missing_dependency_errors(object, property, dependencies, path, errors);
            }
        }
    }
    if let Some(entries) = schema.get("dependentSchemas").and_then(Value::as_object) {
        for property in entries.keys() {
            let Some(subschema) = entries.get(property) else {
                continue;
            };
            if property_present(object, property) {
                validate_schema_node(subschema, patterns, value, path, errors);
            }
        }
    }
}

/// Ajv's property-dependency error (`is.error`): one message per missing
/// dependency, each naming the full dependency list and count.
pub(crate) fn push_missing_dependency_errors(
    object: &Map<String, Value>,
    property: &str,
    dependencies: &[Value],
    path: &str,
    errors: &mut Vec<String>,
) {
    if dependencies.is_empty() {
        return;
    }
    let joined = dependencies.iter().map(js_join_value).collect::<Vec<_>>().join(", ");
    let noun = if dependencies.len() == 1 { "property" } else { "properties" };
    for dependency in dependencies {
        let name = js_join_value(dependency);
        if !property_present(object, &name) {
            errors.push(format!(
                "data{path} must have {noun} {joined} when property {property} is present"
            ));
        }
    }
}

/// JS `Array.prototype.join(", ")` element rendering for a dependency list.
pub(crate) fn js_join_value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(true) => "true".to_owned(),
        Value::Bool(false) => "false".to_owned(),
        Value::Number(number) => {
            number.as_f64().map_or_else(|| number.to_string(), |value| js_number(value).to_string())
        }
        Value::String(text) => text.clone(),
        Value::Array(_) => staged_js_array_string(std::slice::from_ref(value)).unwrap_or_default(),
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

/// JS deep equality (`fast-deep-equal`, what Ajv's `const`, `enum` and
/// `uniqueItems` compare with): numbers compare by value (1 equals 1.0),
/// arrays element-wise and objects by key set and value, on an explicit
/// stack so deeply nested values cannot overflow it.
pub(crate) fn json_deep_equal(left: &Value, right: &Value) -> bool {
    let mut stack = vec![(left, right)];
    while let Some((left, right)) = stack.pop() {
        match (left, right) {
            (Value::Null, Value::Null) => {}
            (Value::Bool(left), Value::Bool(right)) if left == right => {}
            (Value::Number(left), Value::Number(right)) if json_numbers_equal(left, right) => {}
            (Value::String(left), Value::String(right)) if left == right => {}
            (Value::Array(left), Value::Array(right)) => {
                if left.len() != right.len() {
                    return false;
                }
                stack.extend(left.iter().zip(right.iter()));
            }
            (Value::Object(left), Value::Object(right)) => {
                if left.len() != right.len() {
                    return false;
                }
                for (key, value) in left {
                    let Some(other) = right.get(key) else {
                        return false;
                    };
                    stack.push((value, other));
                }
            }
            _ => return false,
        }
    }
    true
}

#[allow(
    clippy::float_cmp,
    reason = "JSON numbers compare as JS doubles, where 1 and 1.0 are equal"
)]
pub(crate) fn json_numbers_equal(left: &serde_json::Number, right: &serde_json::Number) -> bool {
    match (left.as_f64(), right.as_f64()) {
        (Some(left), Some(right)) => left == right,
        _ => left == right,
    }
}

/// The modern era's outbound `_meta` envelope (`_outboundMetaEnvelope`): the
/// negotiated protocol version, the client info and the client capabilities.
pub(crate) fn envelope_meta(version: &str) -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": version,
        "io.modelcontextprotocol/clientInfo": serde_json::from_str::<Value>(CLIENT_INFO).unwrap_or(Value::Null),
        "io.modelcontextprotocol/clientCapabilities": {"roots": {"listChanged": true}, "elicitation": {}},
    })
}

/// Merges the envelope into a request's `params`, request-specific `_meta`
/// winning (`_envelopeOutbound`).
pub(crate) fn enveloped_params(version: &str, params: Value) -> Value {
    let mut meta = envelope_meta(version).as_object().cloned().unwrap_or_default();
    let mut object = match params {
        Value::Object(object) => object,
        _ => Map::new(),
    };
    if let Some(existing) = object.get("_meta").and_then(Value::as_object) {
        for (key, value) in existing {
            meta.insert(key.clone(), value.clone());
        }
    }
    object.insert("_meta".to_owned(), Value::Object(meta));
    Value::Object(object)
}

/// The modern era's server identity: the DiscoverResult's `_meta` carries it
/// under `io.modelcontextprotocol/serverInfo`, and the status row reports it
/// as `serverInfo` (absent in the measured answers, so the row has none).
pub(crate) fn modern_server_info(discover: &Value) -> Option<Value> {
    discover
        .get("_meta")
        .and_then(|meta| meta.get(SERVER_INFO_META))
        .filter(|info| {
            info.get("name").and_then(Value::as_str).is_some()
                && info.get("version").and_then(Value::as_str).is_some()
        })
        .cloned()
}

/// Classifies one probe reply message (`Gc`/`Bc`, measured 2026-12-08): the id
/// must echo the probe's, a JSON-RPC error answer falls back to legacy, an
/// invalid DiscoverResult falls back to legacy, and a valid one selects the
/// modern era when it lists `DISCOVER_VERSION`.
pub(crate) fn classify_probe_message(message: &Value) -> NegotiatedEra {
    let Some(object) = message.as_object() else {
        return NegotiatedEra::Legacy;
    };
    let result = object.get("result");
    let error = object.get("error");
    if result.is_none() && error.is_none() {
        // Not a result or error response: the probe cannot resolve from it.
        return NegotiatedEra::Legacy;
    }
    if object.get("id").and_then(Value::as_str) != Some(DISCOVER_PROBE_ID) {
        // id-mismatch: the server did not echo the probe's id.
        return NegotiatedEra::Legacy;
    }
    let Some(result) = result else {
        // A JSON-RPC error answer (`fo`): the measured -32000 falls back.
        return NegotiatedEra::Legacy;
    };
    if !discover_result_valid(result) {
        return NegotiatedEra::Legacy;
    }
    let modern =
        result.get("supportedVersions").and_then(Value::as_array).is_some_and(|versions| {
            versions.iter().any(|version| version.as_str() == Some(DISCOVER_VERSION))
        });
    if modern {
        NegotiatedEra::Modern { version: DISCOVER_VERSION.to_owned(), discover: result.clone() }
    } else {
        NegotiatedEra::Legacy
    }
}

/// A probe POST body's classification: a body that does not parse as JSON is
/// the malformed arm, which falls back to legacy. A body nested deeper than
/// the cap is reported through the host stderr sink and answers
/// [`NegotiatedEra::Legacy`]; a worker-unavailable parse is reported through
/// the host stderr sink and answers [`NegotiatedEra::Legacy`].
pub(crate) fn classify_probe_body(host: &Host, server: &str, body: &str) -> NegotiatedEra {
    match parse_json_raw_checked(body) {
        Ok(message) => classify_probe_message(&message),
        Err(ParseFailure::TooDeep) => {
            report_json_too_deep(host, server);
            NegotiatedEra::Legacy
        }
        Err(ParseFailure::Unavailable) => {
            report_json_parser_unavailable(host, server);
            NegotiatedEra::Legacy
        }
        Err(ParseFailure::Invalid) => NegotiatedEra::Legacy,
    }
}

/// A probe SSE body's classification: a stream that ends before a message
/// selecting the modern era (including one with no messages at all) is the
/// stream-end arm, which falls back to legacy. A frame nested deeper than the
/// cap is reported through the host stderr sink and skipped; a
/// worker-unavailable parse is reported through the host stderr sink and is
/// skipped, both answering [`NegotiatedEra::Legacy`] when no later message
/// selects the modern era.
pub(crate) fn classify_probe_sse(host: &Host, server: &str, body: &str) -> NegotiatedEra {
    for data in sse_event_data(body) {
        match parse_json_frame_checked(&data) {
            Ok(message) => {
                if let era @ NegotiatedEra::Modern { .. } = classify_probe_message(&message) {
                    return era;
                }
            }
            Err(ParseFailure::TooDeep) => report_json_too_deep(host, server),
            Err(ParseFailure::Unavailable) => report_json_parser_unavailable(host, server),
            Err(ParseFailure::Invalid) => {}
        }
    }
    NegotiatedEra::Legacy
}
