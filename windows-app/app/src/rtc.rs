//! Uma conexão WebRTC por espectador, todas alimentadas pelas mesmas duas trilhas.

use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::Result;
use bytes::Bytes;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use webrtc::{
    api::{
        API, APIBuilder,
        interceptor_registry::{configure_nack, configure_rtcp_reports},
        media_engine::{MIME_TYPE_H264, MIME_TYPE_OPUS, MediaEngine},
    },
    ice_transport::{
        ice_candidate::RTCIceCandidateInit, ice_candidate_pair::RTCIceCandidatePair,
        ice_candidate_type::RTCIceCandidateType, ice_server::RTCIceServer,
    },
    interceptor::registry::Registry,
    media::Sample,
    peer_connection::{
        RTCPeerConnection, configuration::RTCConfiguration,
        peer_connection_state::RTCPeerConnectionState,
        sdp::session_description::RTCSessionDescription,
    },
    rtcp::{
        payload_feedbacks::{
            full_intra_request::FullIntraRequest, picture_loss_indication::PictureLossIndication,
            receiver_estimated_maximum_bitrate::ReceiverEstimatedMaximumBitrate,
        },
        receiver_report::ReceiverReport,
    },
    rtp::extension::{HeaderExtension, abs_send_time_extension::AbsSendTimeExtension},
    rtp_transceiver::{
        RTCPFeedback, RTCRtpTransceiverInit,
        rtp_codec::{
            RTCRtpCodecCapability, RTCRtpCodecParameters, RTCRtpHeaderExtensionCapability,
            RTPCodecType,
        },
        rtp_sender::RTCRtpSender,
        rtp_transceiver_direction::RTCRtpTransceiverDirection,
    },
    track::track_local::{TrackLocal, track_local_static_sample::TrackLocalStaticSample},
};

use crate::{
    bitrate::Feedback,
    server::{IceServer, Server},
};

const ICE_REUSE: Duration = Duration::from_secs(30 * 60);
/// Quanto vale uma resposta sem relay: o bastante para quem entra junto não esperar um
/// por um, e pouco, porque o relay pode voltar logo.
const ICE_RETRY: Duration = Duration::from_secs(10);

/// A última lista de servidores ICE.
#[derive(Default)]
struct IceCache(Option<(Instant, Vec<RTCIceServer>)>);

impl IceCache {
    fn get(&self, now: Instant) -> Option<Vec<RTCIceServer>> {
        let (at, servers) = self.0.as_ref()?;
        let relay = servers.iter().any(|s| s.urls.iter().any(|u| u.starts_with("turn:")));
        let lifetime = if relay { ICE_REUSE } else { ICE_RETRY };
        (now.saturating_duration_since(*at) < lifetime).then(|| servers.clone())
    }

    fn put(&mut self, now: Instant, servers: Vec<RTCIceServer>) {
        self.0 = Some((now, servers));
    }
}
/// Um navegador anuncia poucos relays; o limite só evita acumular sem fim.
const MAX_RELAYS: usize = 32;
/// Relatórios mais antigos que isso não contam.
const FEEDBACK_TTL: Duration = Duration::from_secs(5);
const OPUS_FMTP: &str =
    "minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1;maxaveragebitrate=160000";
/// Marca de envio em cada pacote. Sem ela a estimativa de banda do navegador erra feio.
const ABS_SEND_TIME: &str = "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time";
const H264_FMTP: &str = "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f";

#[derive(Default)]
struct Reports {
    /// Última estimativa de banda (REMB) deste navegador.
    estimate_kbps: Option<u32>,
    /// Estimativa que acabou de cair, ainda não tratada.
    backoff_kbps: Option<u32>,
    loss: Option<(f32, Instant)>,
}

impl Reports {
    /// A estimativa nunca passa muito do que o navegador recebe: com a tela parada ela é
    /// baixa sem haver problema, e sobe devagar. Só uma queda indica congestionamento.
    fn estimate(&mut self, kbps: u32) {
        if let Some(previous) = self.estimate_kbps
            && u64::from(kbps) * 10 < u64::from(previous) * 9
        {
            self.backoff_kbps = Some(self.backoff_kbps.map_or(kbps, |b| b.min(kbps)));
        }
        self.estimate_kbps = Some(kbps);
    }
}

