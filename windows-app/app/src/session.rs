//! Uma transmissão: junta captura, sala e espectadores.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use tokio::{
    runtime::Runtime,
    sync::{mpsc, watch},
};

use crate::{
    audio::{
        FRAME_DURATION,
        engine::{AudioEngine, SharedSelection},
        opus::OpusEncoder,
    },
    bitrate::{Controller, Feedback, FrameRate, RELAY_CEILING_KBPS},
    rtc::Host,
    server::{Room, Server},
    signal::{self, Event, Frame, Hello},
    video::{
        pipeline::{VideoControl, VideoFrame, VideoPipeline, VideoSettings, VideoStatus},
        sources::SourceId,
    },
};

/// Quadros prontos que podem esperar pela rede.
const VIDEO_QUEUE: usize = 4;
const AUDIO_QUEUE: usize = 25;

pub struct Options {
    pub server: Server,
    pub video: VideoSettings,
    pub source: SourceId,
    pub max_bitrate_kbps: u32,
    pub audio: SharedSelection,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Phase {
    #[default]
    Connecting,
    Live,
    Reconnecting,
    /// Terminou sozinha; o texto diz o motivo.
    Ended(String),
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub phase: Phase,
    pub viewers: Vec<String>,
    pub connected: u32,
    pub bitrate_kbps: u32,
    pub video: VideoStatus,
    pub audio_level: f32,
    pub audio_problem: Option<String>,
}

pub struct Session {
    /// Link para compartilhar, com a marca desta transmissão.
    pub link: String,
    /// Início, em segundos desde 1970.
    pub started: u64,
    video: Arc<VideoControl>,
    status: Arc<Mutex<Status>>,
    stop: watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
    runtime: Option<Runtime>,
}

impl Session {
    /// Prepara captura e encoder e só então pede a sala (o que publica o aviso no Discord).
    /// Bloqueia: chame fora da thread da interface.
    pub fn start(options: Options, open_room: impl FnOnce() -> Result<Room>) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("keep-net")
            .enable_all()
            .build()?;

        let (video_tx, video_rx) = mpsc::channel::<VideoFrame>(VIDEO_QUEUE);
        let (audio_tx, audio_rx) = mpsc::channel::<Vec<u8>>(AUDIO_QUEUE);
        let video = VideoPipeline::start(
            options.video,
            options.source,
            Controller::new(options.max_bitrate_kbps).update(Default::default()),
            move |frame| video_tx.try_send(frame).is_ok(),
        )
        .context("não foi possível iniciar o vídeo")?;
        let mut opus = OpusEncoder::new()?;
        let audio =
            AudioEngine::start(options.audio.clone(), move |samples| match opus.encode(samples) {
                Ok(packet) => {
                    let _ = audio_tx.try_send(packet);
                }
                Err(error) => log::warn!("{error:#}"),
            })?;

        let room = open_room()?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let session = base36(now.as_millis());
        let link = format!("{}?v={session}", room.room_url);

        let status = Arc::new(Mutex::new(Status::default()));
        let (stop, stopping) = watch::channel(false);
        let control = video.control.clone();
        let (signal_tx, signal_rx) = mpsc::unbounded_channel();
        let host = Host::new(
            options.server.clone(),
            room.room_id.clone(),
            room.token.clone(),
            signal_tx,
            control.keyframe_wanted.clone(),
        )?;
        let driver = Driver {
            host,
            video,
            audio,
            status: status.clone(),
            controller: Controller::new(options.max_bitrate_kbps),
            frame_rate: FrameRate::default(),
            relayed: false,
        };
        let url = options.server.host_socket_url(&room.room_id);
        let hello = Hello { token: room.token.clone(), name: room.host_name.clone(), session };
        let task = runtime.spawn(driver.run(url, hello, signal_rx, video_rx, audio_rx, stopping));

        Ok(Self {
            link,
            started: now.as_secs(),
            video: control,
            status,
            stop,
            task: Some(task),
            runtime: Some(runtime),
        })
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Só a fase, sem copiar o resto do estado.
    pub fn phase(&self) -> Phase {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).phase.clone()
    }

