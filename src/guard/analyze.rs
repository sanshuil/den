//! Command analysis for the PreToolUse hook (modelled on dcg's pipeline).
//!
//! 1. quick reject: no interesting keyword → nothing to do
//! 2. lex (src/lex.rs): quotes, separators, redirects, heredocs, $(…)
//! 3. per simple command: strip env assignments and wrappers
//!    (env, command, nohup, time, nice, timeout, sudo …), then apply rules
//!    only to executed positions. Quoted data, comments, and heredocs written
//!    to files are never matched, so `echo "git reset --hard"` is fine.
//! 4. recurse into `bash -c`, `eval`, `$(…)`, backticks, shell heredocs
//! 5. inline interpreter code (python -c, node -e, heredoc to python3 -) is
//!    scanned for *native* file deletion APIs
//!
//! den's angle differs from dcg: deletes that go through PATH (`rm`, `git
//! clean`, `os.system("rm …")`, `xargs rm`, `find -exec rm`) are already
//! handled by the shim with session context. The hook only flags what the
//! shim can't see, plus a few git commands that discard work.

use crate::guard::lex::{self, Cmd, Word};

const MAX_DEPTH: usize = 4;
const MAX_LEN: usize = 64 * 1024;

const GUARDED: &[&str] = &["rm", "rmdir", "unlink", "git", "mktemp"];
const BIN_DIRS: &[&str] = &["/bin/", "/usr/bin/", "/usr/local/bin/", "/opt/homebrew/bin/", "/sbin/", "/usr/sbin/"];

const QUICK: &[&str] = &[
    "rm", "unlink", "git", "find", "rsync", "shred", "truncate", "dd", "sudo", "doas", "env", "path=",
    "den_", "eval", "-c", "python", "node", "perl", "ruby", "php", "bun", "deno", "<<", "$(", "`", "xargs",
];

#[derive(Debug, Clone)]
pub struct Finding {
    pub rule: &'static str,
    pub label: &'static str,
    /// the (sub)command it was found in
    pub snippet: String,
}

#[derive(Debug, Default)]
pub struct Analysis {
    pub rewritten: Option<String>,
    pub findings: Vec<Finding>,
    /// the lexer hit an unterminated quote / heredoc somewhere
    pub incomplete: bool,
}

pub fn analyze(cmd: &str, rewrite: bool) -> Analysis {
    let mut a = Analysis::default();
    let low = cmd.to_ascii_lowercase();
    if !QUICK.iter().any(|k| low.contains(k)) {
        return a;
    }
    if cmd.len() > MAX_LEN {
        a.incomplete = true;
        raw_fallback(cmd, &mut a);
        return a;
    }
    let lexed = lex::lex(cmd);
    a.incomplete = lexed.incomplete;
    if rewrite {
        a.rewritten = rewrite_abs(cmd, &lexed.cmds);
    }
    walk(&lexed.cmds, 0, &mut a);
    if lexed.incomplete && a.findings.is_empty() {
        raw_fallback(cmd, &mut a);
    }
    dedup(&mut a.findings);
    a
}

fn dedup(f: &mut Vec<Finding>) {
    let mut seen = std::collections::HashSet::new();
    f.retain(|x| seen.insert((x.rule, x.snippet.clone())));
}

fn base(w: &str) -> &str {
    w.rsplit('/').next().unwrap_or(w)
}

fn abs_guarded(w: &Word) -> bool {
    let b = base(&w.text);
    w.text.contains('/') && GUARDED.contains(&b) && BIN_DIRS.iter().any(|d| w.text == format!("{d}{b}"))
}

fn snippet(c: &Cmd) -> String {
    let mut s = c.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
    if s.len() > 120 {
        let mut k = 117;
        while !s.is_char_boundary(k) {
            k -= 1;
        }
        s.truncate(k);
        s.push('…');
    }
    s
}

