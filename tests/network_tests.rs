//! Testes de integração da malha P2P real (WebRTC em loopback).
//!
//! A sinalização usa um servidor Rendezvous efêmero e o áudio local fica
//! desativado. O que está sob teste é a malha, o roster, a eleição e o
//! tratamento do limite de participantes.

use std::time::Duration;

use hydrargyum::modules::call_session::{
    CallSession, EmbeddedServerConfig, SessionConfig, SessionError, SessionIntent, SessionStatus,
    ShutdownHandle,
};
use hydrargyum::modules::protocol::{Invite, RejectReason};
use hydrargyum::modules::signaling::RendezvousServer;
use hydrargyum::modules::webrtc_transport::TransportConfig;
use hydrargyum::modules::webrtc_transport::crypto::RoomSecret;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MESH_TIMEOUT: Duration = Duration::from_secs(15);
const FAILOVER_TIMEOUT: Duration = Duration::from_secs(10);

async fn start_rendezvous() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind do rendezvous");
    let address = listener.local_addr().expect("endereço local");
    tokio::spawn(async move {
        let _ = hydrargyum::modules::signaling::serve(RendezvousServer::new(), listener).await;
    });
    format!("ws://{address}")
}

fn test_config(server: &str, room: &str, name: &str) -> SessionConfig {
    let mut transport = TransportConfig::loopback();
    // Mantém os testes rápidos; a produção usa 3500 ms.
    transport.peer_timeout = Duration::from_secs(2);

    SessionConfig {
        rendezvous_url: server.to_owned(),
        rendezvous_addr: None,
        embedded_server: None,
        tls_fingerprint: None,
        room: room.to_owned(),
        display_name: name.to_owned(),
        enable_audio: false,
        transport,
        signaling_timeout: Duration::from_secs(3),
        join_timeout: Duration::from_secs(10),
        room_secret: RoomSecret::new(&[42u8; 32]).expect("segredo de teste"),
        // O Rendezvous efêmero dos testes fala ws:// em loopback. A aplicação,
        // a CLI e os testes de URL continuam exigindo wss://.
        allow_insecure_transport: true,
        intent: SessionIntent::Create,
    }
}

struct Client {
    peer_id: hydrargyum::modules::protocol::PeerId,
    status: watch::Receiver<SessionStatus>,
    shutdown: ShutdownHandle,
    task: JoinHandle<Result<(), SessionError>>,
}

async fn connect(server: &str, room: &str, name: &str) -> Client {
    let (session, shutdown) = timeout(
        CONNECT_TIMEOUT,
        CallSession::connect(test_config(server, room, name)),
    )
    .await
    .expect("timeout conectando")
    .expect("falha conectando");

    let peer_id = session.peer_id();
    let status = session.status_receiver();
    let task = tokio::spawn(session.run());

    Client {
        peer_id,
        status,
        shutdown,
        task,
    }
}

async fn wait_watch_status<F>(
    status: &mut watch::Receiver<SessionStatus>,
    limit: Duration,
    mut predicate: F,
) -> SessionStatus
where
    F: FnMut(&SessionStatus) -> bool,
{
    let deadline = Instant::now() + limit;
    loop {
        let current = status.borrow().clone();
        if predicate(&current) {
            return current;
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timeout aguardando status; último: {current:?}"
        );

        timeout(remaining, status.changed())
            .await
            .expect("timeout aguardando mudança de status")
            .expect("canal de status encerrado");
    }
}

async fn wait_status<F>(client: &mut Client, limit: Duration, predicate: F) -> SessionStatus
where
    F: FnMut(&SessionStatus) -> bool,
{
    wait_watch_status(&mut client.status, limit, predicate).await
}

async fn wait_members(client: &mut Client, count: usize) -> SessionStatus {
    wait_status(client, MESH_TIMEOUT, |status| {
        status.admitted
            && status
                .roster
                .as_ref()
                .is_some_and(|roster| roster.len() == count)
    })
    .await
}

async fn wait_connected(client: &mut Client, expected: usize) -> SessionStatus {
    wait_status(client, MESH_TIMEOUT, |status| {
        status.connected_peers.len() == expected
    })
    .await
}

