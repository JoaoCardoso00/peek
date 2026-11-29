//! No Windows, enviar UDP para uma porta fechada faz a próxima leitura do soquete
//! falhar. A conexão precisa sobreviver a isso: o Firefox, por exemplo, anuncia
//! endereços em que ninguém escuta.

use std::{net::UdpSocket, sync::Arc, time::Duration};

use keep::{rtc::Host, server::Server};
use serde_json::{Value, json};
use tokio::{sync::mpsc, time::timeout};
use webrtc::{
    api::{APIBuilder, media_engine::MediaEngine},
    ice_transport::ice_candidate::RTCIceCandidateInit,
    peer_connection::{
        RTCPeerConnection, configuration::RTCConfiguration,
        peer_connection_state::RTCPeerConnectionState,
        sdp::session_description::RTCSessionDescription,
    },
};

async fn viewer(candidates: mpsc::UnboundedSender<RTCIceCandidateInit>) -> Arc<RTCPeerConnection> {
    let mut media = MediaEngine::default();
    media.register_default_codecs().unwrap();
    let api = APIBuilder::new().with_media_engine(media).build();
    let pc = Arc::new(api.new_peer_connection(RTCConfiguration::default()).await.unwrap());
    pc.on_ice_candidate(Box::new(move |candidate| {
        if let Some(candidate) = candidate {
            let _ = candidates.send(candidate.to_json().unwrap());
        }
        Box::pin(async {})
    }));
    pc
}

/// Endereço IPv4 desta máquina com uma porta em que ninguém escuta.
fn closed_port(address: &str) -> u16 {
    UdpSocket::bind((address, 0)).unwrap().local_addr().unwrap().port()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connects_even_when_the_viewer_advertises_a_closed_port() {
    let (to_room, mut from_host) = mpsc::unbounded_channel::<Value>();
    // Porta 9 fechada: sem servidor, a busca de ICE falha e usa o STUN padrão.
    let server = Server::new("http://127.0.0.1:9").unwrap();
    let host = Host::new(server, "room01".into(), String::new(), to_room, Arc::default()).unwrap();
    let (candidate_tx, mut candidate_rx) = mpsc::unbounded_channel();
    let pc = viewer(candidate_tx).await;
    host.offer_to("viewer".into());

    let connected = async {
        // Recebe a oferta e responde, guardando os candidatos dos dois lados.
        let mut host_candidates = Vec::new();
        while pc.remote_description().await.is_none() {
            let message = from_host.recv().await.unwrap();
            let data = &message["data"];
            if let Some(sdp) = data.get("sdp") {
                let offer: RTCSessionDescription = serde_json::from_value(sdp.clone()).unwrap();
                pc.set_remote_description(offer).await.unwrap();
            } else {
                host_candidates.push(data["candidate"].clone());
            }
        }
        let answer = pc.create_answer(None).await.unwrap();
        let mut gathered = pc.gathering_complete_promise().await;
        pc.set_local_description(answer.clone()).await.unwrap();
        let _ = gathered.recv().await;
        let mut viewer_candidates = Vec::new();
        while let Ok(candidate) = candidate_rx.try_recv() {
            viewer_candidates.push(candidate);
        }
        host.handle_signal("viewer", json!({ "sdp": answer })).await;

        // Primeiro, só endereços em que ninguém escuta, em todas as interfaces.
        let mut priority = 0u32;
        for candidate in &viewer_candidates {
            let fields: Vec<&str> = candidate.candidate.split_whitespace().collect();
            let (address, kind) = (fields[4], fields[7]);
            if kind == "host" && UdpSocket::bind((address, 0)).is_ok() {
                priority += 1;
                let text = format!(
                    "candidate:{priority} 1 udp {} {address} {} typ host",
                    2_130_706_000 + priority,
                    closed_port(address)
                );
                host.handle_signal(
                    "viewer",
                    json!({ "candidate": { "candidate": text, "sdpMid": "0", "sdpMLineIndex": 0 } }),
                )
                .await;
            }
        }
        assert!(priority > 0, "sem interface de rede para testar");
        tokio::time::sleep(Duration::from_millis(1500)).await;

        // Depois, os verdadeiros.
        for candidate in viewer_candidates {
            host.handle_signal("viewer", json!({ "candidate": candidate })).await;
        }
        for candidate in host_candidates {
            let _ = pc.add_ice_candidate(serde_json::from_value(candidate).unwrap()).await;
        }
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        while !(pc.connection_state() == RTCPeerConnectionState::Connected && host.connected() == 1)
        {
            tokio::select! {
                Some(message) = from_host.recv() => {
                    if let Some(candidate) = message["data"].get("candidate") {
                        let _ = pc.add_ice_candidate(serde_json::from_value(candidate.clone()).unwrap()).await;
                    }
                }
                _ = tick.tick() => {}
            }
        }
    };
    let result = timeout(Duration::from_secs(20), connected).await;
    host.close().await;
    pc.close().await.unwrap();
    assert!(result.is_ok(), "a conexão não foi estabelecida");
}
