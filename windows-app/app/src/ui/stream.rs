//! A tela principal: o que transmitir, com que qualidade e com que som.

use eframe::egui::{
    self, Align, Button, Color32, ComboBox, CornerRadius, Layout, RichText, ScrollArea, Sense, Ui,
    collapsing_header::{CollapsingState, paint_default_icon},
    vec2,
};
use keep::{
    audio::sessions::AudioApp,
    config::{AudioMode, AudioSelection, Config, MAX_VOLUME, Resolution},
    session::{Phase, Status},
};

use super::{
    KeepApp, Screen, StartWarning, Stream,
    widgets::{
        ACCENT, BACKGROUND, GREEN, Icon, RED, YELLOW, card, heading, help, icon_button, primary,
        section, shorten, watching,
    },
    window_label,
};

/// Altura da lista de programas antes de ganhar rolagem própria.
const APPS_HEIGHT: f32 = 168.0;

impl KeepApp {
    pub(super) fn header(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let size = vec2(40.0, 40.0);
            match &self.avatar {
                Some(texture) => {
                    ui.add(egui::Image::new(texture).fit_to_exact_size(size).corner_radius(20));
                }
                None => {
                    let (area, _) = ui.allocate_exact_size(size, Sense::hover());
                    ui.painter().circle_filled(area.center(), 20.0, ACCENT);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, Icon::Gear, "Configurações").clicked() {
                    self.screen = Screen::Settings;
                }
                // Uma consulta em andamento pode renovar a sessão; sair espera por ela.
                let idle = matches!(self.stream, Stream::Idle) && !self.usage_busy;
                if ui.add_enabled(idle, Button::new("Sair da conta")).clicked() {
                    self.log_out();
                    return;
                }
                // O nome ocupa o que sobrar, cortado se for longo.
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    if let Some(account) = &self.account {
                        let name = RichText::new(&account.user.name).size(18.0).strong();
                        ui.add(egui::Label::new(name).truncate());
                    }
                });
            });
        });
    }

    pub(super) fn welcome(&mut self, ui: &mut Ui) {
        ui.with_layout(Layout::top_down(Align::Max), |ui| {
            if icon_button(ui, Icon::Gear, "Configurações").clicked() {
                self.screen = Screen::Settings;
            }
        });
        ui.vertical_centered(|ui| {
            let width = ui.available_width().min(300.0);
            let logo =
                egui::Image::new(&self.logo).fit_to_exact_size(vec2(width, width * 9.0 / 16.0));
            ui.add(logo);
            ui.add_space(12.0);
            ui.label("Escolha o que aparece e o que se ouve.");
            ui.add_space(16.0);
            if self.login.is_some() {
                ui.spinner();
                ui.label("Conclua o login no navegador.");
                if ui.button("Cancelar").clicked() {
                    self.cancel_login();
                }
            } else {
                let ready = !self.config.server_url.is_empty();
                let button = primary("Entrar com Discord", ACCENT).min_size(vec2(240.0, 44.0));
                if ui.add_enabled(ready, button).clicked() {
                    self.log_in();
                }
                ui.weak("O Keep só lê o seu nome e a sua foto.");
                if ready && ui.link("Aviso de privacidade").clicked() {
                    self.open_privacy();
                }
                if !ready {
                    ui.colored_label(
                        YELLOW,
                        "Primeiro informe o servidor em Configurações, em Avançado.",
                    );
                }
            }
        });
    }

    pub(super) fn stream_screen(&mut self, ui: &mut Ui) {
        self.source_section(ui);
        self.quality_section(ui);
        self.audio_section(ui);
    }

    fn source_section(&mut self, ui: &mut Ui) {
        section(ui, "Tela", |ui| {
            let previous = self.source;
            let selected = self.source;
            let monitor = self.monitors.iter().find(|s| Some(s.id) == selected);
            let window = || self.windows.iter().find(|s| Some(s.id) == selected);
            let title = monitor
                .map(|s| s.title.clone())
                .or_else(|| window().map(|s| window_label(&s.title, s.id.is_minimized())));
            let title = title.unwrap_or_else(|| "Escolha uma tela".to_owned());
            let mut refresh = false;
            ui.horizontal(|ui| {
                // Reserva o botão e as margens da própria caixa.
                let width = (ui.available_width() - 56.0).max(120.0);
                let combo = ComboBox::from_id_salt("source")
                    .width(width)
                    // As janelas minimizadas alongam a lista.
                    .height(360.0)
                    .truncate()
                    .selected_text(title)
                    .show_ui(ui, |ui| {
                        for monitor in &self.monitors {
                            ui.selectable_value(&mut self.source, Some(monitor.id), &monitor.title);
                        }
                        if !self.windows.is_empty() {
                            ui.separator();
                            ui.weak("Janelas");
                        }
                        for window in &self.windows {
                            ui.selectable_value(
                                &mut self.source,
                                Some(window.id),
                                window_label(&window.title, window.id.is_minimized()),
                            );
                        }
                    });
                // Atualiza a lista ao abrir, para incluir janelas novas.
                let button = icon_button(ui, Icon::Refresh, "Atualizar a lista");
                refresh = combo.response.clicked() || button.clicked();
            });
            if self.source != previous {
                self.remember_source();
                if let (Stream::Live(session), Some(source)) = (&self.stream, self.source) {
                    session.set_source(source);
                }
            }
            if refresh {
                self.refresh_sources();
            }
            if matches!(self.stream, Stream::Idle)
                && let Some(name) = self.missing_source()
            {
                let name = shorten(&name, 40);
                ui.weak(format!("Aguardando “{name}”. Enquanto isso, vale a tela acima."));
            }
        });
    }

    /// Uma linha com o resumo; clicar mostra as opções.
    fn quality_section(&mut self, ui: &mut Ui) {
        let id = ui.make_persistent_id("quality");
        let mut state = CollapsingState::load_with_default_open(ui.ctx(), id, false);
        card(ui, |ui| {
            let row = ui
                .scope_builder(egui::UiBuilder::new().sense(Sense::click()), |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (area, icon) = ui.allocate_exact_size(vec2(12.0, 18.0), Sense::hover());
                        let icon = icon.with_new_rect(area.shrink2(vec2(1.0, 4.0)));
                        paint_default_icon(ui, state.openness(ui.ctx()), &icon);
                        // Sem seleção de texto, para o clique valer na linha toda.
                        ui.add(egui::Label::new(heading("Qualidade")).selectable(false));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let summary = RichText::new(summary(&self.config)).weak();
                            ui.add(egui::Label::new(summary).truncate().selectable(false));
                        });
                    });
                })
                .response
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if row.clicked() {
                state.toggle(ui);
            }
            state.show_body_unindented(ui, |ui| self.quality_options(ui));
        });
        state.store(ui.ctx());
    }

    fn quality_options(&mut self, ui: &mut Ui) {
        ui.separator();
        let idle = matches!(self.stream, Stream::Idle);
        egui::Grid::new("quality-grid").num_columns(2).spacing(vec2(12.0, 8.0)).show(ui, |ui| {
            ui.label("Resolução");
            ui.add_enabled_ui(idle, |ui| {
                ui.horizontal(|ui| {
                    for resolution in Resolution::ALL {
                        ui.selectable_value(
                            &mut self.config.resolution,
                            resolution,
                            resolution.label(),
                        );
                    }
                });
            });
            ui.end_row();

            ui.label("Fluidez");
            ui.add_enabled_ui(idle, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.config.fps, 30, "30 fps");
                    ui.selectable_value(&mut self.config.fps, 60, "60 fps");
                });
            });
            ui.end_row();

            // Fora do bloqueio: dá para trocar com a transmissão no ar.
            ui.label("Imagem");
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.config.stretch, false, "Original");
                ui.selectable_value(&mut self.config.stretch, true, "Esticada (16:9)");
                help(
                    ui,
                    "Esticada: jogos em 4:3 ou 5:4 preenchem a tela de quem assiste. \
                     Dá para trocar durante a transmissão.",
                );
            });
            ui.end_row();

            ui.label("Limite");
            ui.horizontal(|ui| {
                ui.add_enabled_ui(idle, |ui| {
                    let mut mbps = self.config.max_bitrate_kbps as f32 / 1000.0;
                    let slider = egui::Slider::new(&mut mbps, 1.5..=20.0)
                        .step_by(0.5)
                        .custom_formatter(|value, _| megabits(value as f32))
                        .custom_parser(parse_megabits);
                    if ui.add(slider).changed() {
                        self.config.max_bitrate_kbps = (mbps * 1000.0) as u32;
                    }
                });
                help(
                    ui,
                    "O máximo de envio do vídeo para cada pessoa. Diminua se o ping do jogo \
                     subir durante a transmissão. Com alguém assistindo pela retransmissão da \
                     Cloudflare, o vídeo fica em no máximo 8 Mbps para todos.",
                );
            });
            ui.end_row();
        });
        if !idle {
            ui.weak("Pare a transmissão para mudar resolução, fluidez e internet.");
        }
    }

    fn audio_section(&mut self, ui: &mut Ui) {
        let per_app = self.per_app;
        let apps = &self.apps;
        let audio = &mut self.config.audio;
        section(ui, "Áudio", |ui| {
            ui.horizontal(|ui| {
                ComboBox::from_id_salt("audio-mode")
                    .width((ui.available_width() - 48.0).max(120.0))
                    .selected_text(mode_label(audio.mode))
                    .show_ui(ui, |ui| {
                        for mode in [
                            AudioMode::Apps,
                            AudioMode::SystemExcept,
                            AudioMode::System,
                            AudioMode::Off,
                        ] {
                            let separate =
                                matches!(mode, AudioMode::Apps | AudioMode::SystemExcept);
                            ui.add_enabled_ui(per_app || !separate, |ui| {
                                ui.selectable_value(&mut audio.mode, mode, mode_label(mode));
                            });
                        }
                    });
                help(ui, mode_help(audio.mode));
            });
            if !per_app {
                ui.colored_label(
                    YELLOW,
                    "Não foi possível separar o som por app neste Windows. Se continuar assim, \
                     atualize o Windows ou escolha “Todo o som do computador”.",
                );
            }

            match audio.mode {
                AudioMode::Apps => app_list(ui, apps, audio),
                AudioMode::SystemExcept => {
                    ui.horizontal(|ui| {
                        ui.label("Deixar de fora");
                        let selected = audio
                            .except
                            .as_deref()
                            .map_or_else(|| "Escolha o app".to_owned(), AudioApp::display_name);
                        ComboBox::from_id_salt("except").selected_text(selected).show_ui(
                            ui,
                            |ui| {
                                for app in apps {
                                    ui.selectable_value(
                                        &mut audio.except,
                                        Some(app.exe.clone()),
                                        AudioApp::display_name(&app.exe),
                                    );
                                }
                            },
                        );
                    });
                }
                AudioMode::System => {
                    ui.weak("Inclui a chamada do Discord: quem assiste na call se ouve de volta.");
                }
                AudioMode::Off => {}
            }
            ui.separator();
            // Vale para tudo o que sai na transmissão, programas e microfone juntos.
            // Em duas linhas: numa só, não cabe na menor janela.
            ui.horizontal(|ui| {
                ui.label("Volume da transmissão");
                help(
                    ui,
                    "Ajusta tudo o que quem assiste ouve, inclusive o microfone se ele estiver \
                     ligado. O som no seu computador não muda.",
                );
            });
            ui.add(egui::Slider::new(&mut audio.volume, 0..=MAX_VOLUME).step_by(5.0).suffix("%"));
            ui.separator();
            ui.checkbox(&mut audio.microphone, "Incluir meu microfone");
        });
    }

    pub(super) fn controls(&mut self, ui: &mut Ui) {
        let status = match &self.stream {
            Stream::Live(session) => Some((session.status(), session.link.clone())),
            _ => None,
        };
        let wide = vec2(ui.available_width(), 42.0);
        if let Some((status, link)) = status {
            self.live_status(ui, &status, &link);
            if ui.add_sized(wide, primary("Parar transmissão", RED)).clicked() {
                self.stop_stream();
            }
            return;
        }
        match self.stream {
            Stream::Starting | Stream::Stopping => {
                ui.vertical_centered(|ui| {
                    ui.spinner();
                    ui.label(if matches!(self.stream, Stream::Starting) {
                        "Preparando a transmissão…"
                    } else {
                        "Encerrando…"
                    });
                });
            }
            _ => {
                let warning = self.selected_window_warning();
                let blocked = matches!(warning, Some(StartWarning::Blocked(_)));
                let ready = self.source.is_some() && !blocked;
                ui.vertical_centered(|ui| {
                    if let Some(StartWarning::Blocked(text) | StartWarning::NoPictureYet(text)) =
                        warning
                    {
                        ui.colored_label(YELLOW, text);
                    }
                    ui.checkbox(&mut self.config.announce, "Avisar no chat do Discord");
                });
                ui.add_enabled_ui(ready, |ui| {
                    if ui.add_sized(wide, primary("Iniciar transmissão", ACCENT)).clicked() {
                        self.start_stream();
                    }
                });
                if let Some((Some(keys), true)) = self.hotkey {
                    ui.vertical_centered(|ui| {
                        ui.weak(format!("Atalho: {keys}"));
                    });
                }
            }
        }
    }

    fn live_status(&mut self, ui: &mut Ui, status: &Status, link: &str) {
        ui.horizontal(|ui| {
            let (color, text) = match status.phase {
                Phase::Live => (RED, "AO VIVO"),
                Phase::Reconnecting => (YELLOW, "Reconectando…"),
                _ => (YELLOW, "Conectando…"),
            };
            // Desenhado: a fonte do app não tem o caractere de ponto cheio.
            let (dot, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            ui.painter().circle_filled(dot.center(), 5.0, color);
            ui.label(RichText::new(text).color(color).strong());
            let people = ui.label(watching(status.viewers.len()));
            if !status.viewers.is_empty() {
                people.on_hover_text(status.viewers.join("\n"));
            }
        });

        // Escala com raiz para sons baixos ficarem visíveis.
        let level = status.audio_level.clamp(0.0, 1.0).sqrt();
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
        ui.painter().rect_filled(area, CornerRadius::same(3), BACKGROUND);
        let mut filled = area;
        filled.set_width(area.width() * level);
        ui.painter().rect_filled(filled, CornerRadius::same(3), GREEN);

        let video = &status.video;
        let sent = format!("{:.1}", status.bitrate_kbps as f32 / 1000.0).replace('.', ",");
        let details = format!(
            "{}×{} · {} fps · {sent} Mbps · {}",
            video.width, video.height, video.fps, video.encoder,
        );
        ui.label(RichText::new(details).small().weak());
        if let Some(notice) = video.notice {
            ui.colored_label(YELLOW, notice);
        }
        if !video.hardware && video.width > 0 {
            ui.colored_label(YELLOW, "Sem encoder na placa de vídeo: usando o processador.");
        }
        if let Some(problem) = video.switch_problem {
            ui.colored_label(YELLOW, problem);
        }
        for problem in [&video.problem, &status.audio_problem].into_iter().flatten() {
            ui.colored_label(YELLOW, problem);
        }
        ui.horizontal(|ui| {
            if ui.button("Copiar link").clicked() {
                ui.ctx().copy_text(link.to_owned());
                self.link_copied = true;
            }
            if self.link_copied {
                ui.weak("Link copiado.");
            }
        });
    }
}

