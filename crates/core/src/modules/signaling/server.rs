use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use ring::hmac;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, mpsc};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request};
use tokio_tungstenite::{WebSocketStream, accept_hdr_async_with_config};

use crate::modules::protocol::{
    ClientMessage, EncryptedSignal, ErrorCode, IceServer, PeerId, ServerMessage,
};

pub use super::config::{IpPrefix, RendezvousConfig};
use super::tls::{HostTls, server_config};

const MAX_PARTICIPANTS: usize = 8;
const MAX_MESSAGE_SIZE: usize = 64 * 1024;
const TURN_CREDENTIAL_TTL_SECONDS: u64 = 3600;
const CONNECTION_WINDOW: Duration = Duration::from_secs(60);
const REAPER_INTERVAL: Duration = Duration::from_secs(1);
const PING_PAYLOAD: &[u8] = b"hydrargyum-ping";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const SEND_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_PENDING_HANDSHAKES: usize = 64;
/// Teto do WebSocket, bem acima do limite da aplicação: mensagens entre 64 KiB
/// e este valor recebem `ErrorCode::RateLimited` em JSON; acima disso o quadro
/// é recusado pelo protocolo.
const MAX_WS_MESSAGE_SIZE: usize = 1024 * 1024;
/// Fila por conexão: um peer lento não pode acumular memória sem limite nem
/// atrasar indefinidamente os Pongs/PeerJoined.
const MAX_OUTBOUND_MESSAGES: usize = 512;

fn websocket_config() -> tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
    // Aceitamos no WS um pouco mais que o limite da aplicação para que uma
    // mensagem gigante receba `ErrorCode::RateLimited` em JSON, em vez de um
    // erro de protocolo que fecha o socket sem explicação. O teto do WS ainda
    // protege contra quadros muito maiores.
    tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(MAX_WS_MESSAGE_SIZE))
        .max_frame_size(Some(MAX_WS_MESSAGE_SIZE))
        .max_write_buffer_size(MAX_MESSAGE_SIZE * 4)
}

/// Chave de limites por cliente. IPv6 é agregado por /64; IPv4 é por IP.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum ClientKey {
    V4(Ipv4Addr),
    V6([u8; 8]),
}

impl ClientKey {
    fn from_ip(ip: IpAddr) -> Self {
        match ip {
            IpAddr::V4(addr) => Self::V4(addr),
            IpAddr::V6(addr) => {
                let octets = addr.octets();
                let mut prefix = [0u8; 8];
                prefix.copy_from_slice(&octets[..8]);
                Self::V6(prefix)
            }
        }
    }
}

#[derive(Clone)]
struct PeerHandle {
    tx: mpsc::Sender<ServerMessage>,
    /// Identifica a conexão WebSocket que registrou este peer, para que uma
    /// reconexão rápida não seja removida pelo `mark_empty` da conexão antiga.
    connection_id: u64,
}

struct Room {
    peers: HashMap<PeerId, PeerHandle>,
    creator: ClientKey,
    /// `Some` quando o último WebSocket saiu. A sala só é removida quando
    /// este instante completa `room_ttl`.
    empty_since: Option<Instant>,
}

#[derive(Default)]
struct StateInner {
    rooms: HashMap<String, Room>,
    rooms_by_ip: HashMap<ClientKey, HashSet<String>>,
    connections: HashMap<ClientKey, VecDeque<Instant>>,
}

struct ServerState {
    inner: Mutex<StateInner>,
    config: RendezvousConfig,
    /// Limita handshakes TLS/HTTP em andamento, antes de qualquer autenticação.
    pending_handshakes: Arc<tokio::sync::Semaphore>,
}

impl ServerState {
    fn new(mut config: RendezvousConfig) -> Self {
        // Configurações construídas em código não passam por `load()`: evita
        // que `interval(0)` entre em panic (com `panic = abort` em release).
        if config.ping_interval.is_zero() {
            config.ping_interval = Duration::from_secs(1);
        }
        if config.pong_misses == 0 {
            config.pong_misses = 1;
        }
        if config.room_ttl.is_zero() {
            config.room_ttl = Duration::from_secs(5);
        }
        Self {
            inner: Mutex::new(StateInner::default()),
            config,
            pending_handshakes: Arc::new(tokio::sync::Semaphore::new(MAX_PENDING_HANDSHAKES)),
        }
    }
}

