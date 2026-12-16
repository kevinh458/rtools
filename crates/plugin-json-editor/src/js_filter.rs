use serde_json::{Map, Number, Value};

/// Evaluates uTools-style JavaScript filter expressions against a JSON root (`this`).
///
/// Supported syntax examples:
/// - `.key.subkey`, `this.key.subkey`, `["special-key"]`
/// - `[0][1]`, `[-1]`
/// - `.length`, `.keys()`, `.values()`, `.reverse()`, `.flat()`
/// - `Object.keys(this)`, `Object.values(this)`, `Object.entries(this)`
/// - `.slice(0, 5)`, `.join(", ")`
/// - `.map(x => x.name)`, `.map(x => x.a.b)`
/// - `.filter(x => x.age >= 18)`, `.filter(x => x.name.includes("foo"))`, `.filter(x => x.ok == true)`
/// - `.find(x => x.id == 2)`
/// - Chaining any of the above: `.users.filter(x => x.active == true).map(x => x.name).slice(0, 3)`
pub fn eval_js_filter(root: &Value, expr: &str) -> Result<Value, String> {
    let raw = expr.trim();
    if raw.is_empty() || raw == "this" {
        return Ok(root.clone());
    }

    // Handle top-level Object.keys(...) / Object.values(...) / Object.entries(...)
    if let Some(inner) = strip_call(raw, "Object.keys") {
        let target = eval_js_filter(root, inner)?;
        return match target {
            Value::Object(m) => Ok(Value::Array(m.keys().cloned().map(Value::String).collect())),
            Value::Array(a) => Ok(Value::Array(
                (0..a.len()).map(|i| Value::String(i.to_string())).collect(),
            )),
            _ => Err("Object.keys 仅支持对象或数组".to_string()),
        };
    }
    if let Some(inner) = strip_call(raw, "Object.values") {
        let target = eval_js_filter(root, inner)?;
        return match target {
            Value::Object(m) => Ok(Value::Array(m.into_values().collect())),
            Value::Array(a) => Ok(Value::Array(a)),
            _ => Err("Object.values 仅支持对象或数组".to_string()),
        };
    }
    if let Some(inner) = strip_call(raw, "Object.entries") {
        let target = eval_js_filter(root, inner)?;
        return match target {
            Value::Object(m) => Ok(Value::Array(
                m.into_iter()
                    .map(|(k, v)| Value::Array(vec![Value::String(k), v]))
                    .collect(),
            )),
            _ => Err("Object.entries 仅支持对象".to_string()),
        };
    }

    let s = raw.strip_prefix("this").unwrap_or(raw).trim();
    if s.is_empty() {
        return Ok(root.clone());
    }

    let steps = tokenize_chain(s)?;
    let mut cur = root.clone();
    for step in steps {
        cur = apply_step(&cur, &step)?;
    }
    Ok(cur)
}

#[derive(Debug, Clone)]
enum ChainStep {
    Prop(String),
    Index(isize),
    Method { name: String, args: String },
}

fn strip_call<'a>(s: &'a str, fn_name: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(fn_name)?.trim();
    if rest.starts_with('(') && rest.ends_with(')') {
        Some(rest[1..rest.len() - 1].trim())
    } else {
        None
    }
}

fn tokenize_chain(input: &str) -> Result<Vec<ChainStep>, String> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut steps = Vec::new();

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }

        if bytes[i] == b'.' {
            i += 1;
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$' || bytes[i] >= 0x80) {
                i += 1;
            }
            let ident = input[start..i].trim().to_string();
            if ident.is_empty() {
                return Err("属性名不能为空".to_string());
            }
            // Check if followed by (...)
            let mut j = i;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < len && bytes[j] == b'(' {
                let close = find_matching_delim(input, j, b'(', b')')
                    .ok_or_else(|| format!("方法 .{ident}(...) 缺少闭合括号"))?;
                let args = input[j + 1..close].trim().to_string();
                steps.push(ChainStep::Method { name: ident, args });
                i = close + 1;
            } else {
                steps.push(ChainStep::Prop(ident));
            }
        } else if bytes[i] == b'[' {
            let close = find_matching_delim(input, i, b'[', b']')
                .ok_or_else(|| "索引 [...] 缺少闭合方括号".to_string())?;
            let inside = input[i + 1..close].trim();
            if (inside.starts_with('"') && inside.ends_with('"'))
                || (inside.starts_with('\'') && inside.ends_with('\''))
            {
                let key = inside[1..inside.len() - 1].to_string();
                steps.push(ChainStep::Prop(key));
            } else if let Ok(idx) = inside.parse::<isize>() {
                steps.push(ChainStep::Index(idx));
            } else {
                return Err(format!("无效的索引表达式: [{inside}]"));
            }
            i = close + 1;
        } else {
            // Bare leading identifier like `users.map(...)` without leading dot
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$' || bytes[i] >= 0x80) {
                i += 1;
            }
            if i == start {
                return Err(format!("无法解析的字符: {}", &input[i..]));
            }
            let ident = input[start..i].to_string();
            let mut j = i;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < len && bytes[j] == b'(' {
                let close = find_matching_delim(input, j, b'(', b')')
                    .ok_or_else(|| format!("方法 {ident}(...) 缺少闭合括号"))?;
                let args = input[j + 1..close].trim().to_string();
                steps.push(ChainStep::Method { name: ident, args });
                i = close + 1;
            } else {
                steps.push(ChainStep::Prop(ident));
            }
        }
    }

    Ok(steps)
}

