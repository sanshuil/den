use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Allow,
    Trash,
    Confirm,
    Deny,
}

impl Action {
    /// Bulk escalation. Tops out at confirm: a big delete becomes a question
    /// for the human, never a silent pass.
    pub fn escalate(self) -> Action {
        match self {
            Action::Allow => Action::Trash,
            Action::Trash => Action::Confirm,
            a => a,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Allow => "allow",
            Action::Trash => "trash",
            Action::Confirm => "confirm",
            Action::Deny => "deny",
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub tmp: TmpCfg,
    pub delete: DeleteCfg,
    pub hook: HookCfg,
    pub claude_tmp: ClaudeTmpCfg,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClaudeTmpCfg {
    /// clean /tmp/claude-<uid>/<project>/<session>/ dirs in `den gc`
    pub clean: bool,
    /// idle time (newest file mtime) before a dir is removed
    pub expire: String,
}

impl Default for ClaudeTmpCfg {
    fn default() -> Self {
        ClaudeTmpCfg { clean: true, expire: "3d".into() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HookCfg {
    /// deletes the shim cannot see (find -delete, python os.remove, sudo rm …):
    /// "ask" (agent's own permission prompt) | "deny" | "allow"
    pub opaque: String,
    /// rewrite absolute /bin/rm, /usr/bin/git … to bare names so the shim sees them
    pub rewrite: bool,
}

impl Default for HookCfg {
    fn default() -> Self {
        HookCfg {
            opaque: "ask".into(),
            rewrite: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TmpCfg {
    /// where session tmp dirs live: <root>/<session-id>. "" = inside the session folder
    pub root: String,
    pub expire: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DeleteCfg {
    pub own_tmp: Action,
    pub created: Action,
    pub existing: Action,
    pub outside: Action,
    pub bulk_threshold: usize,
    pub confirm_timeout: String,
    pub protected: Vec<String>,
}

impl Default for TmpCfg {
    fn default() -> Self {
        TmpCfg {
            root: "/tmp/den".into(),
            expire: "3d".into(),
        }
    }
}

impl Default for DeleteCfg {
    fn default() -> Self {
        DeleteCfg {
            own_tmp: Action::Allow,
            created: Action::Trash,
            existing: Action::Confirm,
            outside: Action::Deny,
            bulk_threshold: 20,
            confirm_timeout: "60s".into(),
            protected: [
                "~",
                "/",
                "~/Desktop",
                "~/Documents",
                "~/Downloads",
                "~/project",
                "~/Project",
                "~/.ssh",
                "~/.config",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        }
    }
}

pub const DEFAULT_TOML: &str = r#"# den global config. A project can override any key in <project>/.den.toml

[tmp]
# session TMPDIR = <root>/<session-id>, linked from ~/.den/sessions/<id>/tmp
# "" keeps it inside the session folder instead
root = "/tmp/den"
# ended sessions older than this are removed by `den gc` (runs on every `den run`)
expire = "3d"

[delete]
# action per class: allow | trash | confirm | deny
#   allow   = really delete
#   trash   = move into the session's trash/ (restore with `den restore`)
#   confirm = macOS dialog; "Allow delete" -> trash, Block / timeout -> blocked
#   deny    = blocked, the agent gets an error message
own_tmp  = "allow"    # files under this session's $TMPDIR
created  = "trash"    # files this session created
existing = "confirm"  # files that existed before the session (or tracked by git)
outside  = "deny"     # pre-existing files outside the project

# more than N files in one command -> one level stricter (allow -> trash -> confirm)
bulk_threshold = 20
# unanswered dialog counts as Block
confirm_timeout = "60s"
# deleting these paths themselves is always denied (plus /, $HOME, the project
# root and its ancestors, any .git directory, and den's own data)
protected = ["~", "/", "~/Desktop", "~/Documents", "~/Downloads", "~/project", "~/Project", "~/.ssh", "~/.config"]

[hook]
# agent hooks (den init --agent claude)
# deletes the shim can't see (find -delete, python os.remove, sudo rm, rsync --delete):
# "ask" = the agent's own permission prompt | "deny" | "allow"
opaque = "ask"
# rewrite absolute /bin/rm, /usr/bin/git … to bare names so the shim catches them
rewrite = true

[claude_tmp]
# Claude Code's own temp area /tmp/claude-<uid>/<project>/<session-id>/ (task
# output). `den gc` removes session dirs idle longer than expire; running
# sessions and loose files at the root are never touched.
clean = true
expire = "3d"
"#;

pub fn global_path() -> PathBuf {
    std::env::var_os("DEN_CONFIG")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::util::home_dir().join(".config/den/config.toml"))
}

fn merge(a: &mut toml::Table, b: toml::Table) {
    for (k, v) in b {
        if let toml::Value::Table(bt) = v {
            if let Some(toml::Value::Table(at)) = a.get_mut(&k) {
                merge(at, bt);
                continue;
            }
            a.insert(k, toml::Value::Table(bt));
        } else {
            a.insert(k, v);
        }
    }
}

pub fn load(project: Option<&Path>) -> Result<Config> {
    let mut merged = toml::Table::new();
    let mut files = vec![global_path()];
    if let Some(p) = project {
        files.push(p.join(".den.toml"));
    }
    for f in files {
        if let Ok(s) = std::fs::read_to_string(&f) {
            let t: toml::Table =
                toml::from_str(&s).with_context(|| format!("parse {}", f.display()))?;
            merge(&mut merged, t);
        }
    }
    let s = toml::to_string(&merged)?;
    let mut cfg: Config = toml::from_str(&s).context("invalid den config")?;
    if let Ok(r) = std::env::var("DEN_TMP_ROOT") {
        cfg.tmp.root = r;
    }
    crate::util::parse_duration(&cfg.tmp.expire)?;
    crate::util::parse_duration(&cfg.delete.confirm_timeout)?;
    crate::util::parse_duration(&cfg.claude_tmp.expire)?;
    if !["ask", "deny", "allow"].contains(&cfg.hook.opaque.as_str()) {
        anyhow::bail!("hook.opaque must be ask | deny | allow");
    }
    Ok(cfg)
}