impl StateInner {
    /// Conta conexões novas na janela recente. `false` significa excesso.
    fn register_connection(&mut self, key: ClientKey, now: Instant, limit: usize) -> bool {
        let entry = self.connections.entry(key).or_default();
        entry.retain(|seen| now.duration_since(*seen) < CONNECTION_WINDOW);
        if entry.len() >= limit {
            return false;
        }
        entry.push_back(now);
        true
    }

    fn forget_room(&mut self, name: &str, creator: &ClientKey) {
        let Some(owned) = self.rooms_by_ip.get_mut(creator) else {
            return;
        };
        owned.remove(name);
        if owned.is_empty() {
            self.rooms_by_ip.remove(creator);
        }
    }
}

/// Servidor Rendezvous em memória. Não loga IPs, convites, segredos ou SDP.
pub struct RendezvousServer {
    state: Arc<ServerState>,
    accept_task: Option<tokio::task::JoinHandle<()>>,
}

impl Default for RendezvousServer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for RendezvousServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl RendezvousServer {
    pub fn new() -> Self {
        Self::with_config(RendezvousConfig::default())
    }

    pub fn with_config(config: RendezvousConfig) -> Self {
        Self {
            state: Arc::new(ServerState::new(config)),
            accept_task: None,
        }
    }

    /// Configura credenciais TURN temporárias (coturn via TURN REST API).
    pub fn with_turn(mut self, turn_url: String, turn_secret: Vec<u8>) -> Self {
        let state = Arc::get_mut(&mut self.state).expect("state ainda não compartilhado");
        state.config.turn_url = Some(turn_url);
        state.config.turn_secret = Some(turn_secret);
        self
    }

    /// Associa o servidor a um endereço local e devolve a porta efetiva.
    pub async fn bind(addr: impl tokio::net::ToSocketAddrs) -> std::io::Result<(Self, SocketAddr)> {
        let listener = TcpListener::bind(addr).await?;
        let local_addr = listener.local_addr()?;
        let mut server = Self::new();
        let state = Arc::clone(&server.state);
        let accept_task = tokio::spawn(async move {
            if let Err(error) = accept_loop(listener, state).await {
                log::error!("rendezvous: erro no accept loop: {error}");
            }
        });
        server.accept_task = Some(accept_task);
        Ok((server, local_addr))
    }

    /// Associa um Rendezvous TLS autoassinado. O certificado é gerado pelo
    /// host; os clientes confiam na impressão digital que vem no convite.
    pub async fn bind_tls(
        addr: impl tokio::net::ToSocketAddrs,
        tls: &HostTls,
    ) -> anyhow::Result<(Self, SocketAddr)> {
        Self::bind_tls_with_config(addr, tls, RendezvousConfig::default()).await
    }

    /// Versão de `bind_tls` com configuração explícita (TURN, limites, etc.).
    pub async fn bind_tls_with_config(
        addr: impl tokio::net::ToSocketAddrs,
        tls: &HostTls,
        config: RendezvousConfig,
    ) -> anyhow::Result<(Self, SocketAddr)> {
        let listener = TcpListener::bind(addr).await?;
        let local_addr = listener.local_addr()?;
        let acceptor = Arc::new(TlsAcceptor::from(server_config(tls)?));
        let mut server = Self::with_config(config);
        let state = Arc::clone(&server.state);
        let accept_task = tokio::spawn(async move {
            if let Err(error) = accept_loop_tls(listener, state, acceptor).await {
                log::error!("rendezvous TLS: erro no accept loop: {error}");
            }
        });
        server.accept_task = Some(accept_task);
        Ok((server, local_addr))
    }

    pub fn shutdown(&mut self) {
        if let Some(task) = self.accept_task.take() {
            task.abort();
        }
    }

    /// Executa o servidor em um listener já aberto (útil para testes).
    pub async fn serve(self, listener: TcpListener) -> std::io::Result<()> {
        accept_loop(listener, Arc::clone(&self.state)).await
    }
}