struct Peer {
    /// Identifica esta tentativa, para ignorar trabalhos substituídos.
    generation: u64,
    pc: Option<Arc<RTCPeerConnection>>,
    /// Candidatos que chegaram antes da resposta.
    pending: Vec<RTCIceCandidateInit>,
    answered: bool,
    reports: Arc<Mutex<Reports>>,
    /// Relays que este espectador anunciou nesta tentativa.
    relays: HashSet<SocketAddr>,
}

impl Peer {
    /// Guarda o endereço de um candidato, se for de relay.
    fn note_candidate(&mut self, line: &str) {
        if self.relays.len() < MAX_RELAYS
            && let Some(address) = relay_address(line)
        {
            self.relays.insert(address);
        }
    }
}

/// O endereço de um candidato "relay", na linha enviada pela sala ou na do SDP.
fn relay_address(line: &str) -> Option<SocketAddr> {
    // candidate:<base> <componente> <protocolo> <prioridade> <endereço> <porta> typ <tipo>
    let fields: Vec<&str> = line.trim_start_matches("a=").split_ascii_whitespace().collect();
    if fields.get(6..8) != Some(&["typ", "relay"][..]) || !fields[0].starts_with("candidate:") {
        return None;
    }
    Some(SocketAddr::new(fields[4].parse().ok()?, fields[5].parse().ok()?))
}

/// Se o par ICE em uso passa por um relay TURN, de um lado ou do outro. Vale o par
/// escolhido: relays apenas oferecidos não contam.
fn through_relay(pair: &RTCIceCandidatePair, announced: &HashSet<SocketAddr>) -> bool {
    let relay = RTCIceCandidateType::Relay;
    if pair.local.typ == relay || pair.remote.typ == relay {
        return true;
    }
    // O pacote de um relay pode chegar antes do candidato dele. O par fica então com um
    // endereço "peer reflexive", igual ao anunciado depois.
    pair.remote.typ == RTCIceCandidateType::Prflx
        && pair
            .remote
            .address
            .parse()
            .is_ok_and(|ip| announced.contains(&SocketAddr::new(ip, pair.remote.port)))
}

/// Se alguma das rotas em uso passa por um relay.
fn any_through_relay<'a>(
    routes: impl IntoIterator<Item = &'a (RTCIceCandidatePair, HashSet<SocketAddr>)>,
) -> bool {
    routes.into_iter().any(|(pair, announced)| through_relay(pair, announced))
}

pub struct Host {
    api: API,
    video: Arc<TrackLocalStaticSample>,
    audio: Arc<TrackLocalStaticSample>,
    server: Server,
    room_id: String,
    room_token: String,
    outgoing: mpsc::UnboundedSender<Value>,
    peers: Mutex<HashMap<String, Peer>>,
    generations: AtomicU64,
    /// Relógio RTP do último quadro de vídeo enviado.
    video_clock: Mutex<Option<u64>>,
    ice: tokio::sync::Mutex<IceCache>,
    /// Ligado quando alguém precisa de um quadro completo.
    pub keyframe_wanted: Arc<AtomicBool>,
}

impl Host {
    pub fn new(
        server: Server,
        room_id: String,
        room_token: String,
        outgoing: mpsc::UnboundedSender<Value>,
        keyframe_wanted: Arc<AtomicBool>,
    ) -> Result<Arc<Self>> {
        let mut media = MediaEngine::default();
        media.register_codec(
            RTCRtpCodecParameters {
                capability: opus_capability(),
                payload_type: 111,
                ..Default::default()
            },
            RTPCodecType::Audio,
        )?;
        media.register_codec(
            RTCRtpCodecParameters {
                capability: h264_capability(),
                payload_type: 102,
                ..Default::default()
            },
            RTPCodecType::Video,
        )?;
        for kind in [RTPCodecType::Audio, RTPCodecType::Video] {
            media.register_header_extension(
                RTCRtpHeaderExtensionCapability { uri: ABS_SEND_TIME.to_owned() },
                kind,
                None,
            )?;
        }
        // Sem transport-cc de propósito: assim o navegador estima a banda e envia REMB.
        let registry = configure_rtcp_reports(configure_nack(Registry::new(), &mut media));
        let api =
            APIBuilder::new().with_media_engine(media).with_interceptor_registry(registry).build();

        let track = |capability, id: &str| {
            Arc::new(TrackLocalStaticSample::new(capability, id.to_owned(), "keep".to_owned()))
        };
        Ok(Arc::new(Self {
            api,
            video: track(h264_capability(), "video"),
            audio: track(opus_capability(), "audio"),
            server,
            room_id,
            room_token,
            outgoing,
            peers: Mutex::default(),
            generations: AtomicU64::new(0),
            video_clock: Mutex::new(None),
            ice: Default::default(),
            keyframe_wanted,
        }))
    }

