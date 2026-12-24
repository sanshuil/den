//! Agent hook integration (rtk-style): the agent calls `den hook claude` on
//! SessionStart / UserPromptSubmit / PreToolUse / SessionEnd, so no `den run` wrapper is needed.
//!
//! - SessionStart: create (or resume) the den session for the agent's
//!   session_id and export TMPDIR / PATH (shims) via CLAUDE_ENV_FILE.
//! - UserPromptSubmit: a new reply starts; delete answers remembered for the
//!   last one end.
//! - PreToolUse(Bash): rewrite absolute /bin/rm etc. to bare names so the shim
//!   sees them; deletes the shim can never see (find -delete, sudo rm, python
//!   os.remove, git reset --hard …) go to the agent's own permission prompt.
//! - SessionEnd: record new files, close the session, gc.
//!
//! Hook failures never block the agent (exit 0, message on stderr); the shim
//! stays the fail-closed layer.

use crate::guard::audit::{self, DeleteLog};
use crate::session::{self, Session};
use crate::util::{canon, den_home, now};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};

pub fn run(agent: &str) -> i32 {
    if agent != "claude" {
        eprintln!("den: unsupported agent {agent:?} (supported: claude)");
        return 0;
    }
    let mut buf = String::new();
    if std::io::stdin().read_to_string(&mut buf).is_err() {
        return 0;
    }
    match handle_claude(&buf) {
        Ok(Some(out)) => {
            println!("{out}");
            0
        }
        Ok(None) => 0,
        Err(e) => {
            eprintln!("den hook: {e:#}");
            0
        }
    }
}

fn handle_claude(input: &str) -> Result<Option<Value>> {
    let v: Value = serde_json::from_str(input).context("hook input is not JSON")?;
    let event = v["hook_event_name"].as_str().unwrap_or_default();
    let sid = v["session_id"].as_str().unwrap_or_default();
    let cwd = v["cwd"]
        .as_str()
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .context("no cwd")?;
    if sid.is_empty() {
        bail!("no session_id in hook input");
    }
    match event {
        "SessionStart" => session_start(sid, &cwd),
        "UserPromptSubmit" => {
            if let Some(s) = session::find_agent("claude", sid) {
                s.touch();
                crate::guard::remember::new_turn(&s.dir)?;
            }
            Ok(None)
        }
        "PreToolUse" => pre_tool_use(&v, sid, &cwd),
        "SessionEnd" => session_end(sid),
        _ => Ok(None),
    }
}

// ---------------------------------------------------------------- sessions

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Shell snippet that puts a shell into the session.
pub fn env_script(s: &Session) -> Result<String> {
    let shims = canon(&crate::guard::shim::ensure_shims()?);
    let dir = canon(&s.dir);
    let tmp = canon(&s.tmp());
    let mut out = String::new();
    for (k, val) in [
        ("DEN_SESSION", s.meta.id.clone()),
        ("DEN_SESSION_DIR", dir.display().to_string()),
        ("DEN_PROJECT", s.meta.cwd.clone()),
        ("DEN_START", format!("{:.6}", s.meta.start)),
        ("TMPDIR", format!("{}/", tmp.display())),
        ("TMP", tmp.display().to_string()),
        ("TEMP", tmp.display().to_string()),
    ] {
        out.push_str(&format!("export {k}={}\n", shell_quote(&val)));
    }
    let sh = shell_quote(&shims.display().to_string());
    out.push_str(&format!(
        "case \":$PATH:\" in *:{sh}:*) ;; *) export PATH={sh}:\"$PATH\" ;; esac\n"
    ));
    Ok(out)
}

/// Byte ranges of the `env_script` blocks in `text` that belong to a session
/// other than `id`.
fn stale_blocks(text: &str, id: &str) -> Vec<std::ops::Range<usize>> {
    const KEYS: [&str; 7] = ["DEN_SESSION", "DEN_SESSION_DIR", "DEN_PROJECT", "DEN_START", "TMPDIR", "TMP", "TEMP"];
    let own = format!("export DEN_SESSION={}", shell_quote(id));
    let mut lines = vec![];
    let mut at = 0;
    for l in text.split_inclusive('\n') {
        lines.push((at, l));
        at += l.len();
    }
    lines
        .windows(KEYS.len() + 1)
        .filter(|w| {
            KEYS.iter().zip(*w).all(|(k, (_, l))| l.starts_with(&format!("export {k}='")))
                && w[KEYS.len()].1.starts_with("case \":$PATH:\" in ")
                && w[0].1.trim_end() != own
        })
        .map(|w| w[0].0..w[KEYS.len()].0 + w[KEYS.len()].1.len())
        .collect()
}

