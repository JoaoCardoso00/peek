//! Barra lateral com quem está ao vivo, à maneira da lista de servidores do Discord:
//! só as fotos, e o nome ao passar o mouse.

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Sense, Stroke, StrokeKind, Ui, vec2};
use keep::{
    lives::{Live, Update, Watcher},
    shell,
};

use super::{
    Event, KeepApp,
    widgets::{ACCENT, GREEN, RED, SIDEBAR, SURFACE, YELLOW, watching},
};

const WIDTH: f32 = 60.0;
const PHOTO: f32 = 40.0;
/// Espaço em volta da foto para o anel não ser cortado.
const RING: f32 = 2.0;
/// Cinza dos avisos da barra.
const MUTED: Color32 = Color32::from_rgb(128, 132, 142);
/// Janela fora de vista por esse tempo fecha a conexão: ninguém está olhando a lista.
const HIDDEN_LIMIT: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct LiveList {
    /// A conexão e de quem ela é: servidor e conta.
    watcher: Option<((String, String), Watcher)>,
    pub(super) lives: Vec<Live>,
    pub(super) problem: Option<String>,
    /// A conexão está entregando listas; uma queda desliga. Sem isso, "vazia" ainda não
    /// quer dizer nada.
    connected: bool,
    hidden_since: Option<Instant>,
}

/// O que a barra mostra quando não há fotos.
#[derive(Debug, PartialEq, Eq)]
enum Placeholder<'a> {
    Loading,
    Empty,
    Unavailable(&'a str),
}

impl LiveList {
    fn apply(&mut self, update: Update) {
        match update {
            Update::Lives(lives) => {
                self.lives = lives;
                self.problem = None;
                self.connected = true;
            }
            Update::Offline(problem) => {
                self.lives.clear();
                // A queda de uma conexão que funcionava é rotina, e a nova tentativa vem
                // em segundos: só a falha dela vira aviso.
                let routine = std::mem::take(&mut self.connected);
                self.problem = (!routine).then_some(problem);
            }
        }
    }

    /// Esquece o que veio da conexão anterior.
    fn reset(&mut self) {
        self.watcher = None;
        self.lives.clear();
        self.problem = None;
        self.connected = false;
    }

    fn placeholder(&self) -> Option<Placeholder<'_>> {
        if !self.lives.is_empty() {
            return None;
        }
        Some(match &self.problem {
            Some(problem) => Placeholder::Unavailable(problem),
            None if self.connected => Placeholder::Empty,
            None => Placeholder::Loading,
        })
    }
}

impl KeepApp {
    /// Liga a conexão enquanto há login e a janela está à vista.
    pub(super) fn sync_lives(&mut self, hidden: bool) {
        #[cfg(debug_assertions)]
        if self.preview.is_some() {
            return;
        }
        if hidden {
            self.live_list.hidden_since.get_or_insert_with(Instant::now);
        } else {
            self.live_list.hidden_since = None;
        }
        let away = self.live_list.hidden_since.is_some_and(|since| since.elapsed() >= HIDDEN_LIMIT);
        let wanted = self
            .account
            .as_ref()
            .filter(|_| !away && self.login.is_none())
            .map(|account| (self.config.server_url.as_str(), account.user.id.as_str()));
        let watched = self.live_list.watcher.as_ref();
        if watched.map(|((server, user), _)| (server.as_str(), user.as_str())) == wanted {
            return;
        }
        let wanted = wanted.map(|(server, user)| (server.to_owned(), user.to_owned()));
        self.live_list.reset();
        let (Some(key), Some(account), Ok(server)) = (wanted, self.account.clone(), self.server())
        else {
            return;
        };
        // Novidades de uma conexão já trocada são ignoradas pela chave.
        let (updates, renewals) = (self.mailbox.clone(), self.mailbox.clone());
        let owner = key.clone();
        let watcher = Watcher::start(
            server,
            account,
            move |update| {
                updates.post(Event::Lives(owner.clone(), update));
            },
            move |account| {
                renewals.post(Event::Renewed(Box::new(account)));
            },
        );
        match watcher {
            Ok(watcher) => self.live_list.watcher = Some((key, watcher)),
            Err(error) => {
                log::warn!("lista de lives indisponível: {error:#}");
                self.live_list.problem =
                    Some("Não foi possível abrir a lista de lives.".to_owned());
            }
        }
    }

    pub(super) fn receive_lives(&mut self, owner: (String, String), update: Update) {
        if self.live_list.watcher.as_ref().is_none_or(|(key, _)| *key != owner) {
            return;
        }
        if let Update::Lives(lives) = &update {
            for url in lives.iter().filter_map(|live| live.avatar_url.clone()) {
                self.fetch_photo(url);
            }
        }
        self.live_list.apply(update);
    }