    /// `time` é o instante da captura: os intervalos entre quadros variam.
    pub async fn send_video(&self, data: Vec<u8>, time: Duration) {
        let advance = {
            let ticks = (time.as_micros() * 9 / 100) as u64;
            let mut clock = self.video_clock.lock().unwrap_or_else(|e| e.into_inner());
            let advance = clock.map_or(0, |last| ticks.saturating_sub(last));
            *clock = Some(clock.map_or(ticks, |last| last.max(ticks)));
            advance
        };
        // O empacotador só avança o relógio depois de cada amostra. Uma amostra vazia, que
        // não gera pacote, leva o relógio até o instante deste quadro.
        if advance > 0 {
            send(&self.video, Vec::new(), video_span(advance)).await;
        }
        send(&self.video, data, Duration::ZERO).await;
    }

    pub async fn send_audio(&self, data: Vec<u8>, duration: Duration) {
        send(&self.audio, data, duration).await;
    }

    /// Cria (ou recria) a conexão de um espectador e envia a oferta.
    pub fn offer_to(self: &Arc<Self>, viewer: String) {
        let generation = self.generations.fetch_add(1, Ordering::Relaxed) + 1;
        let previous = self.lock().insert(
            viewer.clone(),
            Peer {
                generation,
                pc: None,
                pending: Vec::new(),
                answered: false,
                reports: Arc::default(),
                relays: HashSet::new(),
            },
        );
        close_later(previous.and_then(|p| p.pc));
        let host = self.clone();
        tokio::spawn(async move {
            if let Err(error) = host.connect(&viewer, generation).await {
                log::warn!("não foi possível conectar um espectador: {error:#}");
                host.remove_if(&viewer, generation);
            }
        });
    }

    /// Refaz as conexões que não chegaram a ficar prontas e descarta quem saiu.
    pub fn sync(self: &Arc<Self>, present: &[String]) {
        let gone: Vec<String> =
            self.lock().keys().filter(|id| !present.contains(id)).cloned().collect();
        for id in gone {
            self.remove(&id);
        }
        for id in present {
            let connected = self.lock().get(id).is_some_and(|peer| {
                peer.pc
                    .as_ref()
                    .is_some_and(|pc| pc.connection_state() == RTCPeerConnectionState::Connected)
            });
            if !connected {
                self.offer_to(id.clone());
            }
        }
    }

