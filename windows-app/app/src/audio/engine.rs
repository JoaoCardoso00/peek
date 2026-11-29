//! Mantém as capturas em dia com a seleção do usuário e entrega o áudio mixado.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::Result;

use super::{
    FRAME_DURATION, FRAME_LEN,
    capture::{Capture, CaptureKind, default_device_id},
    mixer::{Gain, soft_clip},
    sessions::{self, Process},
};
use crate::config::{AudioMode, AudioSelection};

/// Intervalo para notar apps abertos, fechados ou troca de dispositivo.
const RESCAN: Duration = Duration::from_millis(1500);
/// Limite de instâncias independentes do mesmo programa.
const MAX_ROOTS: usize = 8;

/// Seleção compartilhada com a interface: mudanças valem durante a transmissão.
pub type SharedSelection = Arc<Mutex<AudioSelection>>;

type Sources = Arc<Mutex<Vec<Arc<super::mixer::SourceBuffer>>>>;

pub struct AudioEngine {
    stop: Arc<AtomicBool>,
    level: Arc<AtomicU32>,
    problem: Arc<Mutex<Option<String>>>,
    threads: Vec<JoinHandle<()>>,
}

impl AudioEngine {
    /// `sink` recebe blocos de 20 ms em estéreo intercalado, em ritmo constante.
    pub fn start(
        selection: SharedSelection,
        mut sink: impl FnMut(&[f32]) + Send + 'static,
    ) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let level = Arc::new(AtomicU32::new(0));
        let problem = Arc::new(Mutex::new(None));
        let sources: Sources = Arc::default();
        let volume = Arc::new(AtomicU32::new(100));

