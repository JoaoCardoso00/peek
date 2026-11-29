//! Só em builds de desenvolvimento: `KEEP_UI_PREVIEW=imagem.png` abre a janela com um
//! usuário fictício, salva uma imagem dela e fecha. Não grava configurações.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use eframe::egui;

pub struct Preview {
    path: PathBuf,
    started: Instant,
    requested: bool,
}

impl Preview {
    pub fn from_env() -> Option<Self> {
        let path = std::env::var_os("KEEP_UI_PREVIEW")?.into();
        Some(Self { path, started: Instant::now(), requested: false })
    }

    pub fn step(&mut self, context: &egui::Context) {
        context.request_repaint_after(Duration::from_millis(100));
        if self.requested || self.started.elapsed() < Duration::from_secs(4) {
            return;
        }
        self.requested = true;
        let (path, closing) = (self.path.clone(), context.clone());
        context.send_viewport_cmd(egui::ViewportCommand::Screenshot(
            egui::ScreenshotCallback::new(move |image| {
                let [width, height] = image.size;
                let pixels: Vec<u8> = image.pixels.iter().flat_map(|p| p.to_array()).collect();
                match image::save_buffer(
                    &path,
                    &pixels,
                    width as u32,
                    height as u32,
                    image::ExtendedColorType::Rgba8,
                ) {
                    Ok(()) => log::info!("prévia salva em {}", path.display()),
                    Err(error) => log::error!("prévia não salva: {error}"),
                }
                closing.send_viewport_cmd(egui::ViewportCommand::Close);
                closing.request_repaint();
            }),
        ));
    }
}
