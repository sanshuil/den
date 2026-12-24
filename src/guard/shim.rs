use super::classify::{Class, Ctx, Scan};
use crate::config::Action;
use super::audit::DeleteLog;
use super::remember::{self, Span};
use crate::util::{canon, find_real, human_size, now, parse_duration, resolve, shims_dir};
use anyhow::{Context, Result, bail};
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const SHIMS: &[&str] = &["rm", "rmdir", "unlink", "git", "mktemp"];

/// Entry point when invoked as rm / rmdir / unlink / git / mktemp.
pub fn dispatch(name: &str, args: Vec<OsString>) -> ! {
    let in_session = std::env::var_os("DEN_SESSION").is_some_and(|s| !s.is_empty());
    if name == "mktemp" {
        exec_mktemp(in_session, args);
    }
    if !in_session || (name == "git" && !git_clean_deletes(&args)) {
        exec_real(name, &args);
    }
    let code = match run(name, &args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("den: internal error, delete blocked: {e:#}");
            1
        }
    };
    std::process::exit(code)
}

fn exec_real(name: &str, args: &[OsString]) -> ! {
    let real = find_real(name);
    let err = Command::new(&real).arg0(name).args(args).exec();
    eprintln!("den: cannot exec {}: {err}", real.display());
    std::process::exit(127)
}

/// macOS mktemp ignores $TMPDIR unless -t is used without a template path, so
/// inside a session add `-p $TMPDIR` when the caller gave no -p and no
/// absolute/relative template path.
fn exec_mktemp(in_session: bool, args: Vec<OsString>) -> ! {
    let tmp = std::env::var_os("TMPDIR").filter(|s| !s.is_empty());
    let mut args = args;
    if in_session && let Some(tmp) = tmp {
        let has_p = args.iter().any(|a| {
            let b = a.as_bytes();
            b == b"-p" || b.starts_with(b"--tmpdir") || (b.starts_with(b"-p") && b.len() > 2)
        });
        let has_path_template = args
            .iter()
            .any(|a| !a.as_bytes().starts_with(b"-") && a.as_bytes().contains(&b'/'));
        if !has_p && !has_path_template {
            let mut v = vec![OsString::from("-p"), tmp];
            v.extend(args);
            args = v;
        }
    }
    exec_real("mktemp", &args)
}

struct Req {
    cmd: String,
    targets: Vec<PathBuf>,
    recursive: bool,
    verbose: bool,
    errors: i32,
}

fn cmdline(name: &str, args: &[OsString]) -> String {
    let mut s = name.to_string();
    for a in args {
        s.push(' ');
        s.push_str(&a.to_string_lossy());
    }
    if s.len() > 300 {
        s.truncate(300);
        s.push('…');
    }
    s
}

