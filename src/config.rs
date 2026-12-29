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
    pub worktree: WorktreeCfg,
    pub branch: BranchCfg,
    pub session: SessionCfg,
    pub snapshot: SnapshotCfg,
    /// agents recognised from a shell (`den init shell`); merged over the
    /// built-in table by `agents()`
    pub agents: std::collections::BTreeMap<String, AgentCfg>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentCfg {
    /// env var the agent gives its shells that holds its own session id;
    /// "" switches the agent off
    pub key_env: String,
    /// env var with the pid of the agent process, when there is one per
    /// session; without it the session's liveness is its idle time alone
    pub pid_env: String,
    /// check the shell's command for deletes the shim can't see; off for
    /// agents whose own hook does that
    pub analyze: bool,
}

impl Default for AgentCfg {
    fn default() -> Self {
        AgentCfg { key_env: String::new(), pid_env: String::new(), analyze: true }
    }
}

impl Config {
    pub fn agents(&self) -> std::collections::BTreeMap<String, AgentCfg> {
        let mut t = std::collections::BTreeMap::new();
        t.insert(
            "claude".to_string(),
            AgentCfg { key_env: "CLAUDE_CODE_SESSION_ID".into(), pid_env: "CLAUDE_PID".into(), analyze: false },
        );
        t.insert("alma".to_string(), AgentCfg { key_env: "ALMA_THREAD_ID".into(), ..Default::default() });
        // Antigravity CLI. The root id: its subagents work in the same session.
        t.insert(
            "agy".to_string(),
            AgentCfg { key_env: "ANTIGRAVITY_ROOT_CONVERSATION_ID".into(), ..Default::default() },
        );
        t.extend(self.agents.clone());
        t
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionCfg {
    /// idle time before the whole session folder (trash, snapshot, logs) is
    /// removed. The scratch tmp dir goes earlier, after tmp.expire.
    pub expire: String,
}

impl Default for SessionCfg {
    fn default() -> Self {
        SessionCfg { expire: "7d".into() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SnapshotCfg {
    /// keep a session-start copy of the files git can't give back
    pub enabled: bool,
    /// stop listing after this many files
    pub max_files: usize,
    /// total bytes of real copies when the filesystem can't clone
    pub copy_limit: String,
}

impl Default for SnapshotCfg {
    fn default() -> Self {
        SnapshotCfg { enabled: true, max_files: 2000, copy_limit: "200M".into() }
    }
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
pub struct WorktreeCfg {
    /// remove agent-made git worktrees that are safe to remove in `den gc`
    pub clean: bool,
    /// idle time (git activity, dir mtime) before such a worktree is removed
    pub expire: String,
}

impl Default for WorktreeCfg {
    fn default() -> Self {
        WorktreeCfg { clean: true, expire: "7d".into() }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BranchCfg {
    /// also delete safe agent-made branches in `den gc` (off: `den branch --clean` only)
    pub clean: bool,
    /// idle time (last reflog entry, commit date) before such a branch goes
    pub expire: String,
}

impl Default for BranchCfg {
    fn default() -> Self {
        BranchCfg { clean: false, expire: "14d".into() }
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

pub const DEFAULT_TOML: &str = r#"# den global config. A project's <project>/.den.toml can make [delete] and
# [hook] stricter (never looser); the rest is read from this file only.

[tmp]
# session TMPDIR = <root>/<session-id>, linked from ~/.den/sessions/<id>/tmp
# "" keeps it inside the session folder instead
root = "/tmp/den"
# a session's scratch tmp dir is removed once the session has been idle this
# long (`den gc`, which also runs when sessions start and end)
expire = "3d"

[session]
# the rest of the session folder (trash, snapshot, logs) is kept this long
# after the session was last active, so `den restore` outlives the scratch files
expire = "7d"

[snapshot]
# at session start, keep a copy of what git can't give back: uncommitted
# changes, untracked files, ignored files up to 1M. Protects against
# overwrites (mv, > file, sed -i), which the delete guard never sees.
# Restore with `den restore --snapshot <path>`.
enabled = true
# stop after this many files
max_files = 2000
# copies are APFS clones (free); where cloning isn't possible, real copies
# are made up to this total
copy_limit = "200M"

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

# more than N files in one command -> one level stricter (allow -> trash -> confirm);
# for files this session created that dialog can be told to remember the answer
bulk_threshold = 20
# unanswered dialog counts as Block
confirm_timeout = "60s"
# deleting these paths themselves is always denied (plus /, $HOME, the project
# root and its ancestors, any .git directory, and den's own data)
protected = ["~", "/", "~/Desktop", "~/Documents", "~/Downloads", "~/project", "~/Project", "~/.ssh", "~/.config"]

[hook]
# agent hooks (den init claude)
# deletes the shim can't see (find -delete, python os.remove, sudo rm, rsync --delete):
# "ask" = the agent's own permission prompt | "deny" | "allow"
opaque = "ask"
# rewrite absolute /bin/rm, /usr/bin/git … to bare names so the shim catches them
rewrite = true

# Agents recognised from the shells they start (`den init shell`): no hook
# API needed, just an env var that carries the agent's own session id.
# Built in: claude ($CLAUDE_CODE_SESSION_ID), alma ($ALMA_THREAD_ID),
# agy (Antigravity CLI, $ANTIGRAVITY_ROOT_CONVERSATION_ID).
# [agents.myagent]
# key_env = "MYAGENT_SESSION_ID"
# pid_env = ""       # var with the agent's pid, if it runs one process per session
# analyze = true     # check commands for deletes the shim can't see (den's own dialog)
# `den config --edit` puts a change here into effect; after editing by hand, run `den init shell`.

[claude_tmp]
# Claude Code's own temp area /tmp/claude-<uid>/<project>/<session-id>/ (task
# output). `den gc` removes session dirs idle longer than expire; running
# sessions and loose files at the root are never touched.
clean = true
expire = "3d"

[worktree]
# git worktrees agents made (during a den session, or under .claude/worktrees
# and the like) in the repos den sessions ran in. `den gc` removes those idle
# longer than expire with a plain `git worktree remove`, and only when nothing
# would be lost: no uncommitted/untracked changes, no ignored files, HEAD on a
# branch/tag/remote, not locked, no running session inside. Branches stay.
clean = true
expire = "7d"

[branch]
# local branches agents made (created during a den session in that repo).
# `den branch --clean` deletes those idle longer than expire whose commits are
# all on a remote or the default branch; each is logged, `den branch --restore
# <name>` brings it back. clean = true lets `den gc` do it too.
clean = false
expire = "14d"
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

fn parse(files: &[PathBuf]) -> Result<Config> {
    let mut merged = toml::Table::new();
    for f in files {
        if let Ok(s) = std::fs::read_to_string(f) {
            let t: toml::Table =
                toml::from_str(&s).with_context(|| format!("parse {}", f.display()))?;
            merge(&mut merged, t);
        }
    }
    let s = toml::to_string(&merged)?;
    toml::from_str(&s).context("invalid den config")
}

fn opaque_rank(s: &str) -> u8 {
    match s {
        "allow" => 0,
        "ask" => 1,
        _ => 2,
    }
}

/// The global config, with the project's `.den.toml` on top where it makes
/// the guard stricter. The project file is inside the tree the agent works
/// in, so it must not be a way to switch the guard off: it can raise an
/// action (allow < trash < confirm < deny), lower `bulk_threshold`, add
/// `protected` paths and tighten `hook.opaque`; everything else is the
/// user's own config.
pub fn load(project: Option<&Path>) -> Result<Config> {
    let global = global_path();
    let mut cfg = parse(std::slice::from_ref(&global))?;
    if let Some(p) = project {
        let local = parse(&[global, p.join(".den.toml")])?;
        let (d, l) = (&mut cfg.delete, local.delete);
        d.own_tmp = d.own_tmp.max(l.own_tmp);
        d.created = d.created.max(l.created);
        d.existing = d.existing.max(l.existing);
        d.outside = d.outside.max(l.outside);
        d.bulk_threshold = d.bulk_threshold.min(l.bulk_threshold);
        for x in l.protected {
            if !d.protected.contains(&x) {
                d.protected.push(x);
            }
        }
        if opaque_rank(&local.hook.opaque) > opaque_rank(&cfg.hook.opaque) {
            cfg.hook.opaque = local.hook.opaque;
        }
        cfg.hook.rewrite |= local.hook.rewrite;
    }
    if let Ok(r) = std::env::var("DEN_TMP_ROOT") {
        cfg.tmp.root = r;
    }
    crate::util::parse_duration(&cfg.tmp.expire)?;
    crate::util::parse_duration(&cfg.delete.confirm_timeout)?;
    crate::util::parse_duration(&cfg.claude_tmp.expire)?;
    crate::util::parse_duration(&cfg.worktree.expire)?;
    crate::util::parse_duration(&cfg.branch.expire)?;
    crate::util::parse_duration(&cfg.session.expire)?;
    crate::util::parse_size(&cfg.snapshot.copy_limit)?;
    if !["ask", "deny", "allow"].contains(&cfg.hook.opaque.as_str()) {
        anyhow::bail!("hook.opaque must be ask | deny | allow");
    }
    Ok(cfg)
}
