use std::path::PathBuf;

use anyhow::Context;
use clap::Parser;
use hydrargyum::modules::signaling::{RendezvousConfig, RendezvousServer, serve};
use tokio::net::TcpListener;

#[derive(Debug, Parser)]
#[command(
    name = "hydrargyum-rendezvous",
    version,
    about = "Servidor Rendezvous mínimo para o handshake WebRTC"
)]
struct Args {
    /// Arquivo JSON opcional com a configuração do servidor.
    #[arg(long, value_name = "ARQUIVO")]
    config: Option<PathBuf>,

    /// Sobrescreve o endereço TCP do arquivo/das variáveis de ambiente.
    #[arg(long)]
    bind: Option<String>,

    /// URL do servidor TURN (ex: turn:turn.example.com:3478?transport=udp).
    #[arg(long)]
    turn_url: Option<String>,

    /// Segredo compartilhado com o coturn para credenciais temporárias.
    /// Também pode vir de HYDRARGYUM_TURN_SECRET ou do arquivo de configuração.
    #[arg(long)]
    turn_secret: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let args = Args::parse();

    // Ordem de precedência: padrões → arquivo → ambiente → flags de CLI.
    let mut config = RendezvousConfig::load(args.config.as_deref())?;
    if let Some(bind) = args.bind {
        config.bind = bind.parse().context("--bind inválido")?;
    }
    if let Some(url) = args.turn_url {
        config.turn_url = Some(url);
    }
    if let Some(secret) = args.turn_secret {
        config.turn_secret = Some(secret.into_bytes());
    }
    if config.turn_url.is_some() && config.turn_secret.is_none() {
        anyhow::bail!("TURN exige URL e segredo (use --turn-secret ou HYDRARGYUM_TURN_SECRET)");
    }

    let listener = TcpListener::bind(config.bind).await?;
    let server = RendezvousServer::with_config(config);

    // Não registramos endereços IPs: o servidor é público e atrás de proxy.
    log::info!("Rendezvous iniciado");

    serve(server, listener).await?;
    Ok(())
}