fn run(name: &str, args: &[OsString]) -> Result<i32> {
    let ctx = Ctx::from_env()?;
    let req = match name {
        "rm" => parse_rm(&ctx, name, args)?,
        "rmdir" | "unlink" => parse_plain(&ctx, name, args)?,
        "git" => parse_git_clean(&ctx, args)?,
        _ => bail!("unknown shim {name}"),
    };
    if req.targets.is_empty() {
        return Ok(req.errors.min(1));
    }
    let scan = ctx.scan(&req.targets, req.recursive);
    let mut action = scan.action;
    let mut result = action.as_str().to_string();
    if action == Action::Confirm {
        let sd = ctx.session_dir.clone().context("no session dir")?;
        // Only deletes that ask for their size alone, all files this session
        // made. A policy of created = "confirm" keeps asking.
        let dirs = if scan.worst == Class::Created && ctx.action_for(Class::Created) < Action::Confirm {
            remember::dirs(&req.targets)
        } else {
            None
        };
        if dirs.is_some() && remember::covers(&sd, &req.targets) {
            action = Action::Trash;
            result = "remembered".into();
        } else {
            match confirm(&ctx, &req, &scan, dirs.as_deref(), remember::turn(&sd).is_some())? {
                Answer::Block => {
                    action = Action::Deny;
                    result = "confirm_refused".into();
                }
                Answer::Once => {
                    action = Action::Trash;
                    result = "confirmed".into();
                }
                Answer::Remember(span) => {
                    action = Action::Trash;
                    result = "confirmed".into();
                    if let Err(e) = remember::add(&sd, dirs.as_deref().unwrap_or_default(), span) {
                        eprintln!("den: could not remember the answer: {e:#}");
                    }
                }
            }
        }
    }
    let log = |result: &str| {
        super::audit::record(
            ctx.session_dir.as_ref().unwrap(),
            &DeleteLog {
                time: now(),
                cmd: req.cmd.clone(),
                targets: req.targets.iter().map(|p| p.display().to_string()).collect(),
                class: scan.worst.as_str().into(),
                action: scan.action.as_str().into(),
                result: result.into(),
            },
        );
    };
    match action {
        Action::Allow => {
            log(&result);
            exec_real(name, args);
        }
        Action::Trash => {
            let sd = ctx.session_dir.clone().unwrap();
            for t in &req.targets {
                // earlier targets may already be in the trash: record the
                // attempt before bailing so deletes.log matches trash.jsonl
                if let Err(e) = crate::recovery::trash::put(&sd, t, &req.cmd) {
                    log("trash_failed");
                    return Err(e.context(format!("trash {}", t.display())));
                }
                if req.verbose {
                    println!("{}", ctx.display(t));
                }
            }
            log(&result);
            Ok(req.errors.min(1))
        }
        Action::Deny | Action::Confirm => {
            log(&result);
            let shown: Vec<String> = req.targets.iter().take(8).map(|p| ctx.display(p)).collect();
            let more = if req.targets.len() > 8 {
                format!(" (+{} more)", req.targets.len() - 8)
            } else {
                String::new()
            };
            let why = if result == "confirm_refused" {
                "the user did not approve it"
            } else {
                "policy denies it"
            };
            eprintln!(
                "den: blocked delete of {} path(s) [{}], {why}: {}{more}\n\
                 den: ask the user to delete it themselves, or keep scratch files under $TMPDIR",
                req.targets.len(),
                scan.worst.as_str(),
                shown.join(" "),
            );
            Ok(1)
        }
    }
}

fn parse_rm(ctx: &Ctx, name: &str, args: &[OsString]) -> Result<Req> {
    let (mut recursive, mut force, mut dir, mut verbose) = (false, false, false, false);
    let mut paths = Vec::new();
    let mut opts_done = false;
    for a in args {
        let b = a.as_bytes();
        if !opts_done && b == b"--" {
            opts_done = true;
        } else if !opts_done && b.starts_with(b"--") {
            match b {
                b"--recursive" => recursive = true,
                b"--force" => force = true,
                b"--dir" => dir = true,
                b"--verbose" => verbose = true,
                b"--interactive" | b"--one-file-system" | b"--preserve-root"
                | b"--no-preserve-root" => {}
                _ => bail!("unsupported option {}", a.to_string_lossy()),
            }
        } else if !opts_done && b.len() > 1 && b[0] == b'-' {
            for c in &b[1..] {
                match c {
                    b'r' | b'R' => recursive = true,
                    b'f' => force = true,
                    b'd' => dir = true,
                    b'v' => verbose = true,
                    b'i' | b'I' | b'P' | b'W' | b'x' => {}
                    _ => bail!("unsupported option -{}", *c as char),
                }
            }
        } else {
            paths.push(PathBuf::from(a));
        }
    }
    let mut errors = 0;
    let mut targets = Vec::new();
    for p in paths {
        let abs = resolve(&p, &ctx.cwd);
        match std::fs::symlink_metadata(&abs) {
            Err(_) => {
                if !force {
                    eprintln!("{name}: {}: No such file or directory", p.display());
                    errors += 1;
                }
            }
            Ok(md) if md.is_dir() && !recursive => {
                let empty = std::fs::read_dir(&abs).map(|mut d| d.next().is_none()).unwrap_or(false);
                if dir && empty {
                    targets.push(abs);
                } else {
                    let why = if dir { "Directory not empty" } else { "is a directory" };
                    eprintln!("{name}: {}: {why}", p.display());
                    errors += 1;
                }
            }
            Ok(_) => targets.push(abs),
        }
    }
    Ok(Req {
        cmd: cmdline(name, args),
        targets,
        recursive,
        verbose,
        errors,
    })
}