/// Atalho para binários: roda em um listener já aberto até ser cancelado.
pub async fn serve(server: RendezvousServer, listener: TcpListener) -> std::io::Result<()> {
    accept_loop(listener, Arc::clone(&server.state)).await
}

struct ReaperGuard(tokio::task::JoinHandle<()>);

impl Drop for ReaperGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn accept_loop(listener: TcpListener, state: Arc<ServerState>) -> std::io::Result<()> {
    let _reaper = ReaperGuard(spawn_reaper(Arc::clone(&state)));

    loop {
        let (stream, address) = listener.accept().await?;
        let state = Arc::clone(&state);
        let permit = match Arc::clone(&state.pending_handshakes).try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                log::debug!("rendezvous: muitos handshakes pendentes; conexão recusada");
                continue;
            }
        };
        tokio::spawn(async move {
            if let Err(error) = handle_connection(stream, state, address.ip(), permit).await {
                log::debug!("rendezvous: conexão encerrada: {error}");
            }
        });
    }
}

async fn accept_loop_tls(
    listener: TcpListener,
    state: Arc<ServerState>,
    acceptor: Arc<TlsAcceptor>,
) -> std::io::Result<()> {
    let _reaper = ReaperGuard(spawn_reaper(Arc::clone(&state)));

    loop {
        let (stream, address) = listener.accept().await?;
        let state = Arc::clone(&state);
        let acceptor = Arc::clone(&acceptor);
        let permit = match Arc::clone(&state.pending_handshakes).try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                log::debug!("rendezvous TLS: muitos handshakes pendentes; conexão recusada");
                continue;
            }
        };
        tokio::spawn(async move {
            let stream =
                match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                    Ok(Ok(stream)) => stream,
                    Ok(Err(error)) => {
                        log::debug!("rendezvous TLS: handshake falhou: {error}");
                        return;
                    }
                    Err(_) => {
                        log::debug!("rendezvous TLS: handshake excedeu {HANDSHAKE_TIMEOUT:?}");
                        return;
                    }
                };
            if let Err(error) = handle_connection(stream, state, address.ip(), permit).await {
                log::debug!("rendezvous TLS: conexão encerrada: {error}");
            }
        });
    }
}

fn spawn_reaper(state: Arc<ServerState>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(REAPER_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let mut inner = state.inner.lock().await;
            purge_expired(&mut inner, &state.config);
        }
    })
}

fn purge_expired(inner: &mut StateInner, config: &RendezvousConfig) {
    let expired: Vec<(String, ClientKey)> = inner
        .rooms
        .iter()
        .filter(|(_, room)| {
            room.empty_since
                .is_some_and(|since| since.elapsed() >= config.room_ttl)
        })
        .map(|(name, room)| (name.clone(), room.creator.clone()))
        .collect();

    for (name, creator) in expired {
        inner.rooms.remove(&name);
        inner.forget_room(&name, &creator);
    }

    inner.connections.retain(|_, seen| {
        seen.retain(|instant| instant.elapsed() < CONNECTION_WINDOW);
        !seen.is_empty()
    });
}

