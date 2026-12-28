//! `den clean … --blocked`: deletes an agent tried and den stopped, done
//! after all, with the user's yes.
//!
//! The paths come from the sessions' deletes.log. One is offered only if it is
//! still what the agent wanted gone: nothing in it is newer than the block, it
//! is not protected, and it is no session's project. Ones the user was asked
//! about and did not approve need --refused (the log can't tell a Block click
//! from a timeout).
//!
//! Always asks through den's dialog: an agent may run this command too, and it
//! must not be a way around the guard. Everything goes to the trash of a new
//! session record, not of the old one, which gc may be about to drop.

use super::audit::{self, DeleteLog};
use super::classify::{Class, Ctx};
use crate::session::{self, Session};
use crate::util::*;
use anyhow::Result;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct Item {
    /// last time it was blocked
    time: f64,
    refused: bool,
    /// only ever `rmdir`ed: the agent meant an empty dir
    rmdir: bool,
    session: usize,
}

enum Verdict {
    Go { bytes: u64, class: Class },
    Skip(&'static str),
}

/// Blocked targets of the sessions that still exist, by path.
fn collect(sessions: &[Session]) -> BTreeMap<PathBuf, Item> {
    let mut out: BTreeMap<PathBuf, Item> = BTreeMap::new();
    for (i, s) in sessions.iter().enumerate() {
        for l in audit::entries(s) {
            let refused = l.result == "confirm_refused";
            if !refused && l.result != "deny" {
                continue;
            }
            let rmdir = l.cmd.starts_with("rmdir");
            for t in &l.targets {
                let p = PathBuf::from(t);
                if !p.is_absolute() || std::fs::symlink_metadata(&p).is_err() {
                    continue;
                }
                let e = out.entry(p).or_insert(Item { time: l.time, refused, rmdir, session: i });
                e.refused |= refused;
                e.rmdir &= rmdir;
                if l.time > e.time {
                    e.time = l.time;
                    e.session = i;
                }
            }
        }
    }
    out
}

/// Was anything in the tree created or modified after `t`? Unreadable = yes.
fn newer_than(p: &Path, t: f64) -> bool {
    walkdir::WalkDir::new(p).follow_links(false).into_iter().any(|e| {
        let Ok(e) = e else { return true };
        let modified = e
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(f64::INFINITY, |d| d.as_secs_f64());
        modified > t || birthtime(e.path()).is_some_and(|b| b > t)
    })
}

fn judge(p: &Path, it: &Item, ctx: &Ctx, projects: &[PathBuf], refused_too: bool) -> Verdict {
    // a parent became a symlink since: this is some other file now
    if resolve(p, Path::new("/")) != p {
        return Verdict::Skip("path leads elsewhere now");
    }
    if projects.iter().any(|x| x.starts_with(p)) {
        return Verdict::Skip("a session's project");
    }
    if ctx.class_of(p) == Class::Protected {
        return Verdict::Skip("protected");
    }
    if it.refused && !refused_too {
        return Verdict::Skip("you did not approve it (--refused)");
    }
    if it.rmdir && std::fs::read_dir(p).is_ok_and(|mut d| d.next().is_some()) {
        return Verdict::Skip("no longer empty");
    }
    if newer_than(p, it.time) {
        return Verdict::Skip("changed since it was blocked");
    }
    let scan = ctx.scan(&[p.to_path_buf()], true);
    if scan.worst == Class::Protected {
        return Verdict::Skip("protected (or has a .git inside)");
    }
    Verdict::Go { bytes: scan.bytes, class: scan.worst }
}

pub fn clean(id: Option<String>, older: Option<String>, ended: bool, refused: bool, dry_run: bool) -> Result<i32> {
    // named by the user: may still be running. In bulk: finished ones only.
    let named = id.is_some();
    let mut sessions = session::gc::select(id, older, ended)?;
    if !named {
        sessions.retain(|s| !s.meta.running());
    }
    let projects: Vec<PathBuf> = session::all().iter().map(|s| canon(Path::new(&s.meta.cwd))).collect();
    let mut ctxs: BTreeMap<usize, Ctx> = BTreeMap::new();
    let mut go: Vec<(PathBuf, u64, Class)> = vec![];
    for (p, it) in collect(&sessions) {
        // sorted: a parent comes before what is inside it
        if go.iter().any(|(g, ..)| p.starts_with(g)) {
            continue;
        }
        if let std::collections::btree_map::Entry::Vacant(v) = ctxs.entry(it.session) {
            v.insert(Ctx::for_session(&sessions[it.session])?);
        }
        match judge(&p, &it, &ctxs[&it.session], &projects, refused) {
            Verdict::Go { bytes, class } => {
                println!("{}  {:>7}  {}", if dry_run { "would trash" } else { "to trash" }, human_size(bytes), tilde(&p));
                go.push((p, bytes, class));
            }
            Verdict::Skip(why) => println!("keep  {}  ({why})", tilde(&p)),
        }
    }
    let total = human_size(go.iter().map(|g| g.1).sum());
    let from = sessions.len();
    if dry_run || go.is_empty() {
        println!("{} blocked delete(s) to carry out, {total}, from {from} session(s)", go.len());
        return Ok(0);
    }

    let timeout = parse_duration(&crate::config::load(None)?.delete.confirm_timeout)?.max(1.0) as u64;
    let mut shown: Vec<String> = go.iter().take(12).map(|g| tilde(&g.0)).collect();
    if go.len() > 12 {
        shown.push(format!("… and {} more (den clean … --blocked --dry-run lists all)", go.len() - 12));
    }
    let text = format!(
        "Delete what agents tried to delete and den blocked?\n\n{} item(s), {total}, from {from} session(s):\n{}\n\nThey go to the trash (den restore).\nNo answer in {timeout}s = blocked.",
        go.len(),
        shown.join("\n"),
    );
    if !super::shim::dialog(&text, "Allow delete", timeout) {
        eprintln!("den: not approved, nothing deleted");
        return Ok(1);
    }

    let cmd = "den clean --blocked".to_string();
    let mut rec = session::create_with("clean", std::slice::from_ref(&cmd), &canon(&den_home()), "clean", None, std::process::id())?;
    let mut n = 0;
    for (p, _, class) in &go {
        let r = crate::recovery::trash::put(&rec.dir, p, &cmd);
        if let Err(e) = &r {
            eprintln!("den: {}: {e:#}", tilde(p));
        } else {
            n += 1;
        }
        audit::record(
            &rec.dir,
            &DeleteLog {
                time: now(),
                cmd: cmd.clone(),
                targets: vec![p.display().to_string()],
                class: class.as_str().into(),
                action: "confirm".into(),
                result: if r.is_ok() { "confirmed" } else { "trash_failed" }.into(),
            },
        );
    }
    let code = i32::from(n < go.len());
    rec.meta.end = Some(now());
    rec.meta.exit_code = Some(code);
    rec.save()?;
    println!("trashed {n} item(s)\nput them back: den restore --session {} --all", rec.meta.id);
    Ok(code)
}
