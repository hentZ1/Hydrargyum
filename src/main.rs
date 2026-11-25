use anyhow::Context;
use clap::Parser;
use hydrargyum::modules::call_session::{CallSession, SessionConfig};
use hydrargyum::modules::webrtc_transport::TransportConfig;

#[derive(Parser)]
#[command(
    name = "hydrargyum",
    version,
    about = "Chamada de voz P2P em malha completa (2 a 8 participantes)"
)]
struct Args {
    /// URL `wss://` do servidor Rendezvous.
    #[arg(long)]
    server: String,

    /// Nome da sala.
    #[arg(long, default_value = "geral")]
    room: String,

    /// Nome exibido para os demais participantes.
    #[arg(long, default_value = "Hydrargyum")]
    name: String,

    /// Executa sem captura/reprodução local (útil para testes e servidores).
    #[arg(long)]
    no_audio: bool,

    /// URL do TURN (`turn:...` ou `turns:...`) para relay de mídia.
    #[arg(long, value_name = "URL")]
    turn: Option<String>,

    /// Usuário do TURN.
    #[arg(long, value_name = "USUARIO", requires = "turn")]
    turn_user: Option<String>,

    /// Senha do TURN. Prefira a variável HYDRARGYUM_TURN_PASSWORD.
    #[arg(long, value_name = "SENHA", requires = "turn")]
    turn_password: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let args = Args::parse();
    let mut transport = TransportConfig::default();

    if let Some(turn) = args.turn.as_deref() {
        let username = args
            .turn_user
            .as_deref()
            .context("--turn exige --turn-user")?;
        let password = args
            .turn_password
            .clone()
            .or_else(|| std::env::var("HYDRARGYUM_TURN_PASSWORD").ok())
            .context("--turn exige --turn-password ou HYDRARGYUM_TURN_PASSWORD")?;
        transport = transport
            .with_turn(turn.to_owned(), username.to_owned(), password)
            .context("configuração TURN inválida")?;
    }

    let config = SessionConfig {
        rendezvous_url: args.server,
        room: args.room,
        display_name: args.name,
        enable_audio: !args.no_audio,
        transport,
        ..SessionConfig::default()
    };

    let (session, shutdown) = CallSession::connect(config)
        .await
        .context("não foi possível entrar na sala")?;

    log::info!(
        "peer local {} (áudio {})",
        session.peer_id(),
        if session.audio_enabled() {
            "ativo"
        } else {
            "desativado"
        }
    );

    let mut task = tokio::spawn(session.run());
    tokio::select! {
        result = &mut task => {
            result.context("tarefa da sessão falhou")??;
        }
        _ = tokio::signal::ctrl_c() => {
            log::info!("encerrando sessão...");
            shutdown.request();
            task.await.context("tarefa da sessão falhou")??;
        }
    }

    Ok(())
}
