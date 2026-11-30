//! A estrutura da janela: qual tela aparece, o que fica fixo e os avisos.

use eframe::egui::{self, Align, Button, Layout, ScrollArea, Ui};

use super::{
    KeepApp, SAVE_FAILED, Screen, Stream,
    widgets::{BACKGROUND, RED, SURFACE, card},
};

impl KeepApp {
    pub(super) fn draw(&mut self, ui: &mut Ui) {
        if self.restarting {
            ui.disable();
        }
        // Antes de tudo: as teclas apertadas agora são do novo atalho.
        self.capture_hotkey(ui);
        if self.screen == Screen::Settings && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            // Com uma lista aberta ou um campo em edição, o Esc é deles.
            let busy = egui::Popup::is_any_open(ui.ctx()) || ui.ctx().egui_wants_keyboard_input();
            if !busy {
                self.screen = Screen::Stream;
            }
        }
        let margin = egui::Margin::symmetric(16, 12);
        let bar = egui::Frame::new().fill(SURFACE).inner_margin(margin);
        let signed_in = self.account.is_some();

        // Antes das outras áreas, para ocupar a altura toda.
        self.sidebar(ui);
        match self.screen {
            // Sem login, o logotipo da tela de entrada já identifica o app.
            Screen::Stream if signed_in => {
                egui::Panel::top("header").frame(bar).show(ui, |ui| self.header(ui));
            }
            Screen::Stream => {}
            Screen::Settings => {
                egui::Panel::top("settings-header")
                    .frame(bar)
                    .show(ui, |ui| self.settings_header(ui));
            }
        }
        // Parar a transmissão continua à mão nas Configurações; iniciar, só na tela
        // principal.
        let streaming = !matches!(self.stream, Stream::Idle);
        if signed_in && (self.screen == Screen::Stream || streaming) {
            egui::Panel::bottom("controls").frame(bar).show(ui, |ui| self.controls(ui));
        }
        let body = egui::Frame::new().fill(BACKGROUND).inner_margin(margin);
        egui::CentralPanel::default().frame(body).show(ui, |ui| {
            // Cada tela guarda a própria posição de rolagem.
            ScrollArea::vertical().id_salt(self.screen).auto_shrink(false).show(ui, |ui| {
                self.messages(ui);
                match self.screen {
                    Screen::Stream if signed_in => self.stream_screen(ui),
                    Screen::Stream => self.welcome(ui),
                    Screen::Settings => self.settings_screen(ui),
                }
            });
        });
    }

    /// Atualização disponível e erros, no topo de qualquer tela.
    fn messages(&mut self, ui: &mut Ui) {
        let release = self.release.as_ref().filter(|_| !self.update_deferred);
        if let Some(version) = release.map(|release| release.version.clone()) {
            card(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("Versão {version} disponível."));
                    let idle = matches!(self.stream, Stream::Idle) && self.login.is_none();
                    let update = Button::new("Atualizar e reiniciar");
                    if ui.add_enabled(!self.update_busy && idle, update).clicked() {
                        self.download_update();
                    }
                    if !self.update_busy && ui.button("Depois").clicked() {
                        self.update_deferred = true;
                    }
                    if !idle {
                        ui.weak("Encerre a transmissão ou o login antes de atualizar.");
                    }
                });
                if self.update_busy {
                    ui.spinner();
                    ui.label(&self.update_status);
                }
            });
        }
        if self.save_warning && dismissible(ui, SAVE_FAILED) {
            self.save_warning = false;
        }
        if let Some(error) = &self.error
            && dismissible(ui, error)
        {
            self.error = None;
        }
    }
}

/// Um aviso em destaque; `true` quando a pessoa o fecha.
fn dismissible(ui: &mut Ui, text: &str) -> bool {
    let mut close = false;
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                close = ui.small_button("×").clicked();
                ui.with_layout(Layout::left_to_right(Align::Min).with_main_wrap(true), |ui| {
                    ui.colored_label(RED, text);
                });
            });
        });
    });
    close
}
