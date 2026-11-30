//! Thread de vídeo: captura, converte e codifica no ritmo pedido.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow};
use windows::Win32::{
    Graphics::Direct3D11::ID3D11Texture2D,
    System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL},
};

use super::{
    black::BlackWatch,
    capture::Grabber,
    convert::Converter,
    encoder::{self, Encoder, Format, Packet},
    gpu::Gpu,
    layout::video_size,
    sources::SourceId,
};
use crate::{com::ComGuard, config::Resolution};

/// Quanto a captura e o encoder podem levar para ficar prontos.
const START_LIMIT: Duration = Duration::from_secs(20);
/// Intervalo mínimo entre quadros completos pedidos pelos espectadores.
const KEYFRAME_SPACING: Duration = Duration::from_millis(500);
/// Falhas seguidas antes de desistir do encoder da placa.
const FAILURE_LIMIT: u32 = 3;
const RETRY_PAUSE: Duration = Duration::from_millis(500);
const SOFTWARE_BOUNDS: (u32, u32) = (1280, 720);
const SOFTWARE_FPS: u32 = 30;
/// Depois da última mudança, continua codificando para a imagem ganhar nitidez.
const SETTLE: Duration = Duration::from_millis(250);
/// Com a imagem parada, um quadro de tempos em tempos.
const KEEPALIVE: Duration = Duration::from_secs(1);
/// Tempo sem mudar para um tamanho novo da fonte valer.
const RESIZE_SETTLE: Duration = Duration::from_secs(1);
pub const SWITCH_FAILED: &str = "Não foi possível mudar a imagem. A anterior continua no ar. Se a \
     janela estiver escondida (como em outra área de trabalho), traga-a de volta e escolha de novo.";
const MINIMIZED: &str =
    "A janela transmitida está minimizada: quem assiste não vê nada novo até você restaurá-la.";
const WAITING: &str =
    "A janela transmitida está minimizada: quem assiste vê uma tela preta até você restaurá-la.";
/// Maior vídeo da tela preta mostrada enquanto se espera uma janela minimizada.
const WAITING_BOUNDS: (u32, u32) = (1920, 1080);
const BLACK: &str =
    "A imagem transmitida está preta. Em jogos, use tela cheia em janela (sem bordas).";

#[derive(Clone, Copy, Debug)]
pub struct VideoSettings {
    pub resolution: Resolution,
    pub fps: u32,
    /// Estica imagens mais estreitas que 16:9 até preencher a tela.
    pub stretch: bool,
    /// Ignora o encoder da placa (diagnóstico).
    pub force_software: bool,
}

pub struct VideoFrame {
    pub data: Vec<u8>,
    /// Instante da captura, contado do início do vídeo. Os intervalos variam: com a
    /// tela parada quase nada é enviado.
    pub time: Duration,
    pub keyframe: bool,
}

#[derive(Clone, Debug, Default)]
pub struct VideoStatus {
    pub encoder: String,
    pub hardware: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub frames: u64,
    /// Aviso que não interrompe a transmissão.
    pub problem: Option<String>,
    /// O vídeo parou de vez.
    pub failure: Option<String>,
    /// Situação passageira que faz quem assiste ver uma imagem parada ou preta.
    pub notice: Option<&'static str>,
    /// A última troca pedida falhou: a imagem anterior continua no ar. Só outra troca
    /// apaga este aviso.
    pub switch_problem: Option<&'static str>,
}

pub struct VideoControl {
    pub bitrate_kbps: AtomicU32,
    /// Teto temporário de quadros por segundo; 0 usa o configurado.
    pub fps_limit: AtomicU32,
    pub keyframe_wanted: Arc<AtomicBool>,
    /// A fonte e o formato (esticado ou não) pedidos, sob uma trava só.
    choice: Mutex<(SourceId, bool)>,
    status: Mutex<VideoStatus>,
    rejected: AtomicU32,
}

