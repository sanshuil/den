use crate::classify::Ctx;
use crate::config::{self, Action};
use crate::session::{self, Session, TrashEntry};
use crate::shim::SHIMS;
use crate::util::*;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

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

pub fn created_files(project: &Path, start: f64, skip: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let walker = ignore::WalkBuilder::new(project)
        .hidden(false)
        .git_ignore(true)
        .git_exclude(true)
        .require_git(false)
        .filter_entry(|e| {
            let n = e.file_name();
            n != ".git" && n != "node_modules" && n != "target"
        })
        .build();
    for e in walker.flatten() {
        let p = e.path();
        if p.starts_with(skip) || !e.file_type().is_some_and(|t| t.is_file() || t.is_symlink()) {
            continue;
        }
        if birthtime(p).is_some_and(|b| b >= start) {
            out.push(
                p.strip_prefix(project)
                    .unwrap_or(p)
                    .display()
                    .to_string(),
            );
        }
        if out.len() >= 10000 {
            break;
        }
    }
    out.sort();
    out
}

#[cfg(unix)]
fn set_parent_signals(ignore: bool) {
    let h = if ignore { libc::SIG_IGN } else { libc::SIG_DFL };
    unsafe {
        libc::signal(libc::SIGINT, h);
        libc::signal(libc::SIGQUIT, h);
    }
}

pub fn run(name: Option<String>, cmd: Vec<String>) -> Result<i32> {
    if cmd.is_empty() {
        bail!("usage: den run [--name NAME] -- <command...>");
    }
    if std::env::var_os("DEN_SESSION").is_some_and(|s| !s.is_empty()) {
        eprintln!("den: already inside a session, running without a new one");
        let st = Command::new(&cmd[0]).args(&cmd[1..]).status()?;
        return Ok(st.code().unwrap_or(1));
    }
    let _ = gc(false);
    let shims = ensure_shims()?;
    let cwd = canon(&std::env::current_dir()?);
    let cfg = config::load(Some(&cwd))?; // fail early on a broken config
    let agent = name.unwrap_or_else(|| {
        Path::new(&cmd[0])
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "session".into())
    });
    let mut s = session::create(&agent, &cmd, &cwd)?;
    let tmp = canon(&s.tmp());
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![shims.clone()];
    paths.extend(std::env::split_paths(&path).filter(|p| canon(p) != canon(&shims)));
    let new_path = std::env::join_paths(paths)?;

    eprintln!("den: session {} · tmp {}", s.meta.id, tmp.display());
    let mut child = Command::new(&cmd[0]);
    child
        .args(&cmd[1..])
        .env("DEN_SESSION", &s.meta.id)
        .env("DEN_SESSION_DIR", canon(&s.dir))
        .env("DEN_PROJECT", &cwd)
        .env("DEN_START", format!("{:.6}", s.meta.start))
        .env("TMPDIR", format!("{}/", tmp.display()))
        .env("TMP", &tmp)
        .env("TEMP", &tmp)
        .env("PATH", new_path);
    set_parent_signals(true);
    let status = child.status();
    set_parent_signals(false);
    let code = match status {
        Ok(st) => {
            use std::os::unix::process::ExitStatusExt;
            st.code().or(st.signal().map(|g| 128 + g)).unwrap_or(1)
        }
        Err(e) => {
            eprintln!("den: cannot start {}: {e}", cmd[0]);
            127
        }
    };
    let created = created_files(&cwd, s.meta.start, &den_home());
    std::fs::write(s.dir.join("created.txt"), created.join("\n"))?;
    s.meta.end = Some(now());
    s.meta.exit_code = Some(code);
    s.save()?;
    summary(&s, &created);
    let _ = cfg;
    Ok(code)
}

fn counts(s: &Session) -> (usize, usize, usize) {
    let logs = s.delete_logs();
    let blocked = logs
        .iter()
        .filter(|l| matches!(l.result.as_str(), "deny" | "confirm_refused" | "hook_deny"))
        .count();
    (s.created().len(), s.trash_entries().len(), blocked)
}

pub fn summary(s: &Session, created: &[String]) {
    let (_, trashed, blocked) = counts(s);
    let dur = s.meta.end.unwrap_or_else(now) - s.meta.start;
    eprintln!(
        "\nden: session {} ended ({}) · tmp {} · {} new file(s) in project · {} trashed · {} blocked",
        s.meta.id,
        human_dur(dur),
        human_size(dir_size(&s.tmp())),
        created.len(),
        trashed,
        blocked
    );
    for f in created.iter().take(10) {
        eprintln!("  + {f}");
    }
    if created.len() > 10 {
        eprintln!("  … {} more", created.len() - 10);
    }
    let ch = crate::snapshot::changes(&s.dir, Path::new(&s.meta.cwd));
    if !ch.is_empty() {
        let del = ch.iter().filter(|c| c.1 == crate::snapshot::Change::Deleted).count();
        eprintln!(
            "den: {} file(s) with no git copy were modified and {del} deleted; \
             the versions from session start: den restore --snapshot <path>",
            ch.len() - del
        );
    }
    eprintln!("den: details: den show {}", s.meta.id);
}