    /// Aparece para quem entrou na conta, mesmo sem ninguém ao vivo.
    pub(super) fn sidebar(&mut self, ui: &mut Ui) {
        if self.account.is_none() {
            return;
        }
        let side = ((WIDTH - PHOTO - 2.0 * RING) / 2.0) as i8;
        let margin = egui::Margin::symmetric(side, 8);
        let frame = egui::Frame::new().fill(SIDEBAR).inner_margin(margin);
        egui::Panel::left("lives")
            .frame(frame)
            .resizable(false)
            .show_separator_line(false)
            .exact_size(WIDTH)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 6.0;
                        // Emprestada por um instante, para não copiar a lista a cada desenho.
                        let lives = std::mem::take(&mut self.live_list.lives);
                        for live in &lives {
                            self.live_button(ui, live);
                        }
                        self.live_list.lives = lives;
                        if let Some(placeholder) = self.live_list.placeholder() {
                            placeholder_icon(ui, &placeholder);
                        }
                    });
            });
    }

    fn live_button(&mut self, ui: &mut Ui, live: &Live) {
        let (space, response) =
            ui.allocate_exact_size(vec2(PHOTO, PHOTO) + vec2(RING, RING) * 2.0, Sense::click());
        let area = space.shrink(RING);
        let mine = self.account.as_ref().is_some_and(|a| a.user.id == live.host_id);
        // Como no Discord, o círculo vira um quadrado arredondado sob o mouse.
        let round = ui.ctx().animate_bool(response.id, response.hovered());
        let corner = CornerRadius::same(egui::lerp(PHOTO / 2.0..=12.0, round).round() as u8);
        let photo = live.avatar_url.as_ref().and_then(|url| self.photos.get(url));
        match photo {
            Some(Some(texture)) => {
                egui::Image::new(texture).corner_radius(corner).paint_at(ui, area);
            }
            _ => {
                ui.painter().rect_filled(area, corner, ACCENT);
                ui.painter().text(
                    area.center(),
                    egui::Align2::CENTER_CENTER,
                    initial(&live.name),
                    egui::FontId::proportional(18.0),
                    Color32::WHITE,
                );
            }
        }
        let ring = if mine { GREEN } else { RED };
        ui.painter().rect_stroke(area, corner, Stroke::new(RING, ring), StrokeKind::Outside);
        let response = response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(describe(live, mine));
        if response.clicked()
            && let Err(error) = shell::open_url(&live.url)
        {
            self.error = Some(error.to_string());
        }
    }
}

/// Ocupa o lugar das fotos: um sinal de transmissão apagado, ou "!" sem a lista. Sem anel,
/// para não ser confundido com alguém ao vivo, e sem clique.
fn placeholder_icon(ui: &mut Ui, placeholder: &Placeholder) {
    let (space, response) =
        ui.allocate_exact_size(vec2(PHOTO, PHOTO) + vec2(RING, RING) * 2.0, Sense::hover());
    let center = space.center();
    let painter = ui.painter();
    painter.circle_filled(center, PHOTO / 2.0, SURFACE);
    let text = match placeholder {
        Placeholder::Unavailable(problem) => {
            painter.text(
                center,
                egui::Align2::CENTER_CENTER,
                "!",
                egui::FontId::proportional(20.0),
                YELLOW,
            );
            format!("Lista de lives indisponível\n{problem}")
        }
        Placeholder::Loading | Placeholder::Empty => {
            painter.circle_filled(center, 2.6, MUTED);
            // Duas ondas de cada lado do ponto.
            for radius in [7.0, 12.0] {
                for middle in [0.0, std::f32::consts::PI] {
                    let arc = (0..=16)
                        .map(|step| {
                            let angle = middle - 0.75 + step as f32 / 16.0 * 1.5;
                            center + egui::Vec2::angled(angle) * radius
                        })
                        .collect();
                    painter.add(egui::Shape::line(arc, Stroke::new(1.6, MUTED)));
                }
            }
            if *placeholder == Placeholder::Empty {
                "Ninguém ao vivo agora".to_owned()
            } else {
                "Carregando a lista de lives…".to_owned()
            }
        }
    };
    response.on_hover_text(text);
}

fn initial(name: &str) -> String {
    name.chars().next().map_or_else(|| "?".into(), |c| c.to_uppercase().collect())
}

fn describe(live: &Live, mine: bool) -> String {
    let who = if mine { format!("{} (você)", live.name) } else { live.name.clone() };
    let people = watching(live.viewers as usize);
    format!("{who}\n{people}\nClique para assistir")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_says_nobody_is_live_only_once_a_list_arrived() {
        let mut list = LiveList::default();
        assert_eq!(list.placeholder(), Some(Placeholder::Loading));
        list.apply(Update::Lives(Vec::new()));
        assert_eq!(list.placeholder(), Some(Placeholder::Empty));
        // Uma queda de rotina (o servidor renova a conexão de hora em hora) não é alarme:
        // só quando a nova tentativa também falha.
        list.apply(Update::Offline("A conexão caiu.".into()));
        assert_eq!(list.placeholder(), Some(Placeholder::Loading));
        // Sem conexão não se sabe se há alguém ao vivo.
        list.apply(Update::Offline("Sem rede.".into()));
        assert_eq!(list.placeholder(), Some(Placeholder::Unavailable("Sem rede.")));
        let live = Live {
            room_id: "sala".into(),
            host_id: "1".into(),
            name: "Ana".into(),
            avatar_url: None,
            url: "https://keep.example/s/sala".into(),
            viewers: 0,
        };
        list.apply(Update::Lives(vec![live]));
        assert_eq!(list.placeholder(), None, "com fotos não há aviso");
    }
}
