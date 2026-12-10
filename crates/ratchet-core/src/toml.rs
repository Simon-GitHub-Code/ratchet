use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TomlError {
    pub line: usize,
    pub message: String,
}

impl TomlError {
    #[must_use]
    pub fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

impl fmt::Display for TomlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for TomlError {}

#[derive(Debug, Clone, PartialEq)]
pub enum TomlValue {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Array(Vec<Self>),
    Table(BTreeMap<String, Self>),
}

impl TomlValue {
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            _ => None,
        }
    }

    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub const fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(n) => Some(*n),
            Self::Int(n) => Some(*n as f64),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_array(&self) -> Option<&[Self]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_table(&self) -> Option<&BTreeMap<String, Self>> {
        match self {
            Self::Table(map) => Some(map),
            _ => None,
        }
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Self> {
        self.as_table()?.get(key)
    }

    #[must_use]
    pub fn as_string_list(&self) -> Option<Vec<String>> {
        let items = self.as_array()?;
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            out.push(item.as_str()?.to_owned());
        }
        Some(out)
    }
}

#[must_use]
pub fn escape_toml_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < '\u{0020}' => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[must_use]
pub fn format_toml_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        key.to_owned()
    } else {
        escape_toml_string(key)
    }
}

#[must_use]
pub fn format_toml_value(value: &TomlValue) -> String {
    match value {
        TomlValue::Str(s) => escape_toml_string(s),
        TomlValue::Int(n) => n.to_string(),
        TomlValue::Float(f) => format_float(*f),
        TomlValue::Bool(b) => String::from(if *b { "true" } else { "false" }),
        TomlValue::Array(items) => {
            let parts: Vec<String> = items.iter().map(format_toml_value).collect();
            format!("[{}]", parts.join(", "))
        }
        TomlValue::Table(map) => {
            let parts: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{} = {}", format_toml_key(k), format_toml_value(v)))
                .collect();
            format!("{{ {} }}", parts.join(", "))
        }
    }
}

#[must_use]
pub fn format_float(value: f64) -> String {
    let raw = format!("{value}");
    if raw.contains('.') || raw.contains('e') || raw.contains('E') {
        raw
    } else {
        format!("{raw}.0")
    }
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
}

impl<'a> Parser<'a> {
    const fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn starts_with(&self, prefix: &str) -> bool {
        self.src[self.pos..].starts_with(prefix)
    }

    fn err(&self, message: impl Into<String>) -> TomlError {
        TomlError::new(self.line, message)
    }