/// Programas com som, marcáveis. Apps marcados continuam na lista mesmo fechados.
fn app_list(ui: &mut Ui, apps: &[AudioApp], audio: &mut AudioSelection) {
    let closed: Vec<String> =
        audio.apps.iter().filter(|exe| !apps.iter().any(|a| &a.exe == *exe)).cloned().collect();
    if apps.is_empty() && closed.is_empty() {
        ui.weak("Os programas aparecem aqui quando usam o som.");
    } else {
        let rows = apps
            .iter()
            .map(|a| (a.exe.as_str(), if a.playing { "tocando" } else { "" }))
            .chain(closed.iter().map(|exe| (exe.as_str(), "fechado")));
        ScrollArea::vertical().id_salt("apps").max_height(APPS_HEIGHT).show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (exe, state) in rows {
                ui.horizontal(|ui| {
                    let mut marked = audio.apps.contains(exe);
                    if ui.checkbox(&mut marked, AudioApp::display_name(exe)).changed() {
                        if marked {
                            audio.apps.insert(exe.to_owned());
                        } else {
                            audio.apps.remove(exe);
                        }
                    }
                    if !state.is_empty() {
                        let color = if state == "tocando" { GREEN } else { Color32::GRAY };
                        ui.label(RichText::new(state).small().color(color));
                    }
                });
            }
        });
    }
    if audio.apps.is_empty() {
        ui.colored_label(YELLOW, "Nenhum app marcado: a transmissão fica sem som.");
    }
}

