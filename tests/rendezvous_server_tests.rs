//! Testes de integração do servidor Rendezvous.
//!
//! Clientes WebSocket de teste conectam ao servidor em memória na mesma
//! máquina e verificam:
//! - entrada e roteamento de Signal entre peers da mesma sala;
//! - sala cheia (máximo de 8 participantes);
//! - mensagem grande demais rejeitada;
//! - entrega de IceConfig ao entrar.
//!
//! Estes testes usam `ws://` localmente, aceito apenas em testes internos.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

use hydrargyum::modules::signaling::{RendezvousConfig, RendezvousServer};

type WsSink = futures_util::stream::SplitSink<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    Message,
>;
type WsStream = futures_util::stream::SplitStream<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
>;
type RawWsSink = futures_util::stream::SplitSink<
    tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    Message,
>;
type RawWsStream =
    futures_util::stream::SplitStream<tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>>;

async fn spawn_server() -> u16 {
    spawn_server_with_config(RendezvousConfig::default()).await
}

async fn spawn_server_with_config(config: RendezvousConfig) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = RendezvousServer::with_config(config);
    tokio::spawn(async move {
        let _ = server.serve(listener).await;
    });
    // Pausa para garantir que o servidor esteja ouvindo.
    tokio::time::sleep(Duration::from_millis(200)).await;
    port
}

/// Conecta com um cabeçalho X-Forwarded-For arbitrário, para testar a política
/// de proxies confiáveis do servidor.
async fn connect_with_forwarded_for(port: u16, forwarded_for: &str) -> (RawWsSink, RawWsStream) {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let url = format!("ws://127.0.0.1:{port}/xff");
    let mut request = url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("X-Forwarded-For", forwarded_for.parse().unwrap());
    let tcp = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let (socket, _) = tokio_tungstenite::client_async(request, tcp).await.unwrap();
    socket.split()
}

/// Conecta um cliente WebSocket, faz o Register e retorna (peer_id, sink, stream).
/// Não consome as mensagens de resposta; o teste lê o que precisar.
async fn connect_client(port: u16, room: &str, display_name: &str) -> (String, WsSink, WsStream) {
    let url = format!("ws://127.0.0.1:{}/{}", port, room);
    let (ws_stream, _) = connect_async(url).await.unwrap();
    let (mut sink, stream) = ws_stream.split();

    let peer_id = uuid::Uuid::new_v4().to_string();
    let register = json!({
        "Register": {
            "room": room,
            "peer_id": peer_id,
            "display_name": display_name,
        }
    });
    sink.send(Message::Text(
        serde_json::to_string(&register).unwrap().into(),
    ))
    .await
    .unwrap();

    (peer_id, sink, stream)
}

/// Lê a próxima mensagem e retorna o JSON parseado.
async fn read_next<S>(stream: &mut S) -> serde_json::Value
where
    S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    match tokio::time::timeout(Duration::from_secs(10), stream.next()).await {
        Ok(Some(Ok(msg))) => {
            let text = msg.to_string();
            let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
            parsed
        }
        Ok(Some(Err(e))) => panic!("erro na mensagem WebSocket: {}", e),
        Ok(None) => panic!("stream fechado pelo servidor"),
        Err(_) => panic!("timeout aguardando mensagem"),
    }
}

/// Aguarda uma mensagem com a chave do tipo especificado.
async fn wait_for_type<S>(stream: &mut S, type_name: &str) -> serde_json::Value
where
    S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        let parsed = read_next(stream).await;
        if parsed.get(type_name).is_some() {
            return parsed;
        }
    }
}

