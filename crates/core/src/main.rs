use std::time::Duration;

use anyhow::{Context, bail};
use clap::Parser;
use hydrargyum::modules::call_session::{CallSession, SessionConfig, SessionError};
use hydrargyum::modules::protocol::validate_rendezvous_url;
use hydrargyum::modules::webrtc_transport::TransportConfig;

/// Limite para estabelecer a sessão (WebSocket + registro na sala).
/// 30s permite DNS, TLS, handshake WebSocket e resposta do Rendezvous
/// mesmo através de proxies corporativos e NATs lentos.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Limite para o encerramento gracioso depois do Ctrl+C.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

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

/// Fechamento da sinalização é uma saída normal, não um erro de execução.
fn session_finished(result: Result<(), SessionError>) -> anyhow::Result<()> {
    match result {
        Ok(()) => Ok(()),
        Err(SessionError::SignalingClosed(_)) => {
            log::info!("sinalização encerrada; saindo normalmente");
            Ok(())
        }
        Err(error) => Err(error).context("sessão encerrada com erro"),
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let args = Args::parse();

    // Validação antes de abrir sessão, áudio ou TURN: um `--server` inválido
    // não deve iniciar nenhum recurso.
    let server = args.server.trim().to_owned();
    if !server.to_ascii_lowercase().starts_with("wss://") {
        bail!("--server deve usar wss:// (ex.: wss://rendezvous.example.com)");
    }
    validate_rendezvous_url(&server, false).context("--server inválido")?;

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
        rendezvous_url: server,
        room: args.room,
        display_name: args.name,
        enable_audio: !args.no_audio,
        transport,
        ..SessionConfig::default()
    };

    let (session, shutdown) = tokio::time::timeout(CONNECT_TIMEOUT, CallSession::connect(config))
        .await
        .context("tempo limite ao conectar ao Rendezvous")?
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
            session_finished(result.context("tarefa da sessão falhou")?)?;
        }
        signal = tokio::signal::ctrl_c() => {
            signal.context("falha ao aguardar Ctrl+C")?;
            log::info!("encerrando sessão...");
            shutdown.request();
            match tokio::time::timeout(SHUTDOWN_TIMEOUT, &mut task).await {
                Ok(result) => session_finished(result.context("tarefa da sessão falhou")?)?,
                Err(_) => {
                    log::warn!("a sessão não encerrou em {SHUTDOWN_TIMEOUT:?}; abortando");
                    task.abort();
                    let _ = task.await;
                }
            }
        }
    }

    Ok(())
}