pub fn ls() -> Result<()> {
    let all = session::all();
    if all.is_empty() {
        println!("no sessions");
        return Ok(());
    }
    println!(
        "{:<34} {:<8} {:>6} {:>8} {:>5} {:>7} {:>7}  PROJECT",
        "ID", "STATUS", "AGE", "TMP", "NEW", "TRASHED", "BLOCKED"
    );
    let home = home_dir().display().to_string();
    for s in all {
        let (new, trashed, blocked) = counts(&s);
        let status = if s.meta.running() {
            "running".to_string()
        } else if s.meta.end.is_none() && s.meta.pid == 0 {
            // attached from a shell: no process of its own, only an idle clock
            if now() - s.last_active() < 900.0 { "active" } else { "idle" }.to_string()
        } else if s.meta.end.is_none() {
            "crashed".to_string()
        } else {
            match s.meta.exit_code {
                Some(c) => format!("exit {c}"),
                None => "ended".to_string(),
            }
        };
        let proj = s.meta.cwd.replacen(&home, "~", 1);
        let proj = if s.meta.source == "run" { proj } else { format!("{proj}  [{}]", s.meta.source) };
        println!(
            "{:<34} {:<8} {:>6} {:>8} {:>5} {:>7} {:>7}  {}",
            s.meta.id,
            status,
            human_dur(now() - s.meta.start),
            human_size(dir_size(&s.tmp())),
            new,
            trashed,
            blocked,
            proj
        );
    }
    Ok(())
}

pub fn show(q: &str) -> Result<()> {
    let s = session::find(q)?;
    let m = &s.meta;
    println!("session  {}", m.id);
    println!("command  {}", m.cmd.join(" "));
    println!("project  {}", m.cwd);
    println!(
        "time     {} → {}",
        local_time(m.start, false),
        m.end.map(|e| local_time(e, false)).unwrap_or_else(|| {
            if m.running() {
                "running".into()
            } else if m.pid == 0 {
                format!("last active {}", local_time(s.last_active(), false))
            } else {
                "crashed (no end)".into()
            }
        })
    );
    if let Some(c) = m.exit_code {
        println!("exit     {c}");
    }
    println!("dir      {}", s.dir.display());
    if let Some(sid) = &m.agent_session {
        println!("agent    {} session {sid}", m.source);
        if let Some(d) = crate::claudetmp::find(sid) {
            println!("claude   {} ({})", d.path.display(), human_size(d.bytes));
        }
    }

    let tmp = s.tmp();
    let files: Vec<_> = walkdir::WalkDir::new(&tmp)
        .min_depth(1)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .collect();
    println!("\ntmp: {} file(s), {}", files.len(), human_size(dir_size(&tmp)));
    for e in files.iter().take(15) {
        println!("  {}", e.path().strip_prefix(&tmp).unwrap_or(e.path()).display());
    }
    if files.len() > 15 {
        println!("  … {} more", files.len() - 15);
    }

    let created = s.created();
    println!("\nnew files in project: {}", created.len());
    for f in created.iter().take(30) {
        println!("  + {f}");
    }
    if created.len() > 30 {
        println!("  … {} more", created.len() - 30);
    }

    if let Some(i) = crate::snapshot::info(&s.dir) {
        match &i.skipped {
            Some(why) => println!("\nsnapshot: none ({why})"),
            None => println!(
                "\nsnapshot: {} file(s) with no git copy at session start, {} saved{}{}",
                i.listed,
                i.saved,
                if i.partial { " (partial: limit reached)" } else { "" },
                if i.unstable > 0 { format!(", {} kept changing while copied (not saved)", i.unstable) } else { String::new() }
            ),
        }
        let ch = crate::snapshot::changes(&s.dir, Path::new(&m.cwd));
        for (rel, c) in ch.iter().take(30) {
            let mark = if *c == crate::snapshot::Change::Deleted { "deleted " } else { "modified" };
            println!("  {mark}  {}", rel.display());
        }
        if ch.len() > 30 {
            println!("  … {} more", ch.len() - 30);
        }
        if !ch.is_empty() {
            println!("  restore: den restore --snapshot <path> --session {}", m.id);
        }
    }

    let trash = s.trash_entries();
    println!("\ntrash: {} item(s)", trash.len());
    for t in &trash {
        println!("  {}  ({})", t.orig, local_time(t.time, false));
    }
    if !trash.is_empty() {
        println!("  restore: den restore <path>  |  den restore --session {} --all", m.id);
    }

    let logs = s.delete_logs();
    println!("\ndelete log: {} decision(s)", logs.len());
    for l in logs.iter().rev().take(15).rev() {
        println!(
            "  {}  {:<15} {:<9} {}",
            &local_time(l.time, false)[11..],
            l.result,
            l.class,
            l.cmd
        );
    }
    Ok(())
}