async fn handle_connection<S>(
    stream: S,
    state: Arc<ServerState>,
    socket_ip: IpAddr,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> anyhow::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let forwarded = Arc::new(StdMutex::new(None::<IpAddr>));
    let forwarded_for_callback = Arc::clone(&forwarded);
    let websocket = tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        accept_hdr_async_with_config(
            stream,
            #[allow(clippy::result_large_err)]
            move |request: &Request, response| {
                if let Some(value) = request.headers().get("x-forwarded-for") {
                    // O salto mais à direita é o acrescentado pelo proxy de
                    // confiança; o cliente pode forjar apenas os anteriores.
                    let candidate = value
                        .to_str()
                        .ok()
                        .and_then(|text| text.split(',').next_back())
                        .and_then(|text| IpAddr::from_str(text.trim()).ok());
                    *forwarded_for_callback.lock().unwrap_or_else(|e| {
                        log::warn!("mutex de X-Forwarded-For envenenado: {e}");
                        e.into_inner()
                    }) = candidate;
                }
                Ok::<_, ErrorResponse>(response)
            },
            Some(websocket_config()),
        ),
    )
    .await
    .map_err(|_| anyhow::anyhow!("handshake WebSocket excedeu {HANDSHAKE_TIMEOUT:?}"))??;
    let (mut sink, mut stream) = websocket.split();

    let trusted = state
        .config
        .trusted_proxies
        .iter()
        .any(|prefix| prefix.contains(socket_ip));
    let client_ip = if trusted {
        forwarded.lock().unwrap_or_else(|e| {
            log::warn!("mutex de forwarded envenenado: {e}");
            e.into_inner()
        }).take().unwrap_or(socket_ip)
    } else {
        socket_ip
    };
    let client_key = ClientKey::from_ip(client_ip);

    // O cliente é o último salto do X-Forwarded-For quando o socket vem de
    // um proxy confiável; o cliente não consegue forjar esse último valor.
    {
        let mut inner = state.inner.lock().await;
        if !inner.register_connection(
            client_key.clone(),
            Instant::now(),
            state.config.max_connections_per_minute,
        ) {
            drop(inner);
            send_error(
                &mut sink,
                ErrorCode::RateLimited,
                "limite de conexões excedido",
            )
            .await;
            let _ = sink.close().await;
            return Ok(());
        }
    }
    // Handshake concluído: libera a vaga para a próxima conexão.
    drop(permit);

    let first = match tokio::time::timeout(HANDSHAKE_TIMEOUT, stream.next()).await {
        Ok(Some(Ok(Message::Text(text)))) => {
            if text.len() > MAX_MESSAGE_SIZE {
                send_error(&mut sink, ErrorCode::RateLimited, "mensagem muito grande").await;
                let _ = sink.close().await;
                return Ok(());
            }
            match serde_json::from_str::<ClientMessage>(&text) {
                Ok(message) => message,
                Err(error) => {
                    log::warn!("rendezvous: primeira mensagem inválida: {error}");
                    let _ = sink.close().await;
                    return Ok(());
                }
            }
        }
        Ok(Some(Ok(_))) => anyhow::bail!("primeira mensagem deve ser Register em texto"),
        Ok(Some(Err(error))) => return Err(error.into()),
        Ok(None) => return Ok(()),
        Err(_) => anyhow::bail!("primeira mensagem excedeu {HANDSHAKE_TIMEOUT:?}"),
    };

    let (room, peer_id, display_name) = match first {
        ClientMessage::Register {
            room,
            peer_id,
            display_name,
        } => (room, peer_id, display_name),
        _ => {
            send_error(
                &mut sink,
                ErrorCode::InvalidRoom,
                "primeira mensagem deve ser Register",
            )
            .await;
            let _ = sink.close().await;
            return Ok(());
        }
    };

    let (out_tx, mut out_rx) = mpsc::channel::<ServerMessage>(MAX_OUTBOUND_MESSAGES);

    let (_existing, previous_peers, connection_id) =
        match prepare_room(&state, &room, peer_id, client_key, out_tx).await {
            Ok(result) => result,
            Err(code) => {
                let message = match code {
                    ErrorCode::RateLimited => "limite de salas por cliente excedido",
                    ErrorCode::DuplicatePeer => "peer_id duplicado",
                    ErrorCode::RoomFull => "sala cheia",
                    _ => "falha ao entrar na sala",
                };
                send_error(&mut sink, code, message).await;
                let _ = sink.close().await;
                return Ok(());
            }
        };

    let mut slow_peers = Vec::new();
    for (existing_id, handle) in previous_peers {
        if handle
            .tx
            .try_send(ServerMessage::PeerJoined {
                peer_id,
                display_name: display_name.clone(),
            })
            .is_err()
        {
            log::warn!("rendezvous: fila de saída cheia ao anunciar {peer_id} para {existing_id}");
            slow_peers.push(existing_id);
        }
    }
    // Um peer lento é desconectado em vez de ficar com o roster divergente.
    disconnect_peers(&state, &room, &slow_peers).await;

    let mut ping = tokio::time::interval(state.config.ping_interval);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ping.tick().await;
    let mut last_pong = Instant::now();
    let pong_deadline = state
        .config
        .ping_interval
        .saturating_mul(state.config.pong_misses.max(1) as u32);

    let result = loop {
        tokio::select! {
            _ = ping.tick() => {
                if last_pong.elapsed() >= pong_deadline {
                    break Ok(());
                }
                let ping = Message::Ping(PING_PAYLOAD.to_vec().into());
                if tokio::time::timeout(SEND_TIMEOUT, sink.send(ping)).await.is_err() {
                    break Ok(());
                }
            }
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        if text.len() > MAX_MESSAGE_SIZE {
                            send_error(
                                &mut sink,
                                ErrorCode::RateLimited,
                                "mensagem muito grande",
                            ).await;
                            continue;
                        }
                        let message = match serde_json::from_str::<ClientMessage>(&text) {
                            Ok(message) => message,
                            Err(error) => {
                                log::warn!("rendezvous: mensagem inválida de {peer_id}: {error}");
                                continue;
                            }
                        };
                        match message {
                            ClientMessage::Relay { to, payload } => {
                                relay(&state, &room, peer_id, to, payload).await;
                            }
                            ClientMessage::Leave => break Ok(()),
                            ClientMessage::Register { .. } => {
                                log::warn!("rendezvous: Register duplicado de {peer_id}");
                            }
                        }
                    }
                    // Apenas a resposta ao nosso Ping conta como sinal de vida;
                    // Pongs arbitrários não podem renovar o heartbeat.
                    Some(Ok(Message::Pong(data))) if data.as_ref() == PING_PAYLOAD => {
                        last_pong = Instant::now();
                    }
                    Some(Ok(Message::Close(_))) | None => break Ok(()),
                    Some(Ok(_)) => {}
                    Some(Err(error)) => break Err(error.into()),
                }
            }
            outgoing = out_rx.recv() => {
                match outgoing {
                    Some(message) => {
                        let text = serde_json::to_string(&message)?;
                        if tokio::time::timeout(SEND_TIMEOUT, sink.send(Message::Text(text.into())))
                            .await
                            .is_err()
                        {
                            break Ok(());
                        }
                    }
                    None => break Ok(()),
                }
            }
        }
    };

    mark_empty(&state, &room, peer_id, connection_id).await;
    let _ = sink.close().await;
    result
}

