#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimpleCommand {
    pub words: Vec<String>,
    pub redirects: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedScript {
    pub commands: Vec<SimpleCommand>,
    pub nested: Vec<String>,
    pub unclosed: bool,
}

fn is_redir_fd(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit())
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn parse_shell(input: &str) -> ParsedScript {
    let bytes = input.as_bytes();
    let mut pos = 0;
    let mut commands: Vec<SimpleCommand> = Vec::new();
    let mut nested: Vec<String> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut redirects: Vec<String> = Vec::new();
    let mut expect_redir = false;
    let mut unclosed = false;

    let flush_cmd = |words_vec: &mut Vec<String>,
                     redirs_vec: &mut Vec<String>,
                     out: &mut Vec<SimpleCommand>| {
        if !words_vec.is_empty() || !redirs_vec.is_empty() {
            out.push(SimpleCommand {
                words: std::mem::take(words_vec),
                redirects: std::mem::take(redirs_vec),
            });
        }
    };

    while pos < bytes.len() {
        let b = bytes[pos];
        if matches!(b, b' ' | b'\t' | b'\r') {
            pos += 1;
            continue;
        }
        if b == b'#' {
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        if matches!(b, b'\n' | b';') {
            flush_cmd(&mut words, &mut redirects, &mut commands);
            expect_redir = false;
            pos += 1;
            continue;
        }
        if b == b'|' {
            flush_cmd(&mut words, &mut redirects, &mut commands);
            expect_redir = false;
            pos += if bytes.get(pos + 1).is_some_and(|&n| n == b'|' || n == b'&') {
                2
            } else {
                1
            };
            continue;
        }
        if b == b'&' {
            if bytes.get(pos + 1) == Some(&b'>') {
                pos += if bytes.get(pos + 2) == Some(&b'>') {
                    3
                } else {
                    2
                };
                expect_redir = true;
                continue;
            }
            flush_cmd(&mut words, &mut redirects, &mut commands);
            expect_redir = false;
            pos += if bytes.get(pos + 1) == Some(&b'&') {
                2
            } else {
                1
            };
            continue;
        }
        if b == b'>' {
            if bytes.get(pos + 1) == Some(&b'&') {
                pos += 2;
                while pos < bytes.len()
                    && !matches!(bytes[pos], b' ' | b'\t' | b'\n' | b';' | b'|' | b'&')
                {
                    pos += 1;
                }
                continue;
            }
            pos += if bytes.get(pos + 1).is_some_and(|&n| n == b'>' || n == b'|') {
                2
            } else {
                1
            };
            expect_redir = true;
            continue;
        }
        if b == b'<' {
            pos += if bytes.get(pos + 1) == Some(&b'<') {
                if bytes.get(pos + 2) == Some(&b'<') {
                    3
                } else {
                    2
                }
            } else {
                1
            };
            continue;
        }
        if matches!(b, b'(' | b')') {
            flush_cmd(&mut words, &mut redirects, &mut commands);
            expect_redir = false;
            pos += 1;
            continue;
        }

        let mut token = String::new();
        while pos < bytes.len() {
            let c = bytes[pos];
            if matches!(
                c,
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'&' | b'>' | b'<' | b'(' | b')'
            ) {
                break;
            }
            if c == b'\'' {
                pos += 1;
                let start = pos;
                while pos < bytes.len() && bytes[pos] != b'\'' {
                    pos += 1;
                }
                token.push_str(&input[start..pos]);
                if pos < bytes.len() {
                    pos += 1;
                } else {
                    unclosed = true;
                }
            } else if c == b'"' {
                pos += 1;
                while pos < bytes.len() && bytes[pos] != b'"' {
                    if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
                        pos += 1;
                        let ch = input[pos..].chars().next().unwrap_or('\0');
                        token.push(ch);
                        pos += ch.len_utf8();
                    } else if bytes[pos] == b'$' && bytes.get(pos + 1) == Some(&b'(') {
                        if let Some((sub, next_pos)) = scan_command_sub(input, pos + 2) {
                            nested.push(sub);
                            pos = next_pos;
                        } else {
                            unclosed = true;
                            pos = bytes.len();
                        }
                    } else if bytes[pos] == b'`' {
                        if let Some((sub, next_pos)) = scan_backtick(input, pos + 1) {
                            nested.push(sub);
                            pos = next_pos;
                        } else {
                            unclosed = true;
                            pos = bytes.len();
                        }
                    } else {
                        let ch = input[pos..].chars().next().unwrap_or('\0');
                        token.push(ch);
                        pos += ch.len_utf8();
                    }
                }
                if pos < bytes.len() {
                    pos += 1;
                } else {
                    unclosed = true;
                }
            } else if c == b'\\' && pos + 1 < bytes.len() {
                pos += 1;
                let ch = input[pos..].chars().next().unwrap_or('\0');
                token.push(ch);
                pos += ch.len_utf8();
            } else if c == b'$' && bytes.get(pos + 1) == Some(&b'(') {
                if let Some((sub, next_pos)) = scan_command_sub(input, pos + 2) {
                    nested.push(sub);
                    token.push_str("_substitution_");
                    pos = next_pos;
                } else {
                    unclosed = true;
                    pos = bytes.len();
                }
            } else if c == b'`' {
                if let Some((sub, next_pos)) = scan_backtick(input, pos + 1) {
                    nested.push(sub);
                    token.push_str("_substitution_");
                    pos = next_pos;
                } else {
                    unclosed = true;
                    pos = bytes.len();
                }
            } else {
                let ch = input[pos..].chars().next().unwrap_or('\0');
                token.push(ch);
                pos += ch.len_utf8();
            }
        }

        if is_redir_fd(&token) && bytes.get(pos) == Some(&b'>') {
            continue;
        }
        if expect_redir {
            redirects.push(token);
            expect_redir = false;
        } else {
            words.push(token);
        }
    }
    flush_cmd(&mut words, &mut redirects, &mut commands);
    ParsedScript {
        commands,
        nested,
        unclosed,
    }
}

