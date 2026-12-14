mod classify;
mod cmd;
mod config;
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
    /// Write default config and install shims under ~/.den
    Init,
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
        Cmd::Init => cmd::init().map(|_| 0),
    };
    match res {
        Ok(c) => std::process::exit(c),
        Err(e) => {
            eprintln!("den: {e:#}");
            std::process::exit(1);
        }
    }
}