        let manager = {
            let (stop, sources, problem) = (stop.clone(), sources.clone(), problem.clone());
            let volume = volume.clone();
            std::thread::Builder::new()
                .name("audio-manager".into())
                .spawn(move || manage(&selection, &sources, &volume, &problem, &stop))?
        };
        let mixer = {
            let (stop, level) = (stop.clone(), level.clone());
            std::thread::Builder::new().name("audio-mixer".into()).spawn(move || {
                let mut frame = vec![0f32; FRAME_LEN];
                let mut gain = Gain::default();
                let mut next = Instant::now();
                while !stop.load(Ordering::Acquire) {
                    next += FRAME_DURATION;
                    let now = Instant::now();
                    if next > now {
                        std::thread::sleep(next - now);
                    } else if now - next > Duration::from_millis(500) {
                        // O computador dormiu ou travou: não tenta recuperar o atraso.
                        next = now;
                    }
                    frame.fill(0.0);
                    for source in sources.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                        source.mix_into(&mut frame);
                    }
                    gain.apply(&mut frame, volume.load(Ordering::Relaxed) as f32 / 100.0);
                    soft_clip(&mut frame);
                    let peak = frame.iter().fold(0f32, |peak, s| peak.max(s.abs()));
                    level.store(peak.to_bits(), Ordering::Relaxed);
                    sink(&frame);
                }
            })?
        };

        Ok(Self { stop, level, problem, threads: vec![manager, mixer] })
    }

    /// Pico do último bloco, de 0 a 1.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    /// Mensagem sobre uma fonte que não pôde ser capturada.
    pub fn problem(&self) -> Option<String> {
        self.problem.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

/// Quais capturas a seleção atual pede.
pub fn plan(selection: &AudioSelection, processes: &[Process]) -> HashSet<CaptureKind> {
    let mut wanted = HashSet::new();
    match selection.mode {
        AudioMode::Apps => {
            for exe in &selection.apps {
                wanted.extend(
                    sessions::root_pids(processes, exe)
                        .into_iter()
                        .take(MAX_ROOTS)
                        .map(CaptureKind::Process),
                );
            }
        }
        AudioMode::SystemExcept => {
            let excluded = selection
                .except
                .as_deref()
                .and_then(|exe| sessions::root_pids(processes, exe).first().copied());
            // Com o app fechado não há o que excluir.
            wanted.insert(excluded.map_or(CaptureKind::System, CaptureKind::AllExcept));
        }
        AudioMode::System => {
            wanted.insert(CaptureKind::System);
        }
        AudioMode::Off => {}
    }
    if selection.microphone {
        wanted.insert(CaptureKind::Microphone);
    }
    wanted
}

/// Listar os processos é a parte cara da verificação; só os modos por app precisam.
fn needs_processes(selection: &AudioSelection) -> bool {
    match selection.mode {
        AudioMode::Apps => !selection.apps.is_empty(),
        AudioMode::SystemExcept => selection.except.is_some(),
        AudioMode::System | AudioMode::Off => false,
    }
}

fn manage(
    selection: &SharedSelection,
    sources: &Sources,
    volume: &AtomicU32,
    problem: &Mutex<Option<String>>,
    stop: &AtomicBool,
) {
    let mut captures = HashMap::<CaptureKind, Capture>::new();
    let mut applied = None;
    let mut scanned = Instant::now();
    while !stop.load(Ordering::Acquire) {
        // A escolha só é copiada quando há o que refazer; a trava é solta antes disso.
        let changed = {
            let current = selection.lock().unwrap_or_else(|e| e.into_inner());
            volume.store(current.volume, Ordering::Relaxed);
            (applied.as_ref() != Some(&*current) || scanned.elapsed() >= RESCAN)
                .then(|| current.clone())
        };
        if let Some(current) = changed {
            let processes = if needs_processes(&current) {
                sessions::processes().unwrap_or_else(|error| {
                    log::warn!("não foi possível listar processos: {error:#}");
                    Vec::new()
                })
            } else {
                Vec::new()
            };
            let wanted = plan(&current, &processes);
            captures.retain(|kind, capture| {
                wanted.contains(kind)
                    && capture.is_alive()
                    && (capture.device_id.is_none()
                        || capture.device_id == default_device_id(*kind))
            });
            let mut failure = None;
            for kind in wanted {
                if captures.contains_key(&kind) {
                    continue;
                }
                match Capture::start(kind) {
                    Ok(capture) => {
                        captures.insert(kind, capture);
                    }
                    Err(error) => {
                        log::warn!("não foi possível capturar {kind:?}: {error:#}");
                        failure = Some(match kind {
                            CaptureKind::Microphone => "Microfone indisponível.".to_owned(),
                            CaptureKind::System => "Áudio do sistema indisponível.".to_owned(),
                            _ => "Não foi possível capturar o áudio de um dos apps.".to_owned(),
                        });
                    }
                }
            }
            *problem.lock().unwrap_or_else(|e| e.into_inner()) = failure;
            *sources.lock().unwrap_or_else(|e| e.into_inner()) =
                captures.values().map(|c| c.buffer.clone()).collect();
            applied = Some(current);
            scanned = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    sources.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn processes() -> Vec<Process> {
        let p = |pid, parent, exe: &str| Process { pid, parent, exe: exe.into() };
        vec![p(10, 1, "game.exe"), p(20, 1, "discord.exe"), p(21, 20, "discord.exe")]
    }

    #[test]
    fn captures_only_marked_apps_plus_microphone() {
        let selection = AudioSelection {
            apps: ["game.exe".to_owned(), "closed.exe".to_owned()].into(),
            microphone: true,
            ..Default::default()
        };
        assert_eq!(
            plan(&selection, &processes()),
            HashSet::from([CaptureKind::Process(10), CaptureKind::Microphone])
        );
    }

    #[test]
    fn excluding_a_closed_app_captures_the_whole_system() {
        let mut selection = AudioSelection {
            mode: AudioMode::SystemExcept,
            except: Some("discord.exe".into()),
            ..Default::default()
        };
        assert_eq!(plan(&selection, &processes()), HashSet::from([CaptureKind::AllExcept(20)]));
        selection.except = Some("closed.exe".into());
        assert_eq!(plan(&selection, &processes()), HashSet::from([CaptureKind::System]));
    }

    #[test]
    fn processes_are_listed_only_when_an_app_is_named() {
        let mut selection = AudioSelection::default();
        assert!(!needs_processes(&selection));
        selection.apps.insert("game.exe".into());
        assert!(needs_processes(&selection));
        selection.mode = AudioMode::SystemExcept;
        assert!(!needs_processes(&selection));
        selection.except = Some("discord.exe".into());
        assert!(needs_processes(&selection));
        selection.mode = AudioMode::System;
        assert!(!needs_processes(&selection));
    }

    #[test]
    fn off_captures_nothing() {
        let selection = AudioSelection { mode: AudioMode::Off, ..Default::default() };
        assert!(plan(&selection, &processes()).is_empty());
    }
}