    async fn connect(self: &Arc<Self>, viewer: &str, generation: u64) -> Result<()> {
        let configuration =
            RTCConfiguration { ice_servers: self.ice_servers().await, ..Default::default() };
        let pc = Arc::new(self.api.new_peer_connection(configuration).await?);
        let reports = {
            let mut peers = self.lock();
            match peers.get_mut(viewer).filter(|p| p.generation == generation) {
                Some(peer) => {
                    peer.pc = Some(pc.clone());
                    Some(peer.reports.clone())
                }
                None => None,
            }
        };
        let Some(reports) = reports else {
            pc.close().await?;
            return Ok(());
        };

        for track in [&self.video, &self.audio] {
            let transceiver = pc
                .add_transceiver_from_track(
                    track.clone() as Arc<dyn TrackLocal + Send + Sync>,
                    Some(RTCRtpTransceiverInit {
                        direction: RTCRtpTransceiverDirection::Sendonly,
                        send_encodings: Vec::new(),
                    }),
                )
                .await?;
            let sender = transceiver.sender().await;
            tokio::spawn(read_feedback(sender, reports.clone(), self.keyframe_wanted.clone()));
        }

        // Fracos: a conexão guarda estes callbacks e não pode manter o host (nem a si mesma) viva.
        let weak = Arc::downgrade(self);
        let id = viewer.to_owned();
        pc.on_ice_candidate(Box::new(move |candidate| {
            if let (Some(host), Some(candidate)) = (weak.upgrade(), candidate) {
                match candidate.to_json() {
                    Ok(init) => host.signal(&id, json!({ "candidate": init })),
                    Err(error) => log::warn!("candidato ICE inválido: {error}"),
                }
            }
            Box::pin(async {})
        }));
        let weak = Arc::downgrade(self);
        let id = viewer.to_owned();
        pc.on_peer_connection_state_change(Box::new(move |state| {
            if let Some(host) = weak.upgrade() {
                log::info!("espectador {id}: {state}");
                match state {
                    RTCPeerConnectionState::Connected => {
                        host.keyframe_wanted.store(true, Ordering::Release);
                    }
                    RTCPeerConnectionState::Failed => host.remove_if(&id, generation),
                    _ => {}
                }
            }
            Box::pin(async {})
        }));

        let offer = pc.create_offer(None).await?;
        pc.set_local_description(offer.clone()).await?;
        if self.is_current(viewer, generation) {
            self.signal(viewer, json!({ "sdp": offer }));
        }
        Ok(())
    }

    /// Resposta ou candidato vindos de um espectador.
    pub async fn handle_signal(&self, viewer: &str, data: Value) {
        if let Some(sdp) = data.get("sdp") {
            let Ok(answer) = serde_json::from_value::<RTCSessionDescription>(sdp.clone()) else {
                log::warn!("resposta SDP inválida");
                return;
            };
            let pc = self.lock().get_mut(viewer).and_then(|peer| {
                // Sem trickle, os candidatos vêm na própria resposta.
                answer.sdp.lines().for_each(|line| peer.note_candidate(line));
                peer.pc.clone()
            });
            let Some(pc) = pc else {
                return;
            };
            if let Err(error) = pc.set_remote_description(answer).await {
                log::warn!("resposta recusada: {error}");
                return;
            }
            let pending = match self.lock().get_mut(viewer) {
                Some(peer) => {
                    peer.answered = true;
                    std::mem::take(&mut peer.pending)
                }
                None => return,
            };
            for candidate in pending {
                add_candidate(&pc, candidate).await;
            }
        } else if let Some(candidate) = data.get("candidate") {
            let Ok(candidate) = serde_json::from_value::<RTCIceCandidateInit>(candidate.clone())
            else {
                return;
            };
            // Só há transporte por UDP. O Firefox também anuncia endereços TCP (porta 9),
            // que seriam tentados à toa.
            if !is_udp(&candidate.candidate) {
                return;
            }
            let ready = self.lock().get_mut(viewer).and_then(|peer| {
                peer.note_candidate(&candidate.candidate);
                if peer.answered {
                    return peer.pc.clone().map(|pc| (pc, candidate));
                }
                if peer.pending.len() < 100 {
                    peer.pending.push(candidate);
                }
                None
            });
            if let Some((pc, candidate)) = ready {
                add_candidate(&pc, candidate).await;
            }
        }
    }

    pub fn remove(&self, viewer: &str) {
        let removed = self.lock().remove(viewer);
        close_later(removed.and_then(|p| p.pc));
    }

    /// Remove o espectador só se a tentativa `generation` ainda for a atual. Conferir e
    /// remover sob a mesma trava: entre duas, uma tentativa nova pode entrar no lugar.
    fn remove_if(&self, viewer: &str, generation: u64) {
        let removed = {
            let mut peers = self.lock();
            if peers.get(viewer).is_some_and(|peer| peer.generation == generation) {
                peers.remove(viewer)
            } else {
                None
            }
        };
        close_later(removed.and_then(|peer| peer.pc));
    }

    pub async fn close(&self) {
        let peers: Vec<Peer> = self.lock().drain().map(|(_, peer)| peer).collect();
        for peer in peers {
            if let Some(pc) = peer.pc {
                let _ = tokio::time::timeout(Duration::from_secs(2), pc.close()).await;
            }
        }
    }