/// Claude keeps the env files of earlier starts of a session and sources all
/// of them, `sessionstart-hook-<n>.sh` in order. When the den session behind
/// one was collected and a new one made, the old exports could win. Blank
/// them, in `f` and the files beside it. In place, same length: another hook
/// may be appending to its file right now. Blocks of the current session stay,
/// so two den hooks running at once can't erase each other's.
fn drop_stale_env(f: &Path, id: &str) {
    let is_hook_env = |p: &Path| {
        p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("sessionstart-hook-") && n.ends_with(".sh"))
    };
    let mut files = vec![f.to_path_buf()];
    if is_hook_env(f)
        && let Some(rd) = f.parent().and_then(|d| std::fs::read_dir(d).ok())
    {
        files.extend(rd.flatten().map(|e| e.path()).filter(|p| p != f && is_hook_env(p)));
    }
    for p in files {
        use std::os::unix::fs::FileExt;
        let Ok(text) = std::fs::read_to_string(&p) else { continue };
        let stale = stale_blocks(&text, id);
        if stale.is_empty() {
            continue;
        }
        let r = std::fs::OpenOptions::new().write(true).open(&p).and_then(|fh| {
            stale.iter().try_for_each(|b| fh.write_all_at(&vec![b'\n'; b.len()], b.start as u64))
        });
        if let Err(e) = r {
            eprintln!("den hook: stale env in {}: {e}", p.display());
        }
    }
}

/// Process id of the agent itself (hooks run under `sh -c`).
fn agent_pid() -> u32 {
    fn ps(field: &str, pid: u32) -> Option<String> {
        let o = std::process::Command::new("/bin/ps")
            .args(["-o", &format!("{field}="), "-p", &pid.to_string()])
            .output()
            .ok()?;
        Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
    }
    let mut pid = unsafe { libc::getppid() } as u32;
    for _ in 0..4 {
        let comm = ps("comm", pid).unwrap_or_default();
        let base = comm.rsplit('/').next().unwrap_or("").trim_start_matches('-');
        if !["sh", "bash", "zsh", "dash", "env", "den"].contains(&base) {
            break;
        }
        match ps("ppid", pid).and_then(|p| p.parse().ok()) {
            Some(p) if p > 1 => pid = p,
            _ => break,
        }
    }
    pid
}

/// The den session for this agent session, creating it if needed.
fn ensure_session(sid: &str, cwd: &Path) -> Result<Session> {
    if let Some(s) = session::find_agent("claude", sid) {
        return Ok(s);
    }
    // launched via `den run -- claude`: adopt the wrapper's session
    if let Some(id) = std::env::var("DEN_SESSION").ok().filter(|s| !s.is_empty())
        && let Some(mut s) = session::by_id(&id)
    {
        if s.meta.agent_session.is_none() {
            s.meta.agent_session = Some(sid.to_string());
            s.save()?;
        }
        return Ok(s);
    }
    let _lock = session::lock()?;
    if let Some(s) = session::find_agent("claude", sid) {
        return Ok(s); // made meanwhile, by the shell snippet or a parallel hook
    }
    let s = super::open_session(
        "claude",
        &["claude".to_string()],
        &canon(cwd),
        "claude",
        Some(sid),
        agent_pid(),
    )?;
    std::fs::write(s.dir.join("env.sh"), env_script(&s)?)?;
    Ok(s)
}

/// Marker in the session dir: SessionStart wrote our env into CLAUDE_ENV_FILE.
const ENV_INJECTED: &str = "env.injected";