    fn skip_inline_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    fn skip_comment_if_any(&mut self) {
        if self.peek() == Some(b'#') {
            while let Some(b) = self.peek() {
                if b == b'\n' {
                    break;
                }
                self.pos += 1;
            }
        }
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\r') => self.pos += 1,
                Some(b'\n') => {
                    self.pos += 1;
                    self.line += 1;
                }
                Some(b'#') => self.skip_comment_if_any(),
                _ => break,
            }
        }
    }

    fn expect_line_end(&mut self) -> Result<(), TomlError> {
        self.skip_inline_ws();
        self.skip_comment_if_any();
        match self.peek() {
            None => Ok(()),
            Some(b'\r') => {
                self.pos += 1;
                if self.peek() == Some(b'\n') {
                    self.pos += 1;
                    self.line += 1;
                }
                Ok(())
            }
            Some(b'\n') => {
                self.pos += 1;
                self.line += 1;
                Ok(())
            }
            Some(_) => Err(self.err("unexpected trailing token on line")),
        }
    }

    fn parse_document(&mut self) -> Result<BTreeMap<String, TomlValue>, TomlError> {
        let mut root = BTreeMap::new();
        let mut active_path: Vec<String> = Vec::new();
        loop {
            self.skip_ws_and_comments();
            let Some(byte) = self.peek() else {
                break;
            };
            if byte == b'[' {
                if self.starts_with("[[") {
                    self.pos += 2;
                    let path = self.parse_key_path()?;
                    self.skip_inline_ws();
                    if !self.starts_with("]]") {
                        return Err(self.err("expected ']]' closing array table header"));
                    }
                    self.pos += 2;
                    self.expect_line_end()?;
                    ensure_array_table(&mut root, &path, self.line)?;
                    active_path = path;
                } else {
                    self.pos += 1;
                    let path = self.parse_key_path()?;
                    self.skip_inline_ws();
                    if self.peek() != Some(b']') {
                        return Err(self.err("expected ']' closing table header"));
                    }
                    self.pos += 1;
                    self.expect_line_end()?;
                    ensure_table(&mut root, &path, self.line)?;
                    active_path = path;
                }
            } else {
                let key_path = self.parse_key_path()?;
                self.skip_inline_ws();
                if self.peek() != Some(b'=') {
                    return Err(self.err("expected '=' after key"));
                }
                self.pos += 1;
                self.skip_inline_ws();
                let value = self.parse_value()?;
                self.expect_line_end()?;
                let target = resolve_active_table_mut(&mut root, &active_path, self.line)?;
                insert_dotted(target, &key_path, value, self.line)?;
            }
        }
        Ok(root)
    }

    fn parse_key_path(&mut self) -> Result<Vec<String>, TomlError> {
        let mut parts = Vec::new();
        loop {
            self.skip_inline_ws();
            let part = self.parse_simple_key()?;
            parts.push(part);
            self.skip_inline_ws();
            if self.peek() == Some(b'.') {
                self.pos += 1;
            } else {
                break;
            }
        }
        Ok(parts)
    }

    fn parse_simple_key(&mut self) -> Result<String, TomlError> {
        match self.peek() {
            Some(b'"') => self.parse_basic_string(),
            Some(b'\'') => self.parse_literal_string(),
            Some(_) => {
                let start = self.pos;
                while let Some(b) = self.peek() {
                    if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                if self.pos == start {
                    return Err(self.err("expected key"));
                }
                Ok(self.src[start..self.pos].to_owned())
            }
            None => Err(self.err("unexpected end of input while parsing key")),
        }
    }

    fn parse_value(&mut self) -> Result<TomlValue, TomlError> {
        match self.peek() {
            Some(b'"') => {
                if self.starts_with("\"\"\"") {
                    self.parse_multiline_basic_string().map(TomlValue::Str)
                } else {
                    self.parse_basic_string().map(TomlValue::Str)
                }
            }
            Some(b'\'') => {
                if self.starts_with("'''") {
                    self.parse_multiline_literal_string().map(TomlValue::Str)
                } else {
                    self.parse_literal_string().map(TomlValue::Str)
                }
            }
            Some(b'[') => self.parse_array(),
            Some(b'{') => self.parse_inline_table(),
            Some(b't') => self.parse_bool("true", true),
            Some(b'f') => self.parse_bool("false", false),
            Some(b'+' | b'-' | b'0'..=b'9') => self.parse_number(),
            Some(_) => Err(self.err("unexpected token while parsing value")),
            None => Err(self.err("unexpected end of input while parsing value")),
        }
    }

    fn parse_bool(&mut self, literal: &str, value: bool) -> Result<TomlValue, TomlError> {
        if self.starts_with(literal) {
            self.pos += literal.len();
            Ok(TomlValue::Bool(value))
        } else {
            Err(self.err(format!("expected '{literal}'")))
        }
    }

    fn parse_basic_string(&mut self) -> Result<String, TomlError> {
        self.pos += 1;
        let mut out = String::new();
        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\n' => return Err(self.err("unterminated basic string")),
                b'\\' => {
                    self.pos += 1;
                    out.push(self.parse_escape()?);
                }
                _ => {
                    out.push(self.next_utf8_char());
                }
            }
        }
        Err(self.err("unterminated basic string"))
    }

    fn parse_multiline_basic_string(&mut self) -> Result<String, TomlError> {
        self.pos += 3;
        if self.peek() == Some(b'\r') {
            self.pos += 1;
        }
        if self.peek() == Some(b'\n') {
            self.pos += 1;
            self.line += 1;
        }
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            if self.starts_with("\"\"\"") {
                self.pos += 3;
                return Ok(out);
            }
            match self.peek() {
                Some(b'\\') => {
                    self.pos += 1;
                    out.push(self.parse_escape()?);
                }
                Some(b'\n') => {
                    self.pos += 1;
                    self.line += 1;
                    out.push('\n');
                }
                _ => {
                    out.push(self.next_utf8_char());
                }
            }
        }
        Err(self.err("unterminated multiline basic string"))
    }

    fn parse_literal_string(&mut self) -> Result<String, TomlError> {
        self.pos += 1;
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b == b'\'' {
                let s = self.src[start..self.pos].to_owned();
                self.pos += 1;
                return Ok(s);
            }
            if b == b'\n' {
                return Err(self.err("unterminated literal string"));
            }
            self.pos += 1;
        }
        Err(self.err("unterminated literal string"))
    }

    fn parse_multiline_literal_string(&mut self) -> Result<String, TomlError> {
        self.pos += 3;
        if self.peek() == Some(b'\r') {
            self.pos += 1;
        }
        if self.peek() == Some(b'\n') {
            self.pos += 1;
            self.line += 1;
        }
        let start = self.pos;
        while self.pos < self.bytes.len() {
            if self.starts_with("'''") {
                let s = self.src[start..self.pos].to_owned();
                self.pos += 3;
                return Ok(s);
            }
            if self.peek() == Some(b'\n') {
                self.line += 1;
            }
            self.pos += 1;
        }
        Err(self.err("unterminated multiline literal string"))
    }

    fn parse_escape(&mut self) -> Result<char, TomlError> {
        let Some(esc) = self.peek() else {
            return Err(self.err("unterminated escape sequence"));
        };
        self.pos += 1;
        match esc {
            b'"' => Ok('"'),
            b'\\' => Ok('\\'),
            b'n' => Ok('\n'),
            b'r' => Ok('\r'),
            b't' => Ok('\t'),
            b'b' => Ok('\u{0008}'),
            b'f' => Ok('\u{000C}'),
            b'u' => self.parse_unicode_escape(4),
            b'U' => self.parse_unicode_escape(8),
            _ => Err(self.err("invalid escape sequence")),
        }
    }

    fn parse_unicode_escape(&mut self, digits: usize) -> Result<char, TomlError> {
        let slice = self
            .src
            .get(self.pos..self.pos + digits)
            .ok_or_else(|| self.err("truncated unicode escape"))?;
        let code =
            u32::from_str_radix(slice, 16).map_err(|_| self.err("invalid unicode escape"))?;
        self.pos += digits;
        char::from_u32(code).ok_or_else(|| self.err("invalid unicode scalar"))
    }

    fn next_utf8_char(&mut self) -> char {
        let ch = self.src[self.pos..].chars().next().unwrap_or('\0');
        self.pos += ch.len_utf8();
        ch
    }

    fn parse_array(&mut self) -> Result<TomlValue, TomlError> {
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(TomlValue::Array(items));
            }
            items.push(self.parse_value()?);
            self.skip_ws_and_comments();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(TomlValue::Array(items));
                }
                _ => return Err(self.err("expected ',' or ']' in array")),
            }
        }
    }

    fn parse_inline_table(&mut self) -> Result<TomlValue, TomlError> {
        self.pos += 1;
        let mut map = BTreeMap::new();
        self.skip_inline_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(TomlValue::Table(map));
        }
        loop {
            let key_path = self.parse_key_path()?;
            self.skip_inline_ws();
            if self.peek() != Some(b'=') {
                return Err(self.err("expected '=' in inline table"));
            }
            self.pos += 1;
            self.skip_inline_ws();
            let value = self.parse_value()?;
            insert_dotted(&mut map, &key_path, value, self.line)?;
            self.skip_inline_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_inline_ws();
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(TomlValue::Table(map));
                }
                _ => return Err(self.err("expected ',' or '}' in inline table")),
            }
        }
    }

    fn parse_number(&mut self) -> Result<TomlValue, TomlError> {
        let start = self.pos;
        let mut is_float = false;
        while let Some(b) = self.peek() {
            if matches!(b, b'0'..=b'9' | b'+' | b'-' | b'_') {
                self.pos += 1;
            } else if matches!(b, b'.' | b'e' | b'E') {
                is_float = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        let cleaned = self.src[start..self.pos].replace('_', "");
        if is_float {
            cleaned
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .map(TomlValue::Float)
                .ok_or_else(|| self.err("invalid float literal"))
        } else {
            cleaned
                .parse::<i64>()
                .map(TomlValue::Int)
                .map_err(|_| self.err("invalid integer literal"))
        }
    }
}

fn ensure_table(
    root: &mut BTreeMap<String, TomlValue>,
    path: &[String],
    line: usize,
) -> Result<(), TomlError> {
    let mut current = root;
    for segment in path {
        let entry = current
            .entry(segment.clone())
            .or_insert_with(|| TomlValue::Table(BTreeMap::new()));
        current = match entry {
            TomlValue::Table(map) => map,
            TomlValue::Array(items) => match items.last_mut() {
                Some(TomlValue::Table(map)) => map,
                _ => return Err(TomlError::new(line, format!("'{segment}' is not a table"))),
            },
            _ => return Err(TomlError::new(line, format!("'{segment}' is not a table"))),
        };
    }
    Ok(())
}

fn ensure_array_table(
    root: &mut BTreeMap<String, TomlValue>,
    path: &[String],
    line: usize,
) -> Result<(), TomlError> {
    let Some((last, parents)) = path.split_last() else {
        return Err(TomlError::new(line, "empty array table header"));
    };
    let mut current = root;
    for segment in parents {
        let entry = current
            .entry(segment.clone())
            .or_insert_with(|| TomlValue::Table(BTreeMap::new()));
        current = match entry {
            TomlValue::Table(map) => map,
            TomlValue::Array(items) => match items.last_mut() {
                Some(TomlValue::Table(map)) => map,
                _ => return Err(TomlError::new(line, format!("'{segment}' is not a table"))),
            },
            _ => return Err(TomlError::new(line, format!("'{segment}' is not a table"))),
        };
    }
    let entry = current
        .entry(last.clone())
        .or_insert_with(|| TomlValue::Array(Vec::new()));
    match entry {
        TomlValue::Array(items) => {
            items.push(TomlValue::Table(BTreeMap::new()));
            Ok(())
        }
        _ => Err(TomlError::new(
            line,
            format!("'{last}' is not an array of tables"),
        )),
    }
}

fn resolve_active_table_mut<'a>(
    root: &'a mut BTreeMap<String, TomlValue>,
    path: &[String],
    line: usize,
) -> Result<&'a mut BTreeMap<String, TomlValue>, TomlError> {
    let mut current = root;
    for segment in path {
        let entry = current
            .get_mut(segment)
            .ok_or_else(|| TomlError::new(line, format!("missing table '{segment}'")))?;
        current = match entry {
            TomlValue::Table(map) => map,
            TomlValue::Array(items) => match items.last_mut() {
                Some(TomlValue::Table(map)) => map,
                _ => return Err(TomlError::new(line, format!("'{segment}' is not a table"))),
            },
            _ => return Err(TomlError::new(line, format!("'{segment}' is not a table"))),
        };
    }
    Ok(current)
}