/// Registra o peer na sala. A sala sobrevive à saída do último WebSocket por
/// `room_ttl`, permitindo reconexão curta sem trocar o identificador da sala.
async fn prepare_room(
    state: &ServerState,
    room: &str,
    peer_id: PeerId,
    client_key: ClientKey,
    out_tx: mpsc::Sender<ServerMessage>,
) -> Result<(Vec<PeerId>, Vec<(PeerId, PeerHandle)>, u64), ErrorCode> {
    let mut inner = state.inner.lock().await;
    purge_expired(&mut inner, &state.config);

    let is_new_room = !inner.rooms.contains_key(room);
    let existing_count = inner.rooms_by_ip.get(&client_key).map_or(0, HashSet::len);
    if is_new_room && existing_count >= state.config.max_rooms_per_ip {
        return Err(ErrorCode::RateLimited);
    }

    // Validação antes de qualquer mutação: um peer rejeitado não pode virar
    // creator nem cancelar o TTL de uma sala vazia.
    if inner.rooms.get(room).is_some_and(|current| {
        current.peers.len() >= MAX_PARTICIPANTS && !current.peers.contains_key(&peer_id)
    }) {
        return Err(ErrorCode::RoomFull);
    }

    let old_creator = inner
        .rooms
        .get(room)
        .and_then(|current| (current.creator != client_key).then(|| current.creator.clone()));
    if let Some(old) = old_creator {
        inner.forget_room(room, &old);
    }

    let room_state = inner.rooms.entry(room.to_owned()).or_insert_with(|| Room {
        peers: HashMap::new(),
        creator: client_key.clone(),
        empty_since: None,
    });
    // Reconexão com o mesmo `peer_id` substitui o handle anterior. Isso cobre
    // a janela entre o fechamento do socket e o `mark_empty` assíncrono.
    if room_state.peers.remove(&peer_id).is_some() {
        log::debug!("rendezvous: reconexão do peer {peer_id} substituiu handle anterior");
    }
    room_state.creator = client_key.clone();
    room_state.empty_since = None;

    let existing: Vec<PeerId> = room_state.peers.keys().copied().collect();
    let previous: Vec<(PeerId, PeerHandle)> = room_state
        .peers
        .iter()
        .map(|(peer_id, handle)| (*peer_id, handle.clone()))
        .collect();
    if out_tx
        .try_send(ServerMessage::Registered {
            peers: existing.clone(),
        })
        .is_err()
        || out_tx
            .try_send(ServerMessage::IceConfig {
                ice_servers: generate_ice_config(&state.config),
            })
            .is_err()
    {
        return Err(ErrorCode::RateLimited);
    }
    static CONNECTION_SEQ: AtomicU64 = AtomicU64::new(1);
    let connection_id = CONNECTION_SEQ.fetch_add(1, Ordering::Relaxed);
    room_state.peers.insert(
        peer_id,
        PeerHandle {
            tx: out_tx,
            connection_id,
        },
    );

    inner
        .rooms_by_ip
        .entry(client_key)
        .or_default()
        .insert(room.to_owned());

    Ok((existing, previous, connection_id))
}

