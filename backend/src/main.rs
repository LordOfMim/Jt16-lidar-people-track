mod analyze;
mod api;
mod app;
mod config;
mod counter;
mod geometry;
mod jt16;
mod mask;
mod recording;
mod source;
mod tracker;

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Context;
use clap::{Parser, Subcommand};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

#[derive(Parser)]
#[command(name = "jt16-counter")]
#[command(about = "JT16 lidar people-counting service")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    Serve {
        #[arg(long, default_value = "config/default.json")]
        config: PathBuf,
    },
    CheckConfig {
        #[arg(long, default_value = "config/default.json")]
        config: PathBuf,
    },
    AnalyzeReplay {
        #[arg(long, default_value = "config/default.json")]
        config: PathBuf,
        #[arg(long)]
        recording: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::registry()
        .with(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with(tracing_subscriber::fmt::layer())
        .init();

    let cli = Cli::parse();

    match cli.command {
        Command::Serve { config } => {
            let cfg = config::AppConfig::load(&config)
                .with_context(|| format!("loading {}", config.display()))?;
            let addr: SocketAddr = format!("{}:{}", cfg.web.host, cfg.web.port).parse()?;
            let state = app::AppState::new(cfg, config);
            api::serve(addr, state).await
        }
        Command::CheckConfig { config } => {
            let cfg = config::AppConfig::load(&config)
                .with_context(|| format!("loading {}", config.display()))?;
            cfg.validate()?;
            println!("config ok: {}", config.display());
            Ok(())
        }
        Command::AnalyzeReplay { config, recording } => {
            let analysis = analyze::analyze_replay(config, recording)?;
            println!("{}", serde_json::to_string_pretty(&analysis)?);
            Ok(())
        }
    }
}
