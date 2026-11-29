//! Descobre quais programas têm áudio e quais processos pertencem a eles.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use windows::{
    Win32::{
        Foundation::CloseHandle,
        Media::Audio::{
            AudioSessionStateActive, DEVICE_STATE_ACTIVE, IAudioSessionControl2,
            IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator, eRender,
        },
        System::{
            Com::{CLSCTX_ALL, CoCreateInstance},
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
        },
    },
    core::Interface,
};

use crate::com::ComGuard;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub parent: u32,
    /// Nome do executável em minúsculas.
    pub exe: String,
}

/// Um programa que o usuário pode marcar na lista de áudio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioApp {
    pub exe: String,
    /// Está tocando som agora.
    pub playing: bool,
}

impl AudioApp {
    pub fn display_name(exe: &str) -> String {
        let stem = exe.strip_suffix(".exe").unwrap_or(exe);
        let mut chars = stem.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().chain(chars).collect(),
            None => exe.to_owned(),
        }
    }
}

pub fn processes() -> Result<Vec<Process>> {
    let mut list = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?;
        let mut entry =
            PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            list.push(Process {
                pid: entry.th32ProcessID,
                parent: entry.th32ParentProcessID,
                exe: String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase(),
            });
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    Ok(list)
}

/// Processos "raiz" de um programa: capturar a árvore deles pega também os filhos,
/// que é onde navegadores e o Discord costumam tocar o som.
pub fn root_pids(processes: &[Process], exe: &str) -> Vec<u32> {
    let by_pid: HashMap<u32, &Process> = processes.iter().map(|p| (p.pid, p)).collect();
    let mut roots = Vec::new();
    for process in processes.iter().filter(|p| p.exe == exe && p.pid != 0) {
        let mut current = process;
        let mut seen = HashSet::from([current.pid]);
        while let Some(parent) = by_pid.get(&current.parent) {
            // PIDs são reaproveitados, então a cadeia pode formar um ciclo.
            if parent.exe != exe || !seen.insert(parent.pid) {
                break;
            }
            current = parent;
        }
        if !roots.contains(&current.pid) {
            roots.push(current.pid);
        }
    }
    roots.sort_unstable();
    roots
}

/// PIDs com sessão de áudio em qualquer saída ativa, e se estão tocando.
fn session_pids() -> Result<Vec<(u32, bool)>> {
    let _com = ComGuard::new()?;
    let mut pids = Vec::new();
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let devices = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for d in 0..devices.GetCount()? {
            // Um dispositivo com problema não deve esconder os outros.
            let Ok(manager) = devices
                .Item(d)
                .and_then(|dev| dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None))
            else {
                continue;
            };
            let Ok(sessions) = manager.GetSessionEnumerator() else { continue };
            for s in 0..sessions.GetCount().unwrap_or(0) {
                let Ok(control) =
                    sessions.GetSession(s).and_then(|c| c.cast::<IAudioSessionControl2>())
                else {
                    continue;
                };
                let pid = control.GetProcessId().unwrap_or(0);
                if pid != 0 {
                    let playing =
                        control.GetState().is_ok_and(|state| state == AudioSessionStateActive);
                    pids.push((pid, playing));
                }
            }
        }
    }
    Ok(pids)
}

/// Programas com áudio, ordenados por nome. O próprio Keep fica de fora.
pub fn audio_apps() -> Result<Vec<AudioApp>> {
    let sessions = session_pids()?;
    let processes = processes()?;
    let own = std::process::id();
    let by_pid: HashMap<u32, &Process> = processes.iter().map(|p| (p.pid, p)).collect();
    let mut apps = BTreeMap::<String, bool>::new();
    for (pid, playing) in sessions {
        if pid == own {
            continue;
        }
        if let Some(process) = by_pid.get(&pid) {
            *apps.entry(process.exe.clone()).or_default() |= playing;
        }
    }
    Ok(apps.into_iter().map(|(exe, playing)| AudioApp { exe, playing }).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, parent: u32, exe: &str) -> Process {
        Process { pid, parent, exe: exe.into() }
    }

    #[test]
    fn climbs_to_the_top_process_of_the_same_program() {
        let list = [
            p(1, 0, "explorer.exe"),
            p(10, 1, "chrome.exe"),
            p(11, 10, "chrome.exe"),
            p(12, 11, "chrome.exe"),
            p(20, 1, "chrome.exe"),
        ];
        assert_eq!(root_pids(&list, "chrome.exe"), vec![10, 20]);
        assert!(root_pids(&list, "discord.exe").is_empty());
    }

    #[test]
    fn survives_pid_reuse_cycles() {
        let list = [p(5, 6, "a.exe"), p(6, 5, "a.exe")];
        assert!(!root_pids(&list, "a.exe").is_empty());
    }

    #[test]
    fn names_are_readable() {
        assert_eq!(AudioApp::display_name("discord.exe"), "Discord");
    }
}