async fn send_error<S>(
    sink: &mut SplitSink<WebSocketStream<S>, Message>,
    code: ErrorCode,
    message: &str,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if let Ok(text) = serde_json::to_string(&ServerMessage::Error {
        code,
        message: message.to_owned(),
    }) {
        let _ = tokio::time::timeout(SEND_TIMEOUT, sink.send(Message::Text(text.into()))).await;
    }
}

fn generate_ice_config(config: &RendezvousConfig) -> Vec<IceServer> {
    let mut servers = vec![IceServer {
        urls: vec!["stun:stun.cloudflare.com:3478".to_owned()],
        username: None,
        credential: None,
    }];

    if let (Some(url), Some(secret)) = (&config.turn_url, &config.turn_secret) {
        let exp_secs = (SystemTime::now() + Duration::from_secs(TURN_CREDENTIAL_TTL_SECONDS))
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
            .as_secs();
        let username = format!("{exp_secs}:hydrargyum");
        // TURN REST API do coturn: HMAC-SHA1 do usuario em base64, com
        // `use-auth-secret`/`static-auth-secret` no servidor TURN.
        let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret);
        let tag = hmac::sign(&key, username.as_bytes());
        servers.push(IceServer {
            urls: vec![url.clone()],
            username: Some(username),
            credential: Some(BASE64.encode(tag.as_ref())),
        });
    }

    servers
}

/// Desconecta peers cuja fila de saída encheu. Descartar `PeerJoined`,
/// `PeerLeft` ou `Relay` silenciosamente deixaria rosters e negociações
/// divergentes; derrubar a conexão força uma reconexão limpa.
async fn disconnect_peers(state: &ServerState, room: &str, peers: &[PeerId]) {
    if peers.is_empty() {
        return;
    }
    let mut inner = state.inner.lock().await;
    let Some(room_state) = inner.rooms.get_mut(room) else {
        return;
    };

    let mut pending = peers.to_vec();
    while !pending.is_empty() {
        let mut removed = Vec::new();
        for peer_id in pending {
            if room_state.peers.remove(&peer_id).is_some() {
                log::warn!("rendezvous: peer {peer_id} desconectado por fila de saída cheia");
                removed.push(peer_id);
            }
        }

        let mut next = Vec::new();
        for peer_id in removed {
            for (other_id, handle) in &room_state.peers {
                if handle
                    .tx
                    .try_send(ServerMessage::PeerLeft { peer_id })
                    .is_err()
                {
                    next.push(*other_id);
                }
            }
        }
        pending = next;
    }

    if room_state.peers.is_empty() {
        room_state.empty_since = Some(Instant::now());
    }
}