async fn stop(client: Client) {
    client.shutdown.request();
    let _ = timeout(CONNECT_TIMEOUT, client.task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dois_peers_estabelecem_malha_e_desconectam_graciosamente() {
    let server = start_rendezvous().await;
    let room = "dois";

    let mut first = connect(&server, room, "primeiro").await;
    let first_status = wait_members(&mut first, 1).await;
    assert_eq!(first_status.host_id, Some(first.peer_id));
    assert_eq!(first_status.connected_peers, Vec::new());

    let mut second = connect(&server, room, "segundo").await;
    let second_status = wait_members(&mut second, 2).await;
    assert!(second_status.admitted);
    assert_ne!(second_status.participant_id, first_status.participant_id);
    assert_eq!(second_status.host_id, Some(first.peer_id));

    let first_status = wait_members(&mut first, 2).await;
    assert_eq!(first_status.roster, second_status.roster);

    wait_connected(&mut first, 1).await;
    wait_connected(&mut second, 1).await;

    let second_id = second.peer_id;
    stop(second).await;

    let after = wait_members(&mut first, 1).await;
    assert!(after.roster.as_ref().is_some_and(|roster| {
        roster
            .members
            .iter()
            .all(|member| member.peer_id != second_id)
    }));
    assert_eq!(after.connected_peers, Vec::new());

    stop(first).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn entradas_simultaneas_convergem_sem_split_brain() {
    let server = start_rendezvous().await;
    let room = "simultaneo";

    let (mut first, mut second) =
        tokio::join!(connect(&server, room, "a"), connect(&server, room, "b"),);

    let first_status = wait_members(&mut first, 2).await;
    let second_status = wait_members(&mut second, 2).await;

    assert_eq!(first_status.roster, second_status.roster);
    assert_eq!(first_status.host_id, second_status.host_id);
    assert_eq!(first_status.epoch(), second_status.epoch());

    wait_connected(&mut first, 1).await;
    wait_connected(&mut second, 1).await;

    stop(first).await;
    stop(second).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nono_participante_e_rejeitado() {
    let server = start_rendezvous().await;
    let room = "lotada";

    let mut clients = Vec::new();
    for index in 0..8 {
        let mut client = connect(&server, room, &format!("peer-{index}")).await;
        wait_members(&mut client, index + 1).await;
        clients.push(client);
    }

    let host_id = clients[0].peer_id;
    for client in &mut clients {
        let status = wait_members(client, 8).await;
        assert_eq!(status.host_id, Some(host_id));
    }
    // Malha completa: cada um dos 8 peers precisa das 7 conexões diretas.
    for client in &mut clients {
        wait_connected(client, 7).await;
    }

    // A rejeição pode vir do host (JoinRejected via sinalização) ou do próprio
    // Rendezvous, que limita a sala para evitar abuso de conexões.
    let result = match CallSession::connect(test_config(&server, room, "peer-8")).await {
        Ok((rejected, shutdown)) => {
            let rejected_task = tokio::spawn(rejected.run());
            let result = timeout(FAILOVER_TIMEOUT, rejected_task)
                .await
                .expect("timeout aguardando rejeição")
                .expect("tarefa do nono peer falhou");
            drop(shutdown);
            result
        }
        Err(error) => Err(error),
    };

    assert!(matches!(
        result,
        Err(SessionError::JoinRejected(RejectReason::RoomFull))
    ));

    for client in clients {
        stop(client).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failover_abrupto_elege_o_membro_vivo_mais_antigo() {
    let server = start_rendezvous().await;
    let room = "failover";

    let mut host = connect(&server, room, "host").await;
    let host_status = wait_members(&mut host, 1).await;
    let host_id = host_status.host_id.expect("host inicial");

    let mut second = connect(&server, room, "segundo").await;
    wait_members(&mut second, 2).await;

    let mut third = connect(&server, room, "terceiro").await;
    wait_members(&mut third, 3).await;
    wait_members(&mut host, 3).await;
    wait_connected(&mut second, 2).await;
    wait_connected(&mut third, 2).await;

    let expected_host = second.peer_id;
    assert_ne!(expected_host, host_id);
    assert_eq!(host_status.roster.as_ref().unwrap().members.len(), 1);

    // Queda abrupta: aborta a task sem passar por graceful_shutdown.
    host.task.abort();
    let _ = host.task.await;
    drop(host.shutdown);
    drop(host.status);

    let second_status = wait_status(&mut second, FAILOVER_TIMEOUT, |status| {
        status.host_id == Some(expected_host)
            && status.epoch() == 1
            && status
                .roster
                .as_ref()
                .is_some_and(|roster| roster.len() == 2)
    })
    .await;
    let third_status = wait_status(&mut third, FAILOVER_TIMEOUT, |status| {
        status.host_id == Some(expected_host) && status.epoch() == 1
    })
    .await;

    assert_eq!(second_status.roster, third_status.roster);
    assert!(
        second_status
            .roster
            .as_ref()
            .is_some_and(|roster| roster.members.iter().all(|m| m.peer_id != host_id))
    );

    wait_connected(&mut second, 1).await;
    wait_connected(&mut third, 1).await;

    stop(second).await;
    stop(third).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn timeout_de_heartbeat_dispara_eleicao_sem_peerleft() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let server = start_rendezvous().await;
    let room = "freeze";

    // O host roda em um runtime próprio. Assim podemos bloquear apenas a
    // thread dele, mantendo o socket WebSocket aberto: o servidor não envia
    // PeerLeft e os demais só podem detectar a falha pelo heartbeat.
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let freeze = Arc::new(AtomicBool::new(false));
    let host_freeze = Arc::clone(&freeze);
    let host_config = test_config(&server, room, "host-congelado");

    let host_thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime do host");
        runtime.block_on(async move {
            let (session, shutdown) = CallSession::connect(host_config)
                .await
                .expect("conexão do host");
            let peer_id = session.peer_id();
            let status = session.status_receiver();
            ready_tx
                .send((peer_id, status, shutdown))
                .expect("enviar dados do host");

            let freezer = async move {
                while !host_freeze.load(Ordering::Acquire) {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                // Bloqueia a thread do runtime: sessão e sinalização congelam,
                // mas o socket TCP permanece aberto.
                std::thread::sleep(Duration::from_secs(3));
                std::future::pending::<()>().await;
            };

            tokio::select! {
                result = session.run() => result,
                _ = freezer => Ok(()),
            }
        })
    });

    let (host_id, mut host_status, host_shutdown) = ready_rx.recv().expect("host pronto");
    let host_status_now = wait_watch_status(&mut host_status, Duration::from_secs(5), |status| {
        status.host_id == Some(host_id)
    })
    .await;
    assert!(host_status_now.admitted);

    let mut second = connect(&server, room, "segundo").await;
    wait_members(&mut second, 2).await;
    let mut third = connect(&server, room, "terceiro").await;
    wait_members(&mut third, 3).await;
    wait_connected(&mut second, 2).await;
    wait_connected(&mut third, 2).await;

    let expected_host = second.peer_id;
    freeze.store(true, Ordering::Release);

    // PeerTimeout=2s. Sem PeerLeft, a eleição só ocorre via heartbeat.
    let second_status = wait_status(&mut second, FAILOVER_TIMEOUT, |status| {
        status.host_id == Some(expected_host) && status.epoch() == 1
    })
    .await;
    let third_status = wait_status(&mut third, FAILOVER_TIMEOUT, |status| {
        status.host_id == Some(expected_host) && status.epoch() == 1
    })
    .await;
    assert_eq!(second_status.roster, third_status.roster);
    assert!(
        second_status
            .roster
            .as_ref()
            .is_some_and(|roster| roster.members.iter().all(|m| m.peer_id != host_id))
    );

    // join do runtime do host (que ficou bloqueado por 3s).
    host_shutdown.request();
    let _ = host_thread.join();

    stop(second).await;
    stop(third).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_gracioso_transfere_para_o_mais_antigo() {
    let server = start_rendezvous().await;
    let room = "transferencia";

    let mut host = connect(&server, room, "host").await;
    wait_members(&mut host, 1).await;

    let mut second = connect(&server, room, "segundo").await;
    wait_members(&mut second, 2).await;
    wait_members(&mut host, 2).await;

    let expected_host = second.peer_id;
    stop(host).await;

    let status = wait_status(&mut second, FAILOVER_TIMEOUT, |status| {
        status.host_id == Some(expected_host) && status.epoch() == 1
    })
    .await;

    assert_eq!(status.roster.as_ref().unwrap().len(), 1);
    assert_eq!(status.host_id, Some(expected_host));

    stop(second).await;
}

/// Quem entra com convite numa sala vazia recebe "chamada não está mais ativa"
/// e nunca faz bootstrap para virar host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn convite_em_sala_vazia_nao_vira_host() {
    let server = start_rendezvous().await;
    let invite = Invite {
        rendezvous_url: server.clone(),
        room_secret: RoomSecret::new(&[43u8; 32]).expect("segredo de teste"),
        tls_fingerprint: None,
    };

    let mut config = test_config(&server, "", "convidado");
    config.intent = SessionIntent::Join { invite };

    let result = timeout(CONNECT_TIMEOUT, CallSession::connect(config))
        .await
        .expect("timeout conectando com convite");
    assert!(matches!(result, Err(SessionError::CallNotActive)));
}

/// Dois clientes se encontram pelo Rendezvous usando apenas o convite: o host
/// cria a sala e o convidado entra com o segredo recebido fora da banda.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn convite_conecta_dois_clientes_no_rendezvous() {
    let server = start_rendezvous().await;
    let mut host = connect(&server, "", "host").await;
    wait_members(&mut host, 1).await;

    // O mesmo segredo usado por `test_config`; na aplicação ele vem do convite.
    let invite = Invite {
        rendezvous_url: server.clone(),
        room_secret: RoomSecret::new(&[42u8; 32]).expect("segredo de teste"),
        tls_fingerprint: None,
    };
    let mut guest_config = test_config(&server, "", "convidado");
    guest_config.intent = SessionIntent::Join { invite };

    let (guest_session, guest_shutdown) =
        timeout(CONNECT_TIMEOUT, CallSession::connect(guest_config))
            .await
            .expect("timeout conectando com convite")
            .expect("falha conectando com convite");

    let mut guest = Client {
        peer_id: guest_session.peer_id(),
        status: guest_session.status_receiver(),
        shutdown: guest_shutdown,
        task: tokio::spawn(guest_session.run()),
    };

    let status = wait_members(&mut guest, 2).await;
    assert_eq!(status.host_id, Some(host.peer_id));
    assert!(status.admitted);
    wait_members(&mut host, 2).await;
    wait_connected(&mut host, 1).await;
    wait_connected(&mut guest, 1).await;

    stop(guest).await;
    stop(host).await;
}

/// No modo em que o host roda o próprio sinalizador, o convite leva a URL
/// anunciada e o convidado entra nela — sem servidor público externo.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_anuncia_seu_rendezvous_no_convite() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("porta livre");
    let address = listener.local_addr().expect("endereço local");
    drop(listener);
    let advertise_url = format!("wss://{address}");

    let mut host_config = test_config("", "", "host");
    host_config.embedded_server = Some(EmbeddedServerConfig {
        // Reproduz o padrão da UI: bind em todas as interfaces, mas o host se
        // conecta localmente pelo loopback (endereço unspecified não é válido).
        bind: format!("0.0.0.0:{}", address.port()),
        advertise_url: advertise_url.clone(),
    });

    let (host_session, host_shutdown) = timeout(CONNECT_TIMEOUT, CallSession::connect(host_config))
        .await
        .expect("timeout conectando no Rendezvous do host")
        .expect("falha conectando no Rendezvous do host");
    let invite = host_session.invite().expect("convite do host");
    assert_eq!(invite.rendezvous_url, advertise_url);
    assert!(invite.tls_fingerprint.is_some());

    let host_id = host_session.peer_id();
    let mut host = Client {
        peer_id: host_id,
        status: host_session.status_receiver(),
        shutdown: host_shutdown,
        task: tokio::spawn(host_session.run()),
    };
    wait_members(&mut host, 1).await;

    let mut guest_config = test_config("", "", "convidado");
    guest_config.intent = SessionIntent::Join { invite };
    let (guest_session, guest_shutdown) =
        timeout(CONNECT_TIMEOUT, CallSession::connect(guest_config))
            .await
            .expect("timeout conectando com convite do host")
            .expect("falha conectando com convite do host");
    let mut guest = Client {
        peer_id: guest_session.peer_id(),
        status: guest_session.status_receiver(),
        shutdown: guest_shutdown,
        task: tokio::spawn(guest_session.run()),
    };

    let status = wait_members(&mut guest, 2).await;
    assert_eq!(status.host_id, Some(host_id));
    wait_members(&mut host, 2).await;
    wait_connected(&mut host, 1).await;
    wait_connected(&mut guest, 1).await;

    stop(guest).await;
    stop(host).await;
}

trait SessionStatusExt {
    fn epoch(&self) -> u64;
}

impl SessionStatusExt for SessionStatus {
    fn epoch(&self) -> u64 {
        self.roster.as_ref().map_or(0, |roster| roster.epoch)
    }
}
