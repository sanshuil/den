//! Small shell lexer (dcg-style context classification, simplified).
//!
//! Splits a command line into simple commands and keeps track of where each
//! piece of text sits, so rules only look at *executed* positions:
//! - quotes, backslash escapes, comments (dropped)
//! - `;` `&&` `||` `|` `&` newlines and `( )` as command separators
//! - redirections (targets kept apart from argv)
//! - heredocs / here-strings (bodies attached to their command)
//! - `$(...)` and backticks (inner text kept for recursive analysis)

#[derive(Debug, Clone, Default)]
pub struct Word {
    pub text: String,
    /// byte span in the source string
    pub start: usize,
    pub end: usize,
    /// any part of the word was quoted or escaped
    pub quoted: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Cmd {
    pub words: Vec<Word>,
    /// heredoc and here-string bodies fed to this command
    pub heredocs: Vec<String>,
    /// files this command writes via > / >>
    pub redir_out: Vec<String>,
    /// `$(...)` / backtick bodies found anywhere in this command
    pub subs: Vec<String>,
    /// this command reads the previous one's stdout
    pub piped: bool,
}

#[derive(Debug, Default)]
pub struct Lexed {
    pub cmds: Vec<Cmd>,
    /// unterminated quote / substitution / heredoc
    pub incomplete: bool,
}

struct Lx<'a> {
    s: &'a str,
    b: &'a [u8],
    i: usize,
    out: Lexed,
    word: Option<Word>,
    /// next finished word is a redirect target: Some(is_output)
    redir: Option<bool>,
    /// heredoc pending until next newline: (cmd index, delimiter, strip tabs)
    pending: Vec<(usize, String, bool)>,
    /// next finished word is a heredoc delimiter: strip tabs?
    want_delim: Option<bool>,
    /// next finished word is a here-string
    want_herestr: bool,
}

pub fn lex(s: &str) -> Lexed {
    let mut l = Lx {
        s,
        b: s.as_bytes(),
        i: 0,
        out: Lexed::default(),
        word: None,
        redir: None,
        pending: vec![],
        want_delim: None,
        want_herestr: false,
    };
    l.out.cmds.push(Cmd::default());
    l.run();
    l.finish_word();
    if !l.pending.is_empty() {
        l.out.incomplete = true;
    }
    l.out.cmds.retain(|c| !c.words.is_empty() || !c.heredocs.is_empty());
    l.out
}