async fn relay(
    state: &ServerState,
    room: &str,
    from: PeerId,
    to: Option<PeerId>,
    payload: EncryptedSignal,
) {
    let inner = state.inner.lock().await;
    let Some(room_state) = inner.rooms.get(room) else {
        return;
    };

    let message = ServerMessage::Relay {
        from,
        payload: payload.clone(),
    };
    let slow = match to {
        Some(target) => {
            if room_state
                .peers
                .get(&target)
                .is_some_and(|handle| handle.tx.try_send(message).is_err())
            {
                log::warn!("rendezvous: fila de saída cheia ao relay para {target}");
                vec![target]
            } else {
                Vec::new()
            }
        }
        None => {
            let mut slow = Vec::new();
            for (peer_id, handle) in &room_state.peers {
                if *peer_id != from && handle.tx.try_send(message.clone()).is_err() {
                    log::warn!("rendezvous: fila de saída cheia ao relay para {peer_id}");
                    slow.push(*peer_id);
                }
            }
            slow
        }
    };
    drop(inner);
    disconnect_peers(state, room, &slow).await;
}

/// Remove o peer e marca a sala como vazia. A remoção efetiva acontece no
/// reaper, após `room_ttl`, para permitir reconexões curtas.
async fn mark_empty(state: &ServerState, room: &str, peer_id: PeerId, connection_id: u64) {
    let mut inner = state.inner.lock().await;
    let Some(room_state) = inner.rooms.get_mut(room) else {
        return;
    };

    // Só remove se esta ainda for a conexão que registrou o peer.
    let removed = room_state
        .peers
        .get(&peer_id)
        .is_some_and(|handle| handle.connection_id == connection_id);
    let mut slow = Vec::new();
    if removed {
        room_state.peers.remove(&peer_id);
        for (other_id, handle) in &room_state.peers {
            if handle
                .tx
                .try_send(ServerMessage::PeerLeft { peer_id })
                .is_err()
            {
                slow.push(*other_id);
            }
        }

        if room_state.peers.is_empty() {
            room_state.empty_since = Some(Instant::now());
        }
    }
    drop(inner);
    disconnect_peers(state, room, &slow).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv6_e_agregado_por_64() {
        let first = ClientKey::from_ip(IpAddr::from_str("2001:db8:1:2::1").unwrap());
        let second = ClientKey::from_ip(IpAddr::from_str("2001:db8:1:2:ffff::9").unwrap());
        let other = ClientKey::from_ip(IpAddr::from_str("2001:db8:1:3::1").unwrap());
        assert_eq!(first, second);
        assert_ne!(first, other);
    }

    #[test]
    fn sala_vazia_so_expira_apos_ttl() {
        let config = RendezvousConfig {
            room_ttl: Duration::from_millis(50),
            ..RendezvousConfig::default()
        };
        let state = ServerState::new(config);
        let key = ClientKey::from_ip(IpAddr::V4(Ipv4Addr::LOCALHOST));
        {
            let mut inner = state.inner.blocking_lock();
            inner.rooms.insert(
                "sala".to_owned(),
                Room {
                    peers: HashMap::new(),
                    creator: key.clone(),
                    empty_since: Some(Instant::now()),
                },
            );
            inner
                .rooms_by_ip
                .entry(key.clone())
                .or_default()
                .insert("sala".to_owned());
            purge_expired(&mut inner, &state.config);
            assert!(inner.rooms.contains_key("sala"));
        }
        std::thread::sleep(Duration::from_millis(70));
        {
            let mut inner = state.inner.blocking_lock();
            purge_expired(&mut inner, &state.config);
            assert!(!inner.rooms.contains_key("sala"));
            assert!(!inner.rooms_by_ip.contains_key(&key));
        }
    }

    #[test]
    fn limite_de_conexoes_por_janela() {
        let mut inner = StateInner::default();
        let key = ClientKey::from_ip(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let now = Instant::now();
        assert!(inner.register_connection(key.clone(), now, 2));
        assert!(inner.register_connection(key.clone(), now, 2));
        assert!(!inner.register_connection(key.clone(), now, 2));
        assert!(inner.register_connection(
            key,
            now + CONNECTION_WINDOW + Duration::from_millis(1),
            2
        ));
    }
}
