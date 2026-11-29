//! Percebe quando a imagem transmitida fica preta por um tempo, como em jogos em tela
//! cheia exclusiva. Copia alguns pontos a cada dois segundos, sem esperar pela placa.

use std::time::{Duration, Instant};

use anyhow::Result;
use windows::Win32::Graphics::{Direct3D11::*, Dxgi::Common::DXGI_FORMAT_NV12};

use super::gpu::Gpu;

const EVERY: Duration = Duration::from_secs(2);
/// Telas de carregamento escuras passam; mais que isso vale um aviso.
const BLACK_AFTER: Duration = Duration::from_secs(8);
/// Pontos amostrados em cada direção.
const GRID: u32 = 4;
const BLOCK: u32 = 4;
/// Brilho do preto em vídeo é 16.
const BLACK: u8 = 18;

#[derive(Default)]
struct Streak(Option<Instant>);

impl Streak {
    fn note(&mut self, now: Instant, black: bool) {
        if black {
            self.0.get_or_insert(now);
        } else {
            self.0 = None;
        }
    }

    fn long(&self, now: Instant) -> bool {
        self.0.is_some_and(|since| now.duration_since(since) >= BLACK_AFTER)
    }
}

pub struct BlackWatch {
    gpu: Gpu,
    samples: ID3D11Texture2D,
    /// Há uma cópia pedida e ainda não lida.
    pending: bool,
    checked: Option<Instant>,
    streak: Streak,
}

impl BlackWatch {
    pub fn new(gpu: &Gpu) -> Result<Self> {
        let samples = gpu.texture(
            GRID * GRID * BLOCK,
            2,
            DXGI_FORMAT_NV12,
            D3D11_USAGE_STAGING,
            0,
            D3D11_CPU_ACCESS_READ.0 as u32,
        )?;
        Ok(Self {
            gpu: gpu.clone(),
            samples,
            pending: false,
            checked: None,
            streak: Streak::default(),
        })
    }

    /// `image` é o quadro NV12 mais recente, do tamanho `size`. Devolve `true` quando
    /// ele está preto há algum tempo.
    pub fn check(&mut self, now: Instant, image: &ID3D11Texture2D, size: (u32, u32)) -> bool {
        if self.checked.is_none_or(|at| now.duration_since(at) >= EVERY) {
            self.checked = Some(now);
            if self.pending
                && let Some(black) = self.read()
            {
                self.pending = false;
                self.streak.note(now, black);
            }
            if !self.pending {
                self.copy(image, size);
                self.pending = true;
            }
        }
        self.streak.long(now)
    }

    fn copy(&self, image: &ID3D11Texture2D, (width, height): (u32, u32)) {
        // Os formatos de vídeo exigem coordenadas pares.
        let place = |size: u32, index: u32| (size * (2 * index + 1) / (2 * GRID)) & !1;
        for index in 0..GRID * GRID {
            let (left, top) = (place(width, index % GRID), place(height, index / GRID));
            let area =
                D3D11_BOX { left, top, front: 0, right: left + BLOCK, bottom: top + 2, back: 1 };
            unsafe {
                self.gpu.context.CopySubresourceRegion(
                    &self.samples,
                    0,
                    index * BLOCK,
                    0,
                    0,
                    image,
                    0,
                    Some(&area),
                );
            }
        }
        // Envia as cópias agora; sem isso a leitura sem espera pode nunca encontrá-las.
        unsafe { self.gpu.context.Flush() };
    }

    /// `None` se a placa ainda não terminou a cópia.
    fn read(&self) -> Option<bool> {
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.gpu
                .context
                .Map(
                    &self.samples,
                    0,
                    D3D11_MAP_READ,
                    D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                    Some(&mut map),
                )
                .ok()?;
            let width = (GRID * GRID * BLOCK) as usize;
            // As duas primeiras linhas do mapa são o brilho.
            let black = (0..2).all(|row| {
                let start = (map.pData as *const u8).add(row * map.RowPitch as usize);
                std::slice::from_raw_parts(start, width).iter().all(|&luma| luma <= BLACK)
            });
            self.gpu.context.Unmap(&self.samples, 0);
            Some(black)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warns_only_after_a_lasting_black_picture() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut streak = Streak::default();
        streak.note(at(0), true);
        assert!(!streak.long(at(7)));
        assert!(streak.long(at(8)));
        streak.note(at(10), false);
        assert!(!streak.long(at(20)));
        streak.note(at(20), true);
        assert!(!streak.long(at(22)), "a contagem recomeça");
    }
}
