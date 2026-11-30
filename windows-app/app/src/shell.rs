//! Integrações simples com o Windows.

use std::path::Path;

use anyhow::{Result, bail};
use windows::{
    Win32::{
        Foundation::{FILETIME, SYSTEMTIME},
        System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime},
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    },
    core::{HSTRING, w},
};

/// Dia e hora no fuso deste computador, como "29/11 22:45", a partir de milissegundos
/// desde 1970.
pub fn local_time(unix_ms: u64) -> Option<String> {
    // O Windows conta intervalos de 100 ns desde 1601.
    const UNIX_EPOCH: u64 = 116_444_736_000_000_000;
    let ticks = unix_ms.checked_mul(10_000)?.checked_add(UNIX_EPOCH)?;
    let file = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        FileTimeToSystemTime(&file, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some(format!("{:02}/{:02} {:02}:{:02}", local.wDay, local.wMonth, local.wHour, local.wMinute))
}

/// Abre um endereço no navegador padrão. Só `http(s)`: nada de executar arquivos.
pub fn open_url(url: &str) -> Result<()> {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        bail!("endereço não permitido");
    }
    let result =
        unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(url), None, None, SW_SHOWNORMAL) };
    if result.0 as usize <= 32 {
        bail!("não foi possível abrir o navegador");
    }
    Ok(())
}

/// Abre uma pasta no Explorador de Arquivos.
pub fn open_folder(path: &Path) -> Result<()> {
    if !path.is_dir() {
        bail!("a pasta não existe");
    }
    let result = unsafe {
        ShellExecuteW(None, w!("explore"), &HSTRING::from(path), None, None, SW_SHOWNORMAL)
    };
    if result.0 as usize <= 32 {
        bail!("não foi possível abrir {}", path.display());
    }
    Ok(())
}

/// Abre um arquivo de texto no programa padrão do Windows.
pub fn open_text_file(path: &Path) -> Result<()> {
    if path.extension().and_then(|e| e.to_str()) != Some("txt") {
        bail!("arquivo não permitido");
    }
    let result =
        unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(path), None, None, SW_SHOWNORMAL) };
    if result.0 as usize <= 32 {
        bail!("não foi possível abrir {}", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_time_shows_day_and_hour() {
        // Meio-dia de 15 de junho de 2026 (UTC): o mesmo dia ou o vizinho em qualquer fuso.
        let shown = local_time(1_781_524_800_000).unwrap();
        assert!(shown.starts_with("15/06 ") || shown.starts_with("16/06 "), "{shown}");
        assert_eq!(shown.len(), 11);
        assert_eq!(local_time(u64::MAX), None);
    }
}