#[tokio::test]
async fn dois_peers_na_mesma_sala_trocam_peer_joined() {
    let port = spawn_server().await;

    let (_peer_a, mut sink_a, mut stream_a) = connect_client(port, "sala-teste", "Alice").await;
    let (_peer_b, mut sink_b, mut stream_b) = connect_client(port, "sala-teste", "Bob").await;

    // Alice e Bob recebem Registered + IceConfig.
    let _ = read_next(&mut stream_a).await; // Registered
    let _ = read_next(&mut stream_a).await; // IceConfig
    let _ = read_next(&mut stream_b).await; // Registered
    let _ = read_next(&mut stream_b).await; // IceConfig

    // Alice recebe PeerJoined do Bob (Bob entrou depois).
    let peer_joined = wait_for_type(&mut stream_a, "PeerJoined").await;
    assert_eq!(peer_joined["PeerJoined"]["display_name"], "Bob");

    let _ = sink_a.close().await;
    let _ = sink_b.close().await;
}

#[tokio::test]
async fn sala_cheia_rejeita_nono_peer() {
    let port = spawn_server().await;

    let mut sinks = Vec::new();
    let mut streams = Vec::new();

    // 8 peers entram na sala.
    for i in 0..8 {
        let (_peer_id, sink, mut stream) =
            connect_client(port, "sala-cheia", &format!("Peer {i}")).await;
        // Consome Registered + IceConfig.
        let _ = read_next(&mut stream).await;
        let _ = read_next(&mut stream).await;
        sinks.push(sink);
        streams.push(stream);
    }

    // O 9º peer deve receber Error { code: RoomFull }.
    let url = format!("ws://127.0.0.1:{}/sala-cheia", port);
    let (ws_stream, _) = connect_async(url).await.unwrap();
    let (mut sink, mut stream) = ws_stream.split();

    let peer_id = uuid::Uuid::new_v4().to_string();
    let register = json!({
        "Register": {
            "room": "sala-cheia",
            "peer_id": peer_id,
            "display_name": "Nono",
        }
    });
    sink.send(Message::Text(
        serde_json::to_string(&register).unwrap().into(),
    ))
    .await
    .unwrap();

    let error = wait_for_type(&mut stream, "Error").await;
    assert_eq!(error["Error"]["code"], "RoomFull");

    let _ = sink.close().await;
    for sink in sinks.iter_mut() {
        let _ = sink.close().await;
    }
    for _stream in streams.iter_mut() {
        let _ = _stream.next().await;
    }
}

#[tokio::test]
async fn mensagem_grande_demais_e_rejeitada() {
    let port = spawn_server().await;

    let (_peer_id, mut sink, mut stream) = connect_client(port, "sala-grande", "Teste").await;

    // Consome Registered + IceConfig.
    let _ = read_next(&mut stream).await;
    let _ = read_next(&mut stream).await;

    // Envia um texto maior que 64 KiB (limite do servidor).
    let grande = "x".repeat(100_000);
    sink.send(Message::Text(grande.into())).await.unwrap();

    // Deve receber Error { code: RateLimited }.
    let error = wait_for_type(&mut stream, "Error").await;
    assert_eq!(error["Error"]["code"], "RateLimited");

    let _ = sink.close().await;
}

#[tokio::test]
async fn ice_config_entregue_ao_entrar_na_sala() {
    let port = spawn_server().await;

    let (_peer_id, mut _sink, mut stream) = connect_client(port, "sala-ice", "IceTest").await;

    // Consome Registered.
    let _ = read_next(&mut stream).await;

    // Deve receber IceConfig.
    let ice_config = wait_for_type(&mut stream, "IceConfig").await;
    let servers = &ice_config["IceConfig"]["ice_servers"];
    assert!(servers.is_array());
    assert!(!servers.as_array().unwrap().is_empty());

    // O primeiro servidor deve ser STUN da Cloudflare.
    let stun = &servers[0];
    assert!(
        stun["urls"][0]
            .as_str()
            .unwrap()
            .contains("stun.cloudflare.com")
    );

    let _ = _sink.close().await;
}