fn session_start(sid: &str, cwd: &Path) -> Result<Option<Value>> {
    let mut s = ensure_session(sid, cwd)?;
    if s.meta.source == "claude" && !s.meta.running() {
        // resumed session — ended cleanly, or crashed without a SessionEnd
        // (end unset, pid dead). Either way it's live again; if we left the
        // dead pid in place the gc below would treat it as expired.
        s.meta.end = None;
        s.meta.set_pid(agent_pid());
        s.save()?;
    }
    s.touch();
    s.ensure_tmp()?;
    // gc only after this session is registered as live, so a resumed
    // session's own Claude tmp dir is never collected
    let _ = crate::session::gc::gc(false);
    let env = env_script(&s)?;
    std::fs::write(s.dir.join("env.sh"), &env)?;
    if let Some(f) = std::env::var_os("CLAUDE_ENV_FILE").filter(|f| !f.is_empty()) {
        use std::io::Write;
        let f = PathBuf::from(f);
        drop_stale_env(&f, &s.meta.id);
        // resumed: our lines may be there already
        if !std::fs::read_to_string(&f).is_ok_and(|c| c.contains(&env)) {
            let mut fh = std::fs::OpenOptions::new().create(true).append(true).open(&f)?;
            fh.write_all(env.as_bytes())?;
        }
        // the Bash tool's shell now carries the session env; without this
        // marker PreToolUse sources env.sh in front of every command instead
        std::fs::write(s.dir.join(ENV_INJECTED), b"")?;
    }
    let tmp = canon(&s.tmp());
    Ok(Some(json!({
        "hookSpecificOutput": {
            "hookEventName": "SessionStart",
            "additionalContext": format!(
                "den session {}: put scratch/temporary files under $TMPDIR ({}/), not in the project. \
                 Deletes are guarded: files that existed before this session need the user's approval.",
                s.meta.id, tmp.display()
            )
        }
    })))
}

fn session_end(sid: &str) -> Result<Option<Value>> {
    let Some(mut s) = session::find_agent("claude", sid) else {
        return Ok(None);
    };
    crate::guard::remember::clear(&s.dir)?;
    if s.meta.source != "claude" {
        return Ok(None); // owned by `den run`, which closes it itself
    }
    let created = crate::agent::run::created_files(Path::new(&s.meta.cwd), s.meta.start, &den_home());
    std::fs::write(s.dir.join("created.txt"), created.join("\n"))?;
    s.meta.end = Some(now());
    s.save()?;
    crate::agent::run::summary(&s, &created);
    if let Some(d) = crate::session::claudetmp::find(sid) {
        eprintln!("den: Claude tmp for this session: {} ({})", d.path.display(), crate::util::human_size(d.bytes));
    }
    let _ = crate::session::gc::gc(false);
    Ok(None)
}

// ---------------------------------------------------------------- commands

fn pre_tool_use(v: &Value, sid: &str, cwd: &Path) -> Result<Option<Value>> {
    if v["tool_name"].as_str() != Some("Bash") {
        return Ok(None);
    }
    let Some(cmd) = v["tool_input"]["command"].as_str() else {
        return Ok(None);
    };
    let s = ensure_session(sid, cwd)?;
    s.touch();
    let cfg = crate::config::load(Some(Path::new(&s.meta.cwd)))?;
    let a = crate::guard::analyze::analyze(cmd, cfg.hook.rewrite);
    let labels: Vec<&str> = a.findings.iter().map(|f| f.label).collect();
    let mut out = serde_json::Map::new();
    out.insert("hookEventName".into(), "PreToolUse".into());
    let mut reasons = Vec::new();
    // A session den first met mid-flight (hooks installed while it ran) or
    // whose harness ignores CLAUDE_ENV_FILE has no shim on PATH and no
    // TMPDIR: load the env per command, or "the shim checks rm" is a lie.
    let bare = !s.dir.join(ENV_INJECTED).exists();
    if a.rewritten.is_some() || bare {
        let mut c = a.rewritten.clone().unwrap_or_else(|| cmd.to_string());
        if bare {
            c = format!(". {} 2>/dev/null; {c}", shell_quote(&s.dir.join("env.sh").to_string_lossy()));
        }
        let mut input = v["tool_input"].clone();
        input["command"] = Value::String(c);
        out.insert("updatedInput".into(), input);
    }
    if a.rewritten.is_some() {
        reasons.push("den: absolute rm/git path rewritten so the delete guard applies".to_string());
    }
    if !a.findings.is_empty() && cfg.hook.opaque != "allow" {
        let decision = cfg.hook.opaque.as_str(); // ask | deny
        out.insert("permissionDecision".into(), decision.into());
        reasons.push(format!(
            "den [{}]: this command can delete or discard files outside den's guard ({}). {}",
            s.meta.id,
            labels.join("; "),
            if decision == "deny" {
                "Blocked by policy; ask the user to run it, or use plain `rm` so den can trash it."
            } else {
                "Approve only if you expect this deletion."
            }
        ));
        audit::record(
            &s.dir,
            &DeleteLog {
                time: now(),
                cmd: cmd.chars().take(300).collect(),
                targets: vec![],
                class: a.findings.iter().map(|f| f.rule).collect::<Vec<_>>().join(","),
                action: decision.into(),
                result: format!("hook_{decision}"),
            },
        );
    }
    if out.len() == 1 {
        return Ok(None);
    }
    if !reasons.is_empty() {
        out.insert("permissionDecisionReason".into(), reasons.join("\n").into());
    }
    Ok(Some(json!({ "hookSpecificOutput": Value::Object(out) })))
}