fn parse_plain(ctx: &Ctx, name: &str, args: &[OsString]) -> Result<Req> {
    let mut errors = 0;
    let mut targets = Vec::new();
    let mut parents = false;
    for a in args {
        let b = a.as_bytes();
        if b == b"--" {
            continue;
        }
        if name == "rmdir" && (b == b"-p" || b == b"--parents") {
            parents = true;
            continue;
        }
        if b.starts_with(b"-") && b.len() > 1 {
            bail!("unsupported option {}", a.to_string_lossy());
        }
        let abs = resolve(Path::new(a), &ctx.cwd);
        match std::fs::symlink_metadata(&abs) {
            Err(_) => {
                eprintln!("{name}: {}: No such file or directory", a.to_string_lossy());
                errors += 1;
            }
            Ok(md) if name == "rmdir" && !md.is_dir() => {
                eprintln!("{name}: {}: Not a directory", a.to_string_lossy());
                errors += 1;
            }
            Ok(_) if name == "rmdir"
                && std::fs::read_dir(&abs).map(|mut d| d.next().is_some()).unwrap_or(true) =>
            {
                eprintln!("{name}: {}: Directory not empty", a.to_string_lossy());
                errors += 1;
            }
            Ok(md) if name == "unlink" && md.is_dir() => {
                eprintln!("{name}: {}: is a directory", a.to_string_lossy());
                errors += 1;
            }
            Ok(_) => targets.push(abs),
        }
    }
    if parents {
        bail!("rmdir -p is not supported inside a den session");
    }
    Ok(Req {
        cmd: cmdline(name, args),
        targets,
        recursive: false,
        verbose: false,
        errors,
    })
}

/// Global git options that take a separate value argument.
const GIT_VALUE_OPTS: &[&str] = &["-C", "-c", "--git-dir", "--work-tree", "--namespace"];

fn git_subcommand(args: &[OsString]) -> Option<usize> {
    let mut i = 0;
    while i < args.len() {
        let s = args[i].to_string_lossy();
        if GIT_VALUE_OPTS.contains(&s.as_ref()) {
            i += 2;
        } else if s.starts_with('-') {
            i += 1;
        } else {
            return Some(i);
        }
    }
    None
}

/// Flag letters of a short option cluster (`-fdx` → "fdx"). `-e` takes a
/// value, so anything after an `e` is a pattern, not flags (`-fenode`).
fn short_flags(s: &str) -> Option<&str> {
    if !s.starts_with('-') || s.starts_with("--") || s.len() < 2 {
        return None;
    }
    let f = &s[1..];
    Some(f.find('e').map_or(f, |i| &f[..i]))
}

/// Would this git invocation delete files? True for `git clean` that is not
/// a dry run and that git would actually carry out: with -f, with -i, or
/// without either when clean.requireForce is off (`-c clean.requireForce=false`
/// or the user's gitconfig).
fn git_clean_deletes(args: &[OsString]) -> bool {
    let Some(i) = git_subcommand(args) else { return false };
    if args[i] != "clean" {
        return false;
    }
    let (mut force, mut interactive) = (false, false);
    let mut k = i + 1;
    while k < args.len() {
        let s = args[k].to_string_lossy();
        k += 1;
        if s == "--" {
            break;
        }
        if s == "-e" || s == "--exclude" {
            k += 1; // its value
            continue;
        }
        let fl = short_flags(&s).unwrap_or("");
        if s == "--dry-run" || fl.contains('n') {
            return false;
        }
        force |= s == "--force" || fl.contains('f');
        interactive |= s == "--interactive" || fl.contains('i');
    }
    force || interactive || !git_require_force(&args[..i])
}

