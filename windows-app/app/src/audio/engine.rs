//! Mantém as capturas em dia com a seleção do usuário e entrega o áudio mixado.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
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
    sessions::{self, AudioApp, Process},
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

/// O que capturar e, se algo precisou ficar mudo, o motivo.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub captures: HashSet<CaptureKind>,
    pub blocked: Option<String>,
}

/// Quais capturas a seleção atual pede. `processes` é `None` quando o Windows não deixou
/// listar os programas abertos.
pub fn plan(selection: &AudioSelection, processes: Option<&[Process]>) -> Plan {
    let mut plan = Plan::default();
    match selection.mode {
        AudioMode::Apps => {
            if processes.is_none() && !selection.apps.is_empty() {
                plan.blocked = Some(
                    "Não foi possível conferir os programas abertos. O som dos apps marcados não \
                     está sendo transmitido."
                        .to_owned(),
                );
            }
            for exe in &selection.apps {
                plan.captures.extend(
                    sessions::root_pids(processes.unwrap_or_default(), exe)
                        .into_iter()
                        .take(MAX_ROOTS)
                        .map(CaptureKind::Process),
                );
            }
        }
        AudioMode::SystemExcept => match except(selection.except.as_deref(), processes) {
            Ok(kind) => {
                plan.captures.insert(kind);
            }
            Err(reason) => plan.blocked = Some(reason),
        },
        AudioMode::System => {
            plan.captures.insert(CaptureKind::System);
        }
        AudioMode::Off => {}
    }
    if selection.microphone {
        plan.captures.insert(CaptureKind::Microphone);
    }
    plan
}

/// A captura de "tudo, menos um app". Sem garantia de que o app fica de fora, o som do
/// computador não é capturado: é melhor ficar mudo que transmitir o que deveria ficar fora.
fn except(exe: Option<&str>, processes: Option<&[Process]>) -> Result<CaptureKind, String> {
    let Some(exe) = exe else {
        return Ok(CaptureKind::System);
    };
    let Some(processes) = processes else {
        return Err("Não foi possível conferir os programas abertos. O som do computador não \
                    está sendo transmitido, para o app deixado de fora não vazar."
            .to_owned());
    };
    let roots = sessions::root_pids(processes, exe);
    // Com o app fechado não há o que excluir.
    if roots.is_empty() {
        return Ok(CaptureKind::System);
    }
    // O Windows deixa de fora uma única árvore de processos.
    sessions::covering_root(processes, &roots).map(CaptureKind::AllExcept).ok_or_else(|| {
        format!(
            "{} está aberto mais de uma vez, e o Windows só deixa uma cópia de fora. O som do \
             computador não está sendo transmitido; feche as outras cópias para ele voltar.",
            AudioApp::display_name(exe)
        )
    })
}

/// O que dizer quando uma captura não abre.
fn failure_text(kind: CaptureKind) -> &'static str {
    match kind {
        CaptureKind::Microphone => "Microfone indisponível.",
        CaptureKind::System => "Áudio do sistema indisponível.",
        CaptureKind::AllExcept(_) => {
            "O som do computador não está sendo transmitido: não foi possível capturá-lo \
             deixando o app de fora."
        }
        CaptureKind::Process(_) => "Não foi possível capturar o áudio de um dos apps.",
    }
}