// ---------------------------------------------------------------- install

const EVENTS: &[(&str, Option<&str>)] = &[
    ("SessionStart", None),
    ("UserPromptSubmit", None),
    ("PreToolUse", Some("Bash")),
    ("SessionEnd", None),
];

fn is_den_hook(h: &Value) -> bool {
    h["command"]
        .as_str()
        .is_some_and(|c| c.contains("den") && c.ends_with(" hook claude"))
}

/// The den hook events present in a settings file, with their commands.
pub fn installed_claude(settings: &Path) -> Vec<(&'static str, String)> {
    let Ok(s) = std::fs::read_to_string(settings) else { return vec![] };
    let Ok(root) = serde_json::from_str::<Value>(&s) else { return vec![] };
    let mut found = vec![];
    for (ev, _) in EVENTS {
        let cmd = root["hooks"][*ev].as_array().into_iter().flatten().find_map(|e| {
            e["hooks"].as_array()?.iter().find(|h| is_den_hook(h))?["command"].as_str().map(String::from)
        });
        if let Some(c) = cmd {
            found.push((*ev, c));
        }
    }
    found
}

pub fn claude_events() -> usize {
    EVENTS.len()
}

/// Hooks JSON for Claude Code settings.
pub fn claude_hooks(den: &Path) -> Value {
    let cmd = format!("{} hook claude", shell_quote(&den.display().to_string()));
    let mut hooks = serde_json::Map::new();
    for (ev, matcher) in EVENTS {
        let mut entry = serde_json::Map::new();
        if let Some(m) = matcher {
            entry.insert("matcher".into(), (*m).into());
        }
        entry.insert(
            "hooks".into(),
            json!([{ "type": "command", "command": cmd, "timeout": 30 }]),
        );
        hooks.insert((*ev).into(), json!([Value::Object(entry)]));
    }
    json!({ "hooks": Value::Object(hooks) })
}

/// Install (or remove) den hooks in a Claude Code settings.json.
pub fn install_claude(settings: &Path, uninstall: bool) -> Result<String> {
    let den = canon(&std::env::current_exe()?);
    let mut root: Value = match std::fs::read_to_string(settings) {
        Ok(s) if !s.trim().is_empty() => {
            serde_json::from_str(&s).with_context(|| format!("parse {}", settings.display()))?
        }
        _ => json!({}),
    };
    if !root.is_object() {
        bail!("{} is not a JSON object", settings.display());
    }
    if !root["hooks"].is_object() {
        root["hooks"] = json!({});
    }
    let hooks = root["hooks"].as_object_mut().unwrap();
    let had_den = EVENTS.iter().any(|(ev, _)| {
        hooks.get(*ev).and_then(|a| a.as_array()).is_some_and(|arr| {
            arr.iter().any(|e| e["hooks"].as_array().is_some_and(|hs| hs.iter().any(is_den_hook)))
        })
    });
    // drop any previous den entries
    for (ev, _) in EVENTS {
        if let Some(arr) = hooks.get_mut(*ev).and_then(|a| a.as_array_mut()) {
            for entry in arr.iter_mut() {
                if let Some(hs) = entry["hooks"].as_array_mut() {
                    hs.retain(|h| !is_den_hook(h));
                }
            }
            arr.retain(|e| e["hooks"].as_array().is_some_and(|h| !h.is_empty()));
            if arr.is_empty() {
                hooks.remove(*ev);
            }
        }
    }
    if !uninstall {
        let new = claude_hooks(&den);
        for (ev, entries) in new["hooks"].as_object().unwrap() {
            let arr = hooks.entry(ev.clone()).or_insert_with(|| json!([]));
            if let Some(a) = arr.as_array_mut() {
                a.extend(entries.as_array().unwrap().iter().cloned());
            }
        }
    }
    if root["hooks"].as_object().is_some_and(|h| h.is_empty()) {
        root.as_object_mut().unwrap().remove("hooks");
    }
    if settings.exists() {
        // back up the den-free file; a re-install must not replace that
        // backup with a copy that already carries den's hooks
        let bak = settings.with_extension("json.den-bak");
        if !had_den || !bak.exists() {
            std::fs::copy(settings, &bak)?;
        }
    } else if let Some(p) = settings.parent() {
        std::fs::create_dir_all(p)?;
    }
    let tmp = settings.with_extension("json.den-tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&root)? + "\n")?;
    std::fs::rename(&tmp, settings)?;
    Ok(den.display().to_string())
}
