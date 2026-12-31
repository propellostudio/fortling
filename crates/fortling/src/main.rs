//! `fortling`: one binary for the daemon and the CLI.
//!
//! Spec commands (`init`, `validate`, `resolve`, `schema`) run locally. `daemon`
//! runs the daemon; the lifecycle commands (`up`, `status`, `stop`, `down`,
//! `exec`, `send`, `logs`) talk to it over its Unix socket. `secrets` works on the OS
//! keychain directly, and `catalog` on the agent catalog in fortling's state
//! directory (the daemon reads it afresh for every operation).

mod lifecycle;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use fortling_spec::{SPEC_FILE_NAME, init};

#[derive(Parser)]
#[command(
    name = "fortling",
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
        /// Agent CLI to run: one from `fortling catalog`.
        #[arg(long, default_value = "claude-code")]
        agent: String,
        /// Security preset: strict, standard or open.
        #[arg(long, default_value = "standard", value_parser = fortling_spec::presets::NAMES)]
        preset: String,
        /// Sandbox image: base/node-24, base/python-3.13, base/go-1.25 or any
        /// image reference. Default: the one for the detected stack.
        #[arg(long)]
        image: Option<String>,
        /// Host the sandbox may reach, besides the detected package registries.
        /// Repeat it, or separate hosts with commas.
        #[arg(long, value_name = "HOST", value_delimiter = ',')]
        allow: Vec<String>,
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
    /// Run the daemon in the foreground. Not needed normally: other commands
    /// and the app start it in the background.
    Daemon {
        #[command(subcommand)]
        command: Option<DaemonCommand>,
    },
    /// Create or update the sandbox for agent.yaml (asks before widening access).
    Up {
        #[command(flatten)]
        target: Target,
        /// Approve changes that widen access without asking.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Show sessions and their sandboxes.
    #[command(alias = "ps")]
    Status {
        /// Show every session, not just this repo's.
        #[arg(long, short)]
        all: bool,
        #[arg(long, short)]
        file: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Stop this repo's sandbox (keeps it; `up` starts it again).
    Stop {
        #[arg(long, short)]
        file: Option<PathBuf>,
    },
    /// Remove this repo's sandbox and forget the session.
    Down {
        #[arg(long, short)]
        file: Option<PathBuf>,
        /// Also delete the repo's agent home and package-cache volumes.
        #[arg(long)]
        purge: bool,
    },
    /// Sign agents in: your credential per agent, kept in the keychain and
    /// added to every repo that uses that agent (not written to agent.yaml).
    Auth {
        #[command(subcommand)]
        command: Option<AuthCommand>,
        #[arg(long)]
        json: bool,
    },
    /// Your own files and folders, shared read-only with agents in every repo
    /// (not written to agent.yaml).
    Files {
        #[command(subcommand)]
        command: Option<FilesCommand>,
        #[arg(long)]
        json: bool,
    },
    /// Agent CLIs: installed versions, and installing new ones.
    Agents {
        #[command(subcommand)]
        command: Option<AgentsCommand>,
        /// Also ask npm for the latest versions.
        #[arg(long)]
        latest: bool,
        #[arg(long)]
        json: bool,
    },
    /// The agent catalog: the agents fortling knows, and installing signed updates.
    Catalog {
        #[command(subcommand)]
        command: Option<CatalogCommand>,
        #[arg(long)]
        json: bool,
    },
    /// Run a command in this repo's sandbox.
    Exec {
        #[arg(long, short)]
        file: Option<PathBuf>,
        /// Allocate a terminal (default: when stdin and stdout are terminals).
        #[arg(long, short = 't', overrides_with = "no_tty")]
        tty: bool,
        #[arg(long = "no-tty", short = 'T')]
        no_tty: bool,
        /// Forward stdin (default: on).
        #[arg(long = "no-stdin")]
        no_stdin: bool,
        #[arg(trailing_var_arg = true, required = true, allow_hyphen_values = true)]
        cmd: Vec<String>,
    },
    /// Open this repo's agent terminal (starts the agent on first use). Ctrl-]
    /// detaches; the agent keeps running.
    Attach {
        #[arg(long, short)]
        file: Option<PathBuf>,
    },
    /// Copy files and folders into this repo's sandbox for the agent to read,
    /// and print their paths there. What is already in the workspace is not copied.
    Send {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Path to agent.yaml.
        #[arg(long, short)]
        file: Option<PathBuf>,
        /// Send files that may hold credentials without asking.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// List the dev servers in this repo's sandbox and their preview URLs.
    Previews {
        #[arg(long, short)]
        file: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Show this repo's session log: commands, file changes, network requests
    /// (allowed and blocked, with the rule) and secret use.
    Logs {
        #[arg(long, short)]
        file: Option<PathBuf>,
        /// How many of the latest entries to show.
        #[arg(long, short = 'n', default_value_t = 50)]
        tail: usize,
        /// Only one kind of entry.
        #[arg(long = "type", short = 't', value_parser = ["command", "file", "network", "secret", "blocked", "warning"])]
        category: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Add a host to network.egress.allow in agent.yaml (shows the change first).
    /// Like any widening edit, the session applies it once you approve it at `fortling up`.
    Allow {
        /// e.g. github.com
        host: String,
        #[command(flatten)]
        target: Target,
        /// Write without asking.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Store and check the secrets agent.yaml refers to.
    Secrets {
        #[command(subcommand)]
        command: SecretsCommand,
    },
}

#[derive(Subcommand)]
enum DaemonCommand {
    /// Stop the running daemon. Sandboxes keep running; agents' terminals end.
    Stop,
    /// Stop the running daemon and start this version's.
    Restart,
}

#[derive(Subcommand)]
enum AuthCommand {
    /// Store a credential (read without echo) and use it for this agent.
    Connect {
        /// An agent from `fortling catalog`, e.g. claude-code.
        agent: String,
        /// e.g. subscription or api-key (default: the agent's first).
        #[arg(long)]
        credential: Option<String>,
    },
    /// Switch to a credential that is already stored.
    Use { agent: String, credential: String },
    /// Stop adding a credential for this agent (the keychain item stays).
    Disconnect { agent: String },
}

#[derive(Subcommand)]
enum FilesCommand {
    /// Share files or folders (shows what would be shared first).
    Add {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Add the files to the agent's instructions, instead of offering them
        /// to read.
        #[arg(long)]
        instructions: bool,
        /// Share a file even though it looks secret. Repeatable.
        #[arg(long)]
        include: Vec<PathBuf>,
        /// Save without asking.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Stop sharing files or folders.
    Remove {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
}

#[derive(Subcommand)]
enum AgentsCommand {
    /// Install a version (default: the latest) and make it the default.
    Update {
        /// An agent from `fortling catalog`, e.g. claude-code.
        name: String,
        /// Exact version, e.g. 2.1.4.
        #[arg(long)]
        version: Option<String>,
    },
}

#[derive(Subcommand)]
enum CatalogCommand {
    /// Install a signed catalog update from a file or an https:// URL. The
    /// signature is read from <source>.sig unless --signature is given.
    Update {
        source: String,
        /// The signature file or URL.
        #[arg(long)]
        signature: Option<String>,
    },
    /// Maintainers: create a catalog signing key (PKCS#8) and print its public key.
    #[command(hide = true)]
    Keygen { out: PathBuf },
    /// Maintainers: sign a catalog file, writing <file>.sig.
    #[command(hide = true)]
    Sign {
        #[arg(long)]
        key: PathBuf,
        file: PathBuf,
    },
}

#[derive(Subcommand)]
enum SecretsCommand {
    /// Store a value in the OS keychain (read from the terminal without echo, or from stdin).
    Set {
        /// A keychain:// reference, e.g. keychain://fortling/anthropic-api-key.
        reference: String,
    },
    /// Check that every secret agent.yaml refers to can be read. Never prints values.
    Check {
        #[command(flatten)]
        target: Target,
    },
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

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    let rt = || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
    };
    match cli.command {
        Command::Daemon { command } => {
            let rt = rt()?;
            match command {
                None => rt.block_on(lifecycle::daemon()),
                Some(DaemonCommand::Stop) => rt.block_on(lifecycle::daemon_stop()),
                Some(DaemonCommand::Restart) => rt.block_on(lifecycle::daemon_restart()),
            }
            .map(|_| ExitCode::SUCCESS)
        }
        Command::Up { target, yes } => {
            let path = spec_path(target.file.as_deref())?;
            rt()?
                .block_on(lifecycle::up(&path, target.profile, yes))
                .map(|_| ExitCode::SUCCESS)
        }
        Command::Status { all, file, json } => {
            let path = if all {
                None
            } else {
                Some(spec_path(file.as_deref())?)
            };
            rt()?
                .block_on(lifecycle::status(path.as_deref(), json))
                .map(|_| ExitCode::SUCCESS)
        }
        Command::Stop { file } => {
            let path = spec_path(file.as_deref())?;
            rt()?
                .block_on(lifecycle::stop(&path))
                .map(|_| ExitCode::SUCCESS)
        }
        Command::Down { file, purge } => {
            let path = spec_path(file.as_deref())?;
            rt()?
                .block_on(lifecycle::down(&path, purge))
                .map(|_| ExitCode::SUCCESS)
        }
        Command::Auth { command, json } => {
            let rt = rt()?;
            match command {
                None => rt.block_on(lifecycle::auth_status(json)),
                Some(AuthCommand::Connect { agent, credential }) => {
                    let value = read_secret_value(&format!("Credential for {agent}: "))?;
                    rt.block_on(lifecycle::auth_set(&agent, credential, Some(value)))
                }
                Some(AuthCommand::Use { agent, credential }) => {
                    rt.block_on(lifecycle::auth_set(&agent, Some(credential), None))
                }
                Some(AuthCommand::Disconnect { agent }) => {
                    rt.block_on(lifecycle::auth_disconnect(&agent))
                }
            }
            .map(|_| ExitCode::SUCCESS)
        }
        Command::Files { command, json } => {
            let rt = rt()?;
            match command {
                None => rt.block_on(lifecycle::files_list(json)),
                Some(FilesCommand::Add {
                    paths,
                    instructions,
                    include,
                    yes,
                }) => rt.block_on(lifecycle::files_add(&paths, instructions, &include, yes)),
                Some(FilesCommand::Remove { paths }) => {
                    rt.block_on(lifecycle::files_remove(&paths))
                }
            }
            .map(|_| ExitCode::SUCCESS)
        }
        Command::Agents {
            command,
            latest,
            json,
        } => match command {
            None => rt()?
                .block_on(lifecycle::agents(latest, json))
                .map(|_| ExitCode::SUCCESS),
            Some(AgentsCommand::Update { name, version }) => rt()?
                .block_on(lifecycle::update_agent(&name, version))
                .map(|_| ExitCode::SUCCESS),
        },
        Command::Exec {
            file,
            tty,
            no_tty,
            no_stdin,
            cmd,
        } => {
            use std::io::IsTerminal;
            let path = spec_path(file.as_deref())?;
            let tty = if no_tty {
                false
            } else {
                tty || (std::io::stdin().is_terminal() && std::io::stdout().is_terminal())
            };
            let rt = rt()?;
            let code = rt.block_on(lifecycle::exec(&path, cmd, tty, !no_stdin));
            // Reading stdin occupies a blocking thread that only returns on input
            // or EOF; do not wait for it (an open pipe would hang us forever).
            rt.shutdown_background();
            let code = code?;
            Ok(ExitCode::from(code.clamp(0, 255) as u8))
        }
        Command::Attach { file } => {
            let path = spec_path(file.as_deref())?;
            let rt = rt()?;
            let r = rt.block_on(lifecycle::attach(&path));
            // stdin is read on a blocking thread that only returns on input.
            rt.shutdown_background();
            r.map(|_| ExitCode::SUCCESS)
        }
        Command::Send { files, file, yes } => {
            let path = spec_path(file.as_deref())?;
            rt()?
                .block_on(lifecycle::send(&path, &files, yes))
                .map(|_| ExitCode::SUCCESS)
        }
        Command::Previews { file, json } => {
            let path = spec_path(file.as_deref())?;
            rt()?
                .block_on(lifecycle::previews(&path, json))
                .map(|_| ExitCode::SUCCESS)
        }
        Command::Logs {
            file,
            tail,
            category,
            json,
        } => {
            let path = spec_path(file.as_deref())?;
            rt()?
                .block_on(lifecycle::logs(&path, tail, category, json))
                .map(|_| ExitCode::SUCCESS)
        }
        Command::Allow { host, target, yes } => {
            allow(&host, &target, yes).map(|_| ExitCode::SUCCESS)
        }
        Command::Secrets { command } => secrets(command),
        Command::Catalog { command, json } => catalog_cmd(command, json).map(|_| ExitCode::SUCCESS),
        other => run_spec(other).map(|_| ExitCode::SUCCESS),
    }
}

/// A secret from the terminal without echo, or from stdin.
fn read_secret_value(prompt: &str) -> Result<String> {
    use std::io::{IsTerminal, Read};
    Ok(if std::io::stdin().is_terminal() {
        rpassword::prompt_password(prompt)?
    } else {
        let mut v = String::new();
        std::io::stdin().read_to_string(&mut v)?;
        v.strip_suffix('\n')
            .map(|v| v.strip_suffix('\r').unwrap_or(v))
            .unwrap_or(&v)
            .to_string()
    })
}

fn secrets(command: SecretsCommand) -> Result<ExitCode> {
    use fortling_secrets::{SecretRef, SecretStore, SecretValue, SystemStore};
    match command {
        SecretsCommand::Set { reference } => {
            let r: SecretRef = reference.parse()?;
            if matches!(r, SecretRef::Env(_)) {
                bail!(
                    "{r} is read from the daemon's environment; export it, then run `fortling daemon restart`"
                );
            }
            let value = read_secret_value(&format!("Value for {r}: "))?;
            if value.is_empty() {
                bail!("empty value: nothing stored");
            }
            SystemStore.set(&r, &SecretValue::new(value))?;
            println!("stored {r}");
            Ok(ExitCode::SUCCESS)
        }
        SecretsCommand::Check { target } => {
            let (path, text) = read_target(&target)?;
            let user = LocalUser::load();
            let (_, spec, _) =
                fortling_spec::resolve_for(&text, target.profile.as_deref(), Some(user.get()))
                    .with_context(|| format!("{}", path.display()))?;
            if spec.secrets.is_empty() {
                println!("{}: no secrets", path.display());
                return Ok(ExitCode::SUCCESS);
            }
            let mut ok = true;
            for (name, s) in &spec.secrets {
                let r: SecretRef = s.from.parse()?;
                let note = if matches!(r, SecretRef::Env(_)) {
                    " (read from this shell; the daemon reads its own environment)"
                } else {
                    ""
                };
                // Existence only: no value is read, so no keychain prompt.
                match SystemStore.exists(&r).and_then(|found| {
                    if found {
                        Ok(())
                    } else {
                        Err(fortling_secrets::SecretError::NotFound(r.to_string()))
                    }
                }) {
                    Ok(()) => println!("ok       {name}  {r}{note}"),
                    Err(e) => {
                        ok = false;
                        println!("missing  {name}  {e}{note}");
                        if matches!(r, SecretRef::Keychain { .. }) {
                            println!("         store it with: fortling secrets set {r}");
                        }
                    }
                }
            }
            Ok(if ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
    }
}

fn run_spec(command: Command) -> Result<()> {
    match command {
        Command::Init {
            dir,
            agent,
            preset,
            image,
            allow,
            force,
            print,
        } => cmd_init(&dir, &agent, preset, image, allow, force, print),
        Command::Validate { target } => {
            let (path, text) = read_target(&target)?;
            let user = LocalUser::load();
            let (_, _, warnings) =
                fortling_spec::resolve_for(&text, target.profile.as_deref(), Some(user.get()))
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
            let user = LocalUser::load();
            let (resolved, _, warnings) =
                fortling_spec::resolve_for(&text, target.profile.as_deref(), Some(user.get()))
                    .with_context(|| format!("{}", path.display()))?;
            match format {
                Format::Json => println!("{}", serde_json::to_string_pretty(&resolved)?),
                Format::Table => print_table(&resolved),
            }
            print_warnings(&warnings);
            Ok(())
        }
        Command::Schema => {
            print!("{}", fortling_spec::SCHEMA_JSON);
            Ok(())
        }
        _ => unreachable!("lifecycle commands are handled in run()"),
    }
}

/// The user's settings and agent catalog as the daemon would read them, so
/// `resolve`, `validate` and `secrets check` show what `up` would apply.
struct LocalUser {
    settings: fortling_spec::auth::UserSettings,
    catalog: fortling_catalog::Loaded,
}

impl LocalUser {
    fn load() -> Self {
        let read = || -> Result<(fortling_spec::auth::UserSettings, fortling_catalog::Loaded)> {
            let dir = fortling::paths::state_dir()?;
            let path = dir.join("settings.json");
            let settings = match fs::read(&path) {
                Ok(b) => {
                    serde_json::from_slice(&b).with_context(|| format!("{}", path.display()))?
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Default::default(),
                Err(e) => return Err(e).with_context(|| format!("{}", path.display())),
            };
            Ok((settings, fortling_catalog::Store::new(&dir).load()))
        };
        let (settings, catalog) = read().unwrap_or_else(|e| {
            eprintln!("warning: ignoring your fortling settings: {e:#}");
            (Default::default(), builtin_loaded())
        });
        print_warnings(&catalog.warnings);
        Self { settings, catalog }
    }

    fn get(&self) -> fortling_spec::auth::User<'_> {
        fortling_spec::auth::User {
            settings: &self.settings,
            catalog: &self.catalog.catalog,
        }
    }
}

fn builtin_loaded() -> fortling_catalog::Loaded {
    fortling_catalog::Loaded {
        catalog: fortling_catalog::builtin().clone(),
        source: fortling_catalog::Source::BuiltIn,
        local: vec![],
        warnings: vec![],
    }
}

/// Read a file, or fetch an https:// URL.
fn read_source(source: &str) -> Result<Vec<u8>> {
    if source.starts_with("https://") || source.starts_with("http://") {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(fortling::fetch::https_get(
                source,
                fortling_catalog::MAX_BYTES,
            ))
    } else {
        fs::read(source).with_context(|| format!("reading {source}"))
    }
}

fn catalog_cmd(command: Option<CatalogCommand>, json: bool) -> Result<()> {
    match command {
        None => {
            let user = LocalUser::load();
            let l = &user.catalog;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "serial": l.catalog.serial,
                        "source": l.source,
                        "local": l.local,
                        "agents": l.catalog.agents,
                    }))?
                );
                return Ok(());
            }
            let source = match l.source {
                fortling_catalog::Source::BuiltIn => "built in",
                fortling_catalog::Source::Update => "signed update",
            };
            println!("agent catalog {} ({source})", l.catalog.serial);
            for (name, a) in &l.catalog.agents {
                let local = if l.local.contains(name) {
                    "  [local]"
                } else {
                    ""
                };
                println!("  {name:<12} {:<28} npm {}{local}", a.label, a.npm);
                if let Some(u) = fortling_spec::auth::unapproved(name, user.get()) {
                    println!(
                        "  {:<12} awaiting your approval: send your {} also to {} (approve with `fortling up`)",
                        "",
                        u.env,
                        u.hosts.join(", ")
                    );
                }
            }
            Ok(())
        }
        Some(CatalogCommand::Update { source, signature }) => {
            let bytes = read_source(&source)?;
            let sig_source = signature.unwrap_or_else(|| format!("{source}.sig"));
            let sig = String::from_utf8(read_source(&sig_source)?)
                .with_context(|| format!("{sig_source} is not text"))?;
            let store = fortling_catalog::Store::new(&fortling::paths::state_dir()?);
            let r = store
                .install(&bytes, &sig)
                .map_err(|e| anyhow::anyhow!("{e}; the catalog in use is unchanged"))?;
            if !r.changed {
                println!("agent catalog {} is already installed", r.serial);
                return Ok(());
            }
            println!("installed agent catalog {}", r.serial);
            for c in &r.changes {
                println!("  {c}");
            }
            println!(
                "New hosts for a credential apply only after you approve them at the next `fortling up`; \
                 other changes apply at the next `fortling up`."
            );
            Ok(())
        }
        Some(CatalogCommand::Keygen { out }) => {
            let (pk8, public) = fortling_catalog::keygen()?;
            let mut f = fs::OpenOptions::new();
            f.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut f, 0o600);
            f.open(&out)
                .with_context(|| format!("creating {}", out.display()))?
                .write_all(&pk8)?;
            println!("wrote {} (keep it secret; never commit it)", out.display());
            println!("public key: {public}");
            Ok(())
        }
        Some(CatalogCommand::Sign { key, file }) => {
            let pk8 = fs::read(&key).with_context(|| format!("reading {}", key.display()))?;
            let bytes = fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
            fortling_catalog::Catalog::parse(&bytes)?;
            let sig = fortling_catalog::sign(&pk8, &bytes)?;
            let out = PathBuf::from(format!("{}.sig", file.display()));
            fs::write(&out, format!("{sig}\n"))?;
            println!(
                "wrote {} (public key {})",
                out.display(),
                fortling_catalog::public_key(&pk8)?
            );
            Ok(())
        }
    }
}

/// `fortling allow <host>`: the one-line edit, shown, then written.
fn allow(host: &str, target: &Target, yes: bool) -> Result<()> {
    let (path, text) = read_target(target)?;
    let after = fortling_spec::edit::allow_host(&text, host, target.profile.as_deref())
        .with_context(|| format!("{}", path.display()))?;
    println!("{}:", path.display());
    for d in fortling_spec::edit::diff(&text, &after, 2) {
        println!("  {}{}", d.op, d.text);
    }
    if !yes {
        use std::io::IsTerminal;
        if !std::io::stdin().is_terminal() {
            bail!("not written: stdin is not a terminal (re-run with --yes)");
        }
        eprint!("Write this change? [y/N] ");
        std::io::stderr().flush()?;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if !matches!(line.trim(), "y" | "Y" | "yes") {
            bail!("not written");
        }
    }
    fortling::client::spec_file::write_if_unchanged(&path, &text, &after)?;
    println!(
        "wrote {}; run `fortling up` to review and apply it",
        path.display()
    );
    Ok(())
}

/// Canonical path of the agent.yaml a lifecycle command acts on.
fn spec_path(file: Option<&Path>) -> Result<PathBuf> {
    let p = match file {
        Some(p) => p.to_path_buf(),
        None => find_spec(&std::env::current_dir()?).with_context(|| {
            format!("no {SPEC_FILE_NAME} here or in any parent (run `fortling init`)")
        })?,
    };
    p.canonicalize().with_context(|| format!("{}", p.display()))
}

fn cmd_init(
    dir: &Path,
    agent: &str,
    preset: String,
    image: Option<String>,
    allow: Vec<String>,
    force: bool,
    print: bool,
) -> Result<()> {
    if !dir.is_dir() {
        bail!("{} is not a directory", dir.display());
    }
    let user = LocalUser::load();
    let catalog = &user.catalog.catalog;
    let profile = catalog.agent(agent).with_context(|| {
        format!(
            "unknown agent '{agent}' (known: {}; see `fortling catalog`)",
            catalog
                .agents
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    let detection = init::detect(dir);
    let mut choices = init::Choices::detected(&detection);
    choices.preset = preset;
    if let Some(image) = image {
        choices.image = image;
    }
    choices.allow.extend(allow);
    let text = init::render(&detection, agent, profile, &choices)?;
    // Never write a file we would reject ourselves.
    fortling_spec::resolve(&text, None).context("generated agent.yaml failed validation (bug)")?;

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
    println!("  agent: {agent}");
    if !profile.credentials.is_empty() {
        println!("  sign in once (per user, not in this file): fortling auth connect {agent}");
    }
    Ok(())
}

/// Find agent.yaml: `--file`, else the nearest one walking up from the cwd.
fn read_target(t: &Target) -> Result<(PathBuf, String)> {
    let path = match &t.file {
        Some(p) => p.clone(),
        None => find_spec(&std::env::current_dir()?).with_context(|| {
            format!("no {SPEC_FILE_NAME} here or in any parent (run `fortling init`)")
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

fn print_table(r: &fortling_spec::Resolved) {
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

fn op_word(op: fortling_spec::ListOp) -> &'static str {
    match op {
        fortling_spec::ListOp::Replace => "replace",
        fortling_spec::ListOp::Append => "append",
    }
}