impl Lx<'_> {
    fn cur(&mut self) -> &mut Cmd {
        self.out.cmds.last_mut().unwrap()
    }

    fn push_char(&mut self, start: usize, text: &str, quoted: bool) {
        let w = self.word.get_or_insert_with(|| Word {
            start,
            ..Default::default()
        });
        w.text.push_str(text);
        w.quoted |= quoted;
        w.end = self.i;
    }

    fn finish_word(&mut self) {
        let Some(w) = self.word.take() else { return };
        if let Some(strip) = self.want_delim.take() {
            let idx = self.out.cmds.len() - 1;
            self.pending.push((idx, w.text, strip));
        } else if self.want_herestr {
            self.want_herestr = false;
            self.cur().heredocs.push(w.text);
        } else if let Some(out) = self.redir.take() {
            if out {
                self.cur().redir_out.push(w.text);
            }
        } else {
            self.cur().words.push(w);
        }
    }

    fn end_cmd(&mut self, piped_next: bool) {
        self.finish_word();
        self.redir = None;
        let empty = self.cur().words.is_empty() && self.cur().heredocs.is_empty();
        if !empty {
            self.out.cmds.push(Cmd::default());
        }
        self.cur().piped = piped_next;
    }

    fn peek(&self, k: usize) -> u8 {
        *self.b.get(self.i + k).unwrap_or(&0)
    }

    /// Body of `$(...)` starting after `$(`; returns end index after `)`.
    fn read_paren(&mut self, from: usize) -> (String, usize) {
        let mut depth = 1;
        let mut j = from;
        let mut q: u8 = 0;
        while j < self.b.len() {
            let c = self.b[j];
            if q != 0 {
                if c == b'\\' && q == b'"' {
                    j += 1;
                } else if c == q {
                    q = 0;
                }
            } else if c == b'\'' || c == b'"' {
                q = c;
            } else if c == b'\\' {
                j += 1;
            } else if c == b'(' {
                depth += 1;
            } else if c == b')' {
                depth -= 1;
                if depth == 0 {
                    return (self.s[from..j].to_string(), j + 1);
                }
            }
            j += 1;
        }
        self.out.incomplete = true;
        (self.s[from.min(self.s.len())..].to_string(), self.b.len())
    }

    fn read_backtick(&mut self, from: usize) -> (String, usize) {
        let mut j = from;
        while j < self.b.len() {
            match self.b[j] {
                b'\\' => j += 2,
                b'`' => return (self.s[from..j].to_string(), j + 1),
                _ => j += 1,
            }
        }
        self.out.incomplete = true;
        (self.s[from.min(self.s.len())..].to_string(), self.b.len())
    }

    /// At a newline: consume pending heredoc bodies.
    fn read_heredocs(&mut self) {
        for (idx, delim, strip) in std::mem::take(&mut self.pending) {
            let mut body = String::new();
            let mut found = false;
            while self.i < self.b.len() {
                let end = self.s[self.i..].find('\n').map_or(self.b.len(), |k| self.i + k);
                let line = &self.s[self.i..end];
                self.i = (end + 1).min(self.b.len());
                let cmp = if strip { line.trim_start_matches('\t') } else { line };
                if cmp == delim {
                    found = true;
                    break;
                }
                body.push_str(line);
                body.push('\n');
            }
            if !found {
                self.out.incomplete = true;
            }
            if let Some(c) = self.out.cmds.get_mut(idx) {
                c.heredocs.push(body);
            }
        }
    }

    fn run(&mut self) {
        while self.i < self.b.len() {
            let c = self.b[self.i];
            let start = self.i;
            match c {
                b' ' | b'\t' => {
                    self.finish_word();
                    self.i += 1;
                }
                b'\n' => {
                    self.i += 1;
                    self.end_cmd(false);
                    self.read_heredocs();
                }
                b'#' if self.word.is_none() => {
                    while self.i < self.b.len() && self.b[self.i] != b'\n' {
                        self.i += 1;
                    }
                }
                b'\\' => {
                    if self.peek(1) == b'\n' {
                        self.i += 2; // line continuation
                    } else {
                        let ch = self.s[self.i + 1..].chars().next();
                        self.i += 1 + ch.map_or(0, |c| c.len_utf8());
                        if let Some(ch) = ch {
                            self.push_char(start, &ch.to_string(), true);
                        }
                    }
                }
                b'\'' => {
                    let from = self.i + 1;
                    match self.s[from..].find('\'') {
                        Some(k) => {
                            self.i = from + k + 1;
                            let t = self.s[from..from + k].to_string();
                            self.push_char(start, &t, true);
                        }
                        None => {
                            self.out.incomplete = true;
                            self.i = self.b.len();
                            let t = self.s[from..].to_string();
                            self.push_char(start, &t, true);
                        }
                    }
                }
                b'"' => self.double_quoted(start),
                b'$' if self.peek(1) == b'(' && self.peek(2) != b'(' => {
                    let (inner, end) = self.read_paren(self.i + 2);
                    self.i = end;
                    self.cur().subs.push(inner);
                    let raw = self.s[start..end].to_string();
                    self.push_char(start, &raw, false);
                }
                b'`' => {
                    let (inner, end) = self.read_backtick(self.i + 1);
                    self.i = end;
                    self.cur().subs.push(inner);
                    let raw = self.s[start..end].to_string();
                    self.push_char(start, &raw, false);
                }
                b';' | b'&' | b'|' | b'(' | b')' => self.operator(c),
                b'<' | b'>' => self.redirect(c, start),
                _ => {
                    let ch = self.s[self.i..].chars().next().unwrap();
                    self.i += ch.len_utf8();
                    self.push_char(start, &ch.to_string(), false);
                }
            }
        }
    }

    fn double_quoted(&mut self, start: usize) {
        self.i += 1;
        let mut t = String::new();
        loop {
            if self.i >= self.b.len() {
                self.out.incomplete = true;
                break;
            }
            let c = self.b[self.i];
            match c {
                b'"' => {
                    self.i += 1;
                    break;
                }
                b'\\' if matches!(self.peek(1), b'"' | b'\\' | b'$' | b'`' | b'\n') => {
                    if self.peek(1) != b'\n' {
                        t.push(self.peek(1) as char);
                    }
                    self.i += 2;
                }
                b'$' if self.peek(1) == b'(' && self.peek(2) != b'(' => {
                    let s0 = self.i;
                    let (inner, end) = self.read_paren(self.i + 2);
                    self.cur().subs.push(inner);
                    t.push_str(&self.s[s0..end]);
                    self.i = end;
                }
                b'`' => {
                    let s0 = self.i;
                    let (inner, end) = self.read_backtick(self.i + 1);
                    self.cur().subs.push(inner);
                    t.push_str(&self.s[s0..end]);
                    self.i = end;
                }
                _ => {
                    let ch = self.s[self.i..].chars().next().unwrap();
                    t.push(ch);
                    self.i += ch.len_utf8();
                }
            }
        }
        self.push_char(start, &t, true);
    }

    fn operator(&mut self, c: u8) {
        let n = self.peek(1);
        match (c, n) {
            (b'&', b'&') | (b'|', b'|') | (b';', b';') => {
                self.i += 2;
                self.end_cmd(false);
            }
            (b'|', b'&') => {
                self.i += 2;
                self.end_cmd(true);
            }
            (b'|', _) => {
                self.i += 1;
                self.end_cmd(true);
            }
            (b'&', b'>') => {
                // &> file
                self.i += 1;
                let s = self.i;
                self.redirect(b'>', s);
            }
            _ => {
                self.i += 1;
                self.end_cmd(false);
            }
        }
    }

    fn redirect(&mut self, c: u8, _start: usize) {
        // a pending all-digit word is an fd number (2>file), not an argument
        if self.word.as_ref().is_some_and(|w| !w.quoted && !w.text.is_empty() && w.text.bytes().all(|b| b.is_ascii_digit())) {
            self.word = None;
        }
        self.finish_word();
        if c == b'<' && self.peek(1) == b'<' {
            if self.peek(2) == b'<' {
                self.i += 3;
                self.want_herestr = true;
            } else {
                let strip = self.peek(2) == b'-';
                self.i += if strip { 3 } else { 2 };
                self.want_delim = Some(strip);
            }
            while matches!(self.peek(0), b' ' | b'\t') {
                self.i += 1;
            }
            return;
        }
        self.i += 1;
        // >>, >|, <>, >&2, <&0
        if matches!(self.peek(0), b'>' | b'|') {
            self.i += 1;
        }
        if self.peek(0) == b'&' {
            self.i += 1;
            // >&2 : fd dup, no file target
            while self.peek(0).is_ascii_digit() || self.peek(0) == b'-' {
                self.i += 1;
            }
            return;
        }
        while matches!(self.peek(0), b' ' | b'\t') {
            self.i += 1;
        }
        self.redir = Some(c == b'>');
    }
}