fn insert_dotted(
    table: &mut BTreeMap<String, TomlValue>,
    path: &[String],
    value: TomlValue,
    line: usize,
) -> Result<(), TomlError> {
    let Some((last, parents)) = path.split_last() else {
        return Err(TomlError::new(line, "empty key path"));
    };
    let mut current = table;
    for segment in parents {
        let entry = current
            .entry(segment.clone())
            .or_insert_with(|| TomlValue::Table(BTreeMap::new()));
        current = match entry {
            TomlValue::Table(map) => map,
            _ => return Err(TomlError::new(line, format!("'{segment}' is not a table"))),
        };
    }
    if current.contains_key(last) {
        return Err(TomlError::new(line, format!("duplicate key '{last}'")));
    }
    current.insert(last.clone(), value);
    Ok(())
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_toml(input: &str) -> Result<BTreeMap<String, TomlValue>, TomlError> {
    Parser::new(input).parse_document()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{
        TomlError, TomlValue, ensure_array_table, ensure_table, escape_toml_string, format_float,
        format_toml_key, format_toml_value, insert_dotted, parse_toml, resolve_active_table_mut,
    };

    #[test]
    fn parses_tables_arrays_of_tables_primitives_and_inline_tables() {
        let doc = r#"
# header comment
title = "ratchet\n\t\r\"\\\b\f\u0041\U00000042"
literal = 'raw\path'
multi = """
line1
\tline2"""
multi_lit = '''
lit1
lit2'''
multi_crlf = """
ok"""
flag = true
off = false
count = 1_000
neg = -42
ratio = 99.5
exp = 1e2
list = [
  "a",
  "b",
]
empty_list = []
inline = { a = 1, "b.c" = { d = true } }
empty_inline = {}
dotted.key = "val"

[project]
name = "demo"

[a.b]
x = 1

[[gate]]
name = "lint"
paths = ["src/**"]

[[gate]]
name = "test"
[gate.meta]
fast = true
"#;
        let parsed = parse_toml(doc);
        assert!(parsed.is_ok());
        let root = parsed.unwrap_or_default();
        assert_eq!(
            root.get("title").and_then(TomlValue::as_str),
            Some("ratchet\n\t\r\"\\\u{0008}\u{000C}AB")
        );
        assert_eq!(
            root.get("literal").and_then(TomlValue::as_str),
            Some("raw\\path")
        );
        assert_eq!(
            root.get("multi").and_then(TomlValue::as_str),
            Some("line1\n\tline2")
        );
        assert_eq!(
            root.get("multi_lit").and_then(TomlValue::as_str),
            Some("lit1\nlit2")
        );
        assert_eq!(root.get("flag").and_then(TomlValue::as_bool), Some(true));
        assert_eq!(root.get("off").and_then(TomlValue::as_bool), Some(false));
        assert_eq!(root.get("count").and_then(TomlValue::as_i64), Some(1000));
        assert_eq!(root.get("neg").and_then(TomlValue::as_i64), Some(-42));
        assert_eq!(root.get("count").and_then(TomlValue::as_f64), Some(1000.0));
        assert_eq!(root.get("ratio").and_then(TomlValue::as_f64), Some(99.5));
        assert_eq!(root.get("exp").and_then(TomlValue::as_f64), Some(100.0));
        assert_eq!(
            root.get("list").and_then(TomlValue::as_string_list),
            Some(vec![String::from("a"), String::from("b")])
        );
        assert_eq!(
            root.get("inline")
                .and_then(|v| v.get("b.c"))
                .and_then(|v| v.get("d"))
                .and_then(TomlValue::as_bool),
            Some(true)
        );
        let gates = root
            .get("gate")
            .and_then(TomlValue::as_array)
            .unwrap_or(&[]);
        assert_eq!(gates.len(), 2);
        assert_eq!(
            gates[1]
                .get("meta")
                .and_then(|v| v.get("fast"))
                .and_then(TomlValue::as_bool),
            Some(true)
        );
    }

    #[test]
    fn handles_crlf_and_value_accessors_and_formatting() {
        let parsed =
            parse_toml("a = \"x\"\r\nb = \"\"\"\r\nhi\"\"\"\r\nc = '''\r\nlo'''\r'lit' = 1");
        assert!(parsed.is_ok());
        let root = parsed.unwrap_or_default();
        assert_eq!(root.get("b").and_then(TomlValue::as_str), Some("hi"));
        assert_eq!(root.get("c").and_then(TomlValue::as_str), Some("lo"));
        assert_eq!(root.get("lit").and_then(TomlValue::as_i64), Some(1));

        assert_eq!(TomlValue::Int(1).as_str(), None);
        assert_eq!(TomlValue::Bool(true).as_i64(), None);
        assert_eq!(TomlValue::Bool(true).as_f64(), None);
        assert_eq!(TomlValue::Int(1).as_bool(), None);
        assert_eq!(TomlValue::Int(1).as_array(), None);
        assert_eq!(TomlValue::Int(1).as_table(), None);
        assert_eq!(TomlValue::Int(1).get("x"), None);
        assert_eq!(
            TomlValue::Array(vec![TomlValue::Int(1)]).as_string_list(),
            None
        );

        assert_eq!(
            escape_toml_string("a\"\\b\n\r\t\u{0001}"),
            "\"a\\\"\\\\b\\n\\r\\t\\u0001\""
        );
        assert_eq!(format_toml_key("simple-key_1"), "simple-key_1");
        assert_eq!(format_toml_key("a.b"), "\"a.b\"");
        assert_eq!(format_float(10.0), "10.0");
        assert_eq!(format_float(10.5), "10.5");

        let mut map = BTreeMap::new();
        map.insert(String::from("k"), TomlValue::Bool(false));
        assert_eq!(
            format_toml_value(&TomlValue::Str(String::from("s"))),
            "\"s\""
        );
        assert_eq!(format_toml_value(&TomlValue::Int(7)), "7");
        assert_eq!(format_toml_value(&TomlValue::Float(2.0)), "2.0");
        assert_eq!(format_toml_value(&TomlValue::Bool(true)), "true");
        assert_eq!(
            format_toml_value(&TomlValue::Array(vec![
                TomlValue::Int(1),
                TomlValue::Int(2)
            ])),
            "[1, 2]"
        );
        assert_eq!(format_toml_value(&TomlValue::Table(map)), "{ k = false }");
    }

    #[test]
    fn reports_errors_with_line_numbers() {
        let cases = [
            "[unclosed\n",
            "[[unclosed]\n",
            "key\n",
            "a = 1 extra\n",
            "a = \n",
            "a = @\n",
            "a = tru\n",
            "a = fals\n",
            "a = \"unterminated\n",
            "a = \"unterminated",
            "a = \"\"\"unterminated",
            "a = 'unterminated\n",
            "a = 'unterminated",
            "a = '''unterminated",
            "a = \"\\",
            "a = \"\\q\"",
            "a = \"\\u12\"",
            "a = \"\\uZZZZ\"",
            "a = \"\\UD8000000\"",
            "a = [1 2]\n",
            "a = { k 1 }\n",
            "a = { k = 1 x }\n",
            "a = 1..2\n",
            "a = --1\n",
            "a = 1\na = 2\n",
            "a = 1\n[a]\nb = 2\n",
            "a = [1]\n[a.b]\nc = 2\n",
            "a = 1\n[[a]]\nb = 2\n",
            "a = 1\n[[a.b]]\nc = 2\n",
            "a = [1]\n[[a.b]]\nc = 2\n",
            "a = 1\na.b = 2\n",
            "= 1\n",
            "a. = 1\n",
            "[",
            "a = \"\"\"hi\n",
        ];
        for src in cases {
            let err = parse_toml(src).err();
            assert!(err.is_some(), "expected error for: {src:?}");
            let msg = err.map_or_default(|e| format!("{}:{}", e.line, e));
            assert!(msg.contains("line "));
        }

        let mut root = BTreeMap::new();
        assert_eq!(
            ensure_array_table(&mut root, &[], 1),
            Err(TomlError::new(1, "empty array table header"))
        );
        assert_eq!(
            insert_dotted(&mut root, &[], TomlValue::Int(1), 1),
            Err(TomlError::new(1, "empty key path"))
        );
        assert!(resolve_active_table_mut(&mut root, &[String::from("missing")], 2).is_err());
        root.insert(String::from("num"), TomlValue::Int(1));
        assert!(resolve_active_table_mut(&mut root, &[String::from("num")], 3).is_err());
        root.insert(
            String::from("arr"),
            TomlValue::Array(vec![TomlValue::Int(1)]),
        );
        assert!(resolve_active_table_mut(&mut root, &[String::from("arr")], 4).is_err());
        assert!(ensure_table(&mut root, &[String::from("arr")], 5).is_err());
    }

    #[test]
    fn nested_array_of_tables_works_for_architecture_parts() {
        let src = r#"
[architecture]
layers = ["core", "adapters"]

[[architecture.part]]
name = "core"
paths = ["src/core/**"]
depends_on = []
layer = "core"

[[architecture.part]]
name = "api"
paths = ["src/api/**"]
depends_on = ["core"]
layer = "adapters"

[[outer]]
name = "o1"
[[outer.inner]]
name = "i1"
"#;
        let parsed = parse_toml(src);
        assert!(parsed.is_ok());
        let root = parsed.unwrap_or_default();
        let parts = root
            .get("architecture")
            .and_then(|v| v.get("part"))
            .and_then(TomlValue::as_array)
            .unwrap_or(&[]);
        assert_eq!(parts.len(), 2);
        assert_eq!(
            parts[1].get("name").and_then(TomlValue::as_str),
            Some("api")
        );
    }
}
