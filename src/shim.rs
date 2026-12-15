use crate::classify::{Class, Ctx, Scan};
use crate::config::Action;
use crate::session::{DeleteLog, TrashEntry, append_jsonl};
use crate::util::{find_real, human_size, now, parse_duration, resolve};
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
        if confirm(&ctx, &req, &scan)? {
            action = Action::Trash;
            result = "confirmed".into();
        } else {
            action = Action::Deny;
            result = "confirm_refused".into();
        }
    }
    let log = |result: &str| {
        let _ = append_jsonl(
            &ctx.session_dir.as_ref().unwrap().join("deletes.log"),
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
                if let Err(e) = trash_one(&sd, t, &req.cmd) {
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

fn trash_one(session_dir: &Path, p: &Path, cmd: &str) -> Result<PathBuf> {
    let rel = p.strip_prefix("/").unwrap_or(p);
    let mut dest = session_dir.join("trash/abs").join(rel);
    if std::fs::symlink_metadata(&dest).is_ok() {
        let mut n = 1;
        loop {
            let mut name = dest.file_name().unwrap_or_default().to_os_string();
            name.push(format!(".den{n}"));
            let cand = dest.with_file_name(name);
            if std::fs::symlink_metadata(&cand).is_err() {
                dest = cand;
                break;
            }
            n += 1;
        }
    }
    std::fs::create_dir_all(dest.parent().unwrap())?;
    if let Err(e) = std::fs::rename(p, &dest) {
        if e.raw_os_error() != Some(libc::EXDEV) {
            return Err(e.into());
        }
        let st = Command::new("/bin/cp")
            .arg("-RPp")
            .arg(p)
            .arg(&dest)
            .status()?;
        if !st.success() {
            bail!("copy to trash failed");
        }
        if std::fs::symlink_metadata(p)?.is_dir() {
            std::fs::remove_dir_all(p)?;
        } else {
            std::fs::remove_file(p)?;
        }
    }
    append_jsonl(
        &session_dir.join("trash.jsonl"),
        &TrashEntry {
            orig: p.display().to_string(),
            trashed: dest.display().to_string(),
            time: now(),
            cmd: cmd.into(),
        },
    )?;
    Ok(dest)
}

fn as_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn confirm(ctx: &Ctx, req: &Req, scan: &Scan) -> Result<bool> {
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
    Ok(dialog(&text, "Allow delete", timeout))
}

/// A blocking yes/no for the user; no answer, no GUI or any error is a no.
/// DEN_CONFIRM=no answers for them (headless machines); =yes in test builds only.
pub fn dialog(text: &str, yes: &str, timeout: u64) -> bool {
    // "yes" would let the agent answer for the user (`DEN_CONFIRM=yes rm …`),
    // so only test builds take it; "no" (headless machines) is always safe.
    match std::env::var("DEN_CONFIRM").ok().as_deref() {
        Some("yes") if cfg!(debug_assertions) => return true,
        Some("no") => return false,
        _ => {}
    }
    if !cfg!(target_os = "macos") {
        return false;
    }
    let script = format!(
        "display dialog \"{}\" with title \"den · delete confirmation\" buttons {{\"Block\", \"{yes}\"}} default button \"Block\" cancel button \"Block\" with icon caution giving up after {timeout}",
        as_escape(text)
    );
    let out = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let s = String::from_utf8_lossy(&o.stdout);
            s.contains(&format!("button returned:{yes}")) && !s.contains("gave up:true")
        }
        _ => false,
    }
}
