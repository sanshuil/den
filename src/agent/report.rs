//! `den ls` and `den show`.

use crate::guard::{audit, remember};
use crate::recovery::{snapshot, trash};
use crate::session::{self, Session};
use crate::util::*;
use anyhow::Result;
use std::path::Path;

pub fn counts(s: &Session) -> (usize, usize, usize) {
    (s.created().len(), trash::entries(s).len(), audit::blocked(s))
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

pub fn show(q: &str, git_only: bool) -> Result<()> {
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
        if let Some(d) = session::claudetmp::find(sid) {
            println!("claude   {} ({})", d.path.display(), human_size(d.bytes));
        }
    }

    if git_only {
        return show_git(&s, true);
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

    if let Some(i) = snapshot::info(&s.dir) {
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
        let ch = snapshot::changes(&s.dir, Path::new(&m.cwd));
        for (rel, c) in ch.iter().take(30) {
            let mark = if *c == snapshot::Change::Deleted { "deleted " } else { "modified" };
            println!("  {mark}  {}", rel.display());
        }
        if ch.len() > 30 {
            println!("  … {} more", ch.len() - 30);
        }
        if !ch.is_empty() {
            println!("  restore: den restore --snapshot <path> --session {}", m.id);
        }
    }

    let trash = trash::entries(&s);
    println!("\ntrash: {} item(s)", trash.len());
    for t in &trash {
        println!("  {}  ({})", t.orig, local_time(t.time, false));
    }
    if !trash.is_empty() {
        println!("  restore: den restore <path>  |  den restore --session {} --all", m.id);
    }

    let grants = remember::active(&s.dir);
    if !grants.is_empty() {
        println!("\nremembered delete answers: {}", grants.len());
        for g in &grants {
            println!("  {}  ({})", g.dir, g.span());
        }
        println!("  ask again: den forget {}", m.id);
    }

    let logs = audit::entries(&s);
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
    show_git(&s, false)
}

fn is_git_cmd(cmd: &str) -> bool {
    cmd.split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(')).any(|w| w == "git")
}

/// The git part of `den show`: a summary line, or everything with `--git`.
fn show_git(s: &Session, full: bool) -> Result<()> {
    let id = &s.meta.id;
    let blocked: Vec<_> = audit::entries(s)
        .into_iter()
        .filter(|l| is_git_cmd(&l.cmd) && !matches!(l.result.as_str(), "allow" | "trash" | "confirmed" | "remembered" | "attach_allowed"))
        .collect();
    let dirty = snapshot::existing(&s.dir, &canon(Path::new(&s.meta.cwd)));
    let Some(r) = session::gitlog::report(s, &dirty) else {
        println!("\ngit: {} is not in a git repo", s.meta.cwd);
        return Ok(());
    };
    let short = |h: &str| h[..h.len().min(8)].to_string();
    let (add, del) = r.lines();
    let base = r.base.as_deref().map(short).unwrap_or_else(|| "?".into());
    if !full {
        println!(
            "\ngit: {}  since {base}: {} file(s) changed (+{add} −{del}), {} operation(s), {} new worktree(s), {} git command(s) blocked",
            tilde(&r.top),
            r.files.len(),
            r.ops.len(),
            r.worktrees.len(),
            blocked.len()
        );
        if !r.files.is_empty() || !r.ops.is_empty() || !blocked.is_empty() {
            println!("  details: den show {id} --git");
        }
        return Ok(());
    }
    println!("\nrepo     {}", tilde(&r.top));
    if !r.overlap.is_empty() {
        println!(
            "note     other den sessions worked in this repo at the same time, their git steps show up here too: {}",
            r.overlap.join(", ")
        );
    }
    match &r.base {
        None => println!("\nchanged files: unknown (no HEAD at session start)"),
        Some(b) => {
            println!("\nchanged files vs HEAD at start ({}): {} (+{add} −{del})", short(b), r.files.len());
            for f in &r.files {
                let n = f.lines.map_or("binary".into(), |(a, d)| format!("+{a} −{d}"));
                let pre = if f.dirty_before { "  (already changed before the session)" } else { "" };
                println!("  {}  {:<12} {}{pre}", f.status, n, f.path);
            }
            if r.files.iter().any(|f| f.dirty_before) {
                println!("  before-session state of those: den restore --snapshot <path> --session {id}");
            }
        }
    }
    println!("\ngit operations (reflog): {}", r.ops.len());
    for o in &r.ops {
        println!(
            "  {}  {:<18} {} → {}  {}",
            &local_time(o.time, false)[5..],
            o.refname,
            short(&o.old),
            short(&o.new),
            o.msg
        );
    }
    if !r.ops.is_empty() {
        println!("  the hash left of → is what the ref pointed to before; keep it with: git branch rescue <hash>");
    }
    if !r.worktrees.is_empty() {
        println!("\nnew worktrees: {}", r.worktrees.len());
        for w in &r.worktrees {
            println!("  {}", tilde(w));
        }
    }
    println!("\ngit commands stopped: {}", blocked.len());
    for l in &blocked {
        println!("  {}  {:<15} {}", &local_time(l.time, false)[5..], l.result, l.cmd);
    }
    Ok(())
}
