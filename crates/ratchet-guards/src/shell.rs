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

#[allow(clippy::struct_excessive_bools)]
struct ShellParser<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
    commands: Vec<SimpleCommand>,
    nested: Vec<String>,
    heredocs: Vec<String>,
    pending_heredocs: Vec<PendingHeredoc>,
    words: Vec<String>,
    redirects: Vec<String>,
    in_redirects: Vec<String>,
    cmd_heredocs: Vec<usize>,
    cmd_herestrings: Vec<String>,
    expect_redir: bool,
    expect_in_redir: bool,
    expect_herestring: bool,
    pending_opens: usize,
    unclosed: bool,
}

impl<'a> ShellParser<'a> {
    const fn new(input: &'a str) -> Self {
        Self {
            input,
            bytes: input.as_bytes(),
            pos: 0,
            commands: Vec::new(),
            nested: Vec::new(),
            heredocs: Vec::new(),
            pending_heredocs: Vec::new(),
            words: Vec::new(),
            redirects: Vec::new(),
            in_redirects: Vec::new(),
            cmd_heredocs: Vec::new(),
            cmd_herestrings: Vec::new(),
            expect_redir: false,
            expect_in_redir: false,
            expect_herestring: false,
            pending_opens: 0,
            unclosed: false,
        }
    }

    fn flush_cmd(&mut self, piped: bool, then: &str) {
        if !self.words.is_empty()
            || !self.redirects.is_empty()
            || !self.in_redirects.is_empty()
            || !self.cmd_heredocs.is_empty()
            || !self.cmd_herestrings.is_empty()
        {
            self.commands.push(SimpleCommand {
                words: std::mem::take(&mut self.words),
                redirects: std::mem::take(&mut self.redirects),
                in_redirects: std::mem::take(&mut self.in_redirects),
                heredocs: std::mem::take(&mut self.cmd_heredocs),
                herestrings: std::mem::take(&mut self.cmd_herestrings),
                piped,
                then: String::from(then),
                opens: std::mem::take(&mut self.pending_opens),
                closes: 0,
            });
        }
        self.expect_redir = false;
        self.expect_in_redir = false;
        self.expect_herestring = false;
    }

    fn handle_newline(&mut self) {
        self.flush_cmd(false, "\n");
        self.pos += 1;
        for item in self.pending_heredocs.drain(..) {
            let (body, next_pos) =
                consume_heredoc_body(self.input, self.pos, &item.delimiter, item.strip_tabs);
            self.pos = next_pos;
            if !item.quoted {
                scan_unquoted_heredoc_nested(&body, &mut self.nested, &mut self.unclosed);
            }
            self.heredocs[item.index] = body;
        }
    }

    fn handle_pipe(&mut self) {
        let (step, op, is_pipe) = match self.bytes.get(self.pos + 1) {
            Some(&b'|') => (2, "||", false),
            Some(&b'&') => (2, "|&", true),
            _ => (1, "|", true),
        };
        self.flush_cmd(is_pipe, op);
        self.pos += step;
    }

    fn handle_ampersand(&mut self) {
        if self.bytes.get(self.pos + 1) == Some(&b'>') {
            self.pos += if self.bytes.get(self.pos + 2) == Some(&b'>') {
                3
            } else {
                2
            };
            self.expect_redir = true;
            return;
        }
        let (step, op) = if self.bytes.get(self.pos + 1) == Some(&b'&') {
            (2, "&&")
        } else {
            (1, "&")
        };
        self.flush_cmd(false, op);
        self.pos += step;
    }

    fn handle_gt(&mut self) {
        if self.bytes.get(self.pos + 1) == Some(&b'&') {
            self.pos += 2;
            while self.pos < self.bytes.len()
                && !matches!(
                    self.bytes[self.pos],
                    b' ' | b'\t' | b'\n' | b';' | b'|' | b'&'
                )
            {
                self.pos += 1;
            }
            return;
        }
        self.pos += if self
            .bytes
            .get(self.pos + 1)
            .is_some_and(|&n| n == b'>' || n == b'|')
        {
            2
        } else {
            1
        };
        self.expect_redir = true;
    }

    fn handle_lt(&mut self) {
        if self.bytes.get(self.pos + 1) != Some(&b'<') {
            self.pos += 1;
            self.expect_in_redir = true;
            return;
        }
        if self.bytes.get(self.pos + 2) == Some(&b'<') {
            self.pos += 3;
            self.expect_herestring = true;
            return;
        }
        self.pos += 2;
        let strip_tabs = self.bytes.get(self.pos) == Some(&b'-');
        if strip_tabs {
            self.pos += 1;
        }
        let (delimiter, quoted, next_pos) = read_heredoc_delim(self.input, self.pos);
        self.pos = next_pos;
        if !delimiter.is_empty() {
            let index = self.heredocs.len();
            self.heredocs.push(String::new());
            self.cmd_heredocs.push(index);
            self.pending_heredocs.push(PendingHeredoc {
                index,
                delimiter,
                strip_tabs,
                quoted,
            });
        }
    }

