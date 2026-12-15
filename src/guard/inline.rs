//! Inline interpreter code: `python -c`, `node -e`, `perl -e`, `ruby -e`,
//! `php -r`, `osascript -e`, and heredocs / here-strings fed to an interpreter
//! (`python3 - <<'PY'`, `node <<<'…'`).
//!
//! Only native delete APIs are flagged. Shelling out (`os.system("rm x")`,
//! `subprocess.run(["rm", …])`, `execSync("rm …")`) goes through PATH and is
//! caught by den's shim with session context, so it is left alone.
//! Comments are stripped first so `# os.remove is dangerous` doesn't trip it.

use crate::guard::analyze::{Analysis, push};
use crate::guard::lex::Cmd;
use regex::Regex;
use std::sync::LazyLock;

#[derive(Clone, Copy, PartialEq)]
enum Lang {
    Python,
    Js,
    Perl,
    Ruby,
    Php,
    AppleScript,
}

fn lang_of(name: &str) -> Option<Lang> {
    let n = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    Some(match n {
        "python" | "pypy" | "uv" => Lang::Python,
        "node" | "nodejs" | "bun" | "deno" | "tsx" | "ts-node" => Lang::Js,
        "perl" => Lang::Perl,
        "ruby" => Lang::Ruby,
        "php" => Lang::Php,
        "osascript" => Lang::AppleScript,
        _ => return None,
    })
}

/// Flag that introduces inline code for each language.
fn code_flag(l: Lang, a: &str) -> bool {
    let short = |chars: &str| a.starts_with('-') && !a.starts_with("--") && a[1..].chars().any(|c| chars.contains(c));
    match l {
        Lang::Python => short("c"),
        Lang::Js => short("ep") || a == "--eval" || a == "--print" || a == "eval",
        Lang::Perl | Lang::Ruby => short("eE"),
        Lang::Php => short("r"),
        Lang::AppleScript => a == "-e",
    }
}

static PATTERNS: LazyLock<Vec<(Lang, Regex)>> = LazyLock::new(|| {
    let p = |l, r: &str| (l, Regex::new(r).unwrap());
    vec![
        p(Lang::Python, r"\b(os|posix)\s*\.\s*(remove|unlink|rmdir|removedirs)\s*\("),
        p(Lang::Python, r"\bshutil\s*\.\s*rmtree\s*\("),
        p(Lang::Python, r"\.\s*(unlink|rmdir)\s*\(\s*(missing_ok\s*=\s*\w+\s*)?\)"),
        p(Lang::Python, r"\bsend2trash\b"),
        p(Lang::Js, r"\b(rmSync|rmdirSync|unlinkSync)\s*\("),
        p(Lang::Js, r"\bfs(\.promises)?\s*\.\s*(rm|rmdir|unlink)\s*\("),
        p(Lang::Js, r"\b(Deno\.remove|Bun\.file\([^)]*\)\.delete)\b"),
        p(Lang::Js, r"\b(rimraf|fs-extra|del)\b.*\b(remove|sync|rimraf|deleteSync)\b"),
        p(Lang::Perl, r"\b(unlink|rmdir|rmtree|remove_tree)\b"),
        p(Lang::Ruby, r"\b(File\.(delete|unlink)|FileUtils\.(rm|rm_r|rm_rf|rm_f|remove|remove_dir|remove_entry|rmdir|rmtree))\b"),
        p(Lang::Ruby, r"\bDir\.(delete|rmdir|unlink)\b"),
        p(Lang::Php, r"\b(unlink|rmdir)\s*\("),
        p(Lang::AppleScript, r"(?i-u)\bdelete\s+(file|folder|item|every|POSIX file)"),
    ]
});

fn strip_comments(l: Lang, code: &str) -> String {
    code.lines()
        .map(|line| {
            let t = line.trim_start();
            let is_comment = match l {
                Lang::Python | Lang::Perl | Lang::Ruby => t.starts_with('#'),
                Lang::Js | Lang::Php => t.starts_with("//"),
                Lang::AppleScript => t.starts_with("--"),
            };
            if is_comment { "" } else { line }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn scan(l: Lang, code: &str) -> bool {
    let code = strip_comments(l, code);
    PATTERNS.iter().any(|(pl, r)| *pl == l && r.is_match(&code))
}

pub fn check(c: &Cmd, name: &str, args: &[&str], a: &mut Analysis) {
    // `uv run python -c …` / `python3 -m …` etc: find the interpreter word
    let (lang, rest) = match lang_of(name) {
        Some(Lang::Python) if name == "uv" => {
            let Some(p) = args.iter().position(|x| x.starts_with("python")) else { return };
            (Lang::Python, &args[p + 1..])
        }
        Some(l) => (l, args),
        None => return,
    };
    let mut hit = false;
    let mut i = 0;
    while i < rest.len() {
        if code_flag(lang, rest[i]) {
            if let Some(code) = rest.get(i + 1) {
                hit |= scan(lang, code);
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    // program on stdin: `python3 - <<PY`, `python3 <<PY`, `node <<<'…'`
    let reads_stdin = rest.iter().all(|x| x.starts_with('-')) || rest.first() == Some(&"-");
    if reads_stdin {
        for h in &c.heredocs {
            hit |= scan(lang, h);
        }
    }
    if hit {
        push(a, c, "inline-delete", "file deletion inside an inline script (not visible to den's shim)");
    }
}