#[tokio::test]
async fn signal_routu_entre_peers_da_mesma_sala() {
    let port = spawn_server().await;

    let (_peer_a, mut sink_a, mut stream_a) = connect_client(port, "sala-sinal", "Alice").await;
    let (_peer_b, mut _sink_b, mut stream_b) = connect_client(port, "sala-sinal", "Bob").await;

    // Consome mensagens iniciais de ambos.
    let _ = read_next(&mut stream_a).await; // Registered
    let _ = read_next(&mut stream_a).await; // IceConfig
    let _ = read_next(&mut stream_b).await; // Registered (com Alice na lista)
    let _ = read_next(&mut stream_b).await; // IceConfig

    // Alice recebe PeerJoined do Bob.
    let _ = wait_for_type(&mut stream_a, "PeerJoined").await;

    // Alice envia um Signal cifrado (EncryptedSignal) em broadcast.
    // O servidor não interpreta o payload, apenas roteia.
    let signal = json!({
        "Relay": {
            "to": null,
            "payload": {
                "nonce": [1,2,3,4,5,6,7,8,9,10,11,12],
                "sealed": [20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35],
            }
        }
    });
    sink_a
        .send(Message::Text(
            serde_json::to_string(&signal).unwrap().into(),
        ))
        .await
        .unwrap();

    // Bob deve receber Relay com o payload cifrado.
    let relay = wait_for_type(&mut stream_b, "Relay").await;
    assert_eq!(
        relay["Relay"]["payload"]["nonce"],
        json!([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12])
    );
    assert_eq!(
        relay["Relay"]["payload"]["sealed"],
        json!([
            20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35
        ])
    );

    let _ = sink_a.close().await;
    let _ = _sink_b.close().await;
}

/// A sala não pode morrer quando o host fecha o socket: os convidados
/// continuam no mesmo rendezvous e o próximo peer ainda os encontra.
#[tokio::test]
async fn sala_sobrevive_a_saida_do_host() {
    let port = spawn_server().await;

    let (host_id, mut sink_host, mut stream_host) =
        connect_client(port, "sobrevivencia", "Host").await;
    let (_guest_id, mut sink_guest, mut stream_guest) =
        connect_client(port, "sobrevivencia", "Convidado").await;

    let _ = read_next(&mut stream_host).await; // Registered
    let _ = read_next(&mut stream_host).await; // IceConfig
    let _ = read_next(&mut stream_guest).await;
    let _ = read_next(&mut stream_guest).await;
    let _ = wait_for_type(&mut stream_host, "PeerJoined").await;

    let _ = sink_host.close().await;
    drop(stream_host);

    let left = wait_for_type(&mut stream_guest, "PeerLeft").await;
    assert_eq!(left["PeerLeft"]["peer_id"], json!(host_id));

    // O host reconecta dentro da janela de TTL: a sala ainda existe.
    let (_new_id, mut sink_new, mut stream_new) =
        connect_client(port, "sobrevivencia", "Host 2").await;
    let registered = wait_for_type(&mut stream_new, "Registered").await;
    let peers = registered["Registered"]["peers"].as_array().unwrap();
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0], json!(_guest_id));

    let joined = wait_for_type(&mut stream_guest, "PeerJoined").await;
    assert_eq!(joined["PeerJoined"]["display_name"], "Host 2");

    let _ = sink_new.close().await;
    let _ = sink_guest.close().await;
}

/// TTL curto não pode apagar uma sala enquanto ainda há um WebSocket vivo.
#[tokio::test]
async fn ttl_nao_remove_sala_com_peer_vivo() {
    let config = RendezvousConfig {
        room_ttl: Duration::from_millis(150),
        ..RendezvousConfig::default()
    };
    let port = spawn_server_with_config(config).await;

    let (_first, sink_first, mut stream_first) = connect_client(port, "ttl-vivo", "Primeiro").await;
    let _ = read_next(&mut stream_first).await;
    let _ = read_next(&mut stream_first).await;

    tokio::time::sleep(Duration::from_millis(250)).await;

    let (_second, mut sink_second, mut stream_second) =
        connect_client(port, "ttl-vivo", "Segundo").await;
    let registered = wait_for_type(&mut stream_second, "Registered").await;
    assert_eq!(
        registered["Registered"]["peers"].as_array().unwrap().len(),
        1
    );

    let _ = sink_second.close().await;
    drop(sink_first);
}

