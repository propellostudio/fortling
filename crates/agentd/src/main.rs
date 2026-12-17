//! `agentd`: one binary for the daemon and the CLI.
//!
//! M0 ships the spec-only commands (`init`, `validate`, `resolve`, `schema`), which
//! run locally without a daemon. Lifecycle commands (`daemon`, `up`, `exec`, ...)
//! arrive in M1 and talk to the daemon over its Unix socket.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agentd_spec::{SPEC_FILE_NAME, init};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(
    name = "agentd",
    version,
    about = "Run AI coding agents in sandboxes, declared by agent.yaml"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Write a starter agent.yaml by inspecting the repo.
    Init {
        /// Repo directory to inspect and write into.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// Agent CLI to run.
        #[arg(long, default_value = "claude-code", value_parser = agent_names())]
        agent: String,
        /// Overwrite an existing agent.yaml.
        #[arg(long)]
        force: bool,
        /// Print to stdout instead of writing the file.
        #[arg(long)]
        print: bool,
    },
    /// Check agent.yaml against the schema and resolve it (preset, file, profile).
    Validate {
        #[command(flatten)]
        target: Target,
    },
    /// Show the resolved spec and which layer set each value.
    Resolve {
        #[command(flatten)]
        target: Target,
        #[arg(long, value_enum, default_value_t = Format::Table)]
        format: Format,
    },
    /// Print the JSON Schema for agent.yaml.
    Schema,
}

#[derive(clap::Args)]
struct Target {
    /// Path to agent.yaml. Defaults to the nearest one at or above the current directory.
    #[arg(long, short)]
    file: Option<PathBuf>,
    /// Profile to merge on top of the base spec.
    #[arg(long, short)]
    profile: Option<String>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Table,
    Json,
}

fn agent_names() -> clap::builder::PossibleValuesParser {
    clap::builder::PossibleValuesParser::new(init::AGENTS.iter().map(|a| a.name))
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Init {
            dir,
            agent,
            force,
            print,
        } => cmd_init(&dir, &agent, force, print),
        Command::Validate { target } => {
            let (path, text) = read_target(&target)?;
            let (_, _, warnings) = agentd_spec::resolve(&text, target.profile.as_deref())
                .with_context(|| format!("{}", path.display()))?;
            print_warnings(&warnings);
            let profile = target
                .profile
                .map(|p| format!(" (profile {p})"))
                .unwrap_or_default();
            println!("{}: valid{profile}", path.display());
            Ok(())
        }
        Command::Resolve { target, format } => {
            let (path, text) = read_target(&target)?;
            let (resolved, _, warnings) = agentd_spec::resolve(&text, target.profile.as_deref())
                .with_context(|| format!("{}", path.display()))?;
            match format {
                Format::Json => println!("{}", serde_json::to_string_pretty(&resolved)?),
                Format::Table => print_table(&resolved),
            }
            print_warnings(&warnings);
            Ok(())
        }
        Command::Schema => {
            print!("{}", agentd_spec::SCHEMA_JSON);
            Ok(())
        }
    }
}

fn cmd_init(dir: &Path, agent: &str, force: bool, print: bool) -> Result<()> {
    if !dir.is_dir() {
        bail!("{} is not a directory", dir.display());
    }
    let profile = init::agent(agent).expect("clap restricts agent names");
    let detection = init::detect(dir);
    let text = init::render(&detection, profile);
    // Never write a file we would reject ourselves.
    agentd_spec::resolve(&text, None).context("generated agent.yaml failed validation (bug)")?;

    if print {
        print!("{text}");
        return Ok(());
    }
    let path = dir.join(SPEC_FILE_NAME);
    let mut opts = fs::OpenOptions::new();
    opts.write(true);
    if force {
        opts.create(true).truncate(true);
    } else {
        opts.create_new(true);
    }
    let mut f = match opts.open(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            bail!(
                "{} already exists (use --force to overwrite)",
                path.display()
            )
        }
        r => r.with_context(|| format!("creating {}", path.display()))?,
    };
    f.write_all(text.as_bytes())?;

    let stacks: Vec<_> = detection.stacks.iter().map(|s| format!("{s:?}")).collect();
    println!("wrote {}", path.display());
    if !stacks.is_empty() || !detection.frameworks.is_empty() {
        let mut found = stacks;
        found.extend(detection.frameworks.iter().cloned());
        println!("  detected: {}", found.join(", "));
    }
    println!(
        "  agent: {} (secret {} from {})",
        profile.name, profile.secret_env, profile.keychain
    );
    Ok(())
}

/// Find agent.yaml: `--file`, else the nearest one walking up from the cwd.
fn read_target(t: &Target) -> Result<(PathBuf, String)> {
    let path = match &t.file {
        Some(p) => p.clone(),
        None => find_spec(&std::env::current_dir()?).with_context(|| {
            format!("no {SPEC_FILE_NAME} here or in any parent (run `agentd init`)")
        })?,
    };
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    Ok((path, text))
}

fn find_spec(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .map(|d| d.join(SPEC_FILE_NAME))
        .find(|p| p.is_file())
}

fn print_warnings(warnings: &[String]) {
    for w in warnings {
        eprintln!("warning: {w}");
    }
}

fn print_table(r: &agentd_spec::Resolved) {
    let rows = r.rows();
    let width = rows.iter().map(|(p, ..)| p.len()).max().unwrap_or(0);
    for (path, value, origin) in rows {
        let shown = match &value {
            serde_json::Value::String(s) => s.clone(),
            v => v.to_string(),
        };
        let source = match (&origin.op, origin.history.len()) {
            (Some(_), n) if n > 1 => origin
                .history
                .iter()
                .map(|(l, op)| format!("{l} {}", op_word(*op)))
                .collect::<Vec<_>>()
                .join(" → "),
            (Some(op), _) => format!("{} {}", origin.layer, op_word(*op)),
            (None, _) => origin.layer.to_string(),
        };
        println!("{path:<width$}  {shown:<40}  [{source}]");
    }
}

fn op_word(op: agentd_spec::ListOp) -> &'static str {
    match op {
        agentd_spec::ListOp::Replace => "replace",
        agentd_spec::ListOp::Append => "append",
    }
}
