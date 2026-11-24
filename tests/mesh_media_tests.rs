//! Teste do caminho de mídia: SDP/ICE manuais entre dois `MeshTransport` e um
//! pacote Opus atravessando a track WebRTC. Não depende de hardware de áudio.

use std::sync::Arc;
use std::time::Duration;

use hydrargyum::modules::audio_types::{FRAME_SIZE, OPUS_PAYLOAD_TYPE};
use hydrargyum::modules::protocol::{PeerId, SignalPayload};
use hydrargyum::modules::webrtc_transport::{MeshTransport, TransportConfig, TransportEvent};
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout};

const MEDIA_TIMEOUT: Duration = Duration::from_secs(10);

async fn wait_connected(a: &MeshTransport, b: &MeshTransport, a_id: PeerId, b_id: PeerId) {
    let deadline = Instant::now() + MEDIA_TIMEOUT;
    loop {
        if a.connected_peers().await.contains(&b_id) && b.connected_peers().await.contains(&a_id) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timeout aguardando PeerConnection conectada"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pacote_opus_atravessa_a_track_direta() {
    let _ = env_logger::builder().is_test(true).try_init();
    let a_id = PeerId::new();
    let b_id = PeerId::new();

    let (a, mut a_events, mut a_outbound) = MeshTransport::new(a_id, TransportConfig::loopback());
    let (b, mut b_events, mut b_outbound) = MeshTransport::new(b_id, TransportConfig::loopback());

    let a = Arc::new(a);
    let b = Arc::new(b);

    // Encaminha ofertas/respostas em ambos os sentidos.
    let a_out = {
        let b = Arc::clone(&b);
        tokio::spawn(async move {
            while let Some(signal) = a_outbound.recv().await {
                if let Err(error) = b.handle_signal(a_id, signal.payload).await {
                    eprintln!("b recusou sinal de a: {error}");
                }
            }
        })
    };
    let b_out = {
        let a = Arc::clone(&a);
        tokio::spawn(async move {
            while let Some(signal) = b_outbound.recv().await {
                if let Err(error) = a.handle_signal(b_id, signal.payload).await {
                    eprintln!("a recusou sinal de b: {error}");
                }
            }
        })
    };

    // Encaminha candidatos ICE. Eventos de B também vão para o teste.
    let a_ice = {
        let b = Arc::clone(&b);
        tokio::spawn(async move {
            while let Some(event) = a_events.recv().await {
                match event {
                    TransportEvent::LocalIceCandidate { candidate, .. } => {
                        let _ = b
                            .handle_signal(a_id, SignalPayload::IceCandidate { candidate })
                            .await;
                    }
                    TransportEvent::ConnectionStateChanged { peer_id, state } => {
                        eprintln!("a -> {peer_id}: {state:?}");
                    }
                    _ => {}
                }
            }
        })
    };

    let (media_tx, mut media_rx) = mpsc::unbounded_channel();
    let b_ice = {
        let a = Arc::clone(&a);
        tokio::spawn(async move {
            while let Some(event) = b_events.recv().await {
                match event {
                    TransportEvent::LocalIceCandidate { candidate, .. } => {
                        let _ = a
                            .handle_signal(b_id, SignalPayload::IceCandidate { candidate })
                            .await;
                    }
                    other => {
                        if let TransportEvent::ConnectionStateChanged { peer_id, state } = &other {
                            eprintln!("b -> {peer_id}: {state:?}");
                        }
                        let _ = media_tx.send(other);
                    }
                }
            }
        })
    };

    // O lado com menor PeerId cria a oferta; ambos garantem o link para
    // reproduzir o comportamento da sessão.
    a.ensure_peer(b_id, 2).await.expect("link de a");
    b.ensure_peer(a_id, 1).await.expect("link de b");
    wait_connected(&a, &b, a_id, b_id).await;

    let first_payload = vec![0xF8, 0xFF, 0xFE];
    let second_payload = vec![0xF8, 0xFF, 0xFE, 0x01, 0x02];
    a.broadcast_audio(&first_payload).await;
    a.broadcast_audio(&second_payload).await;

    let mut packets = Vec::new();
    while packets.len() < 2 {
        let event = timeout(MEDIA_TIMEOUT, media_rx.recv())
            .await
            .expect("timeout aguardando RTP")
            .expect("canal de eventos encerrado");
        if let TransportEvent::InboundRtp { peer_id, packet } = event {
            assert_eq!(peer_id, a_id);
            packets.push(packet);
        }
    }

    let first = &packets[0];
    let second = &packets[1];

    assert_eq!(first.header.payload_type, OPUS_PAYLOAD_TYPE);
    assert_eq!(second.header.payload_type, OPUS_PAYLOAD_TYPE);
    assert_eq!(first.payload.to_vec(), first_payload);
    assert_eq!(second.payload.to_vec(), second_payload);

    // O packetizer da track deve manter o relógio de mídia e a sequência RTP
    // entre escritas, mesmo que `send_audio` seja chamado várias vezes.
    assert_eq!(first.header.ssrc, second.header.ssrc);
    assert_eq!(
        second.header.sequence_number,
        first.header.sequence_number.wrapping_add(1)
    );
    assert_eq!(
        second.header.timestamp.wrapping_sub(first.header.timestamp),
        FRAME_SIZE as u32
    );

    a.shutdown().await;
    b.shutdown().await;
    a_ice.abort();
    b_ice.abort();
    a_out.abort();
    b_out.abort();
}