/// O aviso que a pessoa vê, juntando o que ficou mudo de propósito e o que falhou.
fn problem_text(blocked: Option<String>, failures: BTreeSet<&'static str>) -> Option<String> {
    let parts: Vec<String> =
        blocked.into_iter().chain(failures.into_iter().map(str::to_owned)).collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Listar os processos é a parte cara da verificação; só os modos por app precisam.
fn needs_processes(selection: &AudioSelection) -> bool {
    match selection.mode {
        AudioMode::Apps => !selection.apps.is_empty(),
        AudioMode::SystemExcept => selection.except.is_some(),
        AudioMode::System | AudioMode::Off => false,
    }
}

/// Se as capturas precisam ser refeitas por causa de uma mudança na escolha. O volume é
/// aplicado direto na mistura: arrastá-lo não pode listar os programas de novo.
fn captures_changed(applied: Option<&AudioSelection>, current: &AudioSelection) -> bool {
    applied.is_none_or(|applied| {
        // Desmontada campo a campo: um campo novo obriga a decidir aqui.
        let AudioSelection { mode, apps, except, microphone, volume: _ } = current;
        (mode, apps, except, microphone)
            != (&applied.mode, &applied.apps, &applied.except, &applied.microphone)
    })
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
    // Falhas já registradas: cada uma é tentada de novo a cada verificação.
    let mut reported = HashSet::new();
    while !stop.load(Ordering::Acquire) {
        // A escolha só é copiada quando há o que refazer; a trava é solta antes disso.
        let changed = {
            let current = selection.lock().unwrap_or_else(|e| e.into_inner());
            volume.store(current.volume, Ordering::Relaxed);
            (captures_changed(applied.as_ref(), &current) || scanned.elapsed() >= RESCAN)
                .then(|| current.clone())
        };
        if let Some(current) = changed {
            let processes = if needs_processes(&current) {
                sessions::processes()
                    .inspect_err(|error| log::warn!("não foi possível listar processos: {error:#}"))
                    .ok()
            } else {
                Some(Vec::new())
            };
            let Plan { captures: wanted, blocked } = plan(&current, processes.as_deref());
            captures.retain(|kind, capture| {
                wanted.contains(kind)
                    && capture.is_alive()
                    && (capture.device_id.is_none()
                        || capture.device_id == default_device_id(*kind))
            });
            let mut failures = BTreeSet::new();
            reported.retain(|kind| wanted.contains(kind));
            for kind in wanted {
                if captures.contains_key(&kind) {
                    continue;
                }
                match Capture::start(kind) {
                    Ok(capture) => {
                        reported.remove(&kind);
                        captures.insert(kind, capture);
                    }
                    Err(error) => {
                        if reported.insert(kind) {
                            log::warn!("não foi possível capturar {kind:?}: {error:#}");
                        }
                        failures.insert(failure_text(kind));
                    }
                }
            }
            *problem.lock().unwrap_or_else(|e| e.into_inner()) = problem_text(blocked, failures);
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
            plan(&selection, Some(&processes())).captures,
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
        let captured = |selection: &AudioSelection| plan(selection, Some(&processes())).captures;
        assert_eq!(captured(&selection), HashSet::from([CaptureKind::AllExcept(20)]));
        selection.except = Some("closed.exe".into());
        assert_eq!(captured(&selection), HashSet::from([CaptureKind::System]));
    }

    #[test]
    fn one_app_inside_another_tree_is_excluded_from_the_top() {
        let selection = AudioSelection {
            mode: AudioMode::SystemExcept,
            except: Some("discord.exe".into()),
            ..Default::default()
        };
        // O Discord reaberto por um auxiliar dele mesmo continua na mesma árvore.
        let mut nested = processes();
        nested.push(Process { pid: 30, parent: 31, exe: "discord.exe".into() });
        nested.push(Process { pid: 31, parent: 20, exe: "helper.exe".into() });
        assert_eq!(
            plan(&selection, Some(&nested)).captures,
            HashSet::from([CaptureKind::AllExcept(20)])
        );
    }

    #[test]
    fn says_why_the_marked_apps_are_silent_when_programs_cannot_be_listed() {
        let mut selection =
            AudioSelection { apps: ["game.exe".to_owned()].into(), ..Default::default() };
        let silent = plan(&selection, None);
        assert!(silent.captures.is_empty());
        assert!(silent.blocked.unwrap().contains("não está sendo transmitido"));
        // Sem app marcado não há som para perder.
        selection.apps.clear();
        assert_eq!(plan(&selection, None).blocked, None);
    }

    #[test]
    fn every_silent_source_is_reported() {
        let none = BTreeSet::new;
        assert_eq!(problem_text(None, none()), None);
        let both = BTreeSet::from([
            failure_text(CaptureKind::Microphone),
            failure_text(CaptureKind::Process(1)),
        ]);
        let text = problem_text(None, both).unwrap();
        assert!(text.contains("Microfone indisponível."), "{text}");
        assert!(text.contains("um dos apps"), "{text}");
        // O motivo de ficar mudo vem primeiro, sem esconder o microfone.
        let mic = BTreeSet::from([failure_text(CaptureKind::Microphone)]);
        assert_eq!(
            problem_text(Some("Motivo.".into()), mic).as_deref(),
            Some("Motivo. Microfone indisponível.")
        );
        // "Tudo, menos um app" que não abre deixa o computador inteiro mudo.
        let text = failure_text(CaptureKind::AllExcept(1));
        assert!(text.starts_with("O som do computador não está sendo transmitido"), "{text}");
    }

    #[test]
    fn mutes_the_computer_when_the_excluded_app_cannot_be_left_out() {
        let selection = AudioSelection {
            mode: AudioMode::SystemExcept,
            except: Some("discord.exe".into()),
            microphone: true,
            ..Default::default()
        };
        // Uma segunda cópia, aberta à parte: nada do computador pode ser capturado.
        let mut twice = processes();
        twice.push(Process { pid: 30, parent: 1, exe: "discord.exe".into() });
        for list in [Some(twice.as_slice()), None] {
            let plan = plan(&selection, list);
            // O microfone não depende disso.
            assert_eq!(plan.captures, HashSet::from([CaptureKind::Microphone]));
            assert!(plan.blocked.is_some());
        }
        let reason = plan(&selection, Some(&twice)).blocked.unwrap();
        assert!(reason.starts_with("Discord está aberto mais de uma vez"), "{reason}");
        // "Desligado" parecia falar dos alto-falantes; e o aviso do Windows corta em 255.
        for list in [Some(twice.as_slice()), None] {
            let reason = plan(&selection, list).blocked.unwrap();
            assert!(reason.contains("não está sendo transmitido"), "{reason}");
            assert!(reason.chars().count() + 30 < 255, "{reason}");
        }
        assert_eq!(plan(&selection, Some(&processes())).blocked, None);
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
    fn changing_only_the_volume_keeps_the_captures() {
        let applied = AudioSelection::default();
        let changed = |change: fn(&mut AudioSelection)| {
            let mut current = applied.clone();
            change(&mut current);
            captures_changed(Some(&applied), &current)
        };
        assert!(captures_changed(None, &applied), "a primeira vez sempre captura");
        assert!(!changed(|_| {}));
        assert!(!changed(|selection| selection.volume = 250));
        assert!(changed(|selection| selection.mode = AudioMode::System));
        assert!(changed(|selection| selection.microphone = true));
        assert!(changed(|selection| selection.except = Some("discord.exe".into())));
        assert!(changed(|selection| {
            selection.apps.insert("game.exe".into());
        }));
    }

    #[test]
    fn off_captures_nothing() {
        let selection = AudioSelection { mode: AudioMode::Off, ..Default::default() };
        assert_eq!(plan(&selection, Some(&processes())), Plan::default());
    }
}