    pub fn connected(&self) -> u32 {
        self.lock()
            .values()
            .filter(|p| {
                p.pc.as_ref()
                    .is_some_and(|pc| pc.connection_state() == RTCPeerConnectionState::Connected)
            })
            .count() as u32
    }

    /// Se algum espectador conectado recebe o vídeo por um relay TURN. As rotas são lidas
    /// de novo a cada chamada, para acompanhar mudanças, reconexões e saídas.
    pub async fn relayed(&self) -> bool {
        let connected: Vec<(Arc<RTCPeerConnection>, HashSet<SocketAddr>)> = self
            .lock()
            .values()
            .filter_map(|peer| {
                let pc = peer
                    .pc
                    .as_ref()
                    .filter(|pc| pc.connection_state() == RTCPeerConnectionState::Connected)?;
                Some((pc.clone(), peer.relays.clone()))
            })
            .collect();
        let mut routes = Vec::with_capacity(connected.len());
        for (pc, announced) in connected {
            let transport = pc.dtls_transport();
            if let Some(pair) = transport.ice_transport().get_selected_candidate_pair().await {
                routes.push((pair, announced));
            }
        }
        any_through_relay(&routes)
    }

    /// Resumo dos relatórios de todos os espectadores. Consome os avisos de congestionamento.
    pub fn feedback(&self) -> Feedback {
        let peers = self.lock();
        let mut feedback = Feedback { viewers: peers.len() as u32, ..Default::default() };
        for peer in peers.values() {
            let mut reports = peer.reports.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(kbps) = reports.backoff_kbps.take() {
                feedback.backoff_kbps =
                    Some(feedback.backoff_kbps.map_or(kbps, |current| current.min(kbps)));
            }
            if let Some((loss, at)) = reports.loss
                && at.elapsed() < FEEDBACK_TTL
            {
                feedback.loss = feedback.loss.max(loss);
            }
        }
        feedback
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Peer>> {
        self.peers.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_current(&self, viewer: &str, generation: u64) -> bool {
        self.lock().get(viewer).is_some_and(|p| p.generation == generation)
    }

    fn signal(&self, viewer: &str, data: Value) {
        let _ = self.outgoing.send(json!({ "type": "signal", "to": viewer, "data": data }));
    }

    async fn ice_servers(&self) -> Vec<RTCIceServer> {
        // Travada durante a consulta: quem chega junto espera a mesma resposta.
        let mut cache = self.ice.lock().await;
        if let Some(servers) = cache.get(Instant::now()) {
            return servers;
        }
        let (server, room) = (self.server.clone(), self.room_id.clone());
        let token = self.room_token.clone();
        let fetched = tokio::task::spawn_blocking(move || server.ice_servers(&room, &token)).await;
        let servers = match fetched {
            Ok(Ok(list)) => usable_ice_servers(list),
            other => {
                log::warn!("sem lista de servidores ICE: {other:?}");
                vec![RTCIceServer {
                    urls: vec!["stun:stun.cloudflare.com:3478".to_owned()],
                    ..Default::default()
                }]
            }
        };
        cache.put(Instant::now(), servers.clone());
        servers
    }
}

/// Duração que o empacotador converte exatamente em `ticks` de 90 kHz (ele trunca).
fn video_span(ticks: u64) -> Duration {
    Duration::from_secs_f64((ticks.min(u64::from(u32::MAX / 2)) as f64 + 0.5) / 90_000.0)
}

async fn send(track: &TrackLocalStaticSample, data: Vec<u8>, duration: Duration) {
    let sample = Sample { data: Bytes::from(data), duration, ..Default::default() };
    let sent_at = HeaderExtension::AbsSendTime(AbsSendTimeExtension::new(SystemTime::now()));
    if let Err(error) = track.write_sample_with_extensions(&sample, &[sent_at]).await {
        log::debug!("mídia não enviada: {error}");
    }
}

/// A pilha ICE usada aqui fala STUN e TURN sobre UDP. Espectadores em redes fechadas
/// ainda usam TURN por TCP do lado deles.
fn usable_ice_servers(list: Vec<IceServer>) -> Vec<RTCIceServer> {
    list.into_iter()
        .filter_map(|server| {
            let username = server.username.unwrap_or_default();
            let credential = server.credential.unwrap_or_default();
            let has_login = !username.is_empty() && !credential.is_empty();
            let urls: Vec<String> = server
                .urls
                .into_iter()
                .filter(|url| {
                    if url.starts_with("stun:") {
                        true
                    } else {
                        has_login
                            && url.starts_with("turn:")
                            && !url.contains("transport=tcp")
                            && !url.contains(":53?")
                            && !url.ends_with(":53")
                    }
                })
                .collect();
            (!urls.is_empty()).then_some(RTCIceServer { urls, username, credential })
        })
        .collect()
}

/// O terceiro campo de um candidato é o protocolo.
fn is_udp(candidate: &str) -> bool {
    candidate.split_whitespace().nth(2).is_none_or(|protocol| protocol.eq_ignore_ascii_case("udp"))
}

async fn add_candidate(pc: &RTCPeerConnection, candidate: RTCIceCandidateInit) {
    // Um candidato vazio apenas marca o fim da lista.
    if candidate.candidate.is_empty() {
        return;
    }
    if let Err(error) = pc.add_ice_candidate(candidate).await {
        log::debug!("candidato ignorado: {error}");
    }
}

fn close_later(pc: Option<Arc<RTCPeerConnection>>) {
    if let Some(pc) = pc {
        tokio::spawn(async move {
            let _ = pc.close().await;
        });
    }
}

/// Lê o RTCP de um envio até a conexão fechar.
async fn read_feedback(
    sender: Arc<RTCRtpSender>,
    reports: Arc<Mutex<Reports>>,
    keyframe_wanted: Arc<AtomicBool>,
) {
    while let Ok((packets, _)) = sender.read_rtcp().await {
        for packet in packets {
            let packet = packet.as_any();
            if packet.is::<PictureLossIndication>() || packet.is::<FullIntraRequest>() {
                keyframe_wanted.store(true, Ordering::Release);
            }
            let mut reports = reports.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(remb) = packet.downcast_ref::<ReceiverEstimatedMaximumBitrate>() {
                reports.estimate((remb.bitrate / 1000.0) as u32);
            } else if let Some(report) = packet.downcast_ref::<ReceiverReport>()
                && let Some(worst) = report.reports.iter().map(|r| r.fraction_lost).max()
            {
                // Áudio e vídeo chegam em relatórios separados: guarda o pior recente.
                let loss = f32::from(worst) / 256.0;
                let keep = reports
                    .loss
                    .is_some_and(|(old, at)| old > loss && at.elapsed() < Duration::from_secs(2));
                if !keep {
                    reports.loss = Some((loss, Instant::now()));
                }
            }
        }
    }
}

fn opus_capability() -> RTCRtpCodecCapability {
    RTCRtpCodecCapability {
        mime_type: MIME_TYPE_OPUS.to_owned(),
        clock_rate: 48_000,
        channels: 2,
        sdp_fmtp_line: OPUS_FMTP.to_owned(),
        rtcp_feedback: Vec::new(),
    }
}

fn h264_capability() -> RTCRtpCodecCapability {
    let feedback = |typ: &str, parameter: &str| RTCPFeedback {
        typ: typ.to_owned(),
        parameter: parameter.to_owned(),
    };
    RTCRtpCodecCapability {
        mime_type: MIME_TYPE_H264.to_owned(),
        clock_rate: 90_000,
        channels: 0,
        sdp_fmtp_line: H264_FMTP.to_owned(),
        // `nack` e `nack pli` são acrescentados por `configure_nack`.
        rtcp_feedback: vec![feedback("goog-remb", ""), feedback("ccm", "fir")],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_without_a_relay_is_reused_only_briefly() {
        let server =
            |url: &str| vec![RTCIceServer { urls: vec![url.to_owned()], ..Default::default() }];
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let mut cache = IceCache::default();
        assert!(cache.get(start).is_none());

        cache.put(start, server("stun:stun.example:3478"));
        // Quem entra logo em seguida não espera outra consulta.
        assert!(cache.get(after(9)).is_some());
        assert!(cache.get(after(10)).is_none());

        cache.put(start, server("turn:relay.example:3478"));
        assert!(cache.get(after(29 * 60)).is_some());
        assert!(cache.get(after(30 * 60)).is_none());
    }
    use webrtc::ice_transport::ice_candidate::RTCIceCandidate;

    type Route = (RTCIceCandidatePair, HashSet<SocketAddr>);

    #[tokio::test]
    async fn offers_h264_and_stereo_opus_with_bandwidth_feedback() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        // Porta fechada: a busca de ICE falha rápido e cai no STUN padrão.
        let server = Server::new("http://127.0.0.1:9").unwrap();
        let host = Host::new(server, "room01".into(), String::new(), tx, Arc::default()).unwrap();
        host.offer_to("viewer".into());
        let sdp = loop {
            let message = tokio::time::timeout(Duration::from_secs(15), rx.recv())
                .await
                .expect("oferta")
                .unwrap();
            if let Some(sdp) = message["data"]["sdp"]["sdp"].as_str() {
                assert_eq!(message["to"], "viewer");
                assert_eq!(message["data"]["sdp"]["type"], "offer");
                break sdp.to_owned();
            }
        };
        assert!(sdp.contains("profile-level-id=42e01f"));
        assert!(sdp.contains("sprop-stereo=1"));
        assert!(sdp.contains("goog-remb"));
        assert!(sdp.contains("abs-send-time"));
        assert!(sdp.contains("nack pli"));
        assert!(!sdp.contains("transport-cc"));
        assert_eq!(sdp.matches("a=sendonly").count(), 2);
        assert_eq!(sdp.matches("a=msid:keep ").count(), 2);
        host.close().await;
        assert_eq!(host.connected(), 0);
    }

    #[test]
    fn an_old_attempt_never_removes_the_one_that_replaced_it() {
        let (outgoing, _incoming) = mpsc::unbounded_channel();
        let server = Server::new("http://localhost:1").unwrap();
        let host =
            Host::new(server, "room01".into(), String::new(), outgoing, Arc::default()).unwrap();
        let peer = |generation| Peer {
            generation,
            pc: None,
            pending: Vec::new(),
            answered: false,
            reports: Arc::default(),
            relays: HashSet::new(),
        };
        // Duas threads largam juntas: uma desiste da tentativa 1, a outra a substitui.
        const ROUNDS: usize = 500_000;
        let start = std::sync::Barrier::new(2);
        let done = std::sync::Barrier::new(2);
        let lost = std::thread::scope(|scope| {
            scope.spawn(|| {
                for _ in 0..ROUNDS {
                    start.wait();
                    host.remove_if("viewer", 1);
                    done.wait();
                }
            });
            let mut lost = 0;
            for _ in 0..ROUNDS {
                host.lock().insert("viewer".into(), peer(1));
                start.wait();
                host.lock().insert("viewer".into(), peer(2));
                done.wait();
                lost += usize::from(!host.is_current("viewer", 2));
            }
            lost
        });
        assert_eq!(lost, 0, "a conexão nova foi removida {lost} vezes");
    }

    /// Um par em uso, com o tipo de cada lado; o remoto fica em 203.0.113.9:5000.
    fn route(local: RTCIceCandidateType, remote: RTCIceCandidateType) -> Route {
        let local = RTCIceCandidate { typ: local, ..Default::default() };
        let remote = RTCIceCandidate {
            typ: remote,
            address: "203.0.113.9".to_owned(),
            port: 5000,
            ..Default::default()
        };
        (RTCIceCandidatePair::new(local, remote), HashSet::new())
    }

    const HOST: RTCIceCandidateType = RTCIceCandidateType::Host;
    const SRFLX: RTCIceCandidateType = RTCIceCandidateType::Srflx;
    const PRFLX: RTCIceCandidateType = RTCIceCandidateType::Prflx;
    const RELAY: RTCIceCandidateType = RTCIceCandidateType::Relay;

    #[test]
    fn direct_routes_are_not_relayed() {
        assert!(!any_through_relay(&[]));
        for (local, remote) in [(HOST, HOST), (HOST, SRFLX), (SRFLX, PRFLX), (HOST, PRFLX)] {
            assert!(!any_through_relay(&[route(local, remote)]), "{local} {remote}");
        }
    }

    #[test]
    fn a_relay_on_either_side_counts() {
        assert!(any_through_relay(&[route(RELAY, SRFLX)]), "relay local");
        assert!(any_through_relay(&[route(HOST, RELAY)]), "relay remoto");
        assert!(any_through_relay(&[route(RELAY, RELAY)]));
    }

    #[test]
    fn an_offered_relay_counts_only_when_it_is_the_one_in_use() {
        let (pair, mut announced) = route(HOST, PRFLX);
        announced.insert("203.0.113.9:6000".parse().unwrap());
        assert!(!through_relay(&pair, &announced), "relay anunciado, mas não usado");
        announced.insert("203.0.113.9:5000".parse().unwrap());
        assert!(through_relay(&pair, &announced), "o pacote chegou antes do candidato");
        // Um par direto no mesmo endereço não vira relay.
        let (direct, _) = route(HOST, SRFLX);
        assert!(!through_relay(&direct, &announced));
    }

    #[test]
    fn one_relayed_viewer_among_many_counts_until_it_leaves_or_changes_route() {
        let mut routes = vec![route(HOST, SRFLX), route(HOST, RELAY), route(HOST, HOST)];
        assert!(any_through_relay(&routes), "espectadores mistos");
        let relayed = routes.remove(1);
        assert!(!any_through_relay(&routes), "o último pelo relay saiu");
        routes.push(relayed);
        assert!(any_through_relay(&routes), "voltou");
        routes[2] = route(HOST, SRFLX);
        assert!(!any_through_relay(&routes), "mudou para a rota direta");
        routes[0] = route(RELAY, HOST);
        assert!(any_through_relay(&routes), "mudou para o relay");
    }

    #[test]
    fn reads_relay_addresses_from_candidate_lines() {
        let line = "candidate:3 1 udp 41885439 104.30.1.9 50000 typ relay raddr 0.0.0.0 rport 0";
        let expected = Some("104.30.1.9:50000".parse().unwrap());
        assert_eq!(relay_address(line), expected);
        assert_eq!(relay_address(&format!("a={line}")), expected);
        assert_eq!(relay_address(&line.replace("relay", "srflx")), None);
        assert_eq!(relay_address(&line.replace("104.30.1.9", "abc.local")), None);
        for other in ["", "a=ice-ufrag:abc", "a=x 1 udp 1 1.2.3.4 5 typ relay"] {
            assert_eq!(relay_address(other), None, "{other}");
        }
    }

    #[test]
    fn ignores_tcp_candidates_but_not_the_end_marker() {
        assert!(is_udp("candidate:0 1 UDP 2122252543 a.local 61401 typ host"));
        assert!(!is_udp("candidate:3 1 TCP 2105524479 a.local 9 typ host tcptype active"));
        assert!(is_udp(""));
    }

    #[test]
    fn video_spans_convert_back_to_exact_ticks() {
        for ticks in (1..20_000).chain([90_000, 1_350_007, 90_000 * 3600]) {
            let converted = (video_span(ticks).as_secs_f64() * 90_000.0) as u32;
            assert_eq!(u64::from(converted), ticks);
        }
    }

    #[test]
    fn only_a_falling_estimate_signals_congestion() {
        let mut reports = Reports::default();
        for kbps in [137, 147, 400, 390] {
            reports.estimate(kbps);
        }
        assert_eq!(reports.backoff_kbps, None);
        reports.estimate(300);
        reports.estimate(320);
        assert_eq!(reports.backoff_kbps, Some(300));
    }

    #[test]
    fn keeps_only_udp_relays_with_credentials() {
        let servers = usable_ice_servers(vec![
            IceServer { urls: vec!["stun:a:3478".into()], username: None, credential: None },
            IceServer {
                urls: vec![
                    "turn:a:3478?transport=udp".into(),
                    "turn:a:3478?transport=tcp".into(),
                    "turns:a:5349?transport=tcp".into(),
                    "turn:a:53?transport=udp".into(),
                ],
                username: Some("u".into()),
                credential: Some("c".into()),
            },
            IceServer { urls: vec!["turn:b".into()], username: None, credential: None },
        ]);
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[1].urls, ["turn:a:3478?transport=udp"]);
    }
}
