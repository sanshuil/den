//! One way in for every agent.
//!
//! A den session is identified by (agent, the agent's own session id). Any
//! entry point that knows those two lands in the same session:
//!
//! - `den hook claude` gets them from the hook JSON;
//! - `den attach` gets them from a shell: `den init shell` installs a
//!   snippet into zsh's startup files that recognises an agent by an env var
//!   it gives its shells (`[agents.<name>] key_env`), so an agent with no hook
//!   API at all (Alma's built-in Bash, …) or one den doesn't hook
//!   (Antigravity CLI) is guarded by config alone.
//!
//! `den attach` prints shell code for `eval`: the session env, or — when the
//! command about to run deletes in a way the shim can't see and the user says
//! no — a message and `exit`.

use crate::config::Config;
use crate::guard::audit::{self, DeleteLog};
use crate::session::{self, Session};
use crate::util::{canon, den_home, home_dir, now};
use anyhow::{Context, Result, bail};
use std::io::Read;
use std::path::{Path, PathBuf};

const MARK: &str = "# den shell-init";

pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The den session of this agent session: found, or created.
pub fn session(agent: &str, key: &str, cwd: &Path, pid: u32) -> Result<Session> {
    let mut s = match session::find_agent(agent, key) {
        Some(s) => s,
        None => {
            let _lock = session::lock()?;
            match session::find_agent(agent, key) {
                Some(s) => s,
                None => super::open_session(agent, &[agent.to_string()], &canon(cwd), agent, Some(key), pid)?,
            }
        }
    };
    // back after an end, or after the process that held it went away
    if s.meta.end.is_some() || (pid != 0 && !s.meta.running()) {
        s.meta.end = None;
        s.meta.set_pid(pid);
        s.save()?;
    }
    s.touch();
    s.ensure_tmp()?;
    let env = s.dir.join("env.sh");
    if !env.exists() {
        std::fs::write(env, crate::agent::hook::env_script(&s)?)?;
    }
    Ok(s)
}

/// `den attach`: never fails the shell that evals it (a den problem must not
/// break every command of the agent); the shim is the fail-closed layer.
pub fn run(agent: &str, key: &str, pid: u32, cmd: Option<String>) -> i32 {
    match attach(agent, key, pid, cmd) {
        Ok(script) => print!("{script}"),
        Err(e) => eprintln!("den attach: {e:#}"),
    }
    0
}

fn attach(agent: &str, key: &str, pid: u32, cmd: Option<String>) -> Result<String> {
    if agent.is_empty() || key.is_empty() {
        bail!("--agent and --key must not be empty");
    }
    let cwd = canon(&std::env::current_dir()?);
    let s = session(agent, key, &cwd, pid)?;
    let cfg = crate::config::load(Some(Path::new(&s.meta.cwd)))?;
    let cmd = match cmd.as_deref() {
        Some("-") => {
            let mut b = String::new();
            std::io::stdin().read_to_string(&mut b)?;
            b
        }
        Some(c) => c.to_string(),
        None => String::new(),
    };
    let analyze = cfg.agents().get(agent).is_none_or(|a| a.analyze);
    if analyze
        && !cmd.trim().is_empty()
        && let Some(refusal) = check_command(&s, &cfg, &cmd)
    {
        return Ok(refusal);
    }
    crate::agent::hook::env_script(&s)
}

/// What the hook does for Claude, for agents without one: deletes the shim
/// will never see need the user's yes. Some(shell code) = refused.
fn check_command(s: &Session, cfg: &Config, cmd: &str) -> Option<String> {
    if cfg.hook.opaque == "allow" {
        return None;
    }
    let a = crate::guard::analyze::analyze(cmd, true);
    let mut labels: Vec<&str> = a.findings.iter().map(|f| f.label).collect();
    if a.rewritten.is_some() {
        // a hook would rewrite it; a shell that already has its command can't
        labels.push("rm/git called by absolute path, which skips den's guard");
    }
    if labels.is_empty() {
        return None;
    }
    let allowed = cfg.hook.opaque == "ask" && {
        let timeout = crate::util::parse_duration(&cfg.delete.confirm_timeout).unwrap_or(60.0).max(1.0) as u64;
        let shown: String = cmd.chars().take(600).collect();
        crate::guard::shim::dialog(
            &format!(
                "An agent wants to run a command that can delete or discard files outside den's guard.\n\nSession: {}\nProject: {}\n\n{}\n\nCommand:\n{shown}\n\nNo answer in {timeout}s = blocked.",
                s.meta.id,
                s.meta.cwd,
                labels.join("\n"),
            ),
            "Allow",
            timeout,
        )
    };
    let mut rules: Vec<&str> = a.findings.iter().map(|f| f.rule).collect();
    if a.rewritten.is_some() {
        rules.push("absolute-path");
    }
    audit::record(
        &s.dir,
        &DeleteLog {
            time: now(),
            cmd: cmd.chars().take(300).collect(),
            targets: vec![],
            class: rules.join(","),
            action: cfg.hook.opaque.clone(),
            result: if allowed { "attach_allowed" } else { "attach_blocked" }.into(),
        },
    );
    if allowed {
        return None;
    }
    let msg = format!(
        "den [{}]: blocked, this command can delete or discard files outside den's guard ({}). \
         Don't look for another way to delete; tell the user what you wanted to remove and why, \
         or use plain `rm` so den can trash it.",
        s.meta.id,
        labels.join("; ")
    );
    Some(format!("echo {} >&2\nexit 126\n", shell_quote(&msg)))
}

// ------------------------------------------------------------- shell init

fn ident(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !s.as_bytes()[0].is_ascii_digit()
}