/// Rewrite command words like `/bin/rm` to `rm` (only in command position,
/// never in arguments), using the lexer's spans into the original text.
fn rewrite_abs(src: &str, cmds: &[Cmd]) -> Option<String> {
    let mut spans: Vec<(usize, usize, String)> = Vec::new();
    for c in cmds {
        let (_, args) = strip_wrappers(&c.words);
        if let Some(w) = args.first()
            && abs_guarded(w)
            && !w.quoted
            && src.get(w.start..w.end) == Some(w.text.as_str())
        {
            spans.push((w.start, w.end, base(&w.text).to_string()));
        }
    }
    if spans.is_empty() {
        return None;
    }
    spans.sort_by_key(|s| s.0);
    let mut out = String::new();
    let mut last = 0;
    for (a, b, rep) in spans {
        if a < last {
            continue;
        }
        out.push_str(&src[last..a]);
        out.push_str(&rep);
        last = b;
    }
    out.push_str(&src[last..]);
    Some(out)
}

pub struct Wrap {
    /// sudo/doas: PATH is reset, so the shim is bypassed
    pub privileged: bool,
    /// env -i / env PATH=… / PATH=… prefix: shim may be bypassed
    pub path_changed: bool,
    /// a DEN_* variable is set or unset: the session, its config or the
    /// answer to the confirmation would be replaced
    pub den_env: bool,
}

