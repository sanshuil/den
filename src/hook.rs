//! Agent hook integration (rtk-style): the agent calls `den hook claude` on
//! SessionStart / PreToolUse / SessionEnd, so no `den run` wrapper is needed.
//!
//! - SessionStart: create (or resume) the den session for the agent's
//!   session_id and export TMPDIR / PATH (shims) via CLAUDE_ENV_FILE.
//! - PreToolUse(Bash): rewrite absolute /bin/rm etc. to bare names so the shim
//!   sees them; deletes the shim can never see (find -delete, sudo rm, python
//!   os.remove, git reset --hard …) go to the agent's own permission prompt.
//! - SessionEnd: record new files, close the session, gc.
//!
//! Hook failures never block the agent (exit 0, message on stderr); the shim
//! stays the fail-closed layer.

use crate::session::{self, DeleteLog, Session, append_jsonl};
use crate::util::{canon, den_home, now};
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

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
    let shims = canon(&crate::cmd::ensure_shims()?);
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
    let s = session::create_with(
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

fn session_start(sid: &str, cwd: &Path) -> Result<Option<Value>> {
    let _ = crate::cmd::gc(false);
    let mut s = ensure_session(sid, cwd)?;
    if s.meta.end.is_some() && s.meta.source == "claude" {
        // resumed session
        s.meta.end = None;
        s.meta.pid = agent_pid();
        s.save()?;
    }
    let env = env_script(&s)?;
    std::fs::write(s.dir.join("env.sh"), &env)?;
    if let Some(f) = std::env::var_os("CLAUDE_ENV_FILE").filter(|f| !f.is_empty()) {
        use std::io::Write;
        let mut fh = std::fs::OpenOptions::new().create(true).append(true).open(&f)?;
        fh.write_all(env.as_bytes())?;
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
    if s.meta.source != "claude" {
        return Ok(None); // owned by `den run`, which closes it itself
    }
    let created = crate::cmd::created_files(Path::new(&s.meta.cwd), s.meta.start, &den_home());
    std::fs::write(s.dir.join("created.txt"), created.join("\n"))?;
    s.meta.end = Some(now());
    s.save()?;
    crate::cmd::summary(&s, &created);
    let _ = crate::cmd::gc(false);
    Ok(None)
}

// ---------------------------------------------------------------- commands

/// Absolute paths to guarded binaries bypass the PATH shim.
static ABS_BIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(^|[\s;&|(`'"])(?:/usr/local/bin/|/opt/homebrew/bin/|/usr/bin/|/bin/)(rm|rmdir|unlink|git|mktemp)\b"#,
    )
    .unwrap()
});

/// Deletes the shim cannot see, with a human label.
static OPAQUE: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (r"\bfind\b[^;&|]*\s-delete\b", "find -delete"),
        (
            r"\bsudo\b(\s+-\S+)*\s+(\S*/)?(rm|rmdir|unlink|find|git\s+clean)\b",
            "sudo delete (sudo resets PATH)",
        ),
        (r"\brsync\b[^;&|]*\s--delete", "rsync --delete"),
        (
            r"\b(python3?|node|perl|ruby|bun|deno|osascript)\b[\s\S]*(os\.remove|os\.unlink|os\.rmdir|shutil\.rmtree|\.unlink\(|\.rmtree\(|rmSync|unlinkSync|rmdirSync|fs\.rm\b|fs\.promises\.rm|unlink\s*\(|FileUtils\.rm|rm_r?f?\b|delete\s+(file|folder))",
            "file deletion inside a script",
        ),
        (r"\bgit\b[^;&|]*\breset\b[^;&|]*--hard\b", "git reset --hard"),
        (r"\bgit\b[^;&|]*\bcheckout\b[^;&|]*\s(--\s+)?\.(\s|$)", "git checkout . (discards changes)"),
        (r"\bgit\b[^;&|]*\brestore\b[^;&|]*", "git restore (discards changes)"),
        (r"\bgit\b[^;&|]*\bstash\s+(drop|clear)\b", "git stash drop/clear"),
        (r"\btrash\b\s+\S", "trash command"),
    ]
    .into_iter()
    .map(|(r, l)| (Regex::new(r).unwrap(), l))
    .collect()
});

pub struct Analysis {
    pub rewritten: Option<String>,
    pub opaque: Vec<&'static str>,
}

pub fn analyze(cmd: &str, rewrite: bool) -> Analysis {
    let rewritten = if rewrite && ABS_BIN.is_match(cmd) {
        Some(ABS_BIN.replace_all(cmd, "$1$2").into_owned())
    } else {
        None
    };
    let mut opaque: Vec<&'static str> = OPAQUE
        .iter()
        .filter(|(r, l)| match r.find(cmd) {
            // `git restore --staged x` only unstages; it discards nothing
            Some(m) if l.starts_with("git restore") => {
                let seg = m.as_str();
                !seg.contains("--staged") || seg.contains("--worktree") || seg.contains(" -W")
            }
            Some(_) => true,
            None => false,
        })
        .map(|(_, l)| *l)
        .collect();
    opaque.dedup();
    Analysis { rewritten, opaque }
}

fn pre_tool_use(v: &Value, sid: &str, cwd: &Path) -> Result<Option<Value>> {
    if v["tool_name"].as_str() != Some("Bash") {
        return Ok(None);
    }
    let Some(cmd) = v["tool_input"]["command"].as_str() else {
        return Ok(None);
    };
    let s = ensure_session(sid, cwd)?;
    let cfg = crate::config::load(Some(Path::new(&s.meta.cwd)))?;
    let a = analyze(cmd, cfg.hook.rewrite);
    let mut out = serde_json::Map::new();
    out.insert("hookEventName".into(), "PreToolUse".into());
    let mut reasons = Vec::new();
    if let Some(r) = &a.rewritten {
        let mut input = v["tool_input"].clone();
        input["command"] = Value::String(r.clone());
        out.insert("updatedInput".into(), input);
        reasons.push("den: absolute rm/git path rewritten so the delete guard applies".to_string());
    }
    if !a.opaque.is_empty() && cfg.hook.opaque != "allow" {
        let decision = cfg.hook.opaque.as_str(); // ask | deny
        out.insert("permissionDecision".into(), decision.into());
        reasons.push(format!(
            "den [{}]: this command can delete or discard files outside den's guard ({}). {}",
            s.meta.id,
            a.opaque.join(", "),
            if decision == "deny" {
                "Blocked by policy; ask the user to run it, or use plain `rm` so den can trash it."
            } else {
                "Approve only if you expect this deletion."
            }
        ));
        let _ = append_jsonl(
            &s.dir.join("deletes.log"),
            &DeleteLog {
                time: now(),
                cmd: cmd.chars().take(300).collect(),
                targets: vec![],
                class: "opaque".into(),
                action: decision.into(),
                result: format!("hook_{decision}"),
            },
        );
    }
    if reasons.is_empty() {
        return Ok(None);
    }
    out.insert("permissionDecisionReason".into(), reasons.join("\n").into());
    Ok(Some(json!({ "hookSpecificOutput": Value::Object(out) })))
}

// ---------------------------------------------------------------- install

const EVENTS: &[(&str, Option<&str>)] = &[
    ("SessionStart", None),
    ("PreToolUse", Some("Bash")),
    ("SessionEnd", None),
];

fn is_den_hook(h: &Value) -> bool {
    h["command"]
        .as_str()
        .is_some_and(|c| c.contains("den") && c.ends_with(" hook claude"))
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
        let bak = settings.with_extension("json.den-bak");
        std::fs::copy(settings, &bak)?;
    } else if let Some(p) = settings.parent() {
        std::fs::create_dir_all(p)?;
    }
    let tmp = settings.with_extension("json.den-tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&root)? + "\n")?;
    std::fs::rename(&tmp, settings)?;
    Ok(den.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::analyze;

    #[test]
    fn rewrites_absolute_paths() {
        let a = analyze("/bin/rm -rf x && cd y; /usr/bin/git clean -fd", true);
        assert_eq!(a.rewritten.as_deref(), Some("rm -rf x && cd y; git clean -fd"));
        assert!(analyze("rm x", true).rewritten.is_none());
        assert!(analyze("ls /binary/rm", true).rewritten.is_none());
        assert!(analyze("/bin/rm x", false).rewritten.is_none());
    }

    #[test]
    fn flags_opaque_deletes() {
        for c in [
            "find . -name '*.tmp' -delete",
            "sudo rm -rf build",
            "python3 -c 'import shutil; shutil.rmtree(\"out\")'",
            "node -e \"require('fs').rmSync('x',{recursive:true})\"",
            "rsync -a --delete src/ dst/",
            "git reset --hard HEAD~1",
            "git checkout -- .",
            "git restore src/main.rs",
            "git stash drop",
        ] {
            assert!(!analyze(c, true).opaque.is_empty(), "{c}");
        }
        for c in [
            "rm -rf build",
            "find . -name '*.rs'",
            "git restore --staged x",
            "python3 script.py",
            "git status",
            "git checkout main",
            "xargs rm < list",
        ] {
            assert!(analyze(c, true).opaque.is_empty(), "{c}");
        }
    }
}