    /// Só o aviso sobre a imagem, sem copiar o resto do estado.
    pub fn video_notice(&self) -> Option<&'static str> {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).video.notice
    }

    /// Só o problema do som, pelo mesmo motivo.
    pub fn audio_problem(&self) -> Option<String> {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).audio_problem.clone()
    }

    /// Quantas trocas de fonte ou formato falharam.
    pub fn rejected_switches(&self) -> u32 {
        self.video.rejected_switches()
    }

    /// A fonte e o formato que o vídeo está pedindo.
    pub fn video_choice(&self) -> (SourceId, bool) {
        self.video.requested()
    }

    /// Liga ou desliga a imagem esticada sem derrubar ninguém.
    pub fn set_stretch(&self, stretch: bool) {
        self.video.set_stretch(stretch);
    }

    /// Troca a tela ou janela sem derrubar ninguém.
    pub fn set_source(&self, source: SourceId) {
        self.video.set_source(source);
    }
}

/// Encerrar é largar a sessão. Espera a sala ser avisada.
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        if let (Some(runtime), Some(task)) = (self.runtime.take(), self.task.take()) {
            let _ = runtime
                .block_on(async { tokio::time::timeout(Duration::from_secs(8), task).await });
            runtime.shutdown_timeout(Duration::from_secs(1));
        }
    }
}

struct Driver {
    host: Arc<Host>,
    video: VideoPipeline,
    audio: AudioEngine,
    status: Arc<Mutex<Status>>,
    controller: Controller,
    frame_rate: FrameRate,
    /// Na última leitura, alguém recebia por um relay.
    relayed: bool,
}

impl Driver {
    async fn run(
        mut self,
        url: String,
        hello: Hello,
        signal_rx: mpsc::UnboundedReceiver<serde_json::Value>,
        mut video_rx: mpsc::Receiver<VideoFrame>,
        mut audio_rx: mpsc::Receiver<Vec<u8>>,
        mut stopping: watch::Receiver<bool>,
    ) {
        // A sinalização envia o que o host manda; fechar este canal encerra a sala.
        let (to_room, room_rx) = mpsc::unbounded_channel();
        let (event_tx, mut events) = mpsc::unbounded_channel();
        let socket = tokio::spawn(signal::run(url, hello, room_rx, event_tx));
        let forward = tokio::spawn(forward(signal_rx, to_room));

        // Mídia em tarefas próprias, para nada atrasar o envio.
        let video_task = {
            let host = self.host.clone();
            tokio::spawn(async move {
                while let Some(frame) = video_rx.recv().await {
                    host.send_video(frame.data, frame.time).await;
                }
            })
        };
        let audio_task = {
            let host = self.host.clone();
            tokio::spawn(async move {
                while let Some(packet) = audio_rx.recv().await {
                    host.send_audio(packet, FRAME_DURATION).await;
                }
            })
        };

        let started = Instant::now();
        let mut second = tokio::time::interval(Duration::from_secs(1));
        let mut meter = tokio::time::interval(Duration::from_millis(100));
        let ended = loop {
            tokio::select! {
                _ = stopping.changed() => break None,
                event = events.recv() => match event {
                    Some(Event::Frame(frame)) => {
                        if let Some(reason) = self.handle(frame).await {
                            break Some(reason);
                        }
                    }
                    Some(Event::Disconnected(_)) => self.update(|s| {
                        if s.phase == Phase::Live {
                            s.phase = Phase::Reconnecting;
                        }
                    }),
                    None => break Some("A conexão com a sala foi encerrada.".to_owned()),
                },
                _ = second.tick() => {
                    let relayed = self.host.relayed().await;
                    if relayed != self.relayed {
                        self.relayed = relayed;
                        if relayed {
                            log::info!("alguém assiste pela retransmissão: vídeo com teto de {RELAY_CEILING_KBPS} kbps");
                        } else {
                            log::info!("ninguém mais usa a retransmissão: vale o limite escolhido");
                        }
                    }
                    let feedback = Feedback { relayed, ..self.host.feedback() };
                    let target = self.controller.update(feedback);
                    log::debug!("rede: {feedback:?} -> {target} kbps");
                    let current = self.video.control.bitrate_kbps.load(std::sync::atomic::Ordering::Relaxed);
                    if let Some(kbps) = self.controller.adjustment(current) {
                        self.video.control.bitrate_kbps.store(kbps, std::sync::atomic::Ordering::Relaxed);
                    }
                    let limit = self.frame_rate.update(target);
                    self.video.control.fps_limit.store(limit, std::sync::atomic::Ordering::Relaxed);
                    let video = self.video.control.status();
                    if let Some(failure) = &video.failure {
                        break Some(format!("O vídeo parou: {failure}"));
                    }
                    if self.phase() == Phase::Connecting && started.elapsed() > Duration::from_secs(30) {
                        break Some("Não foi possível conectar à sala.".to_owned());
                    }
                }
                _ = meter.tick() => {
                    let connected = self.host.connected();
                    let video = self.video.control.status();
                    let bitrate = self.video.control.bitrate_kbps.load(std::sync::atomic::Ordering::Relaxed);
                    let (level, problem) = (self.audio.level(), self.audio.problem());
                    self.update(|s| {
                        s.connected = connected;
                        s.video = video;
                        s.bitrate_kbps = bitrate;
                        s.audio_level = level;
                        s.audio_problem = problem;
                    });
                }
            }
        };

        // Fecha a sala primeiro: o aviso no Discord muda e ninguém recebe imagem congelada.
        forward.abort();
        let _ = forward.await;
        let _ = socket.await;
        video_task.abort();
        audio_task.abort();
        self.host.close().await;
        let status = self.status.clone();
        // Parar as threads de captura bloqueia.
        let _ = tokio::task::spawn_blocking(move || drop(self)).await;
        if let Some(reason) = ended {
            log::warn!("transmissão encerrada: {reason}");
            status.lock().unwrap_or_else(|e| e.into_inner()).phase = Phase::Ended(reason);
        }
    }

