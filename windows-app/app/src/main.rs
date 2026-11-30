// Sem janela de console nos builds publicados.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod logging;
mod ui;

use eframe::egui;

fn main() -> eframe::Result {
    logging::init();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Keep")
            .with_icon(window_icon())
            .with_inner_size([480.0, 720.0])
            .with_min_inner_size([420.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native("Keep", options, Box::new(|cc| Ok(Box::new(ui::KeepApp::new(cc)))))
}

fn window_icon() -> egui::IconData {
    let image = image::load_from_memory(include_bytes!("../assets/keep.png"))
        .expect("ícone embutido")
        .to_rgba8();
    let (width, height) = image.dimensions();
    egui::IconData { rgba: image.into_raw(), width, height }
}