/// clean.requireForce as git itself resolves it for these global options
/// (-C, -c, --git-dir …). Defaults to true, like git.
fn git_require_force(global: &[OsString]) -> bool {
    let out = Command::new(find_real("git"))
        .args(global)
        .args(["config", "--type=bool", "--get", "clean.requireForce"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    !matches!(out, Ok(o) if String::from_utf8_lossy(&o.stdout).trim() == "false")
}

fn parse_git_clean(ctx: &Ctx, args: &[OsString]) -> Result<Req> {
    let i = git_subcommand(args).context("no git subcommand")?;
    let mut base = ctx.cwd.clone();
    let mut j = 0;
    while j < i {
        if args[j] == "-C" && j + 1 < i {
            base = resolve(Path::new(&args[j + 1]), &base);
        }
        j += if GIT_VALUE_OPTS.contains(&args[j].to_string_lossy().as_ref()) { 2 } else { 1 };
    }
    let mut dry: Vec<OsString> = args[..=i].to_vec();
    dry.push("-n".into());
    // -q would silence the "Would remove" listing we rely on
    let mut opts = true;
    for a in &args[i + 1..] {
        let s = a.to_string_lossy();
        if !opts {
            dry.push(a.clone());
            continue;
        }
        if s == "--" {
            opts = false;
        }
        if s == "--interactive" || short_flags(&s).is_some_and(|f| f.contains('i')) {
            bail!("git clean -i is not supported inside a den session");
        }
        if s == "--quiet" {
            continue;
        }
        if let Some(fl) = short_flags(&s)
            && fl.contains('q')
        {
            // drop q from the flag letters, keep an attached -e value as is
            let rest: String = fl.chars().filter(|c| *c != 'q').collect();
            let rest = format!("{rest}{}", &s[1 + fl.len()..]);
            if !rest.is_empty() {
                dry.push(format!("-{rest}").into());
            }
            continue;
        }
        dry.push(a.clone());
    }
    let out = Command::new(find_real("git"))
        .args(&dry)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .context("run git clean -n")?;
    if !out.status.success() {
        bail!("git clean -n failed");
    }
    let mut targets = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(p) = line.strip_prefix("Would remove ") {
            targets.push(resolve(Path::new(p.trim_end_matches('/')), &base));
        }
    }
    Ok(Req {
        cmd: cmdline("git", args),
        targets,
        recursive: true,
        verbose: false,
        errors: 0,
    })
}

fn as_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

enum Answer {
    Block,
    Once,
    Remember(Span),
}

/// Ask the user. `dirs`: what "Remember" would cover (None = not offered);
/// `reply`: den can tell when the agent's current reply is over.
fn confirm(ctx: &Ctx, req: &Req, scan: &Scan, dirs: Option<&[PathBuf]>, reply: bool) -> Result<Answer> {
    let timeout = parse_duration(&ctx.cfg.delete.confirm_timeout)?.max(1.0) as u64;
    let mut list: Vec<String> = req.targets.iter().take(8).map(|p| ctx.display(p)).collect();
    if req.targets.len() > 8 {
        list.push(format!("… and {} more", req.targets.len() - 8));
    }
    let what = match scan.worst {
        Class::Existing => "files that existed before this session",
        Class::Outside => "files outside the project",
        Class::Created => "files this session created",
        _ => "files",
    };
    let text = format!(
        "An agent wants to delete {what}.\n\nSession: {}\nProject: {}\nCommand: {}\n\n{} item(s), {}:\n{}\n\nAllowed deletes go to the session trash (den restore).\nNo answer in {timeout}s = blocked.",
        ctx.session.as_deref().unwrap_or("-"),
        ctx.project.display(),
        req.cmd,
        scan.count,
        human_size(scan.bytes),
        list.join("\n"),
    );
    let Some(dirs) = dirs else {
        return Ok(if dialog(&text, ALLOW, timeout) { Answer::Once } else { Answer::Block });
    };
    // test builds only, like DEN_CONFIRM=yes
    if cfg!(debug_assertions) {
        match std::env::var("DEN_CONFIRM").ok().as_deref() {
            Some("yes") => return Ok(Answer::Once),
            Some("reply") if reply => return Ok(Answer::Remember(Span::Reply)),
            Some("minutes") => return Ok(Answer::Remember(Span::Minutes)),
            Some("session") => return Ok(Answer::Remember(Span::Session)),
            _ => {}
        }
    }
    if no_dialog() {
        return Ok(Answer::Block);
    }
    const REMEMBER: &str = "Remember...";
    match ask(&text, &["Block", REMEMBER, ALLOW], true, timeout).as_deref() {
        Some(ALLOW) => {}
        Some(REMEMBER) => return Ok(ask_span(dirs, reply, timeout.min(30)).map_or(Answer::Once, Answer::Remember)),
        _ => return Ok(Answer::Block),
    }
    Ok(Answer::Once)
}

/// Second step of "Remember...": for how long. No answer = just this once.
fn ask_span(dirs: &[PathBuf], reply: bool, timeout: u64) -> Option<Span> {
    let minutes = format!("{} minutes", remember::MINUTES);
    let first = if reply { "This reply" } else { "Just once" };
    let list: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
    let text = format!(
        "Stop asking about large deletes of files this session created, directly in:\n{}\n\n\
         They still go to the session trash. Files from before the session always ask.\n\
         Undo: den forget <session>\n\nNo answer in {timeout}s = just this once.",
        list.join("\n")
    );
    match ask(&text, &[first, &minutes, "Whole session"], false, timeout)?.as_str() {
        "This reply" => Some(Span::Reply),
        "Whole session" => Some(Span::Session),
        b if b == minutes => Some(Span::Minutes),
        _ => None,
    }
}

const ALLOW: &str = "Allow delete";

fn no_dialog() -> bool {
    !cfg!(target_os = "macos") || std::env::var("DEN_CONFIRM").is_ok_and(|v| v == "no")
}

/// A blocking yes/no for the user; no answer, no GUI or any error is a no.
/// DEN_CONFIRM=no answers for them (headless machines); =yes in test builds only.
pub fn dialog(text: &str, yes: &str, timeout: u64) -> bool {
    // "yes" would let the agent answer for the user (`DEN_CONFIRM=yes rm …`),
    // so only test builds take it; "no" (headless machines) is always safe.
    if cfg!(debug_assertions) && std::env::var("DEN_CONFIRM").is_ok_and(|v| v == "yes") {
        return true;
    }
    !no_dialog() && ask(text, &["Block", yes], true, timeout).as_deref() == Some(yes)
}

/// The first button is the default; with `cancel` it is Esc's too.
fn script(text: &str, buttons: &[&str], cancel: bool, timeout: u64) -> String {
    let list: Vec<String> = buttons.iter().map(|b| format!("\"{}\"", as_escape(b))).collect();
    let cancel = if cancel { format!(" cancel button {}", list[0]) } else { String::new() };
    format!(
        "display dialog \"{}\" with title \"den · delete confirmation\" buttons {{{}}} default button {}{cancel} with icon caution giving up after {timeout}",
        as_escape(text),
        list.join(", "),
        list[0],
    )
}

/// The button the user clicked; None = cancelled, timed out or no GUI.
fn ask(text: &str, buttons: &[&str], cancel: bool, timeout: u64) -> Option<String> {
    let o = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script(text, buttons, cancel, timeout))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !o.status.success() {
        return None;
    }
    clicked(&String::from_utf8_lossy(&o.stdout), buttons)
}

