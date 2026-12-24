//! Setting den up on a machine, and checking that it is: `den init`,
//! `den doctor`, `den config`.
//!
//! `den init` with no arguments installs every part that applies here:
//!
//! - core: the config file and the rm/git shims (always);
//! - claude: Claude Code's hooks, when Claude Code is installed;
//! - shell: the zsh snippet that guards shells started by other agents;
//! - skill: the agent-facing SKILL.md, into magpie's Library when magpie has
//!   taken it over, otherwise where agents look for skills.
//!
//! Every step is idempotent, so re-running `den init` is also how to repair
//! what `den doctor` reports.

use crate::agent::attach::{self, tilde};
use crate::config;
use crate::guard::shim::SHIMS;
use crate::util::{canon, home_dir, shims_dir};
use anyhow::{Result, bail};
use std::path::{Path, PathBuf};

pub const SKILL: &str = include_str!("../../integrations/skill/den/SKILL.md");

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    Claude,
    Shell,
    Skill,
}

impl Part {
    pub const ALL: [Part; 3] = [Part::Claude, Part::Shell, Part::Skill];

    pub fn name(self) -> &'static str {
        match self {
            Part::Claude => "claude",
            Part::Shell => "shell",
            Part::Skill => "skill",
        }
    }

    pub fn parse(s: &str) -> Result<Part> {
        match Part::ALL.into_iter().find(|p| p.name() == s) {
            Some(p) => Ok(p),
            None => bail!("unknown part {s:?}; parts: claude, shell, skill"),
        }
    }

    /// Whether `den init` with no parts named sets this one up here.
    fn applies(self) -> bool {
        match self {
            Part::Claude => home_dir().join(".claude").is_dir() || on_path("claude").is_some(),
            Part::Shell => {
                std::env::var("SHELL").is_ok_and(|s| s.ends_with("/zsh")) || Path::new("/bin/zsh").exists()
            }
            Part::Skill => true,
        }
    }
}

fn claude_settings(project: bool) -> Result<PathBuf> {
    Ok(if project {
        canon(&std::env::current_dir()?).join(".claude/settings.local.json")
    } else {
        home_dir().join(".claude/settings.json")
    })
}

fn on_path(name: &str) -> Option<PathBuf> {
    let shims = canon(&shims_dir());
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|d| canon(d) != shims)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

fn me() -> Result<PathBuf> {
    Ok(canon(&std::env::current_exe()?))
}

// ------------------------------------------------------------------ skill

fn magpie_library() -> PathBuf {
    home_dir().join(".config/magpie/library/skills")
}

/// Where the skill goes: magpie's copy once magpie has taken it over (magpie
/// hands it to every agent from there); before that, the shared skills folder
/// (magpie takes over from it) and Claude Code's, when there is no magpie.
fn skill_targets() -> Vec<PathBuf> {
    let lib = magpie_library();
    if lib.join("den").is_dir() {
        return vec![lib.join("den")];
    }
    let mut t = vec![home_dir().join(".agents/skills/den")];
    if !lib.is_dir() && home_dir().join(".claude").is_dir() {
        t.push(home_dir().join(".claude/skills/den"));
    }
    t
}

fn install_skill(uninstall: bool) -> Result<String> {
    let lib = magpie_library().join("den");
    if uninstall {
        let mut gone = vec![];
        for d in [home_dir().join(".agents/skills/den"), home_dir().join(".claude/skills/den")] {
            let f = d.join("SKILL.md");
            if std::fs::read_to_string(&f).is_ok_and(|s| s.contains("\nname: den\n")) {
                std::fs::remove_file(&f)?;
                let _ = std::fs::remove_dir(&d);
                gone.push(tilde(&d));
            }
        }
        let mut msg = if gone.is_empty() { "not installed".to_string() } else { format!("removed {}", gone.join(", ")) };
        if lib.is_dir() {
            msg.push_str(&format!("; magpie's copy {} stays: remove it in magpie's Library", tilde(&lib)));
        }
        return Ok(msg);
    }
    let targets = skill_targets();
    for d in &targets {
        std::fs::create_dir_all(d)?;
        std::fs::write(d.join("SKILL.md"), SKILL)?;
    }
    let list: Vec<String> = targets.iter().map(|d| tilde(d)).collect();
    let mut msg = list.join(", ");
    if lib.is_dir() {
        msg.push_str(" (magpie hands it to its agents)");
    } else if magpie_library().is_dir() {
        msg.push_str(
            "\n           to hand it to every agent through magpie:\n             \
             magpie library skill take-over den\n             \
             magpie library skill agents den <agent,agent,…>",
        );
    }
    Ok(msg)
}

// ------------------------------------------------------------------- init

