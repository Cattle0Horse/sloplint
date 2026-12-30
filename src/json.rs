//! Dependency-free RFC 8259 JSON parser and serializer for hooks and `--format json`.

use std::fmt::Write as _;

const MAX_JSON_DEPTH: usize = 128;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum JsonValue {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    pub(crate) fn as_object(&self) -> Option<&[(String, JsonValue)]> {
        match self {
            Self::Object(entries) => Some(entries),
            _ => None,
        }
    }

    pub(crate) fn as_object_mut(&mut self) -> Option<&mut Vec<(String, JsonValue)>> {
        match self {
            Self::Object(entries) => Some(entries),
            _ => None,
        }
    }

    pub(crate) fn get(&self, key: &str) -> Option<&JsonValue> {
        self.as_object()?
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s),
            _ => None,
        }
    }

    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub(crate) fn set_field(&mut self, key: String, value: JsonValue) -> Result<(), String> {
        let Some(entries) = self.as_object_mut() else {
            return Err("JSON root must be an object".to_string());
        };
        if let Some((_, existing)) = entries.iter_mut().find(|(k, _)| *k == key) {
            *existing = value;
        } else {
            entries.push((key, value));
        }
        Ok(())
    }

    pub(crate) fn to_compact_string(&self) -> String {
        let mut out = String::new();
        self.write_formatted(&mut out, None, 0);
        out
    }

    pub(crate) fn to_pretty_string(&self) -> String {
        let mut out = String::new();
        self.write_formatted(&mut out, Some(2), 0);
        out.push('\n');
        out
    }

    fn write_formatted(&self, out: &mut String, indent_step: Option<usize>, depth: usize) {
        if depth > MAX_JSON_DEPTH {
            out.push_str("null");
            return;
        }
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::Number(raw) => out.push_str(raw),
            Self::String(s) => write_json_string(out, s),
            Self::Array(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    if let Some(step) = indent_step {
                        out.push('\n');
                        push_indent(out, (depth + 1) * step);
                    }
                    item.write_formatted(out, indent_step, depth + 1);
                }
                if let Some(step) = indent_step {
                    out.push('\n');
                    push_indent(out, depth * step);
                }
                out.push(']');
            }
            Self::Object(entries) => {
                if entries.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push('{');
                for (index, (key, value)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    if let Some(step) = indent_step {
                        out.push('\n');
                        push_indent(out, (depth + 1) * step);
                    }
                    write_json_string(out, key);
                    out.push(':');
                    if indent_step.is_some() {
                        out.push(' ');
                    }
                    value.write_formatted(out, indent_step, depth + 1);
                }
                if let Some(step) = indent_step {
                    out.push('\n');
                    push_indent(out, depth * step);
                }
                out.push('}');
            }
        }
    }
}

pub(crate) fn write_json_string(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_indent(out: &mut String, spaces: usize) {
    for _ in 0..spaces {
        out.push(' ');
    }
}

pub(crate) fn parse(input: &str) -> Result<JsonValue, String> {
    let body = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let mut parser = Parser {
        input: body,
        bytes: body.as_bytes(),
        pos: 0,
    };
    parser.skip_ws();
    let value = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(format!(
            "unexpected trailing content at byte {}",
            parser.pos
        ));
    }
    Ok(value)
}