fn find_matching_delim(s: &str, open_idx: usize, open: u8, close: u8) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut in_quote: Option<u8> = None;
    let mut escaped = false;
    for (idx, &b) in bytes.iter().enumerate().skip(open_idx) {
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(q) = in_quote {
            if b == b'\\' {
                escaped = true;
            } else if b == q {
                in_quote = None;
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_quote = Some(b);
        } else if b == open {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

fn apply_step(cur: &Value, step: &ChainStep) -> Result<Value, String> {
    match step {
        ChainStep::Prop(key) => {
            if key == "length" {
                return match cur {
                    Value::Array(a) => Ok(Value::Number(Number::from(a.len()))),
                    Value::String(s) => Ok(Value::Number(Number::from(s.chars().count()))),
                    Value::Object(m) => {
                        if let Some(v) = m.get("length") {
                            Ok(v.clone())
                        } else {
                            Ok(Value::Number(Number::from(m.len())))
                        }
                    }
                    _ => Err("当前值没有 length 属性".to_string()),
                };
            }
            match cur {
                Value::Object(m) => Ok(m.get(key).cloned().unwrap_or(Value::Null)),
                _ => Ok(Value::Null),
            }
        }
        ChainStep::Index(idx) => match cur {
            Value::Array(a) => {
                let len = a.len() as isize;
                let real = if *idx < 0 { len + *idx } else { *idx };
                if real >= 0 && (real as usize) < a.len() {
                    Ok(a[real as usize].clone())
                } else {
                    Ok(Value::Null)
                }
            }
            Value::Object(m) => Ok(m.get(&idx.to_string()).cloned().unwrap_or(Value::Null)),
            _ => Ok(Value::Null),
        },
        ChainStep::Method { name, args } => apply_method(cur, name, args),
    }
}

fn apply_method(cur: &Value, name: &str, args: &str) -> Result<Value, String> {
    match name {
        "keys" => match cur {
            Value::Object(m) => Ok(Value::Array(m.keys().cloned().map(Value::String).collect())),
            Value::Array(a) => Ok(Value::Array(
                (0..a.len()).map(|i| Value::String(i.to_string())).collect(),
            )),
            _ => Err(".keys() 仅支持对象或数组".to_string()),
        },
        "values" => match cur {
            Value::Object(m) => Ok(Value::Array(m.values().cloned().collect())),
            Value::Array(a) => Ok(Value::Array(a.clone())),
            _ => Err(".values() 仅支持对象或数组".to_string()),
        },
        "reverse" => match cur {
            Value::Array(a) => {
                let mut out = a.clone();
                out.reverse();
                Ok(Value::Array(out))
            }
            _ => Err(".reverse() 仅支持数组".to_string()),
        },
        "flat" => match cur {
            Value::Array(a) => {
                let mut out = Vec::new();
                for item in a {
                    match item {
                        Value::Array(inner) => out.extend(inner.iter().cloned()),
                        other => out.push(other.clone()),
                    }
                }
                Ok(Value::Array(out))
            }
            _ => Err(".flat() 仅支持数组".to_string()),
        },
        "slice" => {
            let Value::Array(a) = cur else {
                return Err(".slice() 仅支持数组".to_string());
            };
            let parts: Vec<&str> = args.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
            let len = a.len() as isize;
            let start = parts
                .first()
                .and_then(|s| s.parse::<isize>().ok())
                .map(|i| if i < 0 { (len + i).max(0) } else { i.min(len) })
                .unwrap_or(0) as usize;
            let end = parts
                .get(1)
                .and_then(|s| s.parse::<isize>().ok())
                .map(|i| if i < 0 { (len + i).max(0) } else { i.min(len) })
                .unwrap_or(len) as usize;
            if start >= end {
                Ok(Value::Array(Vec::new()))
            } else {
                Ok(Value::Array(a[start..end].to_vec()))
            }
        }
        "join" => {
            let Value::Array(a) = cur else {
                return Err(".join() 仅支持数组".to_string());
            };
            let sep = unquote_str(args).unwrap_or_else(|| ",".to_string());
            let joined = a
                .iter()
                .map(value_to_plain_str)
                .collect::<Vec<_>>()
                .join(&sep);
            Ok(Value::String(joined))
        }
        "map" => {
            let Value::Array(a) = cur else {
                return Err(".map() 仅支持数组".to_string());
            };
            let (param, body) = parse_arrow_fn(args)?;
            let mut out = Vec::with_capacity(a.len());
            for item in a {
                out.push(eval_lambda_expr(item, &param, &body)?);
            }
            Ok(Value::Array(out))
        }
        "filter" => {
            let Value::Array(a) = cur else {
                return Err(".filter() 仅支持数组".to_string());
            };
            let (param, body) = parse_arrow_fn(args)?;
            let mut out = Vec::new();
            for item in a {
                if eval_predicate(item, &param, &body)? {
                    out.push(item.clone());
                }
            }
            Ok(Value::Array(out))
        }
        "find" => {
            let Value::Array(a) = cur else {
                return Err(".find() 仅支持数组".to_string());
            };
            let (param, body) = parse_arrow_fn(args)?;
            for item in a {
                if eval_predicate(item, &param, &body)? {
                    return Ok(item.clone());
                }
            }
            Ok(Value::Null)
        }
        "includes" => {
            let needle = unquote_str(args).unwrap_or_else(|| args.trim().to_string());
            match cur {
                Value::String(s) => Ok(Value::Bool(s.contains(&needle))),
                Value::Array(a) => Ok(Value::Bool(
                    a.iter().any(|v| value_to_plain_str(v) == needle),
                )),
                _ => Ok(Value::Bool(false)),
            }
        }
        "startsWith" => {
            let needle = unquote_str(args).unwrap_or_else(|| args.trim().to_string());
            match cur {
                Value::String(s) => Ok(Value::Bool(s.starts_with(&needle))),
                _ => Ok(Value::Bool(false)),
            }
        }
        "endsWith" => {
            let needle = unquote_str(args).unwrap_or_else(|| args.trim().to_string());
            match cur {
                Value::String(s) => Ok(Value::Bool(s.ends_with(&needle))),
                _ => Ok(Value::Bool(false)),
            }
        }
        "toLowerCase" => match cur {
            Value::String(s) => Ok(Value::String(s.to_lowercase())),
            _ => Ok(cur.clone()),
        },
        "toUpperCase" => match cur {
            Value::String(s) => Ok(Value::String(s.to_uppercase())),
            _ => Ok(cur.clone()),
        },
        "sort" => {
            let Value::Array(a) = cur else {
                return Err(".sort() 仅支持数组".to_string());
            };
            let mut out = a.clone();
            out.sort_by(|x, y| value_to_plain_str(x).cmp(&value_to_plain_str(y)));
            Ok(Value::Array(out))
        }
        other => Err(format!("暂不支持的方法: .{other}()")),
    }
}

fn parse_arrow_fn(expr: &str) -> Result<(String, String), String> {
    let idx = expr
        .find("=>")
        .ok_or_else(|| "需要箭头函数语法，例如 x => x.name".to_string())?;
    let lhs = expr[..idx].trim();
    let param = lhs
        .trim_start_matches('(')
        .trim_end_matches(')')
        .split(',')
        .next()
        .unwrap_or("x")
        .trim()
        .to_string();
    let rhs = expr[idx + 2..].trim().to_string();
    if param.is_empty() || rhs.is_empty() {
        return Err("箭头函数不完整".to_string());
    }
    Ok((param, rhs))
}

fn eval_lambda_expr(item: &Value, param: &str, body: &str) -> Result<Value, String> {
    let body = body.trim();
    // Support simple object projection: `({a: x.a, b: x.b})`
    let stripped = body
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(body)
        .trim();
    if stripped.starts_with('{') && stripped.ends_with('}') {
        let inner = &stripped[1..stripped.len() - 1];
        let mut obj = Map::new();
        for pair in split_top_level(inner, ',') {
            let pair = pair.trim();
            if pair.is_empty() {
                continue;
            }
            if let Some(colon) = pair.find(':') {
                let k = pair[..colon].trim().trim_matches('"').trim_matches('\'');
                let v_expr = pair[colon + 1..].trim();
                let v = eval_lambda_expr(item, param, v_expr)?;
                obj.insert(k.to_string(), v);
            }
        }
        return Ok(Value::Object(obj));
    }

    if body == param {
        return Ok(item.clone());
    }
    if let Some(rest) = body.strip_prefix(param)
        && (rest.starts_with('.') || rest.starts_with('['))
    {
        return eval_js_filter(item, rest);
    }
    if let Some(s) = unquote_str(body) {
        return Ok(Value::String(s));
    }
    if body == "true" {
        return Ok(Value::Bool(true));
    }
    if body == "false" {
        return Ok(Value::Bool(false));
    }
    if body == "null" {
        return Ok(Value::Null);
    }
    if let Ok(n) = body.parse::<i64>() {
        return Ok(Value::Number(Number::from(n)));
    }
    if let Ok(f) = body.parse::<f64>()
        && let Some(num) = Number::from_f64(f)
    {
        return Ok(Value::Number(num));
    }
    eval_js_filter(item, body)
}

fn eval_predicate(item: &Value, param: &str, body: &str) -> Result<bool, String> {
    let body = body.trim();
    // Logical OR
    if let Some(parts) = split_logical(body, "||") {
        for p in parts {
            if eval_predicate(item, param, p)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    // Logical AND
    if let Some(parts) = split_logical(body, "&&") {
        for p in parts {
            if !eval_predicate(item, param, p)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    // Unary negation
    if let Some(rest) = body.strip_prefix('!')
        && !rest.starts_with('=')
    {
        return Ok(!eval_predicate(item, param, rest)?);
    }

    // Comparison operators
    for op in ["===", "!==", ">=", "<=", "==", "!=", ">", "<"] {
        if let Some(pos) = find_op_top_level(body, op) {
            let lhs = eval_lambda_expr(item, param, &body[..pos])?;
            let rhs = eval_lambda_expr(item, param, &body[pos + op.len()..])?;
            return Ok(compare_values(&lhs, &rhs, op));
        }
    }

    // Truthiness
    let val = eval_lambda_expr(item, param, body)?;
    Ok(is_truthy(&val))
}

fn compare_values(lhs: &Value, rhs: &Value, op: &str) -> bool {
    match op {
        "===" | "==" => lhs == rhs || value_to_plain_str(lhs) == value_to_plain_str(rhs),
        "!==" | "!=" => !(lhs == rhs || value_to_plain_str(lhs) == value_to_plain_str(rhs)),
        ">" | ">=" | "<" | "<=" => {
            if let (Some(a), Some(b)) = (as_f64(lhs), as_f64(rhs)) {
                match op {
                    ">" => a > b,
                    ">=" => a >= b,
                    "<" => a < b,
                    "<=" => a <= b,
                    _ => false,
                }
            } else {
                let a = value_to_plain_str(lhs);
                let b = value_to_plain_str(rhs);
                match op {
                    ">" => a > b,
                    ">=" => a >= b,
                    "<" => a < b,
                    "<=" => a <= b,
                    _ => false,
                }
            }
        }
        _ => false,
    }
}

fn as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

fn value_to_plain_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn unquote_str(s: &str) -> Option<String> {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        Some(s[1..s.len() - 1].to_string())
    } else {
        None
    }
}

fn split_top_level(s: &str, delim: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    for (idx, ch) in s.char_indices() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            c if c == delim && depth == 0 => {
                out.push(&s[start..idx]);
                start = idx + ch.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

fn split_logical<'a>(s: &'a str, op: &str) -> Option<Vec<&'a str>> {
    let bytes = s.as_bytes();
    let op_b = op.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match bytes[i] {
            b'"' | b'\'' => quote = Some(bytes[i]),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            _ if depth == 0 && bytes[i..].starts_with(op_b) => {
                parts.push(s[start..i].trim());
                i += op_b.len();
                start = i;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    if parts.is_empty() {
        None
    } else {
        parts.push(s[start..].trim());
        Some(parts)
    }
}

fn find_op_top_level(s: &str, op: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let op_b = op.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match bytes[i] {
            b'"' | b'\'' => quote = Some(bytes[i]),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            _ if depth == 0 && bytes[i..].starts_with(op_b) => {
                // Avoid matching `>` inside `=>`
                if op == ">" && i > 0 && bytes[i - 1] == b'=' {
                    i += 1;
                    continue;
                }
                return Some(i);
            }
            _ => {}
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn js_filter_supports_paths_filter_map_and_object_keys() {
        let data = json!({
            "users": [
                {"id": 1, "name": "Alice", "age": 28, "active": true},
                {"id": 2, "name": "Bob", "age": 16, "active": false},
                {"id": 3, "name": "Charlie", "age": 32, "active": true}
            ],
            "meta": {"version": "2.0"}
        });

        assert_eq!(eval_js_filter(&data, ".meta.version").unwrap(), json!("2.0"));
        assert_eq!(eval_js_filter(&data, ".users[0].name").unwrap(), json!("Alice"));
        assert_eq!(
            eval_js_filter(&data, ".users.filter(x => x.age >= 18).map(x => x.name)").unwrap(),
            json!(["Alice", "Charlie"])
        );
        assert_eq!(
            eval_js_filter(&data, "Object.keys(this)").unwrap(),
            json!(["meta", "users"])
        );
    }
}