pub fn init(parts: Vec<String>, project: bool, uninstall: bool) -> Result<()> {
    let mut chosen: Vec<Part> = parts.iter().map(|s| Part::parse(s)).collect::<Result<_>>()?;
    let named = !chosen.is_empty();
    if !named {
        chosen = if project {
            vec![Part::Claude] // the only part that has a per-project form
        } else if uninstall {
            Part::ALL.to_vec()
        } else {
            Part::ALL.into_iter().filter(|p| p.applies()).collect()
        };
    }
    if project && chosen.iter().any(|p| *p != Part::Claude) {
        bail!("--project applies to the claude part only");
    }

    if !uninstall {
        let p = config::global_path();
        if p.exists() {
            config::load(None)?; // a broken config would break every hook
            line("config", &format!("{} (kept)", tilde(&p)));
        } else {
            std::fs::create_dir_all(p.parent().unwrap())?;
            std::fs::write(&p, config::DEFAULT_TOML)?;
            line("config", &format!("{} (new)", tilde(&p)));
        }
        line("shims", &tilde(&crate::guard::shim::ensure_shims()?));
    }
    for part in &chosen {
        let msg = match part {
            Part::Claude => {
                let settings = claude_settings(project)?;
                crate::agent::hook::install_claude(&settings, uninstall)?;
                if uninstall {
                    format!("removed from {}", tilde(&settings))
                } else {
                    format!("hooks in {} (backup .den-bak)", tilde(&settings))
                }
            }
            Part::Shell => attach::install_shell(uninstall)?,
            Part::Skill => install_skill(uninstall)?,
        };
        line(part.name(), &msg);
    }
    if !named && !uninstall {
        for p in Part::ALL.into_iter().filter(|p| !chosen.contains(p)) {
            line(p.name(), "skipped (not found on this machine; `den init <part>` to force)");
        }
    }
    if uninstall {
        if !named {
            println!("\nsessions and trash stay in {}; `den clean --ended` to drop them", tilde(&crate::util::den_home()));
        }
    } else {
        println!("\nCheck it with `den doctor`. Agents already running pick den up in their next session.");
    }
    Ok(())
}

fn line(what: &str, msg: &str) {
    println!("  {what:<7} {msg}");
}

// ----------------------------------------------------------------- doctor

#[derive(PartialEq)]
enum St {
    Ok,
    /// not set up; fine if not wanted
    Off,
    /// set up but broken or stale
    Bad,
}

struct Check {
    name: &'static str,
    st: St,
    msg: String,
}

fn check(name: &'static str, st: St, msg: impl Into<String>) -> Check {
    Check { name, st, msg: msg.into() }
}