/// Skip env assignments and wrapper commands; return the real argv.
pub fn strip_wrappers(words: &[Word]) -> (Wrap, &[Word]) {
    let mut w = Wrap { privileged: false, path_changed: false, den_env: false };
    let mut i = 0;
    let is_assign = |t: &str| {
        let Some(eq) = t.find('=') else { return false };
        eq > 0 && t[..eq].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') && !t.as_bytes()[0].is_ascii_digit()
    };
    while i < words.len() {
        let t = words[i].text.as_str();
        if is_assign(t) {
            if t.starts_with("PATH=") {
                w.path_changed = true;
            }
            w.den_env |= t.starts_with("DEN_");
            i += 1;
            continue;
        }
        match base(t) {
            "sudo" | "doas" => {
                w.privileged = true;
                i += 1;
                // sudo options; -u/-g/-C/-D/-h/-p/-r/-t/-U take a value
                while i < words.len() && words[i].text.starts_with('-') {
                    let o = words[i].text.as_str();
                    i += 1;
                    if o == "--" {
                        break;
                    }
                    if matches!(o, "-u" | "-g" | "-C" | "-D" | "-h" | "-p" | "-r" | "-t" | "-U") {
                        i += 1;
                    }
                }
            }
            "env" => {
                i += 1;
                while i < words.len() {
                    let o = words[i].text.as_str();
                    if o == "-i" || o == "--ignore-environment" || o == "-" {
                        w.path_changed = true;
                        i += 1;
                    } else if matches!(o, "-u" | "-C" | "-S" | "--unset" | "--chdir") {
                        w.den_env |= words.get(i + 1).is_some_and(|v| v.text.starts_with("DEN_"));
                        i += 2;
                    } else if o.starts_with("--unset=DEN_") || o.starts_with("-uDEN_") {
                        w.den_env = true;
                        i += 1;
                    } else if o.starts_with('-') {
                        i += 1;
                    } else if is_assign(o) {
                        if o.starts_with("PATH=") {
                            w.path_changed = true;
                        }
                        w.den_env |= o.starts_with("DEN_");
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "command" | "builtin" | "exec" | "nohup" | "time" | "caffeinate" => {
                i += 1;
                while i < words.len() && words[i].text.starts_with('-') {
                    i += 1;
                }
            }
            // rtk (output condenser) runs the command it is given; its own
            // hook rewrites `git checkout` into `rtk git checkout`
            "rtk" => {
                i += 1;
                if i < words.len() && matches!(words[i].text.as_str(), "proxy" | "bypass" | "run") {
                    i += 1;
                }
            }
            "nice" | "ionice" => {
                i += 1;
                while i < words.len() && words[i].text.starts_with('-') {
                    let o = words[i].text.as_str();
                    i += 1;
                    if matches!(o, "-n" | "-c") {
                        i += 1;
                    }
                }
            }
            "timeout" | "gtimeout" => {
                i += 1;
                while i < words.len() && words[i].text.starts_with('-') {
                    let o = words[i].text.as_str();
                    i += 1;
                    if matches!(o, "-s" | "-k" | "--signal" | "--kill-after") {
                        i += 1;
                    }
                }
                i += 1; // duration
            }
            _ => break,
        }
    }
    (w, &words[i.min(words.len())..])
}

fn walk(cmds: &[Cmd], depth: usize, a: &mut Analysis) {
    if depth > MAX_DEPTH {
        a.incomplete = true;
        return;
    }
    for c in cmds {
        for sub in &c.subs {
            recurse_shell(sub, depth, a);
        }
        let (wrap, argv) = strip_wrappers(&c.words);
        let builtin_sets = argv.first().is_some_and(|f| {
            matches!(f.text.as_str(), "export" | "unset" | "typeset" | "declare" | "local" | "readonly")
                && argv[1..].iter().any(|w| w.text.starts_with("DEN_"))
        });
        if wrap.den_env || builtin_sets {
            push(a, c, "den-env", "changes a DEN_* variable (leaves or reconfigures den's delete guard)");
        }
        let Some(first) = argv.first() else { continue };
        let name = base(&first.text);
        let args: Vec<&str> = argv[1..].iter().map(|w| w.text.as_str()).collect();

        // shells: bash -c "…", sh script <<EOF, eval …
        if matches!(name, "sh" | "bash" | "zsh" | "dash" | "ksh") {
            if let Some(p) = args.iter().position(|x| x.starts_with('-') && !x.starts_with("--") && x.contains('c')) {
                if let Some(code) = args.get(p + 1) {
                    recurse_shell(code, depth, a);
                }
            } else if args.iter().all(|x| x.starts_with('-')) {
                for h in &c.heredocs {
                    recurse_shell(h, depth, a);
                }
            }
        }
        if name == "eval" {
            recurse_shell(&args.join(" "), depth, a);
        }
        if name == "xargs" {
            // xargs [opts] cmd args… — the command after the options runs
            let mut k = 0;
            while k < args.len() && args[k].starts_with('-') {
                let o = args[k];
                k += 1;
                if matches!(o, "-I" | "-n" | "-P" | "-L" | "-d" | "-E" | "-s") {
                    k += 1;
                }
            }
            if k < args.len() {
                recurse_shell(&args[k..].join(" "), depth, a);
            }
        }

        rules(c, name, &args, &wrap, a);
        crate::guard::inline::check(c, name, &args, a);
    }
}

fn recurse_shell(code: &str, depth: usize, a: &mut Analysis) {
    let l = lex::lex(code);
    a.incomplete |= l.incomplete;
    walk(&l.cmds, depth + 1, a);
}

pub fn push(a: &mut Analysis, c: &Cmd, rule: &'static str, label: &'static str) {
    a.findings.push(Finding { rule, label, snippet: snippet(c) });
}

fn has_short(args: &[&str], ch: char) -> bool {
    args.iter().any(|x| x.starts_with('-') && !x.starts_with("--") && x[1..].contains(ch))
}

fn has(args: &[&str], long: &str) -> bool {
    args.iter().any(|x| *x == long || x.starts_with(&format!("{long}=")))
}

/// Positional args after a git subcommand (skips global options).
fn git_sub<'a>(args: &'a [&'a str]) -> Option<(&'a str, &'a [&'a str])> {
    let mut i = 0;
    while i < args.len() {
        let x = args[i];
        if matches!(x, "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace") {
            i += 2;
        } else if x.starts_with('-') {
            i += 1;
        } else {
            return Some((x, &args[i + 1..]));
        }
    }
    None
}

/// Destructive rules. Each checks its safe forms first (whitelist-first).
fn rules(c: &Cmd, name: &str, args: &[&str], wrap: &Wrap, a: &mut Analysis) {
    let is_delete_cmd = matches!(name, "rm" | "rmdir" | "unlink" | "shred");

    // the shim can't see these
    if is_delete_cmd && wrap.privileged {
        push(a, c, "privileged-delete", "sudo/doas delete (PATH is reset, den's shim is bypassed)");
    } else if is_delete_cmd && wrap.path_changed {
        push(a, c, "path-reset-delete", "delete with a replaced PATH (den's shim may be bypassed)");
    }
    if name == "git" && wrap.privileged && matches!(git_sub(args), Some(("clean", _))) {
        push(a, c, "privileged-delete", "sudo git clean (den's shim is bypassed)");
    }

    match name {
        "shred" => push(a, c, "shred", "shred (overwrites and deletes files, not recoverable)"),
        "srm" => push(a, c, "shred", "srm secure delete"),
        "find" => {
            if args.contains(&"-delete") {
                push(a, c, "find-delete", "find -delete (deletes without going through rm)");
            }
        }
        "rsync" => {
            if args.iter().any(|x| x.starts_with("--delete") || *x == "--remove-source-files") {
                push(a, c, "rsync-delete", "rsync --delete (removes files in the destination)");
            }
        }
        "truncate" => {
            if args.iter().any(|x| *x == "-s" || x.starts_with("--size") || x.starts_with("-s")) {
                push(a, c, "truncate", "truncate (empties file contents)");
            }
        }
        "dd" => {
            if args.iter().any(|x| x.starts_with("of=")) {
                push(a, c, "dd-write", "dd of=… (overwrites the target)");
            }
        }
        "git" => git_rules(c, args, a),
        _ => {}
    }
}

fn git_rules(c: &Cmd, args: &[&str], a: &mut Analysis) {
    let Some((sub, rest)) = git_sub(args) else { return };
    match sub {
        "reset" => {
            if has(rest, "--hard") || has(rest, "--merge") || has(rest, "--keep") {
                push(a, c, "git-reset-hard", "git reset --hard (discards uncommitted changes)");
            }
        }
        "checkout" => {
            // safe: new branch, plain branch switch
            if has_short(rest, 'b') || has_short(rest, 'B') || has(rest, "--orphan") {
                return;
            }
            let dd = rest.iter().position(|x| *x == "--");
            let forced = has_short(rest, 'f') || has(rest, "--force");
            let pathspec = match dd {
                Some(p) => p + 1 < rest.len(),
                None => rest.iter().any(|x| *x == "." || *x == ":/" || x.contains('*')),
            };
            if pathspec || forced {
                push(a, c, "git-checkout-paths", "git checkout -- <paths> (discards file changes)");
            }
        }
        "restore" => {
            let staged = has(rest, "--staged") || has_short(rest, 'S');
            let worktree = has(rest, "--worktree") || has_short(rest, 'W');
            if !staged || worktree {
                push(a, c, "git-restore", "git restore (discards working-tree changes)");
            }
        }
        "switch" => {
            if has(rest, "--discard-changes") || has_short(rest, 'f') || has(rest, "--force") {
                push(a, c, "git-switch-discard", "git switch --discard-changes");
            }
        }
        "stash" => {
            if matches!(rest.first(), Some(&"drop") | Some(&"clear")) {
                push(a, c, "git-stash-drop", "git stash drop/clear (deletes stashed work)");
            }
        }
        "branch" => {
            if has_short(rest, 'D') || (has_short(rest, 'd') && (has(rest, "--force") || has_short(rest, 'f'))) {
                push(a, c, "git-branch-force-delete", "git branch -D (deletes an unmerged branch)");
            }
        }
        "worktree" => {
            if rest.first() == Some(&"remove") && (has(rest, "--force") || has_short(rest, 'f')) {
                push(a, c, "git-worktree-remove", "git worktree remove --force");
            }
        }
        "push" => {
            let force = has(rest, "--force") || has_short(rest, 'f') || rest.iter().any(|x| x.starts_with('+') && x.len() > 1);
            if force && !has(rest, "--force-with-lease") {
                push(a, c, "git-push-force", "git push --force (can destroy remote commits)");
            }
            if has(rest, "--delete") || (has_short(rest, 'd') && !force) {
                push(a, c, "git-push-delete", "git push --delete (deletes a remote branch)");
            }
        }
        _ => {}
    }
}

/// Last resort when lexing failed or the command is huge: coarse regexes.
fn raw_fallback(cmd: &str, a: &mut Analysis) {
    use regex::Regex;
    use std::sync::LazyLock;
    static RAW: LazyLock<Vec<(Regex, &'static str, &'static str)>> = LazyLock::new(|| {
        [
            (r"\bfind\b[^;&|]*\s-delete\b", "find-delete", "find -delete"),
            (r"\b(sudo|doas)\b[^;&|]*\b(rm|rmdir|unlink|shred)\b", "privileged-delete", "sudo delete"),
            (r"\bgit\b[^;&|]*\breset\b[^;&|]*--hard\b", "git-reset-hard", "git reset --hard"),
            (r"\brsync\b[^;&|]*--delete", "rsync-delete", "rsync --delete"),
            (r"(shutil\.rmtree|os\.(remove|unlink|rmdir)|rmSync|unlinkSync|FileUtils\.rm)", "inline-delete", "file deletion inside a script"),
        ]
        .into_iter()
        .map(|(r, id, l)| (Regex::new(r).unwrap(), id, l))
        .collect()
    });
    for (r, id, l) in RAW.iter() {
        if r.is_match(cmd) {
            a.findings.push(Finding { rule: id, label: l, snippet: "(unparsed command)".into() });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::analyze;

    fn rules(c: &str) -> Vec<&'static str> {
        analyze(c, true).findings.iter().map(|f| f.rule).collect()
    }

    #[test]
    fn flags_destructive() {
        let cases: &[(&str, &str)] = &[
            ("find . -name '*.tmp' -delete", "find-delete"),
            ("cd build && find . -type f -delete", "find-delete"),
            ("sudo rm -rf build", "privileged-delete"),
            ("sudo -u root /bin/rm x", "privileged-delete"),
            ("env -i rm x", "path-reset-delete"),
            ("PATH=/bin rm x", "path-reset-delete"),
            ("rsync -a --delete src/ dst/", "rsync-delete"),
            ("git reset --hard HEAD~1", "git-reset-hard"),
            ("/usr/bin/git -C repo reset --hard", "git-reset-hard"),
            ("git checkout -- .", "git-checkout-paths"),
            ("git checkout -- src/a.rs", "git-checkout-paths"),
            ("git checkout .", "git-checkout-paths"),
            ("git restore src/main.rs", "git-restore"),
            ("git restore --staged --worktree x", "git-restore"),
            ("git restore -S -W x", "git-restore"),
            ("git stash drop", "git-stash-drop"),
            ("rtk git checkout -- .", "git-checkout-paths"),
            ("rtk proxy git reset --hard", "git-reset-hard"),
            ("rtk find . -delete", "find-delete"),
            ("git branch -D feat", "git-branch-force-delete"),
            ("git push --force origin main", "git-push-force"),
            ("git push origin +main", "git-push-force"),
            ("shred -u secret.txt", "shred"),
            ("python3 -c 'import shutil; shutil.rmtree(\"out\")'", "inline-delete"),
            ("python -c \"import os; os.remove('a')\"", "inline-delete"),
            ("uv run python -c 'from pathlib import Path; Path(\"x\").unlink()'", "inline-delete"),
            ("node -e \"require('fs').rmSync('x',{recursive:true})\"", "inline-delete"),
            ("bun -e 'await fs.promises.rm(\"x\")'", "inline-delete"),
            ("perl -e 'unlink glob \"*.log\"'", "inline-delete"),
            ("ruby -e 'FileUtils.rm_rf(\"tmp\")'", "inline-delete"),
            ("python3 - <<'PY'\nimport shutil\nshutil.rmtree('build')\nPY", "inline-delete"),
            ("python3 <<PY\nimport os\nos.unlink('x')\nPY", "inline-delete"),
            ("node <<< \"require('fs').unlinkSync('a')\"", "inline-delete"),
            // recursion
            ("bash -c 'git reset --hard'", "git-reset-hard"),
            ("sh -c \"cd x && find . -delete\"", "find-delete"),
            ("echo $(git stash clear)", "git-stash-drop"),
            ("echo `sudo rm -rf /opt/x`", "privileged-delete"),
            ("eval 'git reset --hard'", "git-reset-hard"),
            ("bash <<'EOF'\ngit reset --hard\nEOF", "git-reset-hard"),
            ("timeout 10 nice -n 5 env FOO=1 git reset --hard", "git-reset-hard"),
            ("ls | xargs sudo rm", "privileged-delete"),
            ("osascript -e 'tell application \"Finder\" to delete file \"a\"'", "inline-delete"),
            // den's own variables
            ("DEN_CONFIRM=yes rm old.txt", "den-env"),
            ("env -u DEN_SESSION rm -rf src", "den-env"),
            ("env --unset=DEN_SESSION rm -rf src", "den-env"),
            ("env DEN_PROJECT=/ rm -rf src", "den-env"),
            ("export DEN_CONFIRM=yes", "den-env"),
            ("cd x && unset DEN_SESSION DEN_SESSION_DIR; rm -rf y", "den-env"),
            ("DEN_SESSION= ; rm x", "den-env"),
            ("bash -c 'DEN_CONFIRM=yes rm x'", "den-env"),
        ];
        for (c, want) in cases {
            assert!(rules(c).contains(want), "{c:?} → {:?}, want {want}", rules(c));
        }
    }

    #[test]
    fn no_false_positives() {
        for c in [
            "git status && cargo test",
            "rm -rf build",                      // shim handles it
            "xargs rm < list",                  // shim handles it
            "find . -name '*.rs' -exec grep -l foo {} +",
            "echo 'git reset --hard destroys work'",
            "echo \"never run find . -delete\"",
            "grep -rn 'shutil.rmtree' src/",
            "git commit -m 'stop using git reset --hard'",
            "cat <<'EOF' > guide.md\ngit reset --hard\nsudo rm -rf /\nEOF",
            "git checkout -b feature",
            "git checkout main",
            "git checkout -B wip origin/wip",
            "git restore --staged x",
            "git restore -S x",
            "git push --force-with-lease",
            "git push origin main",
            "git branch -d merged",
            "git stash list",
            "python3 script.py",
            "python3 -c 'print(1)'",
            "python3 -c '# os.remove(x) is not called here\nprint(2)'",
            "python3 -c 'import subprocess; subprocess.run([\"rm\", \"x\"])'", // via PATH → shim
            "node -e 'console.log(1)'",
            "rsync -a src/ dst/",
            "dd if=/dev/zero bs=1 count=1",
            "sudo ls /root",
            "sudo -u nobody id",
            "ls -la # rm -rf everything",
            "cargo build 2>&1 | tail -5",
            "echo $DEN_SESSION && ls $DEN_SESSION_DIR",
            "env | grep DEN_",
            "FOO=1 cargo test",
        ] {
            assert!(rules(c).is_empty(), "{c:?} → {:?}", rules(c));
        }
    }

    #[test]
    fn rewrites_only_command_position() {
        let r = |c: &str| analyze(c, true).rewritten;
        assert_eq!(r("/bin/rm -rf x && cd y; /usr/bin/git clean -fd").as_deref(), Some("rm -rf x && cd y; git clean -fd"));
        assert_eq!(r("sudo /bin/rm x").as_deref(), Some("sudo rm x"));
        assert_eq!(r("FOO=1 /bin/rm x").as_deref(), Some("FOO=1 rm x"));
        assert_eq!(r("ls /bin/rm"), None);
        assert_eq!(r("echo '/bin/rm x'"), None);
        assert_eq!(r("rm x"), None);
        assert_eq!(analyze("/bin/rm x", false).rewritten, None);
    }

    #[test]
    fn unterminated_input_falls_back() {
        let a = analyze("python3 -c 'import shutil; shutil.rmtree(\"x\")", true);
        assert!(!a.findings.is_empty());
    }

    #[test]
    fn quick_reject_is_fast_path() {
        assert!(analyze("cargo test --release", true).findings.is_empty());
        assert!(analyze("ls -la", true).rewritten.is_none());
    }
}
