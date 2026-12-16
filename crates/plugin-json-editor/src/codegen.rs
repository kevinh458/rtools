use serde_json::Value;

#[derive(Debug, Clone)]
pub struct DiffItem {
    pub path: String,
    pub kind: DiffKind,
    pub left: String,
    pub right: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Added,
    Removed,
    Changed,
}

/// Computes a structured deep diff between two JSON values.
pub fn compute_json_diff(left: &Value, right: &Value) -> Vec<DiffItem> {
    let mut out = Vec::new();
    diff_recursive("$", left, right, &mut out);
    out
}

fn diff_recursive(path: &str, left: &Value, right: &Value, out: &mut Vec<DiffItem>) {
    if left == right {
        return;
    }
    match (left, right) {
        (Value::Object(lm), Value::Object(rm)) => {
            for (k, lv) in lm {
                let p = format!("{path}.{k}");
                match rm.get(k) {
                    None => out.push(DiffItem {
                        path: p,
                        kind: DiffKind::Removed,
                        left: short_val(lv),
                        right: "(已删除)".to_string(),
                    }),
                    Some(rv) => diff_recursive(&p, lv, rv, out),
                }
            }
            for (k, rv) in rm {
                if !lm.contains_key(k) {
                    let p = format!("{path}.{k}");
                    out.push(DiffItem {
                        path: p,
                        kind: DiffKind::Added,
                        left: "(新增)".to_string(),
                        right: short_val(rv),
                    });
                }
            }
        }
        (Value::Array(la), Value::Array(ra)) => {
            let max_len = la.len().max(ra.len());
            for i in 0..max_len {
                let p = format!("{path}[{i}]");
                match (la.get(i), ra.get(i)) {
                    (Some(lv), Some(rv)) => diff_recursive(&p, lv, rv, out),
                    (Some(lv), None) => out.push(DiffItem {
                        path: p,
                        kind: DiffKind::Removed,
                        left: short_val(lv),
                        right: "(已删除)".to_string(),
                    }),
                    (None, Some(rv)) => out.push(DiffItem {
                        path: p,
                        kind: DiffKind::Added,
                        left: "(新增)".to_string(),
                        right: short_val(rv),
                    }),
                    (None, None) => {}
                }
            }
        }
        _ => out.push(DiffItem {
            path: path.to_string(),
            kind: DiffKind::Changed,
            left: short_val(left),
            right: short_val(right),
        }),
    }
}

fn short_val(v: &Value) -> String {
    let s = serde_json::to_string(v).unwrap_or_default();
    if s.chars().count() > 80 {
        let trunc: String = s.chars().take(77).collect();
        format!("{trunc}…")
    } else {
        s
    }
}

/// Converts non-ASCII characters to `\uXXXX` escapes.
pub fn encode_unicode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_ascii() {
            out.push(ch);
        } else {
            let mut buf = [0u16; 2];
            for unit in ch.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

/// Decodes `\uXXXX` escape sequences back into UTF-8 characters.
pub fn decode_unicode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if i + 6 <= bytes.len()
            && bytes[i] == b'\\'
            && (bytes[i + 1] == b'u' || bytes[i + 1] == b'U')
            && let Ok(code) = u16::from_str_radix(&input[i + 2..i + 6], 16)
        {
            if (0xD800..=0xDBFF).contains(&code)
                && i + 12 <= bytes.len()
                && bytes[i + 6] == b'\\'
                && (bytes[i + 7] == b'u' || bytes[i + 7] == b'U')
                && let Ok(low) = u16::from_str_radix(&input[i + 8..i + 12], 16)
                && let Some(ch) = char::decode_utf16([code, low]).next().and_then(|r| r.ok())
            {
                out.push(ch);
                i += 12;
                continue;
            }
            if let Some(ch) = char::from_u32(code as u32) {
                out.push(ch);
                i += 6;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Generates clean TypeScript interfaces from a JSON value.
pub fn to_typescript(val: &Value, root_name: &str) -> String {
    let mut defs = Vec::new();
    let root_ty = ts_type_for(val, root_name, &mut defs);
    if defs.is_empty() {
        format!("export type {root_name} = {root_ty};\n")
    } else {
        defs.join("\n")
    }
}

fn ts_type_for(val: &Value, name_hint: &str, defs: &mut Vec<String>) -> String {
    match val {
        Value::Null => "null".to_string(),
        Value::Bool(_) => "boolean".to_string(),
        Value::Number(_) => "number".to_string(),
        Value::String(_) => "string".to_string(),
        Value::Array(arr) => {
            if let Some(first) = arr.first() {
                let item_name = format!("{}Item", to_pascal(name_hint));
                let inner = ts_type_for(first, &item_name, defs);
                format!("{inner}[]")
            } else {
                "any[]".to_string()
            }
        }
        Value::Object(map) => {
            let iface = to_pascal(name_hint);
            let mut body = format!("export interface {iface} {{\n");
            for (k, v) in map {
                let ty = ts_type_for(v, k, defs);
                let safe_k = if k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    k.clone()
                } else {
                    format!("\"{k}\"")
                };
                body.push_str(&format!("  {safe_k}: {ty};\n"));
            }
            body.push_str("}\n");
            defs.push(body);
            iface
        }
    }
}

/// Generates Rust `#[derive(Serialize, Deserialize)]` structs from a JSON value.
pub fn to_rust_structs(val: &Value, root_name: &str) -> String {
    let mut defs = Vec::new();
    let root_ty = rust_type_for(val, root_name, &mut defs);
    let mut out = "use serde::{Deserialize, Serialize};\n\n".to_string();
    if defs.is_empty() {
        out.push_str(&format!("pub type {root_name} = {root_ty};\n"));
    } else {
        out.push_str(&defs.join("\n"));
    }
    out
}

fn rust_type_for(val: &Value, name_hint: &str, defs: &mut Vec<String>) -> String {
    match val {
        Value::Null => "Option<serde_json::Value>".to_string(),
        Value::Bool(_) => "bool".to_string(),
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                "i64".to_string()
            } else {
                "f64".to_string()
            }
        }
        Value::String(_) => "String".to_string(),
        Value::Array(arr) => {
            if let Some(first) = arr.first() {
                let item_name = format!("{}Item", to_pascal(name_hint));
                let inner = rust_type_for(first, &item_name, defs);
                format!("Vec<{inner}>")
            } else {
                "Vec<serde_json::Value>".to_string()
            }
        }
        Value::Object(map) => {
            let sname = to_pascal(name_hint);
            let mut body = format!(
                "#[derive(Debug, Clone, Serialize, Deserialize)]\npub struct {sname} {{\n"
            );
            for (k, v) in map {
                let ty = rust_type_for(v, k, defs);
                let snake = to_snake(k);
                if snake != *k {
                    body.push_str(&format!("    #[serde(rename = \"{k}\")]\n"));
                }
                body.push_str(&format!("    pub {snake}: {ty},\n"));
            }
            body.push_str("}\n");
            defs.push(body);
            sname
        }
    }
}