pub fn doctor() -> Result<i32> {
    let me = me()?;
    let mut out = vec![];

    out.push(match on_path("den") {
        Some(p) if canon(&p) == me => check("binary", St::Ok, tilde(&me)),
        Some(p) => check("binary", St::Bad, format!("{} runs, but `den` on PATH is {}", tilde(&me), tilde(&p))),
        None => check("binary", St::Bad, format!("{} is not on PATH", tilde(&me))),
    });

    let cfg_path = config::global_path();
    let cfg = config::load(None);
    out.push(match (&cfg, cfg_path.exists()) {
        (Err(e), _) => check("config", St::Bad, format!("{}: {e:#}", tilde(&cfg_path))),
        (Ok(_), true) => check("config", St::Ok, tilde(&cfg_path)),
        (Ok(_), false) => check("config", St::Off, format!("{} missing, defaults in use", tilde(&cfg_path))),
    });

    let dir = shims_dir();
    let stale: Vec<&str> =
        SHIMS.iter().copied().filter(|n| std::fs::read_link(dir.join(n)).ok().map(|t| canon(&t)) != Some(me.clone())).collect();
    out.push(if stale.is_empty() {
        check("shims", St::Ok, format!("{} ({})", tilde(&dir), SHIMS.join(" ")))
    } else if stale.len() == SHIMS.len() && !dir.exists() {
        check("shims", St::Bad, format!("{} missing", tilde(&dir)))
    } else {
        check("shims", St::Bad, format!("{} not pointing at this den: {}", tilde(&dir), stale.join(" ")))
    });

    let settings = claude_settings(false)?;
    let found = crate::agent::hook::installed_claude(&settings);
    let want = format!("{} hook claude", attach::shell_quote(&me.display().to_string()));
    out.push(if found.is_empty() {
        check("claude", St::Off, format!("no den hooks in {}", tilde(&settings)))
    } else if found.len() < crate::agent::hook::claude_events() {
        let have: Vec<&str> = found.iter().map(|(e, _)| *e).collect();
        check("claude", St::Bad, format!("only {} in {}", have.join(", "), tilde(&settings)))
    } else if found.iter().any(|(_, c)| *c != want) {
        check("claude", St::Bad, format!("hooks in {} run another den: {}", tilde(&settings), found[0].1))
    } else {
        check("claude", St::Ok, format!("SessionStart, UserPromptSubmit, PreToolUse(Bash), SessionEnd in {}", tilde(&settings)))
    });

    let line = attach::startup_line();
    let files = attach::startup_files();
    let with: Vec<&PathBuf> =
        files.iter().filter(|f| std::fs::read_to_string(f).is_ok_and(|s| s.lines().any(|l| l == line))).collect();
    let script = attach::script_path();
    out.push(if with.is_empty() {
        check("shell", St::Off, "not in the zsh startup files")
    } else if with.len() < files.len() {
        check("shell", St::Bad, format!("only in {}", tilde(with[0])))
    } else {
        match (&cfg, std::fs::read_to_string(&script)) {
            (_, Err(_)) => check("shell", St::Bad, format!("{} missing", tilde(&script))),
            (Ok(c), Ok(have)) if attach::current_script(c).ok().as_deref() != Some(have.as_str()) => {
                check("shell", St::Bad, format!("{} is out of date (config [agents] or den moved)", tilde(&script)))
            }
            (Ok(c), Ok(_)) => {
                let names: Vec<String> =
                    c.agents().into_iter().filter(|(_, a)| !a.key_env.is_empty()).map(|(n, _)| n).collect();
                check("shell", St::Ok, format!("zsh, agents: {}", names.join(", ")))
            }
            (Err(_), Ok(_)) => check("shell", St::Bad, "config does not load"),
        }
    });

    let targets = skill_targets();
    let states: Vec<(String, Option<bool>)> = targets
        .iter()
        .map(|d| (tilde(d), std::fs::read_to_string(d.join("SKILL.md")).ok().map(|s| s == SKILL)))
        .collect();
    out.push(if states.iter().all(|(_, s)| *s == Some(true)) {
        let by = if magpie_library().join("den").is_dir() { " (via magpie)" } else { "" };
        check("skill", St::Ok, format!("{}{by}", states.iter().map(|(d, _)| d.as_str()).collect::<Vec<_>>().join(", ")))
    } else if states.iter().all(|(_, s)| s.is_none()) {
        check("skill", St::Off, "not installed")
    } else {
        let old: Vec<&str> = states.iter().filter(|(_, s)| *s != Some(true)).map(|(d, _)| d.as_str()).collect();
        check("skill", St::Bad, format!("missing or older than this den: {}", old.join(", ")))
    });

    let mut bad = 0;
    for c in &out {
        let mark = match c.st {
            St::Ok => "ok ",
            St::Off => "-- ",
            St::Bad => {
                bad += 1;
                "!! "
            }
        };
        println!("{mark} {:<7} {}", c.name, c.msg);
    }
    match std::env::var("DEN_SESSION") {
        Ok(id) if !id.is_empty() => println!("\nthis shell is in den session {id}"),
        _ => println!("\nthis shell is not in a den session"),
    }
    if bad > 0 {
        println!("{bad} problem(s): `den init` repairs them (or `den init <part>` for one part)");
    } else if out.iter().any(|c| c.st == St::Off) {
        println!("parts marked -- are not set up; `den init <part>` adds one");
    }
    Ok(if bad > 0 { 1 } else { 0 })
}

// ----------------------------------------------------------------- config

pub fn config_cmd(edit: bool) -> Result<()> {
    let p = config::global_path();
    if !edit {
        println!("{}", p.display());
        if !p.exists() {
            eprintln!("(not written yet; defaults in use; `den config --edit` creates it)");
        }
        return Ok(());
    }
    if !p.exists() {
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(&p, config::DEFAULT_TOML)?;
    }
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".into());
    loop {
        let st = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{editor} \"$1\""))
            .arg("sh")
            .arg(&p)
            .status()?;
        if !st.success() {
            bail!("{editor} exited with {st}");
        }
        match config::load(None) {
            Ok(_) => break,
            Err(e) => {
                eprintln!("den: {e:#}");
                eprint!("edit again? [Y/n] ");
                let mut a = String::new();
                std::io::stdin().read_line(&mut a)?;
                if a.trim().eq_ignore_ascii_case("n") {
                    bail!("config left invalid; den commands fail until it is fixed");
                }
            }
        }
    }
    // the shell snippet bakes in [agents]; keep it in step
    if attach::script_path().exists() {
        let s = attach::current_script(&config::load(None)?)?;
        std::fs::write(attach::script_path(), s)?;
        println!("updated {}", tilde(&attach::script_path()));
    }
    println!("config ok");
    Ok(())
}