fn remove_session(s: &Session) -> Result<u64> {
    let size = s.purge_tmp()? + dir_size(&s.dir);
    std::fs::remove_dir_all(&s.dir).with_context(|| format!("remove {}", s.dir.display()))?;
    Ok(size)
}

pub fn clean(id: Option<String>, older: Option<String>, ended: bool) -> Result<()> {
    let targets: Vec<Session> = if let Some(q) = id {
        vec![session::find(&q)?]
    } else if let Some(o) = older {
        let secs = parse_duration(&o)?;
        session::all()
            .into_iter()
            .filter(|s| now() - s.meta.start > secs)
            .collect()
    } else if ended {
        session::all()
    } else {
        bail!("usage: den clean <id> | --older 3d | --ended");
    };
    let (mut n, mut freed) = (0, 0u64);
    for s in targets {
        if s.meta.running() {
            eprintln!("skip running session {}", s.meta.id);
            continue;
        }
        let t = s.trash_entries().len();
        if t > 0 {
            eprintln!("note: {} had {t} trashed item(s), now gone", s.meta.id);
        }
        freed += remove_session(&s)?;
        n += 1;
    }
    println!("removed {n} session(s), freed {}", human_size(freed));
    Ok(())
}

pub fn gc(verbose: bool) -> Result<()> {
    let cfg = config::load(None)?;
    let tmp_secs = parse_duration(&cfg.tmp.expire)?;
    let all_secs = parse_duration(&cfg.session.expire)?;
    let (mut n, mut nt, mut freed) = (0, 0, 0u64);
    for s in session::all() {
        if s.meta.running() {
            continue;
        }
        // two stages: scratch files go first, the record (trash, snapshot,
        // logs) stays restorable for session.expire
        let idle = now() - s.last_active();
        if idle > all_secs {
            freed += remove_session(&s)?;
            n += 1;
        } else if idle > tmp_secs && s.tmp().is_dir() {
            freed += s.purge_tmp()?;
            nt += 1;
        }
    }
    if verbose {
        println!(
            "gc: removed {n} session(s) idle > {} and the tmp dir of {nt} idle > {}, freed {}",
            cfg.session.expire,
            cfg.tmp.expire,
            human_size(freed)
        );
    }
    // The Claude tmp sweep walks every session dir. `den gc` always does it;
    // the implicit gc on session start/end at most once an hour.
    let stamp = den_home().join("claude-gc.stamp");
    let recent = std::fs::metadata(&stamp)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|d| d.as_secs() < 3600);
    if cfg.claude_tmp.clean && (verbose || !recent) {
        let _ = std::fs::create_dir_all(den_home()).and_then(|_| std::fs::write(&stamp, ""));
        let (cn, cf, _) = crate::claudetmp::gc(parse_duration(&cfg.claude_tmp.expire)?, false)?;
        if verbose {
            println!(
                "gc: removed {cn} idle Claude tmp dir(s) in {} (idle > {}), freed {}",
                crate::claudetmp::root().display(),
                cfg.claude_tmp.expire,
                human_size(cf)
            );
        }
    }
    Ok(())
}

