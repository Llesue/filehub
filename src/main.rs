#![forbid(unsafe_code)]

use std::path::PathBuf;

use anyhow::Context;
use clap::{Parser, Subcommand};
use filehub::app;
use filehub::config;
use filehub::state::AppState;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "filehub", version, about = "Self-hosted file manager")]
struct Cli {
    /// Path to config.json
    #[arg(long, env = "FILEHUB_CONFIG")]
    config: Option<PathBuf>,

    /// Validate config and exit
    #[arg(long)]
    check_config: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Manage the system service
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Build the 1:1 tile cache for a huge image
    #[command(hide = true)]
    Tiles {
        /// Source image
        source: PathBuf,
        /// Cache directory (the directory that contains `tiles/`)
        #[arg(long)]
        cache: PathBuf,
        /// Image page, for multi-page TIFF
        #[arg(long, default_value_t = 0)]
        page: u32,
        /// Tile size override
        #[arg(long)]
        tile: Option<u32>,
    },
    /// First-run setup and upgrade
    Setup {
        /// Accept the defaults without prompting
        #[arg(long)]
        yes: bool,
        /// Allow downgrading an installed service
        #[arg(long)]
        force: bool,
        /// Internal: elevated child process request file
        #[arg(long, hide = true)]
        elevated: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum ServiceAction {
    /// Install the service unit (Linux: systemd)
    Install {
        /// Start the service after installing it
        #[arg(long)]
        start: bool,
        /// Overwrite an existing unit, or reinstall ours
        #[arg(long)]
        force: bool,
        /// Refresh the installed unit and restart the service
        #[arg(long)]
        upgrade: bool,
        /// Service user (Linux)
        #[arg(long)]
        user: Option<String>,
    },
    /// Remove the unit; configuration and data are kept
    Uninstall {
        /// Remove a unit that FileHub did not generate
        #[arg(long)]
        force: bool,
    },
    Start,
    Stop,
    Restart,
    Status {
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if cfg!(windows) && std::env::args().any(|arg| arg == "--service") {
        #[cfg(windows)]
        return filehub::service::run_dispatcher();
        #[cfg(not(windows))]
        anyhow::bail!("Windows service mode is only available on Windows");
    }

    #[cfg(windows)]
    match first_run_wizard() {
        FirstRun::Continue => {}
        FirstRun::Exit => return Ok(()),
        FirstRun::Foreground(path) => {
            let state = AppState::new(Some(&path)).await?;
            return app::run(state).await;
        }
    }

    let cli = Cli::parse();
    if let Some(Command::Tiles {
        source,
        cache,
        page,
        tile,
    }) = &cli.command
    {
        let path = filehub::tiles::generate_cli(source, cache, *page, *tile)
            .map_err(|error| anyhow::anyhow!(error))?;
        println!("{}", path.display());
        return Ok(());
    }
    if let Some(Command::Service { action }) = &cli.command {
        #[cfg(windows)]
        {
            return match action {
                ServiceAction::Install { start, force, .. } => {
                    filehub::service::install(cli.config.as_deref(), *start, *force)
                }
                ServiceAction::Uninstall { .. } => filehub::service::uninstall(),
                _ => anyhow::bail!(
                    "service start/stop/restart/status is not available on Windows yet; use Services (services.msc)"
                ),
            };
        }
        #[cfg(target_os = "linux")]
        {
            use filehub::service_linux as service;
            return match action {
                ServiceAction::Install {
                    start,
                    force,
                    upgrade,
                    user,
                } => service::install(
                    cli.config.as_deref(),
                    *start,
                    *force,
                    *upgrade,
                    user.as_deref(),
                ),
                ServiceAction::Uninstall { force } => service::uninstall(*force),
                ServiceAction::Start => service::control("start"),
                ServiceAction::Stop => service::control("stop"),
                ServiceAction::Restart => service::control("restart"),
                ServiceAction::Status { json } => {
                    let code = service::status(*json)?;
                    if code != 0 {
                        std::process::exit(code);
                    }
                    Ok(())
                }
            };
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            anyhow::bail!("Service management is not available on this platform");
        }
    }
    if let Some(Command::Setup {
        yes,
        force,
        elevated,
    }) = &cli.command
    {
        #[cfg(windows)]
        {
            match filehub::setup::run_wizard(*yes, *force, elevated.as_deref()) {
                Ok(filehub::setup::Outcome::Exit) => return Ok(()),
                Ok(filehub::setup::Outcome::Foreground(path)) => {
                    let state = AppState::new(Some(&path)).await?;
                    return app::run(state).await;
                }
                Err(error) => {
                    eprintln!("{error:#}");
                    filehub::setup::pause();
                    std::process::exit(1);
                }
            }
        }
        #[cfg(target_os = "linux")]
        {
            let _ = elevated;
            match filehub::setup_linux::run(*yes, *force, cli.config.as_deref())? {
                filehub::setup_linux::Outcome::Exit => return Ok(()),
                filehub::setup_linux::Outcome::Foreground(path) => {
                    let state = AppState::new(Some(&path)).await?;
                    return app::run(state).await;
                }
            }
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = (yes, force, elevated);
            anyhow::bail!("setup is not available on this platform");
        }
    }
    let config_file = config::load_config_file(cli.config.as_deref())?;
    let bootstrap = config::build_snapshot(&config_file, &[])?;

    init_tracing(&bootstrap.settings.log.level)?;

    if cli.check_config {
        println!("config ok: listen={}", bootstrap.settings.listen);
        return Ok(());
    }

    let state = AppState::new(cli.config.as_deref()).await?;
    app::run(state).await
}

#[cfg(windows)]
enum FirstRun {
    Continue,
    Exit,
    Foreground(PathBuf),
}

/// Double-clicking an unconfigured `filehub.exe` starts the wizard. With an
/// existing config, an already running service opens the browser; otherwise
/// the previous foreground behaviour is preserved.
#[cfg(windows)]
fn first_run_wizard() -> FirstRun {
    use std::io::IsTerminal;

    if std::env::args_os().len() != 1
        || std::env::var_os("FILEHUB_CONFIG").is_some()
        || !std::io::stdin().is_terminal()
    {
        return FirstRun::Continue;
    }

    // A service may have been installed with a custom data directory, so the
    // default config check must not gate the upgrade/open path.
    if filehub::setup::open_existing_if_running(false, false) {
        return FirstRun::Exit;
    }
    if filehub::platform::default_config_path().exists() {
        return FirstRun::Continue;
    }

    match filehub::setup::run_wizard(false, false, None) {
        Ok(filehub::setup::Outcome::Exit) => FirstRun::Exit,
        Ok(filehub::setup::Outcome::Foreground(path)) => FirstRun::Foreground(path),
        Err(error) => {
            eprintln!("{error:#}");
            filehub::setup::pause();
            std::process::exit(1);
        }
    }
}

fn init_tracing(level: &str) -> anyhow::Result<()> {
    let filter = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new(level))
        .context("invalid log filter")?;

    if std::env::var("RUST_LOG_FORMAT").as_deref() == Ok("json") {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .json()
            .try_init()
            .map_err(|err| anyhow::anyhow!(err))?;
    } else {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .try_init()
            .map_err(|err| anyhow::anyhow!(err))?;
    }

    Ok(())
}