/// Generates Go structs with `json:"..."` tags.
pub fn to_go_structs(val: &Value, root_name: &str) -> String {
    let mut defs = Vec::new();
    let root_ty = go_type_for(val, root_name, &mut defs);
    if defs.is_empty() {
        format!("type {root_name} {root_ty}\n")
    } else {
        defs.join("\n")
    }
}

fn go_type_for(val: &Value, name_hint: &str, defs: &mut Vec<String>) -> String {
    match val {
        Value::Null => "any".to_string(),
        Value::Bool(_) => "bool".to_string(),
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                "int64".to_string()
            } else {
                "float64".to_string()
            }
        }
        Value::String(_) => "string".to_string(),
        Value::Array(arr) => {
            if let Some(first) = arr.first() {
                let item_name = format!("{}Item", to_pascal(name_hint));
                let inner = go_type_for(first, &item_name, defs);
                format!("[]{inner}")
            } else {
                "[]any".to_string()
            }
        }
        Value::Object(map) => {
            let sname = to_pascal(name_hint);
            let mut body = format!("type {sname} struct {{\n");
            for (k, v) in map {
                let ty = go_type_for(v, k, defs);
                let field = to_pascal(k);
                body.push_str(&format!("\t{field} {ty} `json:\"{k}\"`\n"));
            }
            body.push_str("}\n");
            defs.push(body);
            sname
        }
    }
}

/// Converts JSON to clean YAML text.
pub fn to_yaml(val: &Value) -> String {
    let mut out = String::new();
    write_yaml(val, 0, &mut out);
    out
}

fn write_yaml(val: &Value, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    match val {
        Value::Null => out.push_str("null\n"),
        Value::Bool(b) => out.push_str(&format!("{b}\n")),
        Value::Number(n) => out.push_str(&format!("{n}\n")),
        Value::String(s) => {
            if s.contains('\n') || s.contains(':') || s.is_empty() {
                out.push_str(&format!("{}\n", serde_json::to_string(s).unwrap_or_default()));
            } else {
                out.push_str(&format!("{s}\n"));
            }
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                out.push_str("[]\n");
                return;
            }
            for item in arr {
                match item {
                    Value::Object(_) | Value::Array(_) => {
                        out.push_str(&format!("{pad}-\n"));
                        write_yaml(item, indent + 1, out);
                    }
                    _ => {
                        out.push_str(&format!("{pad}- "));
                        write_yaml(item, 0, out);
                    }
                }
            }
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}\n");
                return;
            }
            for (k, v) in map {
                match v {
                    Value::Object(m) if !m.is_empty() => {
                        out.push_str(&format!("{pad}{k}:\n"));
                        write_yaml(v, indent + 1, out);
                    }
                    Value::Array(a) if !a.is_empty() => {
                        out.push_str(&format!("{pad}{k}:\n"));
                        write_yaml(v, indent + 1, out);
                    }
                    _ => {
                        out.push_str(&format!("{pad}{k}: "));
                        write_yaml(v, 0, out);
                    }
                }
            }
        }
    }
}

fn to_pascal(s: &str) -> String {
    let mut out = String::new();
    let mut cap = true;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            if cap {
                out.push(ch.to_ascii_uppercase());
                cap = false;
            } else {
                out.push(ch);
            }
        } else {
            cap = true;
        }
    }
    if out.is_empty() || out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("Root{out}")
    } else {
        out
    }
}

fn to_snake(s: &str) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if i > 0 && !out.ends_with('_') {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() || matches!(trimmed.as_str(), "type" | "match" | "mod" | "ref" | "in") {
        format!("r_{trimmed}")
    } else {
        trimmed
    }
}
