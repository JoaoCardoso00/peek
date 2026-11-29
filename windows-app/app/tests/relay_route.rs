//! O teto de bitrate depende de saber, em conexões de verdade, se alguém recebe por um
//! relay. Um servidor TURN local faz o papel do da Cloudflare.

use std::{
    io::{Read, Write},
    net::{IpAddr, SocketAddr, TcpListener, UdpSocket},
    sync::Arc,
    time::Duration,
};

use keep::{rtc::Host, server::Server};
use serde_json::{Value, json};
use tokio::{sync::mpsc, time::timeout};
use webrtc::{
    api::{APIBuilder, media_engine::MediaEngine},
    ice_transport::{ice_candidate::RTCIceCandidateInit, ice_server::RTCIceServer},
    peer_connection::{
        RTCPeerConnection, configuration::RTCConfiguration,
        peer_connection_state::RTCPeerConnectionState,
        policy::ice_transport_policy::RTCIceTransportPolicy,
        sdp::session_description::RTCSessionDescription,
    },
    turn::{
        auth::{AuthHandler, generate_auth_key},
        relay::relay_static::RelayAddressGeneratorStatic,
        server::{
            Server as Turn,
            config::{ConnConfig, ServerConfig},
        },
    },
    util::vnet::net::Net,
};

const USER: &str = "keep";
const REALM: &str = "keep.test";

struct Auth;

impl AuthHandler for Auth {
    fn auth_handle(
        &self,
        username: &str,
        realm: &str,
        _: SocketAddr,
    ) -> Result<Vec<u8>, webrtc::turn::Error> {
        Ok(generate_auth_key(username, realm, USER))
    }
}

/// O endereço desta máquina na rede. Conectar um soquete UDP não envia nada.
fn local_ip() -> IpAddr {
    let socket = UdpSocket::bind("0.0.0.0:0").unwrap();
    socket.connect("192.0.2.1:9").unwrap();
    socket.local_addr().unwrap().ip()
}

async fn turn_server(ip: IpAddr) -> (Turn, String) {
    let socket = Arc::new(tokio::net::UdpSocket::bind((ip, 0)).await.unwrap());
    let url = format!("turn:{}?transport=udp", socket.local_addr().unwrap());
    let server = Turn::new(ServerConfig {
        conn_configs: vec![ConnConfig {
            conn: socket,
            relay_addr_generator: Box::new(RelayAddressGeneratorStatic {
                relay_address: ip,
                address: ip.to_string(),
                net: Arc::new(Net::new(None)),
            }),
        }],
        realm: REALM.to_owned(),
        auth_handler: Arc::new(Auth),
        channel_bind_timeout: Duration::from_secs(0),
        alloc_close_notify: None,
    })
    .await
    .unwrap();
    (server, url)
}

/// Um servidor Keep que só sabe entregar o TURN local.
fn keep_server(turn: String) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 2048]);
            let body = json!({
                "iceServers": [{ "urls": [turn], "username": USER, "credential": USER }]
            })
            .to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Server::new(&format!("http://{address}")).unwrap()
}

/// Conecta um espectador ao host, direto ou obrigado a passar pelo TURN.
async fn join(
    host: &Arc<Host>,
    from_host: &mut mpsc::UnboundedReceiver<Value>,
    id: &str,
    turn: Option<&str>,
) -> Arc<RTCPeerConnection> {
    let mut media = MediaEngine::default();
    media.register_default_codecs().unwrap();
    let api = APIBuilder::new().with_media_engine(media).build();
    let configuration = match turn {
        Some(url) => RTCConfiguration {
            ice_servers: vec![RTCIceServer {
                urls: vec![url.to_owned()],
                username: USER.to_owned(),
                credential: USER.to_owned(),
            }],
            ice_transport_policy: RTCIceTransportPolicy::Relay,
            ..Default::default()
        },
        None => RTCConfiguration::default(),
    };
    let pc = Arc::new(api.new_peer_connection(configuration).await.unwrap());
    let (candidates, mut own) = mpsc::unbounded_channel::<RTCIceCandidateInit>();
    pc.on_ice_candidate(Box::new(move |candidate| {
        if let Some(candidate) = candidate {
            let _ = candidates.send(candidate.to_json().unwrap());
        }
        Box::pin(async {})
    }));

    let before = host.connected();
    host.offer_to(id.to_owned());
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    let mut early = Vec::new();
    while !(pc.connection_state() == RTCPeerConnectionState::Connected
        && host.connected() == before + 1)
    {
        tokio::select! {
            Some(message) = from_host.recv() => {
                if message["to"] != id {
                    continue;
                }
                let data = &message["data"];
                if let Some(sdp) = data.get("sdp") {
                    let offer: RTCSessionDescription = serde_json::from_value(sdp.clone()).unwrap();
                    pc.set_remote_description(offer).await.unwrap();
                    for candidate in early.drain(..) {
                        let _ = pc.add_ice_candidate(candidate).await;
                    }
                    let answer = pc.create_answer(None).await.unwrap();
                    pc.set_local_description(answer.clone()).await.unwrap();
                    host.handle_signal(id, json!({ "sdp": answer })).await;
                } else if let Some(candidate) = data.get("candidate") {
                    let candidate = serde_json::from_value(candidate.clone()).unwrap();
                    if pc.remote_description().await.is_some() {
                        let _ = pc.add_ice_candidate(candidate).await;
                    } else {
                        early.push(candidate);
                    }
                }
            }
            Some(candidate) = own.recv() => {
                host.handle_signal(id, json!({ "candidate": candidate })).await;
            }
            _ = tick.tick() => {}
        }
    }
    pc
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sees_a_relayed_viewer_while_it_is_watching() {
    let (turn, url) = turn_server(local_ip()).await;
    let (to_room, mut from_host) = mpsc::unbounded_channel::<Value>();
    let host = Host::new(
        keep_server(url.clone()),
        "room01".into(),
        String::new(),
        to_room,
        Arc::default(),
    )
    .unwrap();

    let steps = async {
        assert!(!host.relayed().await, "sem ninguém");
        let direct = join(&host, &mut from_host, "direct", None).await;
        assert!(!host.relayed().await, "o TURN estar disponível não basta");
        let relayed = join(&host, &mut from_host, "relayed", Some(&url)).await;
        assert!(host.relayed().await, "um dos dois passa pelo TURN");
        host.remove("relayed");
        assert!(!host.relayed().await, "quem passava pelo TURN saiu");
        assert_eq!(host.connected(), 1);
        (direct, relayed)
    };
    let (direct, relayed) =
        timeout(Duration::from_secs(40), steps).await.expect("as conexões não ficaram prontas");

    host.close().await;
    direct.close().await.unwrap();
    relayed.close().await.unwrap();
    turn.close().await.unwrap();
}
