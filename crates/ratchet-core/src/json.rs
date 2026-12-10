use std::fmt::{self, Write as _};

const MAX_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonError {
    UnexpectedEof,
    UnexpectedChar(char, usize),
    InvalidEscape(usize),
    InvalidNumber(usize),
    TrailingData(usize),
    DepthLimit,
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => write!(f, "unexpected end of JSON input"),
            Self::UnexpectedChar(ch, pos) => write!(f, "unexpected character '{ch}' at byte {pos}"),
            Self::InvalidEscape(pos) => write!(f, "invalid escape sequence at byte {pos}"),
            Self::InvalidNumber(pos) => write!(f, "invalid number at byte {pos}"),
            Self::TrailingData(pos) => write!(f, "trailing data at byte {pos}"),
            Self::DepthLimit => write!(f, "JSON nesting depth exceeded"),
        }
    }
}

impl std::error::Error for JsonError {}

#[must_use]
pub fn escape_json_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    U64(u64),
    I64(i64),
    Float(String),
    Str(String),
    Array(Vec<Self>),
    Object(Vec<(String, Self)>),
}

impl JsonValue {
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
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
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::U64(n) => Some(*n),
            Self::I64(n) => u64::try_from(*n).ok(),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::I64(n) => Some(*n),
            Self::U64(n) => i64::try_from(*n).ok(),
            _ => None,
        }
    }

    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::U64(n) => Some(*n as f64),
            Self::I64(n) => Some(*n as f64),
            Self::Float(s) => s.parse::<f64>().ok(),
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
    pub fn as_object(&self) -> Option<&[(String, Self)]> {
        match self {
            Self::Object(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Self> {
        let entries = self.as_object()?;
        entries
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, value)| value)
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    fn write_json(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Self::U64(value) => {
                let _ = write!(out, "{value}");
            }
            Self::I64(value) => {
                let _ = write!(out, "{value}");
            }
            Self::Float(raw) => out.push_str(raw),
            Self::Str(value) => out.push_str(&escape_json_string(value)),
            Self::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    item.write_json(out);
                }
                out.push(']');
            }
            Self::Object(entries) => {
                out.push('{');
                for (index, (key, value)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push_str(&escape_json_string(key));
                    out.push(':');
                    value.write_json(out);
                }
                out.push('}');
            }
        }
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    src: &'a str,
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    const fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            src,
            pos: 0,
            depth: 0,
        }
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next_char(&self) -> char {
        self.src[self.pos..].chars().next().unwrap_or('\0')
    }

    fn parse_value(&mut self) -> Result<JsonValue, JsonError> {
        self.skip_ws();
        let byte = self.peek().ok_or(JsonError::UnexpectedEof)?;
        match byte {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonValue::Str),
            b't' => self.parse_literal("true", JsonValue::Bool(true)),
            b'f' => self.parse_literal("false", JsonValue::Bool(false)),
            b'n' => self.parse_literal("null", JsonValue::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(JsonError::UnexpectedChar(self.next_char(), self.pos)),
        }
    }

    fn parse_literal(&mut self, expected: &str, value: JsonValue) -> Result<JsonValue, JsonError> {
        if self.src[self.pos..].starts_with(expected) {
            self.pos += expected.len();
            Ok(value)
        } else {
            Err(JsonError::UnexpectedChar(self.next_char(), self.pos))
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, JsonError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(JsonError::DepthLimit);
        }
        self.pos += 1;
        self.skip_ws();
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonValue::Object(entries));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                let err = self.peek().map_or(JsonError::UnexpectedEof, |_| {
                    JsonError::UnexpectedChar(self.next_char(), self.pos)
                });
                return Err(err);
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                let err = self.peek().map_or(JsonError::UnexpectedEof, |_| {
                    JsonError::UnexpectedChar(self.next_char(), self.pos)
                });
                return Err(err);
            }
            self.pos += 1;
            let value = self.parse_value()?;
            entries.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonValue::Object(entries));
                }
                Some(_) => return Err(JsonError::UnexpectedChar(self.next_char(), self.pos)),
                None => return Err(JsonError::UnexpectedEof),
            }
        }
    }

    fn parse_array(&mut self) -> Result<JsonValue, JsonError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(JsonError::DepthLimit);
        }
        self.pos += 1;
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            let value = self.parse_value()?;
            items.push(value);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonValue::Array(items));
                }
                Some(_) => return Err(JsonError::UnexpectedChar(self.next_char(), self.pos)),
                None => return Err(JsonError::UnexpectedEof),
            }
        }
    }

    fn parse_hex4(&mut self, start: usize) -> Result<u16, JsonError> {
        let slice = self
            .src
            .get(self.pos..self.pos + 4)
            .ok_or(JsonError::InvalidEscape(start))?;
        let code = u16::from_str_radix(slice, 16).map_err(|_| JsonError::InvalidEscape(start))?;
        self.pos += 4;
        Ok(code)
    }

    fn parse_string(&mut self) -> Result<String, JsonError> {
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let byte = self.bytes[self.pos];
            if byte == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if byte == b'\\' {
                let esc_pos = self.pos;
                self.pos += 1;
                let esc = self.peek().ok_or(JsonError::UnexpectedEof)?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let first = self.parse_hex4(esc_pos)?;
                        let ch = if (0xD800..=0xDBFF).contains(&first) {
                            if self.src.get(self.pos..self.pos + 2) != Some("\\u") {
                                return Err(JsonError::InvalidEscape(esc_pos));
                            }
                            self.pos += 2;
                            let second = self.parse_hex4(esc_pos)?;
                            if !(0xDC00..=0xDFFF).contains(&second) {
                                return Err(JsonError::InvalidEscape(esc_pos));
                            }
                            let combined = 0x10000
                                + ((u32::from(first - 0xD800) << 10) | u32::from(second - 0xDC00));
                            char::from_u32(combined).ok_or(JsonError::InvalidEscape(esc_pos))?
                        } else {
                            char::from_u32(u32::from(first))
                                .ok_or(JsonError::InvalidEscape(esc_pos))?
                        };
                        out.push(ch);
                    }
                    _ => return Err(JsonError::InvalidEscape(esc_pos)),
                }
            } else if byte < 0x20 {
                return Err(JsonError::UnexpectedChar(char::from(byte), self.pos));
            } else {
                let ch = self.next_char();
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err(JsonError::UnexpectedEof)
    }

    fn parse_number(&mut self) -> Result<JsonValue, JsonError> {
        let start = self.pos;
        let negative = if self.peek() == Some(b'-') {
            self.pos += 1;
            true
        } else {
            false
        };
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(JsonError::InvalidNumber(start)),
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(JsonError::InvalidNumber(start));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(JsonError::InvalidNumber(start));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let raw = &self.src[start..self.pos];
        if is_float {
            Ok(JsonValue::Float(String::from(raw)))
        } else if negative {
            raw.parse::<i64>()
                .map(JsonValue::I64)
                .map_err(|_| JsonError::InvalidNumber(start))
        } else {
            raw.parse::<u64>()
                .map(JsonValue::U64)
                .map_err(|_| JsonError::InvalidNumber(start))
        }
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_json(input: &str) -> Result<JsonValue, JsonError> {
    let mut parser = Parser::new(input);
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos < parser.bytes.len() {
        return Err(JsonError::TrailingData(parser.pos));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::{JsonError, JsonValue, escape_json_string, parse_json};

    #[test]
    fn json_escaping_covers_all_special_and_control_characters() {
        assert_eq!(escape_json_string("plain"), "\"plain\"");
        assert_eq!(
            escape_json_string("a\"b\\c\u{0008}\u{000C}\n\r\t\u{0001}"),
            "\"a\\\"b\\\\c\\b\\f\\n\\r\\t\\u0001\""
        );
    }

    #[test]
    fn json_value_renders_and_queries_all_variants() {
        let obj = JsonValue::Object(vec![
            (String::from("null_v"), JsonValue::Null),
            (String::from("yes"), JsonValue::Bool(true)),
            (String::from("no"), JsonValue::Bool(false)),
            (String::from("num"), JsonValue::U64(42)),
            (String::from("neg"), JsonValue::I64(-7)),
            (String::from("flt"), JsonValue::Float(String::from("1.5"))),
            (String::from("text"), JsonValue::Str(String::from("hi\n"))),
            (
                String::from("arr"),
                JsonValue::Array(vec![JsonValue::U64(1), JsonValue::Str(String::from("two"))]),
            ),
        ]);
        assert_eq!(
            obj.to_json(),
            "{\"null_v\":null,\"yes\":true,\"no\":false,\"num\":42,\"neg\":-7,\"flt\":1.5,\"text\":\"hi\\n\",\"arr\":[1,\"two\"]}"
        );
        assert_eq!(obj.get("yes").and_then(JsonValue::as_bool), Some(true));
        assert_eq!(obj.get("null_v").and_then(JsonValue::as_bool), None);
        assert_eq!(obj.get("text").and_then(JsonValue::as_str), Some("hi\n"));
        assert_eq!(obj.get("yes").and_then(JsonValue::as_str), None);
        assert_eq!(obj.get("num").and_then(JsonValue::as_u64), Some(42));
        assert_eq!(obj.get("neg").and_then(JsonValue::as_u64), None);
        assert_eq!(obj.get("text").and_then(JsonValue::as_u64), None);
        assert_eq!(obj.get("neg").and_then(JsonValue::as_i64), Some(-7));
        assert_eq!(obj.get("num").and_then(JsonValue::as_i64), Some(42));
        assert_eq!(obj.get("text").and_then(JsonValue::as_i64), None);
        assert_eq!(obj.get("num").and_then(JsonValue::as_f64), Some(42.0));
        assert_eq!(obj.get("neg").and_then(JsonValue::as_f64), Some(-7.0));
        assert_eq!(obj.get("flt").and_then(JsonValue::as_f64), Some(1.5));
        assert_eq!(obj.get("text").and_then(JsonValue::as_f64), None);
        assert_eq!(
            obj.get("arr").and_then(JsonValue::as_array).map(<[_]>::len),
            Some(2)
        );
        assert_eq!(obj.get("num").and_then(JsonValue::as_array), None);
        assert!(obj.as_object().is_some());
        assert!(JsonValue::Null.as_object().is_none());
        assert!(JsonValue::Null.get("x").is_none());
    }

    #[test]
    fn parse_json_handles_all_valid_constructs() -> Result<(), Box<dyn std::error::Error>> {
        let text = " \n\t{ \"a\": true, \"b\": false, \"c\": null, \"d\": 0, \"e\": 123, \"f\": -45, \"g\": 3.14e+2, \"h\": -0.5E-1, \"i\": [], \"j\": {}, \"k\": [1, \"\\\"\\\\\\/\\b\\f\\n\\r\\t\\u0041\\uD83D\\uDE00\", \"caf\\u00e9\", \"π\"] } ";
        let val = parse_json(text)?;
        assert_eq!(val.get("a").and_then(JsonValue::as_bool), Some(true));
        assert_eq!(val.get("b").and_then(JsonValue::as_bool), Some(false));
        assert_eq!(val.get("c"), Some(&JsonValue::Null));
        assert_eq!(val.get("d").and_then(JsonValue::as_u64), Some(0));
        assert_eq!(val.get("e").and_then(JsonValue::as_u64), Some(123));
        assert_eq!(val.get("f").and_then(JsonValue::as_i64), Some(-45));
        assert_eq!(
            val.get("g"),
            Some(&JsonValue::Float(String::from("3.14e+2")))
        );
        assert_eq!(
            val.get("h"),
            Some(&JsonValue::Float(String::from("-0.5E-1")))
        );
        assert_eq!(val.get("i"), Some(&JsonValue::Array(vec![])));
        assert_eq!(val.get("j"), Some(&JsonValue::Object(vec![])));
        let arr = val.get("k").and_then(JsonValue::as_array).ok_or("no k")?;
        assert_eq!(arr[1].as_str(), Some("\"\\/\u{0008}\u{000C}\n\r\tA😀"));
        assert_eq!(arr[2].as_str(), Some("café"));
        assert_eq!(arr[3].as_str(), Some("π"));
        Ok(())
    }

    #[test]
    fn parse_json_rejects_malformed_inputs_and_formats_errors() {
        let cases: Vec<(&str, JsonError)> = vec![
            ("", JsonError::UnexpectedEof),
            ("x", JsonError::UnexpectedChar('x', 0)),
            ("tru", JsonError::UnexpectedChar('t', 0)),
            ("fals", JsonError::UnexpectedChar('f', 0)),
            ("nul", JsonError::UnexpectedChar('n', 0)),
            ("123 extra", JsonError::TrailingData(4)),
            ("{", JsonError::UnexpectedEof),
            ("{1}", JsonError::UnexpectedChar('1', 1)),
            ("{\"unterminated", JsonError::UnexpectedEof),
            ("{\"a\"", JsonError::UnexpectedEof),
            ("{\"a\" 1}", JsonError::UnexpectedChar('1', 5)),
            ("{\"a\":1", JsonError::UnexpectedEof),
            ("{\"a\":1 x}", JsonError::UnexpectedChar('x', 7)),
            ("[1", JsonError::UnexpectedEof),
            ("[1 x]", JsonError::UnexpectedChar('x', 3)),
            ("\"unterminated", JsonError::UnexpectedEof),
            ("\"\\", JsonError::UnexpectedEof),
            ("\"\\q\"", JsonError::InvalidEscape(1)),
            ("\"\\u12\"", JsonError::InvalidEscape(1)),
            ("\"\\uZZZZ\"", JsonError::InvalidEscape(1)),
            ("\"\\uD83D\"", JsonError::InvalidEscape(1)),
            ("\"\\uD83D\\u0041\"", JsonError::InvalidEscape(1)),
            ("\"\\uD83D\\uZZZZ\"", JsonError::InvalidEscape(1)),
            ("\"\\uDC00\"", JsonError::InvalidEscape(1)),
            ("\"\n\"", JsonError::UnexpectedChar('\n', 1)),
            ("-", JsonError::InvalidNumber(0)),
            ("1.", JsonError::InvalidNumber(0)),
            ("1e", JsonError::InvalidNumber(0)),
            (
                "999999999999999999999999999999",
                JsonError::InvalidNumber(0),
            ),
            (
                "-999999999999999999999999999999",
                JsonError::InvalidNumber(0),
            ),
        ];
        for (input, expected) in cases {
            let result = parse_json(input);
            assert_eq!(result, Err(expected.clone()), "input={input:?}");
            assert_ne!(expected.to_string(), "");
        }

        let deep_arr = "[".repeat(70) + &"]".repeat(70);
        assert_eq!(parse_json(&deep_arr), Err(JsonError::DepthLimit));
        assert_ne!(JsonError::DepthLimit.to_string(), "");

        let deep_obj = "{\"a\":".repeat(70) + "1" + &"}".repeat(70);
        assert_eq!(parse_json(&deep_obj), Err(JsonError::DepthLimit));
    }
}
