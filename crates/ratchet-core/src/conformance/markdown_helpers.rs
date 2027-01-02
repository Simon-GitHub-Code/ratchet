use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

pub(super) fn parse_bullets(section: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in section.lines() {
        if let Some(rest) = line.strip_prefix("- ")
            && let Some((k, v)) = rest.split_once(':')
        {
            map.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    map
}

pub(super) fn extract_ticked(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else {
            break;
        };
        let item = after[..end].trim();
        if !item.is_empty() {
            out.push(item.to_owned());
        }
        rest = &after[end + 1..];
    }
    out
}

pub(super) fn parse_application_types(binding: &str) -> Option<Vec<String>> {
    for line in binding.lines() {
        if let Some(rest) = line.strip_prefix("- Application types:") {
            let items: Vec<String> = rest
                .split(',')
                .map(|s| s.trim().trim_matches('`').trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            return Some(items);
        }
    }
    None
}

pub(super) fn numbered_adr_ids(root: &Path) -> BTreeSet<u32> {
    let mut ids = BTreeSet::new();
    let Ok(entries) = fs::read_dir(root.join("docs/adr")) else {
        return ids;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if s.len() >= 5
            && s.ends_with(".md")
            && s.as_bytes()[4] == b'-'
            && let Ok(num) = s[..4].parse::<u32>()
        {
            ids.insert(num);
        }
    }
    ids
}

pub(super) fn extract_adr_numbers(text: &str) -> Vec<u32> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 7 <= bytes.len() {
        if &bytes[i..i + 3] == b"ADR" && (bytes[i + 3] == b' ' || bytes[i + 3] == b'-') {
            let digits = &text[i + 4..];
            if digits.len() >= 4
                && digits.as_bytes()[..4].iter().all(u8::is_ascii_digit)
                && let Ok(num) = digits[..4].parse::<u32>()
            {
                out.push(num);
                i += 8;
                continue;
            }
        }
        i += 1;
    }
    out
}
