//! `den run`, `den env` / `den end`: sessions den starts itself.

use crate::config;
use crate::session::{self, Session};
use crate::util::*;
use anyhow::{Result, bail};
use std::path::Path;
use std::process::Command;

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
    let _ = crate::session::gc::gc(false);
    let shims = crate::guard::shim::ensure_shims()?;
    let cwd = canon(&std::env::current_dir()?);
    let cfg = config::load(Some(&cwd))?; // fail early on a broken config
    let agent = name.unwrap_or_else(|| {
        Path::new(&cmd[0])
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "session".into())
    });
    let mut s = super::open_session(&agent, &cmd, &cwd, "run", None, std::process::id())?;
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

pub fn summary(s: &Session, created: &[String]) {
    let (_, trashed, blocked) = super::report::counts(s);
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
    let ch = crate::recovery::snapshot::changes(&s.dir, Path::new(&s.meta.cwd));
    if !ch.is_empty() {
        let del = ch.iter().filter(|c| c.1 == crate::recovery::snapshot::Change::Deleted).count();
        eprintln!(
            "den: {} file(s) with no git copy were modified and {del} deleted; \
             the versions from session start: den restore --snapshot <path>",
            ch.len() - del
        );
    }
    eprintln!("den: details: den show {}", s.meta.id);
}

/// Print shell exports that put the current shell into a (new) den session.
/// For launchers that can't use hooks:  eval "$(den env --name my-agent)"
pub fn env(name: Option<String>, id: Option<String>) -> Result<()> {
    let s = match id {
        Some(q) => session::find(&q)?,
        None => {
            let cwd = canon(&std::env::current_dir()?);
            let n = name.unwrap_or_else(|| "shell".into());
            super::open_session(&n, std::slice::from_ref(&n), &cwd, "env", None, unsafe {
                libc::getppid() as u32
            })?
        }
    };
    print!("{}", super::hook::env_script(&s)?);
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
