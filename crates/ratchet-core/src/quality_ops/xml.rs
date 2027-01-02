use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XmlEvent {
    Start {
        name: String,
        attrs: BTreeMap<String, String>,
    },
    End(String),
    Text(String),
}

pub(super) fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        if let Some(semi) = rest.find(';') {
            let entity = &rest[1..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &rest[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &rest[1..];
    }
    out.push_str(rest);
    out
}

pub(super) fn parse_xml_attrs(raw: &str) -> Result<BTreeMap<String, String>, String> {
    let mut attrs = BTreeMap::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = raw[start..i].trim();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            return Err(format!("expected '=' after attribute '{name}'"));
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || !matches!(bytes[i], b'"' | b'\'') {
            return Err(format!("expected quoted value for attribute '{name}'"));
        }
        let quote = bytes[i];
        i += 1;
        let vstart = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            return Err(format!("unterminated attribute value for '{name}'"));
        }
        attrs.insert(name.to_owned(), decode_xml_entities(&raw[vstart..i]));
        i += 1;
    }
    Ok(attrs)
}

pub(super) fn find_tag_end(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut quote = None;
    for (i, &b) in bytes.iter().enumerate().skip(start) {
        if quote == Some(b) {
            quote = None;
        } else if quote.is_none() && matches!(b, b'"' | b'\'') {
            quote = Some(b);
        } else if quote.is_none() && b == b'>' {
            return Some(i);
        }
    }
    None
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_xml_events(input: &str) -> Result<Vec<XmlEvent>, String> {
    let mut events = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut saw_root = false;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if let Some(rest) = input[i..].strip_prefix("<!--") {
                let end = rest.find("-->").ok_or("unterminated XML comment")?;
                i += 4 + end + 3;
                continue;
            }
            if let Some(rest) = input[i..].strip_prefix("<![CDATA[") {
                let end = rest.find("]]>").ok_or("unterminated CDATA section")?;
                events.push(XmlEvent::Text(rest[..end].to_owned()));
                i += 9 + end + 3;
                continue;
            }
            if let Some(rest) = input[i..].strip_prefix("<?") {
                let end = rest.find("?>").ok_or("unterminated XML PI")?;
                i += 2 + end + 2;
                continue;
            }
            let end_idx = find_tag_end(input, i + 1).ok_or("unterminated XML tag")?;
            let raw_tag = input[i + 1..end_idx].trim();
            if raw_tag.starts_with('!') {
                i = end_idx + 1;
                continue;
            }
            if let Some(closing) = raw_tag.strip_prefix('/') {
                let name = closing.trim();
                let expected = stack
                    .pop()
                    .ok_or_else(|| format!("unexpected closing tag </{name}>"))?;
                if expected != name {
                    return Err(format!("mismatched closing tag </{name}> for <{expected}>"));
                }
                events.push(XmlEvent::End(name.to_owned()));
            } else {
                let (body, self_closing) = raw_tag
                    .strip_suffix('/')
                    .map_or((raw_tag, false), |s| (s.trim_end(), true));
                let split_at = body.find(char::is_whitespace).unwrap_or(body.len());
                let name = body[..split_at].trim();
                if name.is_empty() {
                    return Err(String::from("missing XML tag name"));
                }
                let attrs = parse_xml_attrs(&body[split_at..])?;
                saw_root = true;
                events.push(XmlEvent::Start {
                    name: name.to_owned(),
                    attrs,
                });
                if self_closing {
                    events.push(XmlEvent::End(name.to_owned()));
                } else {
                    stack.push(name.to_owned());
                }
            }
            i = end_idx + 1;
        } else {
            let next_lt = input[i..].find('<').map_or(bytes.len(), |r| i + r);
            events.push(XmlEvent::Text(decode_xml_entities(&input[i..next_lt])));
            i = next_lt;
        }
    }
    if let Some(unclosed) = stack.last() {
        return Err(format!("unclosed XML tag <{unclosed}>"));
    }
    if !saw_root {
        return Err(String::from("empty XML document"));
    }
    Ok(events)
}
