//! Monitores e janelas que podem ser transmitidos.

use std::collections::HashMap;

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT},
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
        },
        UI::WindowsAndMessaging::{
            EnumWindows, GWL_EXSTYLE, GetShellWindow, GetWindowLongW, GetWindowTextW,
            GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, WS_EX_TOOLWINDOW,
        },
    },
    core::BOOL,
};

use crate::{audio::sessions, config::SavedSource};

const MONITOR_IS_PRIMARY: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceId {
    Monitor(isize),
    Window(isize),
    /// Imagem gerada, usada em diagnósticos.
    TestPattern,
}

impl SourceId {
    /// Uma janela minimizada para de entregar imagens.
    pub fn is_minimized(self) -> bool {
        matches!(self, Self::Window(handle) if unsafe { IsIconic(hwnd(handle)).as_bool() })
    }

    pub fn is_gone(self) -> bool {
        match self {
            Self::Window(handle) => unsafe { !IsWindow(Some(hwnd(handle))).as_bool() },
            Self::Monitor(handle) => !monitors().iter().any(|m| m.id == Self::Monitor(handle)),
            Self::TestPattern => false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Source {
    pub id: SourceId,
    pub title: String,
    /// Executável dono da janela, em minúsculas; vazio nos monitores.
    pub app: String,
}

/// Como lembrar uma escolha.
pub fn describe(id: SourceId, monitors: &[Source], windows: &[Source]) -> Option<SavedSource> {
    if let Some(index) = monitors.iter().position(|monitor| monitor.id == id) {
        return Some(SavedSource::Monitor { index });
    }
    let window = windows.iter().find(|window| window.id == id)?;
    Some(SavedSource::Window { app: window.app.clone(), title: window.title.clone() })
}

/// A tela ou janela lembrada, se estiver disponível. Uma janela com outro título só vale
/// quando é a única do programa, para não escolher a janela errada.
pub fn find(saved: &SavedSource, monitors: &[Source], windows: &[Source]) -> Option<SourceId> {
    match saved {
        SavedSource::Monitor { index } => monitors.get(*index).map(|monitor| monitor.id),
        SavedSource::Window { app, title } => {
            let mut same_app = windows.iter().filter(|w| !app.is_empty() && &w.app == app);
            if let Some(exact) = same_app.clone().find(|w| &w.title == title) {
                return Some(exact.id);
            }
            let only = same_app.next()?;
            same_app.next().is_none().then_some(only.id)
        }
    }
}

pub fn hwnd(handle: isize) -> HWND {
    HWND(handle as *mut _)
}

/// Monitores, com o principal primeiro.
pub fn monitors() -> Vec<Source> {
    unsafe extern "system" fn visit(monitor: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        unsafe {
            let list = &mut *(list.0 as *mut Vec<(bool, i32, HMONITOR, RECT)>);
            let mut info =
                MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(monitor, &mut info).as_bool() {
                let primary = info.dwFlags & MONITOR_IS_PRIMARY != 0;
                list.push((primary, info.rcMonitor.left, monitor, info.rcMonitor));
            }
        }
        true.into()
    }
    let mut found: Vec<(bool, i32, HMONITOR, RECT)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(visit), LPARAM(&raw mut found as isize));
    }
    found.sort_by_key(|(primary, left, ..)| (!*primary, *left));
    found
        .into_iter()
        .enumerate()
        .map(|(index, (primary, _, monitor, rect))| Source {
            id: SourceId::Monitor(monitor.0 as isize),
            title: format!(
                "Monitor {} · {}×{}{}",
                index + 1,
                rect.right - rect.left,
                rect.bottom - rect.top,
                if primary { " (principal)" } else { "" }
            ),
            app: String::new(),
        })
        .collect()
}

/// Janelas visíveis com título, fora as do próprio Keep.
pub fn windows() -> Vec<Source> {
    unsafe extern "system" fn visit(window: HWND, list: LPARAM) -> BOOL {
        unsafe {
            let list = &mut *(list.0 as *mut Vec<(u32, Source)>);
            if let Some((pid, title)) = shareable_title(window) {
                let id = SourceId::Window(window.0 as isize);
                list.push((pid, Source { id, title, app: String::new() }));
            }
        }
        true.into()
    }
    let mut found: Vec<(u32, Source)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&raw mut found as isize));
    }
    // A lista de processos dá os nomes sem abrir nenhum deles.
    let names: HashMap<u32, String> =
        sessions::processes().unwrap_or_default().into_iter().map(|p| (p.pid, p.exe)).collect();
    found
        .into_iter()
        .map(|(pid, window)| Source { app: names.get(&pid).cloned().unwrap_or_default(), ..window })
        .collect()
}

unsafe fn shareable_title(window: HWND) -> Option<(u32, String)> {
    unsafe {
        if !IsWindowVisible(window).as_bool()
            || IsIconic(window).as_bool()
            || window == GetShellWindow()
        {
            return None;
        }
        if GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
            return None;
        }
        // Janelas "ocultas pelo sistema", como apps da loja suspensos.
        let mut cloaked = 0u32;
        let query = DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
        if query.is_ok() && cloaked != 0 {
            return None;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(window, Some(&mut pid));
        if pid == std::process::id() {
            return None;
        }
        let mut title = [0u16; 256];
        let len = GetWindowTextW(window, &mut title).max(0) as usize;
        let title = String::from_utf16_lossy(&title[..len]);
        (!title.trim().is_empty()).then_some((pid, title))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(handle: isize, app: &str, title: &str) -> Source {
        Source { id: SourceId::Window(handle), title: title.into(), app: app.into() }
    }

    #[test]
    fn remembers_a_window_without_guessing_between_several() {
        let saved = SavedSource::Window { app: "cs2.exe".into(), title: "Counter-Strike 2".into() };
        let browser = SavedSource::Window { app: "firefox.exe".into(), title: "Video".into() };
        let windows = [
            window(1, "firefox.exe", "Banco"),
            window(2, "firefox.exe", "Video"),
            window(3, "cs2.exe", "Counter-Strike 2 - outro titulo"),
        ];
        assert_eq!(find(&saved, &[], &windows), Some(SourceId::Window(3)), "única do jogo");
        assert_eq!(find(&browser, &[], &windows), Some(SourceId::Window(2)));
        let changed = [window(1, "firefox.exe", "Banco"), window(4, "firefox.exe", "Email")];
        assert_eq!(find(&browser, &[], &changed), None);
        assert_eq!(find(&saved, &[], &changed), None);
        assert_eq!(
            describe(SourceId::Window(2), &[], &windows),
            Some(browser),
            "descreve o que foi escolhido"
        );
    }

    #[test]
    fn monitors_are_remembered_by_position() {
        let monitors = [Source { id: SourceId::Monitor(9), title: "1".into(), app: String::new() }];
        let saved = describe(SourceId::Monitor(9), &monitors, &[]).unwrap();
        assert_eq!(find(&saved, &monitors, &[]), Some(SourceId::Monitor(9)));
        assert_eq!(find(&SavedSource::Monitor { index: 1 }, &monitors, &[]), None);
    }
}
