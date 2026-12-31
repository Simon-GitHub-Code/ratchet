#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimpleCommand {
    pub words: Vec<String>,
    pub redirects: Vec<String>,
    pub in_redirects: Vec<String>,
    pub heredocs: Vec<usize>,
    pub herestrings: Vec<String>,
    pub piped: bool,
    pub then: String,
    pub opens: usize,
    pub closes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedScript {
    pub commands: Vec<SimpleCommand>,
    pub nested: Vec<String>,
    pub heredocs: Vec<String>,
    pub unclosed: bool,
}

struct PendingHeredoc {
    index: usize,
    delimiter: String,
    strip_tabs: bool,
    quoted: bool,
}

fn is_redir_fd(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit())
}

fn read_heredoc_delim(input: &str, start: usize) -> (String, bool, usize) {
    let bytes = input.as_bytes();
    let mut pos = start;
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t' | b'\r') {
        pos += 1;
    }
    let mut delim = String::new();
    let mut quoted = false;
    while pos < bytes.len() {
        let c = bytes[pos];
        if matches!(
            c,
            b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'&' | b'>' | b'<' | b'(' | b')'
        ) {
            break;
        }
        if c == b'\'' {
            quoted = true;
            pos += 1;
            let s = pos;
            while pos < bytes.len() && bytes[pos] != b'\'' {
                pos += 1;
            }
            delim.push_str(&input[s..pos]);
            if pos < bytes.len() {
                pos += 1;
            }
        } else if c == b'"' {
            quoted = true;
            pos += 1;
            while pos < bytes.len() && bytes[pos] != b'"' {
                if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
                    pos += 1;
                }
                let ch = input[pos..].chars().next().unwrap_or('\0');
                delim.push(ch);
                pos += ch.len_utf8();
            }
            if pos < bytes.len() {
                pos += 1;
            }
        } else if c == b'\\' && pos + 1 < bytes.len() {
            quoted = true;
            pos += 1;
            let ch = input[pos..].chars().next().unwrap_or('\0');
            delim.push(ch);
            pos += ch.len_utf8();
        } else {
            let ch = input[pos..].chars().next().unwrap_or('\0');
            delim.push(ch);
            pos += ch.len_utf8();
        }
    }
    (delim, quoted, pos)
}

fn consume_heredoc_body(
    input: &str,
    start: usize,
    delim: &str,
    strip_tabs: bool,
) -> (String, usize) {
    let bytes = input.as_bytes();
    let mut pos = start;
    let mut lines = Vec::new();
    while pos < bytes.len() {
        let line_start = pos;
        while pos < bytes.len() && bytes[pos] != b'\n' {
            pos += 1;
        }
        let raw_line = &input[line_start..pos];
        if pos < bytes.len() {
            pos += 1;
        }
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let cmp = if strip_tabs {
            line.trim_start_matches('\t')
        } else {
            line
        };
        if cmp == delim {
            break;
        }
        lines.push(line);
    }
    (lines.join("\n"), pos)
}