struct Parser<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.skip_ws();
        let Some(byte) = self.peek() else {
            return Err("unexpected end of JSON input".to_string());
        };
        match byte {
            b'{' => self.parse_object(depth),
            b'[' => self.parse_array(depth),
            b'"' => self.parse_string().map(JsonValue::String),
            b't' => self.expect_literal(b"true", JsonValue::Bool(true)),
            b'f' => self.expect_literal(b"false", JsonValue::Bool(false)),
            b'n' => self.expect_literal(b"null", JsonValue::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(format!(
                "unexpected byte `{}` at byte {}",
                other as char, self.pos
            )),
        }
    }

    fn expect_literal(&mut self, lit: &[u8], value: JsonValue) -> Result<JsonValue, String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(value)
        } else {
            Err(format!("invalid JSON literal at byte {}", self.pos))
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, String> {
        if depth >= MAX_JSON_DEPTH {
            return Err(format!(
                "JSON nesting depth exceeds limit ({MAX_JSON_DEPTH})"
            ));
        }
        self.pos += 1; // '{'
        self.skip_ws();
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(entries));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(format!("expected string key at byte {}", self.pos));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected `:` at byte {}", self.pos));
            }
            self.pos += 1;
            let value = self.parse_value(depth + 1)?;
            entries.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(entries));
                }
                _ => return Err(format!("expected `,` or `}}` at byte {}", self.pos)),
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, String> {
        if depth >= MAX_JSON_DEPTH {
            return Err(format!(
                "JSON nesting depth exceeds limit ({MAX_JSON_DEPTH})"
            ));
        }
        self.pos += 1; // '['
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            let value = self.parse_value(depth + 1)?;
            items.push(value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(format!("expected `,` or `]` at byte {}", self.pos)),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.pos += 1; // '"'
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            match byte {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let Some(&esc) = self.bytes.get(self.pos) else {
                        return Err("unterminated escape sequence in JSON string".to_string());
                    };
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{08}'),
                        b'f' => out.push('\u{0C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                if !self.bytes[self.pos..].starts_with(b"\\u") {
                                    return Err(
                                        "unpaired high surrogate in JSON string".to_string()
                                    );
                                }
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err("invalid low surrogate in JSON string".to_string());
                                }
                                let combined = 0x10000
                                    + (((u32::from(code) - 0xD800) << 10)
                                        | (u32::from(low) - 0xDC00));
                                let ch = char::from_u32(combined)
                                    .ok_or_else(|| "invalid Unicode scalar".to_string())?;
                                out.push(ch);
                            } else {
                                let ch = char::from_u32(u32::from(code))
                                    .ok_or_else(|| "invalid Unicode scalar".to_string())?;
                                out.push(ch);
                            }
                        }
                        _ => {
                            return Err(format!(
                                "invalid escape `\\{}` in JSON string",
                                esc as char
                            ));
                        }
                    }
                }
                0x00..=0x1F => {
                    return Err(format!("unescaped control char at byte {}", self.pos));
                }
                _ => {
                    // `self.input` is already valid UTF-8 and `self.pos` always sits on a char boundary.
                    let ch = self.input[self.pos..]
                        .chars()
                        .next()
                        .ok_or_else(|| "unexpected EOF".to_string())?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
        Err("unterminated JSON string".to_string())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("incomplete \\u escape in JSON string".to_string());
        }
        let hex = &self.input[self.pos..self.pos + 4];
        let val =
            u16::from_str_radix(hex, 16).map_err(|_| format!("invalid hex escape `\\u{hex}`"))?;
        self.pos += 4;
        Ok(val)
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("invalid JSON number at byte {start}")),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid fractional JSON number at byte {start}"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid exponent in JSON number at byte {start}"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let raw = &self.input[start..self.pos];
        Ok(JsonValue::Number(raw.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_json_with_bom_unicode_and_roundtrips() {
        let src = "\u{FEFF}{\"cwd\":\"C:\\\\Users\\\\ca\\\\blog\",\"continuationActive\":false,\"reason\":\"中文\\n行\\u4e2d\"}";
        let parsed = parse(src).expect("valid json");
        assert_eq!(
            parsed.get("cwd").and_then(JsonValue::as_str),
            Some(r"C:\Users\ca\blog")
        );
        assert_eq!(
            parsed
                .get("continuationActive")
                .and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(
            parsed.get("reason").and_then(JsonValue::as_str),
            Some("中文\n行中")
        );
        let reparsed = parse(&parsed.to_compact_string()).expect("roundtrip");
        assert_eq!(parsed, reparsed);
    }

    #[test]
    fn rejects_deeply_nested_json_without_stack_overflow() {
        let deep = format!("{}{}", "[".repeat(256), "]".repeat(256));
        let err = parse(&deep).expect_err("deep nesting must be rejected");
        assert!(err.contains("depth"), "{err}");
    }
}