#[cfg(test)]
mod tests {
    use super::lex;

    fn words(s: &str) -> Vec<Vec<String>> {
        lex(s).cmds.iter().map(|c| c.words.iter().map(|w| w.text.clone()).collect()).collect()
    }

    #[test]
    fn splits_and_quotes() {
        assert_eq!(
            words(r#"echo "a b" 'c;d' e\ f && rm -rf x; ls | wc -l # rm y"#),
            vec![vec!["echo", "a b", "c;d", "e f"], vec!["rm", "-rf", "x"], vec!["ls"], vec!["wc", "-l"]]
        );
    }

    #[test]
    fn redirects_and_heredocs() {
        let l = lex("cat <<'EOF' > out.md 2>&1\ngit reset --hard\nEOF\npython3 - <<PY\nimport os\nPY");
        assert_eq!(l.cmds.len(), 2);
        assert_eq!(l.cmds[0].words[0].text, "cat");
        assert_eq!(l.cmds[0].words.len(), 1);
        assert_eq!(l.cmds[0].redir_out, vec!["out.md"]);
        assert_eq!(l.cmds[0].heredocs[0], "git reset --hard\n");
        assert_eq!(l.cmds[1].heredocs[0], "import os\n");
        assert!(!l.incomplete);
    }

    #[test]
    fn substitutions() {
        let l = lex(r#"echo "$(rm -rf a)" `unlink b` $(( 1 + 2 ))"#);
        assert_eq!(l.cmds[0].subs, vec!["rm -rf a", "unlink b"]);
    }

    #[test]
    fn spans_point_into_source() {
        let s = "cd x && /bin/rm -f y";
        let l = lex(s);
        let w = &l.cmds[1].words[0];
        assert_eq!(&s[w.start..w.end], "/bin/rm");
    }
}