/// Um peer que não responde aos pings do servidor é derrubado após duas
/// respostas perdidas.
#[tokio::test]
async fn pong_perdido_desconecta() {
    let config = RendezvousConfig {
        ping_interval: Duration::from_millis(40),
        pong_misses: 2,
        ..RendezvousConfig::default()
    };
    let port = spawn_server_with_config(config).await;

    let (_peer, mut sink, mut stream) = connect_client(port, "pong", "Silencioso").await;
    let _ = read_next(&mut stream).await;
    let _ = read_next(&mut stream).await;

    // O cliente não lê mais nada: ler dispararia o Pong automático do
    // tungstenite, que é justamente o que este teste quer simular ausente.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let closed = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match stream.next().await {
                None | Some(Ok(Message::Close(_))) => return true,
                Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => {}
                _ => {}
            }
        }
    })
    .await;
    assert!(
        closed.unwrap_or(false),
        "o servidor não derrubou o peer inativo"
    );
    let _ = sink.close().await;
}

/// Sem proxy confiável, X-Forwarded-For não pode mudar a chave de limite: os
/// dois clientes chegam pelo mesmo IP do socket e o segundo é limitado.
#[tokio::test]
async fn xff_nao_confiavel_e_ignorado() {
    let config = RendezvousConfig {
        trusted_proxies: vec![],
        max_connections_per_minute: 1,
        ..RendezvousConfig::default()
    };
    let port = spawn_server_with_config(config).await;

    let (mut sink_first, mut stream_first) = connect_with_forwarded_for(port, "203.0.113.9").await;
    let first_id = register_raw(&mut sink_first, "xff", "Primeiro").await;
    let _ = read_next(&mut stream_first).await;
    let _ = read_next(&mut stream_first).await;

    let (mut sink_second, mut stream_second) =
        connect_with_forwarded_for(port, "203.0.113.10").await;
    let _ = register_raw(&mut sink_second, "xff", "Segundo").await;
    let error = wait_for_type(&mut stream_second, "Error").await;
    assert_eq!(error["Error"]["code"], "RateLimited");

    drop(first_id);
    let _ = sink_first.close().await;
    let _ = sink_second.close().await;
}

/// Com proxy de loopback confiável, dois X-Forwarded-For diferentes contam
/// como clientes distintos para o limite de conexões.
#[tokio::test]
async fn xff_confiavel_e_respeitado() {
    let config = RendezvousConfig {
        max_connections_per_minute: 1,
        ..RendezvousConfig::default()
    };
    let port = spawn_server_with_config(config).await;

    let (mut sink_first, mut stream_first) = connect_with_forwarded_for(port, "203.0.113.9").await;
    let _ = register_raw(&mut sink_first, "xff-confiavel", "Primeiro").await;
    let registered = wait_for_type(&mut stream_first, "Registered").await;
    assert!(registered.get("Registered").is_some());

    let (mut sink_second, mut stream_second) =
        connect_with_forwarded_for(port, "203.0.113.10").await;
    let _ = register_raw(&mut sink_second, "xff-confiavel", "Segundo").await;
    let registered = wait_for_type(&mut stream_second, "Registered").await;
    assert_eq!(
        registered["Registered"]["peers"].as_array().unwrap().len(),
        1
    );

    let _ = sink_first.close().await;
    let _ = sink_second.close().await;
}

async fn register_raw(sink: &mut RawWsSink, room: &str, name: &str) -> String {
    let peer_id = uuid::Uuid::new_v4().to_string();
    let register = json!({
        "Register": {
            "room": room,
            "peer_id": peer_id,
            "display_name": name,
        }
    });
    sink.send(Message::Text(
        serde_json::to_string(&register).unwrap().into(),
    ))
    .await
    .unwrap();
    peer_id
}