pub fn restore(path: Option<String>, session_q: Option<String>, all: bool, force: bool) -> Result<()> {
    let mut entries: Vec<(TrashEntry, PathBuf)> = Vec::new();
    if let Some(q) = &session_q {
        let s = session::find(q)?;
        for e in s.trash_entries() {
            entries.push((e, s.dir.clone()));
        }
    } else {
        for s in session::all() {
            for e in s.trash_entries() {
                entries.push((e, s.dir.clone()));
            }
        }
    }
    entries.sort_by(|a, b| b.0.time.total_cmp(&a.0.time));
    let picked: Vec<TrashEntry> = if all && session_q.is_some() {
        entries.into_iter().map(|e| e.0).collect()
    } else if let Some(p) = path {
        let abs = resolve(Path::new(&p), &canon(&std::env::current_dir()?));
        let abs_s = abs.display().to_string();
        let hit = entries
            .into_iter()
            .find(|(e, _)| e.orig == abs_s || e.orig == p)
            .with_context(|| format!("{p} not found in any session trash"))?;
        vec![hit.0]
    } else {
        bail!("usage: den restore <path> | den restore --session <id> --all");
    };
    let mut done = std::collections::HashSet::new();
    for e in picked {
        if !done.insert(e.orig.clone()) {
            continue;
        }
        let src = PathBuf::from(&e.trashed);
        let dst = PathBuf::from(&e.orig);
        if std::fs::symlink_metadata(&src).is_err() {
            eprintln!("missing in trash (already restored?): {}", e.orig);
            continue;
        }
        if std::fs::symlink_metadata(&dst).is_ok() {
            if !force {
                eprintln!("exists, skipped (use --force): {}", e.orig);
                continue;
            }
            let backup = PathBuf::from(format!("{}.den-replaced", e.orig));
            std::fs::rename(&dst, &backup)?;
            eprintln!("moved existing {} → {}", e.orig, backup.display());
        }
        if let Some(par) = dst.parent() {
            std::fs::create_dir_all(par)?;
        }
        std::fs::rename(&src, &dst).with_context(|| format!("restore {}", e.orig))?;
        println!("restored {}", e.orig);
    }
    Ok(())
}

/// Put back a file as it was when a session started (from its snapshot).
/// Newest session that has a copy wins unless --session names one.
pub fn restore_snapshot(path: Option<String>, session_q: Option<String>, force: bool) -> Result<()> {
    let p = path.context("usage: den restore --snapshot <path> [--session <id>] [--force]")?;
    let abs = resolve(Path::new(&p), &canon(&std::env::current_dir()?));
    let sessions = match &session_q {
        Some(q) => vec![session::find(q)?],
        None => session::all(),
    };
    let (s, src) = sessions
        .into_iter()
        .rev()
        .find_map(|s| {
            let c = crate::snapshot::copy_of(&s.dir, &canon(Path::new(&s.meta.cwd)), &abs)?;
            Some((s, c))
        })
        .with_context(|| format!("{p} is in no session snapshot (clean tracked files are not copied: use git)"))?;
    if std::fs::symlink_metadata(&abs).is_ok() {
        if !force {
            bail!("{} exists; use --force (the current file is kept as {}.den-replaced)", abs.display(), abs.display());
        }
        let backup = PathBuf::from(format!("{}.den-replaced", abs.display()));
        std::fs::rename(&abs, &backup)?;
        eprintln!("moved existing {} → {}", abs.display(), backup.display());
    }
    crate::snapshot::copy_out(&src, &abs).with_context(|| format!("restore {}", abs.display()))?;
    println!(
        "restored {} as of {} (session {})",
        abs.display(),
        local_time(s.meta.start, false),
        s.meta.id
    );
    Ok(())
}

pub fn check_delete(paths: Vec<String>) -> Result<i32> {
    let ctx = Ctx::from_env()?;
    let abs: Vec<PathBuf> = paths
        .iter()
        .map(|p| resolve(Path::new(p), &ctx.cwd))
        .filter(|p| std::fs::symlink_metadata(p).is_ok())
        .collect();
    let scan = ctx.scan(&abs, true);
    let action = if abs.is_empty() { Action::Allow } else { scan.action };
    let v = serde_json::json!({
        "action": action.as_str(),
        "class": scan.worst.as_str(),
        "count": scan.count,
        "bytes": scan.bytes,
        "session": ctx.session,
        "paths": abs.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
    });
    println!("{v}");
    Ok(if action == Action::Allow { 0 } else { 2 })
}

/// Print shell exports that put the current shell into a (new) den session.
/// For launchers that can't use hooks:  eval "$(den env --name my-agent)"
pub fn env(name: Option<String>, id: Option<String>) -> Result<()> {
    let s = match id {
        Some(q) => session::find(&q)?,
        None => {
            let cwd = canon(&std::env::current_dir()?);
            let n = name.unwrap_or_else(|| "shell".into());
            session::create_with(&n, std::slice::from_ref(&n), &cwd, "env", None, unsafe {
                libc::getppid() as u32
            })?
        }
    };
    print!("{}", crate::hook::env_script(&s)?);
    eprintln!("den: session {} (close it with: den end {})", s.meta.id, s.meta.id);
    Ok(())
}

/// Close a session started with `den env` (records new files, prints summary).
pub fn end(q: &str) -> Result<()> {
    let mut s = session::find(q)?;
    if s.meta.end.is_some() {
        bail!("session {} already ended", s.meta.id);
    }
    let created = created_files(Path::new(&s.meta.cwd), s.meta.start, &den_home());
    std::fs::write(s.dir.join("created.txt"), created.join("\n"))?;
    s.meta.end = Some(now());
    s.save()?;
    summary(&s, &created);
    Ok(())
}
