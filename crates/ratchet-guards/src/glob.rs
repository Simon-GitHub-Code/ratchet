#[must_use]
pub fn normalize_posix(raw: &str) -> String {
    let leading_slash = raw.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for segment in raw.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        parts.push(segment);
    }
    if parts.is_empty() {
        return if leading_slash {
            String::from("/")
        } else {
            String::new()
        };
    }
    let joined = parts.join("/");
    if leading_slash {
        format!("/{joined}")
    } else {
        joined
    }
}

fn match_char_class(class: &[char], ch: char) -> bool {
    let (negated, body) = match class.first() {
        Some('!' | '^') => (true, &class[1..]),
        _ => (false, class),
    };
    let mut matched = false;
    let mut i = 0;
    while i < body.len() {
        if i + 2 < body.len() && body[i + 1] == '-' {
            if ch >= body[i] && ch <= body[i + 2] {
                matched = true;
            }
            i += 3;
        } else {
            if ch == body[i] {
                matched = true;
            }
            i += 1;
        }
    }
    if negated { !matched } else { matched }
}

fn match_segment_chars(pat: &[char], txt: &[char]) -> bool {
    let mut p = 0;
    let mut t = 0;
    let mut star_p: Option<usize> = None;
    let mut star_t = 0;
    while t < txt.len() {
        if p < pat.len() && pat[p] == '*' {
            while p < pat.len() && pat[p] == '*' {
                p += 1;
            }
            star_p = Some(p);
            star_t = t;
        } else if p < pat.len() && pat[p] == '?' {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == '[' {
            if let Some(rel_end) = pat[p + 1..].iter().position(|&c| c == ']') {
                let end = p + 1 + rel_end;
                if match_char_class(&pat[p + 1..end], txt[t]) {
                    p = end + 1;
                    t += 1;
                } else if let Some(sp) = star_p {
                    star_t += 1;
                    t = star_t;
                    p = sp;
                } else {
                    return false;
                }
            } else if txt[t] == '[' {
                p += 1;
                t += 1;
            } else if let Some(sp) = star_p {
                star_t += 1;
                t = star_t;
                p = sp;
            } else {
                return false;
            }
        } else if p < pat.len() && pat[p] == txt[t] {
            p += 1;
            t += 1;
        } else if let Some(sp) = star_p {
            star_t += 1;
            t = star_t;
            p = sp;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == '*' {
        p += 1;
    }
    p == pat.len()
}

fn match_segment(pattern: &str, text: &str) -> bool {
    if pattern == "*" {
        return !text.is_empty();
    }
    let pat_chars: Vec<char> = pattern.chars().collect();
    let txt_chars: Vec<char> = text.chars().collect();
    match_segment_chars(&pat_chars, &txt_chars)
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    if pat.is_empty() {
        return path.is_empty();
    }
    if pat[0] == "**" {
        if pat.len() == 1 {
            return true;
        }
        for i in 0..=path.len() {
            if match_segments(&pat[1..], &path[i..]) {
                return true;
            }
        }
        return false;
    }
    if path.is_empty() {
        return false;
    }
    match_segment(pat[0], path[0]) && match_segments(&pat[1..], &path[1..])
}

#[must_use]
pub fn glob_match(path: &str, pattern: &str) -> bool {
    let norm_path = normalize_posix(path);
    let norm_pat = normalize_posix(pattern);
    if norm_pat.is_empty() {
        return norm_path.is_empty();
    }
    let pattern_parts: Vec<&str> = norm_pat.split('/').collect();
    let target_parts: Vec<&str> = if norm_path.is_empty() {
        Vec::new()
    } else {
        norm_path.split('/').collect()
    };
    match_segments(&pattern_parts, &target_parts)
}

#[cfg(test)]
mod tests {
    use super::{glob_match, normalize_posix};

    #[test]
    fn normalize_posix_cleans_paths() {
        assert_eq!(normalize_posix("."), "");
        assert_eq!(normalize_posix("./a//b/"), "a/b");
        assert_eq!(normalize_posix("/"), "/");
        assert_eq!(normalize_posix("/a/./b/"), "/a/b");
    }

    #[test]
    fn glob_match_supports_wildcards_double_star_and_char_classes() {
        assert!(glob_match("", ""));
        assert!(!glob_match("a", ""));
        assert!(glob_match("quality/thresholds.toml", "quality/**"));
        assert!(glob_match("quality/a/b/c.toml", "quality/**"));
        assert!(!glob_match("other/thresholds.toml", "quality/**"));
        assert!(glob_match("a/b/c.py", "**/c.py"));
        assert!(glob_match("c.py", "**/c.py"));
        assert!(!glob_match("a/b/d.py", "**/c.py"));
        assert!(glob_match("a/x.py", "a/*.py"));
        assert!(!glob_match("a/b/x.py", "a/*.py"));
        assert!(glob_match("a/b", "a/*"));
        assert!(glob_match("file1.txt", "file?.txt"));
        assert!(!glob_match("file12.txt", "file?.txt"));
        assert!(glob_match("file3.txt", "file[0-9].txt"));
        assert!(!glob_match("filea.txt", "file[0-9].txt"));
        assert!(glob_match("filea.txt", "file[!0-9].txt"));
        assert!(!glob_match("file3.txt", "file[!0-9].txt"));
        assert!(glob_match("ab1c", "*[0-9]c"));
        assert!(!glob_match("abxc", "*[0-9]c"));
        assert!(glob_match("abc", "a*c"));
        assert!(!glob_match("abd", "a*c"));
        assert!(glob_match("a[b", "a[b"));
        assert!(!glob_match("axb", "a[b"));
        assert!(glob_match("x", "x*"));
        assert!(!glob_match("", "a/b"));
        assert!(glob_match("a1", "a[12]"));
        assert!(!glob_match("a3", "a[12]"));
        assert!(glob_match("a[b", "*[b"));
    }
}