/// Parse "button returned:X, gave up:false".
fn clicked(out: &str, buttons: &[&str]) -> Option<String> {
    let b = out.trim().strip_prefix("button returned:")?.strip_suffix(", gave up:false")?;
    buttons.contains(&b).then(|| b.to_string())
}

/// Point ~/.den/shims/{rm,…} at this binary.
pub fn ensure_shims() -> Result<PathBuf> {
    let dir = shims_dir();
    std::fs::create_dir_all(&dir)?;
    let me = canon(&std::env::current_exe().context("current_exe")?);
    for name in SHIMS {
        let link = dir.join(name);
        if std::fs::read_link(&link).ok().as_deref() == Some(me.as_path()) {
            continue;
        }
        // several shells start at once: build aside, then rename over (atomic)
        let tmp = dir.join(format!(".{name}.{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        std::os::unix::fs::symlink(&me, &tmp)
            .with_context(|| format!("symlink {}", tmp.display()))?;
        std::fs::rename(&tmp, &link).with_context(|| format!("rename to {}", link.display()))?;
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialog_answers() {
        let b = ["Block", "Remember...", ALLOW];
        assert_eq!(clicked("button returned:Allow delete, gave up:false\n", &b).as_deref(), Some(ALLOW));
        assert_eq!(clicked("button returned:Remember..., gave up:false\n", &b).as_deref(), Some("Remember..."));
        assert_eq!(clicked("button returned:, gave up:true\n", &b), None);
        assert_eq!(clicked("", &b), None);
    }

    /// Compile, don't run: a syntax error would block every delete.
    #[cfg(target_os = "macos")]
    #[test]
    fn dialog_scripts_compile() {
        let d = tempfile::tempdir().unwrap();
        for (b, c) in [(&["Block", "Remember...", ALLOW][..], true), (&["This reply", "30 minutes", "Whole session"][..], false)] {
            let st = Command::new("/usr/bin/osacompile")
                .arg("-o")
                .arg(d.path().join("x.scpt"))
                .arg("-e")
                .arg(script("a \"quoted\" \\ text\nline 2 …", b, c, 5))
                .status()
                .unwrap();
            assert!(st.success());
        }
    }
}
