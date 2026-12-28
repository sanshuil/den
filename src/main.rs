mod agent;
mod config;
mod guard;
mod recovery;
mod session;
mod util;

use agent::{attach, hook, report, run, setup};
use guard::{analyze, shim};
use session::{branch, claudetmp, worktree};

use clap::{Parser, Subcommand};
use std::ffi::OsString;
use std::path::Path;

#[derive(Parser)]
#[command(
    name = "den",
    version,
    about = "Per-session tmp folders and a delete guard for AI agents",
    after_help = "Run any agent inside a session:  den run -- claude"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a command (an agent) inside a new session
    Run {
        /// Session name (defaults to the command name)
        #[arg(long)]
        name: Option<String>,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        cmd: Vec<String>,
    },
    /// List sessions
    Ls,
    /// Show one session (id, id prefix/suffix, or "last")
    Show {
        id: String,
        /// only what the session did in git: changed files, reflog, worktrees, blocked git commands
        #[arg(long)]
        git: bool,
    },
    /// Drop the delete answers remembered for a session, so den asks again
    Forget { id: String },
    /// Remove session folders (tmp + trash + logs), or with --blocked the
    /// files their agents tried to delete and den blocked
    Clean {
        id: Option<String>,
        /// Remove sessions started more than this long ago, e.g. 3d
        #[arg(long)]
        older: Option<String>,
        /// Remove all ended sessions
        #[arg(long)]
        ended: bool,
        /// Keep the sessions; trash what they tried to delete and den blocked,
        /// if it is still there unchanged. Asks first
        #[arg(long)]
        blocked: bool,
        /// with --blocked: also deletes you were asked about and did not approve
        #[arg(long, requires = "blocked")]
        refused: bool,
        /// with --blocked: only list
        #[arg(long, requires = "blocked")]
        dry_run: bool,
    },
    /// Remove ended sessions older than tmp.expire
    Gc,
    /// Restore deleted files from session trash
    Restore {
        path: Option<String>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        all: bool,
        /// Overwrite (the existing file is kept as <path>.den-replaced)
        #[arg(long)]
        force: bool,
        /// Restore the file as it was when the session started, from the
        /// session snapshot, instead of from the trash
        #[arg(long)]
        snapshot: bool,
    },
    /// Classify a delete without doing it; JSON out, exit 0 = allow, 2 = not allowed
    CheckDelete {
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Set den up: config, shims, and the parts that apply here
    /// (claude hooks, zsh snippet, agent skill). Safe to re-run; it repairs.
    Init {
        /// Only these parts: claude, shell, skill (default: all that apply)
        parts: Vec<String>,
        /// Claude hooks into ./.claude/settings.local.json instead of ~/.claude/settings.json
        #[arg(long)]
        project: bool,
        /// Remove what `den init` installed (sessions and trash are kept)
        #[arg(long)]
        uninstall: bool,
        /// same as the part `claude` (older spelling)
        #[arg(long, hide = true)]
        agent: Option<String>,
        /// same as the part `shell` (older spelling)
        #[arg(long, hide = true)]
        shell: bool,
    },
    /// Check the installation: binary, config, shims, hooks, shell, skill
    Doctor,
    /// Print the config file path; --edit opens it and validates it
    Config {
        #[arg(long)]
        edit: bool,
    },
    /// Shell entry point: print the env of the den session for (agent, key)
    #[command(hide = true)]
    Attach {
        #[arg(long)]
        agent: String,
        #[arg(long)]
        key: String,
        #[arg(long, default_value_t = 0)]
        pid: u32,
        /// the command the shell is about to run ("-" = stdin)
        #[arg(long)]
        cmd: Option<String>,
    },
    /// Agent hook entry point (reads hook JSON on stdin)
    #[command(hide = true)]
    Hook { agent: String },
    /// Print exports that put a shell/launcher into a den session: eval "$(den env)"
    Env {
        #[arg(long)]
        name: Option<String>,
        /// Reuse an existing session instead of creating one
        #[arg(long)]
        id: Option<String>,
    },
    /// End a session started with `den env`
    End { id: String },
    /// Report (and clean) Claude Code's /tmp/claude-<uid> temp area
    ClaudeTmp {
        /// remove session dirs idle longer than claude_tmp.expire
        #[arg(long)]
        clean: bool,
        /// show what --clean would remove
        #[arg(long)]
        dry_run: bool,
        /// override the idle threshold, e.g. 12h
        #[arg(long)]
        older: Option<String>,
    },
    /// List (and clean) git worktrees agents left in the repos den sessions ran in
    Worktree {
        /// remove the safe ones: agent-made, idle > worktree.expire, nothing to lose
        #[arg(long)]
        clean: bool,
        /// show what --clean would do
        #[arg(long)]
        dry_run: bool,
        /// override the idle threshold, e.g. 2d
        #[arg(long)]
        older: Option<String>,
        /// also worktrees no agent made
        #[arg(long)]
        any: bool,
        /// also delete their branches (git branch -d: merged ones only)
        #[arg(long)]
        branches: bool,
        /// only this repo (also one no den session ran in)
        #[arg(long)]
        repo: Option<String>,
    },
    /// List (and clean) local git branches agents left in the repos den sessions ran in
    Branch {
        /// delete the safe ones: agent-made, idle > branch.expire, all commits on a remote or the default branch
        #[arg(long)]
        clean: bool,
        /// show what --clean would do
        #[arg(long)]
        dry_run: bool,
        /// override the idle threshold, e.g. 3d
        #[arg(long)]
        older: Option<String>,
        /// only this repo (also one no den session ran in)
        #[arg(long)]
        repo: Option<String>,
        /// bring back a branch den deleted (in the current repo or --repo)
        #[arg(long, value_name = "NAME")]
        restore: Option<String>,
    },
    /// Show how the hook would treat a shell command (rewrite / findings)
    Explain {
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
}

fn main() {
    let mut args: Vec<OsString> = std::env::args_os().collect();
    let argv0 = args
        .first()
        .and_then(|a| Path::new(a).file_name().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_default();
    if shim::SHIMS.contains(&argv0.as_str()) {
        args.remove(0);
        shim::dispatch(&argv0, args);
    }

    let cli = Cli::parse();
    let res = match cli.cmd {
        Cmd::Run { name, cmd } => run::run(name, cmd),
        Cmd::Ls => report::ls().map(|_| 0),
        Cmd::Show { id, git } => report::show(&id, git).map(|_| 0),
        Cmd::Forget { id } => guard::remember::forget(&id).map(|_| 0),
        Cmd::Clean { id, older, ended, blocked: true, refused, dry_run } => {
            guard::leftover::clean(id, older, ended, refused, dry_run)
        }
        Cmd::Clean { id, older, ended, .. } => session::gc::clean(id, older, ended).map(|_| 0),
        Cmd::Gc => session::gc::gc(true).map(|_| 0),
        Cmd::Restore {
            path,
            session,
            all,
            force,
            snapshot,
        } => if snapshot {
            recovery::restore::from_snapshot(path, session, force)
        } else {
            recovery::restore::from_trash(path, session, all, force)
        }
        .map(|_| 0),
        Cmd::CheckDelete { paths } => guard::check_delete(paths),
        Cmd::Init {
            mut parts,
            project,
            uninstall,
            agent,
            shell,
        } => {
            if let Some(a) = agent {
                if a != "claude" {
                    eprintln!("den: hooks exist for claude only; other agents: `den init shell` or `den run -- <agent>`");
                    std::process::exit(2);
                }
                parts.push(a);
            }
            if shell {
                parts.push("shell".into());
            }
            setup::init(parts, project, uninstall).map(|_| 0)
        }
        Cmd::Doctor => setup::doctor(),
        Cmd::Config { edit } => setup::config_cmd(edit).map(|_| 0),
        Cmd::Hook { agent } => Ok(hook::run(&agent)),
        Cmd::Attach { agent, key, pid, cmd } => Ok(attach::run(&agent, &key, pid, cmd)),
        Cmd::Env { name, id } => run::env(name, id).map(|_| 0),
        Cmd::End { id } => run::end(&id).map(|_| 0),
        Cmd::ClaudeTmp { clean, dry_run, older } => claudetmp::report(clean, older, dry_run).map(|_| 0),
        Cmd::Worktree { clean, dry_run, older, any, branches, repo } => {
            worktree::report(clean, older, any, branches, dry_run, repo).map(|_| 0)
        }
        Cmd::Branch { clean, dry_run, older, repo, restore } => {
            branch::report(clean, dry_run, older, repo, restore).map(|_| 0)
        }
        Cmd::Explain { command } => {
            let c = command.join(" ");
            let a = analyze::analyze(&c, true);
            println!("command:   {c}");
            if let Some(r) = &a.rewritten {
                println!("rewrite:   {r}");
            }
            if a.findings.is_empty() {
                println!("decision:  allow (deletes via rm / git clean are still checked by the shim)");
            } else {
                println!("decision:  ask (hook.opaque)");
                for f in &a.findings {
                    println!("  [{}] {}\n      in: {}", f.rule, f.label, f.snippet);
                }
            }
            if a.incomplete {
                println!("note:      command was not fully parsed (unterminated quote/heredoc); coarse fallback used");
            }
            Ok(if a.findings.is_empty() { 0 } else { 2 })
        }
    };
    match res {
        Ok(c) => std::process::exit(c),
        Err(e) => {
            eprintln!("den: {e:#}");
            std::process::exit(1);
        }
    }
}