fn mode_label(mode: AudioMode) -> &'static str {
    match mode {
        AudioMode::Apps => "Só os apps marcados",
        AudioMode::SystemExcept => "Tudo, menos um app",
        AudioMode::System => "Todo o som do computador",
        AudioMode::Off => "Nenhum som de apps",
    }
}

fn mode_help(mode: AudioMode) -> &'static str {
    match mode {
        AudioMode::Apps => "Quem assiste ouve apenas os programas que você marcar.",
        AudioMode::SystemExcept => "Útil para tirar o Discord e ninguém ouvir a própria voz.",
        AudioMode::System => "Quem assiste ouve tudo o que toca no computador.",
        AudioMode::Off => "Nenhum programa é ouvido; só o microfone, se estiver marcado.",
    }
}

/// "7,5 Mbps", sem casas quando o valor é inteiro.
fn megabits(value: f32) -> String {
    format!("{value} Mbps").replace('.', ",")
}

/// Aceita o que a pessoa digitar no campo: "7,5", "7.5" ou "7,5 Mbps".
fn parse_megabits(text: &str) -> Option<f64> {
    let number = text.split_whitespace().next()?;
    number.replace(',', ".").parse().ok()
}
/// O que a linha "Qualidade" mostra fechada.
fn summary(config: &Config) -> String {
    let mut text = format!(
        "{} · {} fps · {}",
        config.resolution.label(),
        config.fps,
        megabits(config.max_bitrate_kbps as f32 / 1000.0)
    );
    if config.stretch {
        text.push_str(" · esticada");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_limit_typed_in_either_notation() {
        for text in ["7,5", "7.5", " 7,5 Mbps"] {
            assert_eq!(parse_megabits(text), Some(7.5), "{text}");
        }
        assert_eq!(parse_megabits("muito"), None);
        assert_eq!(parse_megabits(""), None);
    }

    #[test]
    fn summarizes_the_quality() {
        let mut config = Config { max_bitrate_kbps: 8_000, fps: 60, ..Config::default() };
        assert_eq!(summary(&config), "1080p · 60 fps · 8 Mbps");
        config.resolution = Resolution::Source;
        config.fps = 30;
        config.max_bitrate_kbps = 7_500;
        config.stretch = true;
        assert_eq!(summary(&config), "Original · 30 fps · 7,5 Mbps · esticada");
    }
}