    /// Devolve o motivo quando a transmissão precisa terminar.
    async fn handle(&mut self, frame: Frame) -> Option<String> {
        match frame {
            Frame::Hosted { viewers, connections } => {
                self.set_viewers(viewers);
                self.update(|s| s.phase = Phase::Live);
                let present: Vec<String> = connections.into_iter().map(|c| c.id).collect();
                self.host.sync(&present);
            }
            Frame::ViewerJoined { id } => self.host.offer_to(id),
            Frame::ViewerLeft { id } => self.host.remove(&id),
            Frame::Viewers { viewers } => self.set_viewers(viewers),
            Frame::Signal { from, data } => self.host.handle_signal(&from, data).await,
            Frame::Error { code, message } => match code.as_str() {
                "replaced" => return Some("A transmissão foi assumida em outro lugar.".to_owned()),
                "taken" => return Some("Esta sala pertence a outra pessoa.".to_owned()),
                "not-issued" => {
                    return Some(
                        "Esta sala não vale mais. Inicie a transmissão de novo.".to_owned(),
                    );
                }
                _ => log::warn!("a sala respondeu com erro {code}: {message}"),
            },
            Frame::Unknown => {}
        }
        None
    }

    fn set_viewers(&self, viewers: Vec<signal::Viewer>) {
        self.update(|s| s.viewers = viewers.into_iter().map(|v| v.name).collect());
    }

    fn phase(&self) -> Phase {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).phase.clone()
    }

    fn update(&self, change: impl FnOnce(&mut Status)) {
        change(&mut self.status.lock().unwrap_or_else(|e| e.into_inner()));
    }
}

/// Repassa as mensagens das conexões WebRTC para a sala.
async fn forward(
    mut from: mpsc::UnboundedReceiver<serde_json::Value>,
    to: mpsc::UnboundedSender<serde_json::Value>,
) {
    while let Some(message) = from.recv().await {
        if to.send(message).is_err() {
            break;
        }
    }
}

/// Mesmo formato de `session` que a versão web usa.
fn base36(mut value: u128) -> String {
    let mut digits = Vec::new();
    loop {
        digits.push(char::from_digit((value % 36) as u32, 36).expect("menor que 36"));
        value /= 36;
        if value == 0 {
            break;
        }
    }
    digits.iter().rev().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_marks_match_the_room_format() {
        assert_eq!(base36(0), "0");
        assert_eq!(base36(35), "z");
        assert_eq!(base36(36), "10");
        assert!(base36(1_800_000_000_000).len() <= 20);
    }
}
