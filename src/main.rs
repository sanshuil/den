mod analyze;
mod classify;
mod claudetmp;
mod cmd;
mod config;
mod hook;
mod inline;
mod lex;
mod session;
mod shim;
mod util;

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
    Show { id: String },
    /// Remove session folders (tmp + trash + logs)
    Clean {
        id: Option<String>,
        /// Remove sessions started more than this long ago, e.g. 3d
        #[arg(long)]
        older: Option<String>,
        /// Remove all ended sessions
        #[arg(long)]
        ended: bool,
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
    },
    /// Classify a delete without doing it; JSON out, exit 0 = allow, 2 = not allowed
    CheckDelete {
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Write default config + shims; with --agent, install the agent's hooks
    Init {
        /// Install hooks into this agent (supported: claude)
        #[arg(long)]
        agent: Option<String>,
        /// Install into ./.claude/settings.local.json instead of ~/.claude/settings.json
        #[arg(long)]
        project: bool,
        /// Remove den hooks from the agent's settings
        #[arg(long)]
        uninstall: bool,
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
        Cmd::Run { name, cmd } => cmd::run(name, cmd),
        Cmd::Ls => cmd::ls().map(|_| 0),
        Cmd::Show { id } => cmd::show(&id).map(|_| 0),
        Cmd::Clean { id, older, ended } => cmd::clean(id, older, ended).map(|_| 0),
        Cmd::Gc => cmd::gc(true).map(|_| 0),
        Cmd::Restore {
            path,
            session,
            all,
            force,
        } => cmd::restore(path, session, all, force).map(|_| 0),
        Cmd::CheckDelete { paths } => cmd::check_delete(paths),
        Cmd::Init {
            agent,
            project,
            uninstall,
        } => match agent {
            Some(a) => cmd::init_agent(&a, project, uninstall).map(|_| 0),
            None => cmd::init().map(|_| {
                println!("\nhook into Claude Code:  den init --agent claude");
                println!("or wrap any agent:      den run -- codex");
                0
            }),
        },
        Cmd::Hook { agent } => Ok(hook::run(&agent)),
        Cmd::Env { name, id } => cmd::env(name, id).map(|_| 0),
        Cmd::End { id } => cmd::end(&id).map(|_| 0),
        Cmd::ClaudeTmp { clean, dry_run, older } => claudetmp::report(clean, older, dry_run).map(|_| 0),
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
