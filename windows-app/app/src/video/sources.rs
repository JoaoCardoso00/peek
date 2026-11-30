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

    /// Uma janela aberta que está invisível ou escondida pelo Windows, como em outra área
    /// de trabalho: não se sabe quando voltará a entregar imagem. Minimizar não conta.
    pub fn is_hidden(self) -> bool {
        let Self::Window(handle) = self else {
            return false;
        };
        !self.is_gone() && unsafe { invisible_or_cloaked(hwnd(handle)) }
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
/// quando é a única do programa à vista, para não escolher a janela errada.
pub fn find(saved: &SavedSource, monitors: &[Source], windows: &[Source]) -> Option<SourceId> {
    find_with(saved, monitors, windows, SourceId::is_minimized)
}

fn find_with(
    saved: &SavedSource,
    monitors: &[Source],
    windows: &[Source],
    minimized: impl Fn(SourceId) -> bool,
) -> Option<SourceId> {
    match saved {
        SavedSource::Monitor { index } => monitors.get(*index).map(|monitor| monitor.id),
        SavedSource::Window { app, title } => {
            let same_app = windows.iter().filter(|w| !app.is_empty() && &w.app == app);
            if let Some(exact) = same_app.clone().find(|w| &w.title == title) {
                return Some(exact.id);
            }
            // Sem o título, só vale uma janela à vista: uma minimizada seria um palpite
            // que só apareceria na transmissão depois de restaurada.
            let mut visible = same_app.filter(|w| !minimized(w.id));
            let only = visible.next()?;
            visible.next().is_none().then_some(only.id)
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

/// Janelas abertas com título, inclusive as minimizadas, fora as do próprio Keep.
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

unsafe fn invisible_or_cloaked(window: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(window).as_bool() {
            return true;
        }
        // Janelas "ocultas pelo sistema", como apps da loja suspensos.
        let mut cloaked = 0u32;
        let query = DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
        query.is_ok() && cloaked != 0
    }
}

/// Se a janela é do tipo que aparece na lista, sem olhar de quem ela é.
unsafe fn listable(window: HWND) -> bool {
    unsafe {
        !(invisible_or_cloaked(window) || window == GetShellWindow())
            && GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 == 0
    }
}

unsafe fn shareable_title(window: HWND) -> Option<(u32, String)> {
    unsafe {
        if !listable(window) {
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
    fn tells_apart_a_minimized_a_hidden_and_a_closed_window() {
        use windows::{
            Win32::{
                Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute},
                UI::WindowsAndMessaging::{
                    CreateWindowExW, DestroyWindow, SW_HIDE, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE,
                    ShowWindow, WS_EX_TOOLWINDOW, WS_POPUP,
                },
            },
            core::w,
        };

        // Uma janela de verdade, fora da área visível, fora da barra de tarefas e sem foco.
        let window = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("keep-teste"),
                WS_POPUP,
                -32000,
                -32000,
                100,
                100,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let id = SourceId::Window(window.0 as isize);
        let show = |how| {
            let _ = unsafe { ShowWindow(window, how) };
        };
        assert!(id.is_hidden(), "criada sem aparecer");
        show(SW_SHOWNOACTIVATE);
        assert!(!id.is_hidden() && !id.is_minimized(), "à vista");
        show(SW_SHOWMINNOACTIVE);
        // Minimizada não é escondida: a imagem volta sozinha quando ela é restaurada.
        assert!(id.is_minimized() && !id.is_hidden(), "minimizada");
        show(SW_SHOWNOACTIVATE);
        show(SW_HIDE);
        assert!(id.is_hidden(), "invisível");
        show(SW_SHOWNOACTIVATE);
        // Escondida pelo gerenciador de janelas, como em outra área de trabalho. Alguns
        // ambientes sem tela não permitem pedir isso.
        let cloak = BOOL::from(true);
        let cloaked =
            unsafe { DwmSetWindowAttribute(window, DWMWA_CLOAK, (&raw const cloak).cast(), 4) };
        if cloaked.is_ok() {
            assert!(id.is_hidden(), "escondida pelo Windows");
        }
        unsafe { DestroyWindow(window) }.unwrap();
        // Fechada é outra situação, tratada à parte.
        assert!(id.is_gone() && !id.is_hidden());
        assert!(!SourceId::Monitor(1).is_hidden() && !SourceId::TestPattern.is_hidden());
    }

    #[test]
    fn a_minimized_window_is_listed_and_a_hidden_one_is_not() {
        use windows::{
            Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, SW_HIDE, SW_SHOWMINNOACTIVE, ShowWindow,
                WINDOW_EX_STYLE, WS_POPUP,
            },
            core::w,
        };

        // Uma janela comum, fora da área visível; minimizada sem tirar o foco de ninguém.
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("keep-teste"),
                WS_POPUP,
                -32000,
                -32000,
                100,
                100,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let show = |how| {
            let _ = unsafe { ShowWindow(window, how) };
        };
        show(SW_SHOWMINNOACTIVE);
        let minimized = unsafe { listable(window) };
        show(SW_HIDE);
        let hidden = unsafe { listable(window) };
        unsafe { DestroyWindow(window) }.unwrap();
        assert!(minimized, "um jogo minimizado precisa poder ser escolhido");
        assert!(!hidden);
    }

    #[test]
    fn a_minimized_window_is_chosen_only_by_its_exact_title() {
        let saved = SavedSource::Window { app: "firefox.exe".into(), title: "Video".into() };
        let pick = |windows: &[Source], minimized: &[isize]| {
            let is_minimized = |id| minimized.iter().any(|&handle| id == SourceId::Window(handle));
            find_with(&saved, &[], windows, is_minimized)
        };
        let other = [window(1, "firefox.exe", "Banco")];
        // Sobrou só outra janela do programa, minimizada: não é a que a pessoa escolheu.
        assert_eq!(pick(&other, &[1]), None);
        assert_eq!(pick(&other, &[]), Some(SourceId::Window(1)));
        // Uma minimizada não torna a visível ambígua.
        let two = [window(1, "firefox.exe", "Banco"), window(2, "firefox.exe", "Email")];
        assert_eq!(pick(&two, &[1]), Some(SourceId::Window(2)));
        // Com o título exato, minimizada vale.
        let exact = [window(3, "firefox.exe", "Video"), window(2, "firefox.exe", "Email")];
        assert_eq!(pick(&exact, &[3]), Some(SourceId::Window(3)));
    }

    #[test]
    fn monitors_are_remembered_by_position() {
        let monitors = [Source { id: SourceId::Monitor(9), title: "1".into(), app: String::new() }];
        let saved = describe(SourceId::Monitor(9), &monitors, &[]).unwrap();
        assert_eq!(find(&saved, &monitors, &[]), Some(SourceId::Monitor(9)));
        assert_eq!(find(&SavedSource::Monitor { index: 1 }, &monitors, &[]), None);
    }
}