/// The snippet zsh sources at startup. Plain sh, no den call unless one of the
/// agents' variables is set, so an ordinary terminal pays a few `[ -n ]`.
pub fn shell_init(cfg: &Config, den: &Path, shims: &Path) -> Result<String> {
    let den = shell_quote(&den.display().to_string());
    let shims = shell_quote(&shims.display().to_string());
    let mut arms = String::new();
    // an agent started from another agent's shell carries both variables;
    // the one with a process of its own is the inner one, so it goes first
    let mut agents: Vec<_> = cfg.agents().into_iter().collect();
    agents.sort_by_key(|(_, a)| a.pid_env.is_empty());
    for (name, a) in agents {
        if a.key_env.is_empty() {
            continue; // switched off in the config
        }
        if !ident(&a.key_env) || !(a.pid_env.is_empty() || ident(&a.pid_env)) {
            bail!("agents.{name}: key_env / pid_env must be environment variable names");
        }
        if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            bail!("agents.{name}: use letters, digits, - and _ in the name");
        }
        let pid = if a.pid_env.is_empty() { String::new() } else { format!("${{{}-}}", a.pid_env) };
        arms.push_str(&format!(
            "  {kw} [ -n \"${{{k}-}}\" ]; then _den_a={name}; _den_k=${k}; _den_p={pid}\n",
            kw = if arms.is_empty() { "if" } else { "elif" },
            k = a.key_env,
        ));
    }
    if arms.is_empty() {
        arms.push_str("  if false; then :\n");
    }
    Ok(format!(
        "# den shell-init: written by `den init`. Run it again after changing [agents]\n\
         # in the den config (`den config --edit` does); edits here are overwritten.\n\
         #\n\
         # A shell started by a known agent joins that agent session's den session:\n\
         # TMPDIR, the rm/git shims, and a check of the command it was started for.\n\
         if [ -z \"${{DEN_SESSION-}}\" ]; then\n\
         \x20 _den_a=\n\
         {arms}\
         \x20 fi\n\
         \x20 if [ -n \"$_den_a\" ] && [ -x {den} ]; then\n\
         \x20   eval \"$(printf '%s' \"${{ZSH_EXECUTION_STRING-${{BASH_EXECUTION_STRING-}}}}\" | {den} attach --agent \"$_den_a\" --key \"$_den_k\" --pid \"${{_den_p:-0}}\" --cmd -)\"\n\
         \x20 fi\n\
         \x20 unset _den_a _den_k _den_p\n\
         else\n\
         \x20 # a login shell's /etc/zprofile (path_helper) moves the system dirs to the front\n\
         \x20 case \"$PATH\" in {shims}:*) ;; *) PATH={shims}:\"$PATH\" ;; esac\n\
         fi\n"
    ))
}

pub fn startup_files() -> Vec<PathBuf> {
    let dir = std::env::var_os("ZDOTDIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(home_dir);
    // .zshenv: every zsh. .zprofile: again after path_helper in login shells.
    vec![dir.join(".zshenv"), dir.join(".zprofile")]
}

pub fn script_path() -> PathBuf {
    den_home().join("shell-init.sh")
}

/// The line den puts in a startup file.
pub fn startup_line() -> String {
    let q = shell_quote(&script_path().display().to_string());
    format!("[ -r {q} ] && . {q} {MARK}")
}

/// What `den init` would write as shell-init.sh now.
pub fn current_script(cfg: &Config) -> Result<String> {
    let den = canon(&std::env::current_exe()?);
    shell_init(cfg, &den, &canon(&crate::util::shims_dir()))
}

/// Install (or remove) the zsh snippet; returns one line saying what changed.
pub fn install_shell(uninstall: bool) -> Result<String> {
    let script = script_path();
    let line = startup_line();
    let mut touched = vec![];
    for f in startup_files() {
        let old = std::fs::read_to_string(&f).unwrap_or_default();
        let mut kept: Vec<&str> = old.lines().filter(|l| !l.contains(MARK)).collect();
        if uninstall {
            if kept.len() != old.lines().count() {
                std::fs::write(&f, kept.join("\n") + "\n")?;
                touched.push(tilde(&f));
            }
            continue;
        }
        if old.lines().any(|l| l == line) {
            continue;
        }
        let bak = PathBuf::from(format!("{}.den-bak", f.display()));
        if f.exists() && !bak.exists() {
            std::fs::copy(&f, &bak)?;
        }
        kept.push(&line);
        std::fs::write(&f, kept.join("\n") + "\n").with_context(|| format!("write {}", f.display()))?;
        touched.push(tilde(&f));
    }
    if uninstall {
        let _ = std::fs::remove_file(&script);
        return Ok(if touched.is_empty() {
            "not installed".into()
        } else {
            format!("removed from {}", touched.join(", "))
        });
    }
    let cfg = crate::config::load(None)?;
    crate::guard::shim::ensure_shims()?;
    std::fs::write(&script, current_script(&cfg)?)?;
    let names: Vec<String> =
        cfg.agents().into_iter().filter(|(_, a)| !a.key_env.is_empty()).map(|(n, _)| n).collect();
    let files: Vec<String> = startup_files().iter().map(|f| tilde(f)).collect();
    Ok(format!(
        "{} → {} (agents: {}){}",
        files.join(", "),
        tilde(&script),
        names.join(", "),
        if touched.is_empty() { "" } else { ", backups *.den-bak" },
    ))
}

/// `~/x` for paths under $HOME, for messages.
pub fn tilde(p: &Path) -> String {
    match p.strip_prefix(home_dir()) {
        Ok(r) => format!("~/{}", r.display()),
        Err(_) => p.display().to_string(),
    }
}