    fn push_next_char(&mut self, token: &mut String) {
        let ch = self.input[self.pos..].chars().next().unwrap_or('\0');
        token.push(ch);
        self.pos += ch.len_utf8();
    }

    fn consume_substitution(&mut self, sub: Option<(String, usize)>, token: Option<&mut String>) {
        if let Some((body, next_pos)) = sub {
            self.nested.push(body);
            if let Some(tok) = token {
                tok.push_str("_substitution_");
            }
            self.pos = next_pos;
        } else {
            self.unclosed = true;
            self.pos = self.bytes.len();
        }
    }

    fn consume_single_quoted(&mut self, token: &mut String) {
        self.pos += 1;
        let start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\'' {
            self.pos += 1;
        }
        token.push_str(&self.input[start..self.pos]);
        if self.pos < self.bytes.len() {
            self.pos += 1;
        } else {
            self.unclosed = true;
        }
    }

    fn consume_double_quoted(&mut self, token: &mut String) {
        self.pos += 1;
        while self.pos < self.bytes.len() && self.bytes[self.pos] != b'"' {
            if self.bytes[self.pos] == b'\\' && self.pos + 1 < self.bytes.len() {
                self.pos += 1;
                self.push_next_char(token);
            } else if self.bytes[self.pos] == b'$' && self.bytes.get(self.pos + 1) == Some(&b'(') {
                let sub = scan_command_sub(self.input, self.pos + 2);
                self.consume_substitution(sub, None);
            } else if self.bytes[self.pos] == b'`' {
                let sub = scan_backtick(self.input, self.pos + 1);
                self.consume_substitution(sub, None);
            } else {
                self.push_next_char(token);
            }
        }
        if self.pos < self.bytes.len() {
            self.pos += 1;
        } else {
            self.unclosed = true;
        }
    }

    fn consume_word(&mut self) {
        let mut token = String::new();
        while self.pos < self.bytes.len() {
            let c = self.bytes[self.pos];
            if matches!(
                c,
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b'&' | b'>' | b'<' | b'(' | b')'
            ) {
                break;
            }
            if c == b'\'' {
                self.consume_single_quoted(&mut token);
            } else if c == b'"' {
                self.consume_double_quoted(&mut token);
            } else if c == b'\\' && self.pos + 1 < self.bytes.len() {
                self.pos += 1;
                self.push_next_char(&mut token);
            } else if c == b'$' && self.bytes.get(self.pos + 1) == Some(&b'(') {
                let sub = scan_command_sub(self.input, self.pos + 2);
                self.consume_substitution(sub, Some(&mut token));
            } else if c == b'`' {
                let sub = scan_backtick(self.input, self.pos + 1);
                self.consume_substitution(sub, Some(&mut token));
            } else {
                self.push_next_char(&mut token);
            }
        }
        if is_redir_fd(&token) && self.bytes.get(self.pos) == Some(&b'>') {
            return;
        }
        if self.expect_redir {
            self.redirects.push(token);
            self.expect_redir = false;
        } else if self.expect_in_redir {
            self.in_redirects.push(token);
            self.expect_in_redir = false;
        } else if self.expect_herestring {
            self.cmd_herestrings.push(token);
            self.expect_herestring = false;
        } else {
            self.words.push(token);
        }
    }

    fn parse(mut self) -> ParsedScript {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' => self.pos += 1,
                b'#' => {
                    while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
                        self.pos += 1;
                    }
                }
                b'\n' => self.handle_newline(),
                b';' => {
                    self.flush_cmd(false, ";");
                    self.pos += 1;
                }
                b'|' => self.handle_pipe(),
                b'&' => self.handle_ampersand(),
                b'>' => self.handle_gt(),
                b'<' => self.handle_lt(),
                b'(' => {
                    self.flush_cmd(false, "(");
                    self.pending_opens += 1;
                    self.pos += 1;
                }
                b')' => {
                    self.flush_cmd(false, ")");
                    if let Some(last) = self.commands.last_mut() {
                        last.closes += 1;
                    } else {
                        self.pending_opens = self.pending_opens.saturating_sub(1);
                    }
                    self.pos += 1;
                }
                _ => self.consume_word(),
            }
        }
        self.flush_cmd(false, "");
        ParsedScript {
            commands: self.commands,
            nested: self.nested,
            heredocs: self.heredocs,
            unclosed: self.unclosed,
        }
    }
}

#[must_use]
pub fn parse_shell(input: &str) -> ParsedScript {
    ShellParser::new(input).parse()
}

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