impl VideoControl {
    pub fn set_source(&self, source: SourceId) {
        lock(&self.choice).0 = source;
    }

    pub fn set_stretch(&self, stretch: bool) {
        lock(&self.choice).1 = stretch;
    }

    pub fn status(&self) -> VideoStatus {
        lock(&self.status).clone()
    }

    /// A fonte e o formato pedidos. Depois de uma troca que falhou, voltam a ser os que
    /// estão no ar.
    pub fn requested(&self) -> (SourceId, bool) {
        *lock(&self.choice)
    }

    /// Quantas trocas pedidas falharam desde o começo.
    pub fn rejected_switches(&self) -> u32 {
        self.rejected.load(Ordering::Acquire)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct VideoPipeline {
    pub control: Arc<VideoControl>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl VideoPipeline {
    /// Só retorna depois que captura e encoder estão prontos. `sink` devolve `false`
    /// quando precisou descartar o quadro.
    pub fn start(
        settings: VideoSettings,
        source: SourceId,
        bitrate_kbps: u32,
        sink: impl FnMut(VideoFrame) -> bool + Send + 'static,
    ) -> Result<Self> {
        let control = Arc::new(VideoControl {
            bitrate_kbps: AtomicU32::new(bitrate_kbps),
            fps_limit: AtomicU32::new(0),
            keyframe_wanted: Arc::default(),
            choice: Mutex::new((source, settings.stretch)),
            status: Mutex::default(),
            rejected: AtomicU32::new(0),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = {
            let (control, stop) = (control.clone(), stop.clone());
            std::thread::Builder::new().name("video".into()).spawn(move || {
                if let Err(error) = run(settings, &control, &stop, sink, &ready_tx) {
                    log::error!("vídeo interrompido: {error:#}");
                    lock(&control.status).failure = Some(format!("{error:#}"));
                    let _ = ready_tx.send(Err(error));
                }
            })?
        };
        wait_until_ready(ready_rx, &stop, START_LIMIT)?;
        Ok(Self { control, stop, thread: Some(thread) })
    }
}

/// Espera a thread do vídeo dizer que está pronta. Passado o prazo, manda parar: ela
/// pode estar presa no driver, então não é esperada, e termina assim que ele responder.
fn wait_until_ready(
    ready: mpsc::Receiver<Result<()>>,
    stop: &AtomicBool,
    limit: Duration,
) -> Result<()> {
    ready.recv_timeout(limit).unwrap_or_else(|_| {
        stop.store(true, Ordering::Release);
        Err(anyhow!("o vídeo não iniciou a tempo"))
    })
}

impl Drop for VideoPipeline {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Aplica uma troca de fonte ou formato pedida pela pessoa. Se a nova imagem não abrir, o
/// pedido volta a ser o que está no ar: a tela nunca pode mostrar uma janela enquanto
/// outra é transmitida.
fn switch<S>(
    control: &VideoControl,
    stage: &mut S,
    on_air: &mut (SourceId, bool),
    wanted: (SourceId, bool),
    open: impl FnOnce(SourceId, bool) -> Result<S>,
) {
    lock(&control.status).switch_problem = None;
    match open(wanted.0, wanted.1) {
        Ok(new) => {
            *stage = new;
            *on_air = wanted;
        }
        Err(error) => {
            log::warn!("troca de fonte ou formato falhou: {error:#}");
            let mut choice = lock(&control.choice);
            // Um pedido mais novo, feito enquanto este falhava, não é desfeito.
            if *choice != wanted {
                return;
            }
            *choice = *on_air;
            lock(&control.status).switch_problem = Some(SWITCH_FAILED);
            control.rejected.fetch_add(1, Ordering::Release);
        }
    }
}

/// Tudo que depende da fonte e do tamanho do vídeo.
struct Stage {
    source: SourceId,
    grabber: Grabber,
    converter: Converter,
    encoder: Encoder,
    fps: u32,
    /// Tamanho do vídeo e o limite usado para chegar a ele.
    size: (u32, u32),
    bounds: (u32, u32),
    /// Última imagem convertida, para repetir quando preciso.
    latest: Option<ID3D11Texture2D>,
    cadence: Cadence,
    black: Option<BlackWatch>,
    /// A janela estava minimizada ao abrir, quando o Windows informa um tamanho mínimo e
    /// não entrega imagem: vai uma tela preta, e o vídeo é refeito depois que ela voltar.
    opened_minimized: bool,
    /// O que vai no ar é a tela preta da espera.
    black_on_air: bool,
}

/// Decide quando vale a pena codificar.
#[derive(Default)]
struct Cadence {
    changed: Option<Instant>,
    encoded: Option<Instant>,
}

impl Cadence {
    fn due(&mut self, now: Instant, changed: bool, forced: bool) -> bool {
        if changed {
            self.changed = Some(now);
        }
        let settling = self.changed.is_some_and(|at| now.duration_since(at) < SETTLE);
        let stale = self.encoded.is_none_or(|at| now.duration_since(at) >= KEEPALIVE);
        let due = changed || forced || settling || stale;
        if due {
            self.encoded = Some(now);
        }
        due
    }
}

/// Avisa uma vez quando o tamanho da fonte para de mudar, para não refazer o vídeo
/// enquanto uma janela é arrastada ou o monitor troca de modo.
#[derive(Default)]
struct Settled {
    size: (u32, u32),
    since: Option<Instant>,
}

impl Settled {
    fn check(&mut self, now: Instant, size: (u32, u32)) -> bool {
        if size != self.size {
            self.size = size;
            self.since = Some(now);
        }
        self.since.take_if(|since| now.duration_since(*since) >= RESIZE_SETTLE).is_some()
    }

    /// Como `check`, para um vídeo que ainda espera a janela voltar: enquanto ela está
    /// minimizada nada conta, e a espera recomeça quando voltar.
    fn check_restored(&mut self, now: Instant, size: (u32, u32), minimized: bool) -> bool {
        if minimized {
            *self = Self::default();
            return false;
        }
        self.check(now, size)
    }
}

/// Atende pedidos de quadro completo, sem exagerar.
#[derive(Default)]
struct KeyframeGate(Option<Instant>);

impl KeyframeGate {
    fn take(&mut self, wanted: &AtomicBool) -> bool {
        let allowed = self.0.is_none_or(|at| at.elapsed() >= KEYFRAME_SPACING)
            && wanted.swap(false, Ordering::AcqRel);
        if allowed {
            self.0 = Some(Instant::now());
        }
        allowed
    }
}

impl Stage {
    fn new(
        gpu: &Gpu,
        source: SourceId,
        settings: VideoSettings,
        software: bool,
        bitrate_kbps: u32,
        control: &VideoControl,
    ) -> Result<Self> {
        let opened_minimized = source.is_minimized();
        let grabber = Grabber::open(gpu, source)?;
        let format = |bounds: (u32, u32), fps| {
            let picture = if opened_minimized {
                (bounds.0.min(WAITING_BOUNDS.0), bounds.1.min(WAITING_BOUNDS.1))
            } else {
                grabber.size()
            };
            let (width, height) = video_size(picture, bounds, settings.stretch);
            Format { width, height, fps, bitrate_kbps }
        };
        let hardware = (!software && !settings.force_software)
            .then(|| {
                let format = format(settings.resolution.bounds(), settings.fps);
                Encoder::hardware(gpu, format)
                    .map(|encoder| (encoder, format, settings.resolution.bounds()))
            })
            .and_then(|result| {
                result.inspect_err(|error| log::warn!("sem encoder na placa: {error:#}")).ok()
            });
        let (encoder, format, bounds) = match hardware {
            Some(ready) => ready,
            None => {
                // No processador, limita o custo.
                let bounds = settings.resolution.bounds();
                let bounds = (bounds.0.min(SOFTWARE_BOUNDS.0), bounds.1.min(SOFTWARE_BOUNDS.1));
                let format = format(bounds, settings.fps.min(SOFTWARE_FPS));
                (Encoder::software(gpu, format)?, format, bounds)
            }
        };
        let mut converter = Converter::new(gpu, format.width, format.height, settings.stretch)?;
        // Quem assiste não fica com a imagem anterior na tela enquanto a janela não volta.
        let latest = opened_minimized.then(|| converter.black()).transpose()?;
        grabber.limit_rate(format.fps);
        {
            let mut status = lock(&control.status);
            status.encoder = encoder.name.clone();
            status.hardware = encoder.is_hardware();
            status.width = format.width;
            status.height = format.height;
            status.fps = format.fps;
            status.problem = None;
        }
        Ok(Self {
            source,
            grabber,
            converter,
            encoder,
            fps: format.fps,
            size: (format.width, format.height),
            bounds,
            latest,
            black_on_air: opened_minimized,
            cadence: Cadence::default(),
            black: BlackWatch::new(gpu)
                .inspect_err(|error| log::warn!("sem aviso de tela preta: {error:#}"))
                .ok(),
            opened_minimized,
        })
    }

    fn notice(&mut self, now: Instant) -> Option<&'static str> {
        if self.source.is_minimized() {
            return Some(if self.black_on_air { WAITING } else { MINIMIZED });
        }
        let image = self.latest.as_ref()?;
        self.black.as_mut()?.check(now, image, self.size).then_some(BLACK)
    }

    /// A fonte cresceu (como ao sair de um jogo em 4:3) e o vídeo esticado, que
    /// preenche o quadro de qualquer jeito, pode ganhar nitidez. Nunca encolhe.
    fn can_grow(&self) -> bool {
        let (width, height) = video_size(self.grabber.size(), self.bounds, true);
        width * height > self.size.0 * self.size.1
    }

    /// O encoder reparte o bitrate pelos quadros por segundo com que foi aberto. Com menos
    /// quadros que isso, cada um recebe proporcionalmente mais.
    fn set_rate(&mut self, bitrate_kbps: u32, fps: u32) {
        let wanted = bitrate_kbps.saturating_mul(self.fps) / fps.max(1);
        if wanted != self.encoder.bitrate_kbps() {
            self.encoder.set_bitrate(wanted);
        }
    }

    /// Um passo do vídeo. Não devolve nada se não houver o que enviar.
    fn step(
        &mut self,
        time: Duration,
        keyframes: &mut KeyframeGate,
        wanted: &AtomicBool,
    ) -> Result<Vec<Packet>> {
        // Lida mesmo na espera: é por ela que se sabe o tamanho quando a janela volta.
        let changed = match self.grabber.picture()? {
            Some(picture) if !(self.opened_minimized && self.source.is_minimized()) => {
                self.latest = Some(self.converter.convert(&picture)?);
                self.black_on_air = false;
                true
            }
            // Minimizada enquanto o vídeo abria: sem isto, nada seria enviado, e a
            // imagem anterior ficaria na tela de quem assiste.
            _ if self.latest.is_none() && self.source.is_minimized() => {
                self.latest = Some(self.converter.black()?);
                self.opened_minimized = true;
                self.black_on_air = true;
                true
            }
            _ => false,
        };
        let Some(image) = &self.latest else {
            return Ok(Vec::new());
        };
        let keyframe = keyframes.take(wanted);
        if !self.cadence.due(Instant::now(), changed, keyframe) {
            return Ok(Vec::new());
        }
        if keyframe {
            self.encoder.force_keyframe();
        }
        self.encoder.encode(image, time)
    }
}

/// Com o processador ocupado, a thread do vídeo espera a vez do jogo. O áudio e a rede
/// ficam na prioridade normal, para não picotar.
fn yield_processor_to_games() {
    let lowered = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    if let Err(error) = lowered {
        log::warn!("prioridade da thread de vídeo não ajustada: {error}");
    }
}

fn run(
    mut settings: VideoSettings,
    control: &VideoControl,
    stop: &AtomicBool,
    mut sink: impl FnMut(VideoFrame) -> bool,
    ready: &mpsc::Sender<Result<()>>,
) -> Result<()> {
    let _com = ComGuard::new()?;
    encoder::startup()?;
    let gpu = Gpu::new()?;
    gpu.yield_to_games();
    yield_processor_to_games();
    let mut bitrate = control.bitrate_kbps.load(Ordering::Relaxed);
    let mut source = control.requested().0;
    let mut recovery = Recovery::default();
    let mut stage = Stage::new(&gpu, source, settings, recovery.software, bitrate, control)?;
    let mut on_air = (source, settings.stretch);
    if ready.send(Ok(())).is_err() {
        // Ninguém ficou esperando: não há para quem enviar vídeo.
        return Ok(());
    }

    let started = Instant::now();
    let mut next = started;
    let mut keyframes = KeyframeGate::default();
    let mut checked = started;
    let mut resized = Settled::default();

    while !stop.load(Ordering::Acquire) {
        let limit = control.fps_limit.load(Ordering::Relaxed);
        let fps = if limit == 0 { stage.fps } else { stage.fps.min(limit) };
        next += Duration::from_secs(1) / fps;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            // Atrasado: pula quadros em vez de tentar recuperar.
            next = now;
        }

        let wanted = control.requested();
        if wanted != on_air {
            let current = on_air.0;
            switch(control, &mut stage, &mut on_air, wanted, |source, stretch| {
                // Não se sabe quando uma janela escondida voltará a ter imagem. A recusa é
                // só aqui, para a recuperação do encoder poder reabri-la; minimizada passa,
                // com a tela preta.
                if source != current && source.is_hidden() {
                    return Err(anyhow!("a janela escolhida está escondida"));
                }
                let settings = VideoSettings { stretch, ..settings };
                Stage::new(&gpu, source, settings, recovery.software, bitrate, control)
            });
            (source, settings.stretch) = on_air;
        } else if (settings.stretch || stage.opened_minimized)
            && resized.check_restored(
                Instant::now(),
                stage.grabber.size(),
                stage.opened_minimized && stage.source.is_minimized(),
            )
            && (stage.opened_minimized || stage.can_grow())
        {
            match Stage::new(&gpu, stage.source, settings, recovery.software, bitrate, control) {
                Ok(new) => stage = new,
                Err(error) => log::warn!("o vídeo continua no tamanho anterior: {error:#}"),
            }
        }
        if checked.elapsed() > Duration::from_secs(1) {
            checked = Instant::now();
            if stage.source == source && source.is_gone() {
                lock(&control.status).problem =
                    Some("A tela ou janela compartilhada foi fechada. Escolha outra.".to_owned());
            }
            let notice = stage.notice(checked);
            lock(&control.status).notice = notice;
        }

        bitrate = control.bitrate_kbps.load(Ordering::Relaxed);
        stage.set_rate(bitrate, fps);
        lock(&control.status).fps = fps;

        match stage.step(started.elapsed(), &mut keyframes, &control.keyframe_wanted) {
            Ok(packets) => {
                for packet in packets {
                    recovery.succeeded();
                    lock(&control.status).frames += 1;
                    let frame = VideoFrame {
                        data: packet.data,
                        time: packet.time,
                        keyframe: packet.keyframe,
                    };
                    if !sink(frame) {
                        control.keyframe_wanted.store(true, Ordering::Release);
                    }
                }
            }
            Err(error) => {
                let reopened = recovery.retry(&mut stage, error, |stage, software| {
                    Stage::new(&gpu, stage.source, settings, software, bitrate, control)
                })?;
                if !reopened {
                    // Um respiro para o driver antes da próxima tentativa.
                    std::thread::sleep(RETRY_PAUSE);
                }
            }
        }
    }
    Ok(())
}

/// As falhas seguidas do encoder e o que fazer depois de cada uma.
#[derive(Default)]
struct Recovery {
    failures: u32,
    /// O encoder da placa desistiu: o vídeo passou para o processador.
    software: bool,
}

impl Recovery {
    fn succeeded(&mut self) {
        self.failures = 0;
    }

    /// Recomeça a etapa depois de uma falha: erros de driver costumam ser passageiros. Se
    /// ela não reabrir (`false`), a anterior segue valendo e a próxima falha conta. Só
    /// desiste quando o encoder por software também esgota as tentativas, ou quando a
    /// troca para ele não abre nenhuma vez.
    fn retry<S>(
        &mut self,
        stage: &mut S,
        error: anyhow::Error,
        open: impl FnOnce(&S, bool) -> Result<S>,
    ) -> Result<bool> {
        self.failures += 1;
        log::warn!("falha ao codificar ({}): {error:#}", self.failures);
        // Em software, um limite de falhas; antes disso, um para a placa e um para a troca.
        let limit = if self.software { FAILURE_LIMIT } else { 2 * FAILURE_LIMIT };
        if self.failures >= limit {
            return Err(error);
        }
        let software = self.software || self.failures >= FAILURE_LIMIT;
        match open(stage, software) {
            Ok(new) => {
                *stage = new;
                // Só conta como trocado quando a etapa por software abre de fato.
                if software && !self.software {
                    log::warn!("trocando para o encoder por software");
                    self.software = true;
                    self.failures = 0;
                }
                Ok(true)
            }
            Err(error) => {
                log::warn!("o vídeo não reabriu: {error:#}");
                Ok(false)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(source: SourceId) -> VideoControl {
        VideoControl {
            bitrate_kbps: AtomicU32::new(4_000),
            fps_limit: AtomicU32::new(0),
            keyframe_wanted: Arc::default(),
            choice: Mutex::new((source, false)),
            status: Mutex::default(),
            rejected: AtomicU32::new(0),
        }
    }

    const OLD: SourceId = SourceId::Monitor(1);
    const NEW: SourceId = SourceId::Window(2);
    const OTHER: SourceId = SourceId::Window(3);

    #[test]
    fn a_switch_that_fails_puts_the_request_back_to_what_is_on_air() {
        let control = control(OLD);
        let (mut stage, mut on_air) = (1, (OLD, false));
        control.set_source(NEW);
        control.set_stretch(true);
        switch(&control, &mut stage, &mut on_air, (NEW, true), |_, _| Err(anyhow!("janela")));
        assert_eq!((stage, on_air), (1, (OLD, false)));
        // A tela lê daqui: nunca mostra uma coisa enquanto se transmite outra.
        assert_eq!(control.requested(), (OLD, false));
        assert_eq!(control.rejected_switches(), 1);
        assert_eq!(control.status().switch_problem, Some(SWITCH_FAILED));
    }

    #[test]
    fn a_newer_choice_made_while_a_switch_fails_is_kept() {
        let control = control(OLD);
        let (mut stage, mut on_air) = (1, (OLD, false));
        control.set_source(NEW);
        switch(&control, &mut stage, &mut on_air, (NEW, false), |_, _| {
            control.set_source(OTHER);
            Err(anyhow!("janela"))
        });
        assert_eq!(control.requested(), (OTHER, false));
        assert_eq!(on_air, (OLD, false));
        assert_eq!(control.rejected_switches(), 0);
    }

    #[test]
    fn a_switch_that_works_goes_on_air_and_clears_the_warning() {
        let control = control(OLD);
        let (mut stage, mut on_air) = (1, (OLD, false));
        lock(&control.status).switch_problem = Some(SWITCH_FAILED);
        control.set_source(NEW);
        switch(&control, &mut stage, &mut on_air, (NEW, false), |source, stretch| {
            assert_eq!((source, stretch), (NEW, false));
            Ok(2)
        });
        assert_eq!((stage, on_air), (2, (NEW, false)));
        assert_eq!(control.requested(), (NEW, false));
        assert_eq!(control.status().switch_problem, None);
        assert_eq!(control.rejected_switches(), 0);
    }

    #[test]
    fn a_window_minimized_again_before_settling_is_still_reopened_later() {
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let settle = RESIZE_SETTLE.as_millis() as u64;
        let (size, mut settled) = ((1280, 720), Settled::default());
        // Aberta minimizada, restaurada e minimizada de novo antes de o tamanho valer.
        assert!(!settled.check_restored(at(0), size, true));
        assert!(!settled.check_restored(at(100), size, false));
        assert!(!settled.check_restored(at(200), size, true));
        // A espera passada não pode ser gasta com a janela minimizada.
        assert!(!settled.check_restored(at(200 + settle), size, true));
        // Restaurada de vez, com o mesmo tamanho: a espera recomeça e vale uma vez.
        let back = 10_000;
        assert!(!settled.check_restored(at(back), size, false));
        assert!(settled.check_restored(at(back + settle), size, false));
        assert!(!settled.check_restored(at(back + 2 * settle), size, false));
    }

    #[test]
    fn a_stage_that_cannot_reopen_does_not_end_the_video() {
        let mut recovery = Recovery::default();
        let mut stage = 1;
        let reopened = recovery.retry(&mut stage, anyhow!("encode"), |_, _| Err(anyhow!("driver")));
        assert!(!reopened.unwrap());
        assert_eq!(stage, 1, "a etapa anterior continua");
        let reopened = recovery.retry(&mut stage, anyhow!("encode"), |_, software| {
            assert!(!software);
            Ok(2)
        });
        assert!(reopened.unwrap());
        assert_eq!(stage, 2);
    }

    #[test]
    fn the_video_gives_up_only_after_the_software_encoder_fails_too() {
        let mut recovery = Recovery::default();
        let mut stage = 0;
        let mut asked = Vec::new();
        let given_up = loop {
            let result = recovery.retry(&mut stage, anyhow!("encode"), |_, software| {
                asked.push(software);
                Err(anyhow!("driver"))
            });
            if let Err(error) = result {
                break error;
            }
        };
        // Três tentativas na placa e três no processador, mesmo sem reabrir nenhuma vez.
        assert_eq!(asked, [false, false, true, true, true]);
        assert_eq!(given_up.to_string(), "encode");
    }

    #[test]
    fn the_software_encoder_gets_all_its_attempts_once_it_opens() {
        let mut recovery = Recovery::default();
        let mut stage = 0;
        let mut attempt = 0;
        // Só abre por software na segunda tentativa de trocar.
        let mut open = |_: &i32, software: bool| {
            attempt += 1;
            if attempt == 3 { Err(anyhow!("driver")) } else { Ok(i32::from(software)) }
        };
        for _ in 0..4 {
            recovery.retry(&mut stage, anyhow!("encode"), &mut open).unwrap();
        }
        assert!(recovery.software);
        // Já em software: mais duas falhas são toleradas, a terceira encerra.
        for _ in 0..2 {
            recovery.retry(&mut stage, anyhow!("encode"), &mut open).unwrap();
        }
        assert!(recovery.retry(&mut stage, anyhow!("encode"), &mut open).is_err());
    }

    #[test]
    fn a_card_that_recovers_is_not_swapped_for_the_processor() {
        let mut recovery = Recovery::default();
        let mut stage = 0;
        for _ in 0..3 {
            let failed = |_: &i32, _| Err(anyhow!("driver"));
            recovery.retry(&mut stage, anyhow!("encode"), failed).unwrap();
        }
        // A troca não abriu e a placa voltou a codificar: o vídeo continua nela.
        recovery.succeeded();
        assert!(!recovery.software);
        recovery
            .retry(&mut stage, anyhow!("encode"), |_, software| {
                assert!(!software);
                Ok(1)
            })
            .unwrap();
    }

    #[test]
    fn a_picture_that_goes_through_clears_the_failures() {
        let mut recovery = Recovery::default();
        let mut stage = 0;
        for _ in 0..10 {
            recovery
                .retry(&mut stage, anyhow!("encode"), |_, software| Ok(i32::from(software)))
                .unwrap();
            recovery.succeeded();
        }
        assert_eq!(stage, 0, "falhas espaçadas não trocam de encoder");
    }

    #[test]
    fn a_video_that_starts_too_late_is_told_to_stop() {
        let (ready, waiting) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        // Faz o papel da thread presa na inicialização: só avisa depois do prazo.
        let (release, released) = mpsc::channel::<()>();
        let late = std::thread::spawn(move || {
            released.recv().unwrap();
            ready.send(Ok(())).is_err()
        });
        assert!(wait_until_ready(waiting, &stop, Duration::from_millis(20)).is_err());
        assert!(stop.load(Ordering::Acquire));
        release.send(()).unwrap();
        assert!(late.join().unwrap(), "o aviso atrasado não tem quem receba");
    }

    #[test]
    fn a_video_that_starts_in_time_keeps_running() {
        let (ready, waiting) = mpsc::channel();
        let stop = AtomicBool::new(false);
        ready.send(Ok(())).unwrap();
        assert!(wait_until_ready(waiting, &stop, Duration::from_secs(1)).is_ok());
        assert!(!stop.load(Ordering::Acquire));
        // Uma falha relatada pela própria thread chega a quem esperava.
        let (ready, waiting) = mpsc::channel();
        ready.send(Err(anyhow!("sem encoder"))).unwrap();
        let error = wait_until_ready(waiting, &stop, Duration::from_secs(1)).unwrap_err();
        assert_eq!(error.to_string(), "sem encoder");
    }

    #[test]
    fn a_still_picture_is_encoded_only_to_settle_and_keep_alive() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut cadence = Cadence::default();
        assert!(cadence.due(at(0), true, false));
        assert!(cadence.due(at(100), false, false), "ganhando nitidez");
        assert!(!cadence.due(at(300), false, false));
        assert!(!cadence.due(at(1000), false, false));
        assert!(cadence.due(at(1100), false, false), "um quadro por segundo");
        assert!(!cadence.due(at(1200), false, false));
        assert!(cadence.due(at(1300), false, true), "espectador novo");
        assert!(cadence.due(at(1400), true, false), "a tela mudou");
        assert!(cadence.due(at(1600), false, false));
    }

    #[test]
    fn a_new_size_counts_only_after_it_stays() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut settled = Settled::default();
        assert!(!settled.check(at(0), (1280, 960)));
        assert!(!settled.check(at(500), (1920, 1080)), "mudou antes de assentar");
        assert!(!settled.check(at(1400), (1920, 1080)));
        assert!(settled.check(at(1500), (1920, 1080)));
        assert!(!settled.check(at(9000), (1920, 1080)), "avisa uma vez só");
    }

    #[test]
    fn keyframes_are_spaced() {
        let wanted = AtomicBool::new(false);
        let mut gate = KeyframeGate::default();
        assert!(!gate.take(&wanted));
        wanted.store(true, Ordering::Release);
        assert!(gate.take(&wanted));
        wanted.store(true, Ordering::Release);
        assert!(!gate.take(&wanted));
        assert!(wanted.load(Ordering::Acquire), "o pedido continua pendente");
    }
}