fn scan_command_sub(input: &str, start: usize) -> Option<(String, usize)> {
    let bytes = input.as_bytes();
    let mut pos = start;
    let mut depth = 1usize;
    while pos < bytes.len() {
        match bytes[pos] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((String::from(&input[start..pos]), pos + 1));
                }
            }
            b'\\' if pos + 1 < bytes.len() => pos += 1,
            _ => {}
        }
        pos += 1;
    }
    None
}

fn scan_backtick(input: &str, start: usize) -> Option<(String, usize)> {
    let bytes = input.as_bytes();
    let mut pos = start;
    while pos < bytes.len() {
        if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
            pos += 2;
            continue;
        }
        if bytes[pos] == b'`' {
            return Some((String::from(&input[start..pos]), pos + 1));
        }
        pos += 1;
    }
    None
}

#[must_use]
pub fn is_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let clean = name.strip_suffix('+').unwrap_or(name);
    let mut chars = clean.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::{is_env_assignment, parse_shell};

    #[test]
    fn parses_pipelines_redirects_quotes_and_substitutions() {
        let parsed = parse_shell(
            "echo 'hi' > out.txt && cat < in.txt <<EOF | tee -a b.txt 2>&1; a &> c.txt &>> d.txt; 1>| e.txt # comment\n(ls || pwd) & echo \"a\\nb $(git status) `id`\" $(echo \\(x\\) (y)) `echo \\`y\\`` <<< in \\x",
        );
        assert!(!parsed.unclosed);
        assert!(parsed.commands.len() >= 6);
        assert_eq!(parsed.commands[0].words, vec!["echo", "hi"]);
        assert_eq!(parsed.commands[0].redirects, vec!["out.txt"]);
        assert_eq!(parsed.nested.len(), 4);
    }

    #[test]
    fn detects_unclosed_quotes_and_substitutions() {
        assert!(parse_shell("echo 'unclosed").unclosed);
        assert!(parse_shell("echo \"unclosed").unclosed);
        assert!(parse_shell("echo $(unclosed").unclosed);
        assert!(parse_shell("echo `unclosed").unclosed);
        assert!(parse_shell("echo \"$(unclosed\"").unclosed);
        assert!(parse_shell("echo \"`unclosed\"").unclosed);
    }

    #[test]
    fn recognizes_env_assignments() {
        assert!(is_env_assignment("SKIP=ruff"));
        assert!(is_env_assignment("PATH+=/bin"));
        assert!(!is_env_assignment("=bad"));
        assert!(!is_env_assignment("1BAD=x"));
        assert!(!is_env_assignment("plain"));
    }
}