fn scan_unquoted_heredoc_nested(body: &str, nested: &mut Vec<String>, unclosed: &mut bool) {
    let bytes = body.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
            pos += 2;
        } else if bytes[pos] == b'$' && bytes.get(pos + 1) == Some(&b'(') {
            if let Some((sub, next_pos)) = scan_command_sub(body, pos + 2) {
                nested.push(sub);
                pos = next_pos;
            } else {
                *unclosed = true;
                return;
            }
        } else if bytes[pos] == b'`' {
            if let Some((sub, next_pos)) = scan_backtick(body, pos + 1) {
                nested.push(sub);
                pos = next_pos;
            } else {
                *unclosed = true;
                return;
            }
        } else {
            pos += 1;
        }
    }
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn parse_shell(input: &str) -> ParsedScript {
    let bytes = input.as_bytes();
    let mut pos = 0;
    let mut commands: Vec<SimpleCommand> = Vec::new();
    let mut nested: Vec<String> = Vec::new();
    let mut heredocs: Vec<String> = Vec::new();
    let mut pending_heredocs: Vec<PendingHeredoc> = Vec::new();

    let mut words: Vec<String> = Vec::new();
    let mut redirects: Vec<String> = Vec::new();
    let mut in_redirects: Vec<String> = Vec::new();
    let mut cmd_heredocs: Vec<usize> = Vec::new();
    let mut cmd_herestrings: Vec<String> = Vec::new();
    let mut expect_redir = false;
    let mut expect_in_redir = false;
    let mut expect_herestring = false;
    let mut pending_opens = 0usize;
    let mut unclosed = false;

    let flush_cmd = |words_vec: &mut Vec<String>,
                     redirs_vec: &mut Vec<String>,
                     in_redirs_vec: &mut Vec<String>,
                     hd_vec: &mut Vec<usize>,
                     hs_vec: &mut Vec<String>,
                     opens_ref: &mut usize,
                     piped: bool,
                     then: &str,
                     out: &mut Vec<SimpleCommand>| {
        if !words_vec.is_empty()
            || !redirs_vec.is_empty()
            || !in_redirs_vec.is_empty()
            || !hd_vec.is_empty()
            || !hs_vec.is_empty()
        {
            out.push(SimpleCommand {
                words: std::mem::take(words_vec),
                redirects: std::mem::take(redirs_vec),
                in_redirects: std::mem::take(in_redirs_vec),
                heredocs: std::mem::take(hd_vec),
                herestrings: std::mem::take(hs_vec),
                piped,
                then: String::from(then),
                opens: std::mem::take(opens_ref),
                closes: 0,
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
        if b == b'\n' {
            flush_cmd(
                &mut words,
                &mut redirects,
                &mut in_redirects,
                &mut cmd_heredocs,
                &mut cmd_herestrings,
                &mut pending_opens,
                false,
                "\n",
                &mut commands,
            );
            expect_redir = false;
            expect_in_redir = false;
            expect_herestring = false;
            pos += 1;
            for item in pending_heredocs.drain(..) {
                let (body, next_pos) =
                    consume_heredoc_body(input, pos, &item.delimiter, item.strip_tabs);
                pos = next_pos;
                if !item.quoted {
                    scan_unquoted_heredoc_nested(&body, &mut nested, &mut unclosed);
                }
                heredocs[item.index] = body;
            }
            continue;
        }
        if b == b';' {
            flush_cmd(
                &mut words,
                &mut redirects,
                &mut in_redirects,
                &mut cmd_heredocs,
                &mut cmd_herestrings,
                &mut pending_opens,
                false,
                ";",
                &mut commands,
            );
            expect_redir = false;
            expect_in_redir = false;
            expect_herestring = false;
            pos += 1;
            continue;
        }
        if b == b'|' {
            let (step, op, is_pipe) = match bytes.get(pos + 1) {
                Some(&b'|') => (2, "||", false),
                Some(&b'&') => (2, "|&", true),
                _ => (1, "|", true),
            };
            flush_cmd(
                &mut words,
                &mut redirects,
                &mut in_redirects,
                &mut cmd_heredocs,
                &mut cmd_herestrings,
                &mut pending_opens,
                is_pipe,
                op,
                &mut commands,
            );
            expect_redir = false;
            expect_in_redir = false;
            expect_herestring = false;
            pos += step;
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
            let (step, op) = if bytes.get(pos + 1) == Some(&b'&') {
                (2, "&&")
            } else {
                (1, "&")
            };
            flush_cmd(
                &mut words,
                &mut redirects,
                &mut in_redirects,
                &mut cmd_heredocs,
                &mut cmd_herestrings,
                &mut pending_opens,
                false,
                op,
                &mut commands,
            );
            expect_redir = false;
            expect_in_redir = false;
            expect_herestring = false;
            pos += step;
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
            if bytes.get(pos + 1) == Some(&b'<') {
                if bytes.get(pos + 2) == Some(&b'<') {
                    pos += 3;
                    expect_herestring = true;
                } else {
                    pos += 2;
                    let strip_tabs = bytes.get(pos) == Some(&b'-');
                    if strip_tabs {
                        pos += 1;
                    }
                    let (delimiter, quoted, next_pos) = read_heredoc_delim(input, pos);
                    pos = next_pos;
                    if !delimiter.is_empty() {
                        let index = heredocs.len();
                        heredocs.push(String::new());
                        cmd_heredocs.push(index);
                        pending_heredocs.push(PendingHeredoc {
                            index,
                            delimiter,
                            strip_tabs,
                            quoted,
                        });
                    }
                }
            } else {
                pos += 1;
                expect_in_redir = true;
            }
            continue;
        }
        if b == b'(' {
            flush_cmd(
                &mut words,
                &mut redirects,
                &mut in_redirects,
                &mut cmd_heredocs,
                &mut cmd_herestrings,
                &mut pending_opens,
                false,
                "(",
                &mut commands,
            );
            expect_redir = false;
            expect_in_redir = false;
            expect_herestring = false;
            pending_opens += 1;
            pos += 1;
            continue;
        }
        if b == b')' {
            flush_cmd(
                &mut words,
                &mut redirects,
                &mut in_redirects,
                &mut cmd_heredocs,
                &mut cmd_herestrings,
                &mut pending_opens,
                false,
                ")",
                &mut commands,
            );
            expect_redir = false;
            expect_in_redir = false;
            expect_herestring = false;
            if let Some(last) = commands.last_mut() {
                last.closes += 1;
            } else {
                pending_opens = pending_opens.saturating_sub(1);
            }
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
        } else if expect_in_redir {
            in_redirects.push(token);
            expect_in_redir = false;
        } else if expect_herestring {
            cmd_herestrings.push(token);
            expect_herestring = false;
        } else {
            words.push(token);
        }
    }
    flush_cmd(
        &mut words,
        &mut redirects,
        &mut in_redirects,
        &mut cmd_heredocs,
        &mut cmd_herestrings,
        &mut pending_opens,
        false,
        "",
        &mut commands,
    );
    ParsedScript {
        commands,
        nested,
        heredocs,
        unclosed,
    }
}

#[allow(clippy::too_many_lines)]
fn scan_command_sub(input: &str, start: usize) -> Option<(String, usize)> {
    let bytes = input.as_bytes();
    let mut pos = start;
    let mut depth = 1usize;
    let mut at_word_start = true;
    let mut pending_heredocs: Vec<(String, bool)> = Vec::new();
    while pos < bytes.len() {
        match bytes[pos] {
            b'\'' => {
                at_word_start = false;
                pos += 1;
                while pos < bytes.len() && bytes[pos] != b'\'' {
                    pos += 1;
                }
                if pos >= bytes.len() {
                    return None;
                }
                pos += 1;
            }
            b'"' => {
                at_word_start = false;
                pos += 1;
                while pos < bytes.len() && bytes[pos] != b'"' {
                    if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
                        pos += 2;
                    } else if bytes[pos] == b'$' && bytes.get(pos + 1) == Some(&b'(') {
                        let (_, next) = scan_command_sub(input, pos + 2)?;
                        pos = next;
                    } else if bytes[pos] == b'`' {
                        let (_, next) = scan_backtick(input, pos + 1)?;
                        pos = next;
                    } else {
                        pos += 1;
                    }
                }
                if pos >= bytes.len() {
                    return None;
                }
                pos += 1;
            }
            b'`' => {
                at_word_start = false;
                let (_, next) = scan_backtick(input, pos + 1)?;
                pos = next;
            }
            b'\\' => {
                at_word_start = false;
                pos = (pos + 2).min(bytes.len());
            }
            b'#' if at_word_start => {
                while pos < bytes.len() && bytes[pos] != b'\n' {
                    pos += 1;
                }
            }
            b'\n' => {
                pos += 1;
                at_word_start = true;
                for (delim, strip_tabs) in pending_heredocs.drain(..) {
                    let (_, next_pos) = consume_heredoc_body(input, pos, &delim, strip_tabs);
                    pos = next_pos;
                }
            }
            b'<' => {
                at_word_start = true;
                if bytes.get(pos + 1) == Some(&b'<') {
                    if bytes.get(pos + 2) == Some(&b'<') {
                        pos += 3;
                    } else {
                        pos += 2;
                        let strip_tabs = bytes.get(pos) == Some(&b'-');
                        if strip_tabs {
                            pos += 1;
                        }
                        let (delim, _, next_pos) = read_heredoc_delim(input, pos);
                        pos = next_pos;
                        if !delim.is_empty() {
                            pending_heredocs.push((delim, strip_tabs));
                        }
                    }
                } else {
                    pos += 1;
                }
            }
            b'(' => {
                depth += 1;
                at_word_start = true;
                pos += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((String::from(&input[start..pos]), pos + 1));
                }
                at_word_start = true;
                pos += 1;
            }
            b' ' | b'\t' | b'\r' | b';' | b'|' | b'&' | b'>' => {
                at_word_start = true;
                pos += 1;
            }
            _ => {
                at_word_start = false;
                pos += 1;
            }
        }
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
    fn parses_pipelines_redirects_quotes_heredocs_and_subshells() {
        let parsed = parse_shell(
            "echo 'hi' > out.txt && cat < in.txt | tee -a b.txt 2>&1; a &> c.txt &>> d.txt; 1>| e.txt # comment\n(ls || pwd) & echo \"a\\nb $(git status) `id`\" $(echo \\(x\\) (y)) `echo \\`y\\`` <<< 'in str' \\x",
        );
        assert!(!parsed.unclosed);
        assert!(parsed.commands.len() >= 6);
        assert_eq!(parsed.commands[0].words, vec!["echo", "hi"]);
        assert_eq!(parsed.commands[0].redirects, vec!["out.txt"]);
        assert_eq!(parsed.commands[1].in_redirects, vec!["in.txt"]);
        assert_eq!(parsed.nested.len(), 4);

        let sub = parse_shell("(cd /tmp); echo x > a.txt");
        assert_eq!(sub.commands.len(), 2);
        assert_eq!(sub.commands[0].opens, 1);
        assert_eq!(sub.commands[0].closes, 1);
        assert_eq!(sub.commands[1].opens, 0);

        let empty_sub = parse_shell("()");
        assert_eq!(empty_sub.commands.len(), 0);

        let quoted_hd = parse_shell("cat <<'EOF'\nrm -rf quality\n$(git push --force)\nEOF\n");
        assert_eq!(quoted_hd.commands.len(), 1);
        assert_eq!(
            quoted_hd.heredocs,
            vec!["rm -rf quality\n$(git push --force)"]
        );
        assert_eq!(quoted_hd.nested.len(), 0);

        let unquoted_hd = parse_shell("cat <<-EOF\n\t$(git push --force) `id` \\$ok\n\tEOF\n");
        assert_eq!(unquoted_hd.nested, vec!["git push --force", "id"]);

        let dquoted_hd = parse_shell("cat <<\"E\\OF\"\nbody\nEOF");
        assert_eq!(dquoted_hd.heredocs, vec!["body"]);

        let esc_hd = parse_shell("cat << \\END\nbody\nEND");
        assert_eq!(esc_hd.heredocs, vec!["body"]);

        assert_eq!(parse_shell("cat << 'EOF").heredocs.len(), 1);
        assert_eq!(parse_shell("cat << \"EOF").heredocs.len(), 1);
        assert_eq!(parse_shell("cat << ''\n").heredocs.len(), 0);

        let pipe_err = parse_shell("echo a |& bash");
        assert!(pipe_err.commands[0].piped);
        assert_eq!(pipe_err.commands[0].then, "|&");
    }

    #[test]
    fn detects_unclosed_quotes_heredocs_and_substitutions() {
        assert!(parse_shell("echo 'unclosed").unclosed);
        assert!(parse_shell("echo \"unclosed").unclosed);
        assert!(parse_shell("echo $(unclosed").unclosed);
        assert!(parse_shell("echo `unclosed").unclosed);
        assert!(parse_shell("echo \"$(unclosed\"").unclosed);
        assert!(parse_shell("echo \"`unclosed\"").unclosed);
        assert!(parse_shell("cat <<EOF\n$(unclosed\nEOF").unclosed);
        assert!(parse_shell("cat <<EOF\n`unclosed\nEOF").unclosed);
    }

    #[test]
    fn scans_quotes_comments_and_heredocs_inside_command_sub() {
        let morpheus = "gh issue create --title \"test\" --body \"$(cat <<'EOF'\n... tstzrange('-infinity', 'infinity', '[)') ...\nEOF\n)\"";
        let parsed = parse_shell(morpheus);
        assert!(!parsed.unclosed);
        assert_eq!(parsed.commands.len(), 1);
        assert_eq!(parsed.nested.len(), 1);
        assert!(parsed.nested[0].contains("tstzrange('-infinity', 'infinity', '[)')"));

        let tabbed = parse_shell("echo \"$(cat <<-EOF\n\tfoo )\n\tEOF\n)\"");
        assert!(!tabbed.unclosed);
        assert_eq!(tabbed.nested.len(), 1);

        let dquoted_hd = parse_shell("echo \"$(cat <<\"EOF\"\n(unmatched\nEOF\n)\"");
        assert!(!dquoted_hd.unclosed);

        let esc_hd = parse_shell("echo \"$(cat <<\\EOF\n)\nEOF\n)\"");
        assert!(!esc_hd.unclosed);

        let rich = parse_shell(
            "echo $(echo 'a)b' \"c\\\") $(echo d) `echo e`\" `echo f` # comment )\n cat < in.txt <<< 'g)' && echo foo#bar; cat <<''\n)",
        );
        assert!(!rich.unclosed);
        assert_eq!(rich.nested.len(), 1);

        assert!(parse_shell("echo $(echo 'unclosed)").unclosed);
        assert!(parse_shell("echo $(echo \"unclosed)").unclosed);
        assert!(parse_shell("echo $(echo \"$(unclosed\")").unclosed);
        assert!(parse_shell("echo $(echo \"`unclosed\")").unclosed);
        assert!(parse_shell("echo $(echo `unclosed)").unclosed);
        assert!(parse_shell("echo $(cat <<'EOF'\nno terminator\n)").unclosed);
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
