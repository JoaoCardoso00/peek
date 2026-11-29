//! Escolhe o bitrate do vídeo. Um único encode serve a todos, então vale o pior caso.

/// Banda de envio dividida entre os espectadores (mesmo valor da versão web).
pub const UPLOAD_BUDGET_KBPS: u32 = 32_000;
/// Abaixo disso a imagem deixa de ser útil; um espectador lento não derruba os outros além daqui.
pub const FLOOR_KBPS: u32 = 1_200;
/// Teto do vídeo enquanto alguém assiste por um relay TURN, que gasta a franquia da
/// Cloudflare. É o valor do vídeo: áudio, protocolos e reenvios vão além dele.
pub const RELAY_CEILING_KBPS: u32 = 8_000;
const START_KBPS: u32 = 4_000;

/// Abaixo disto por alguns segundos, o vídeo passa para menos quadros.
const REDUCE_BELOW_KBPS: u32 = 2_000;
const REDUCE_AFTER_SECONDS: u32 = 5;
/// Só volta com folga e por mais tempo, para não ficar alternando.
const RESTORE_FROM_KBPS: u32 = 3_200;
const RESTORE_AFTER_SECONDS: u32 = 10;
const REDUCED_FPS: u32 = 30;

/// O que os espectadores relataram recentemente.
#[derive(Clone, Copy, Debug, Default)]
pub struct Feedback {
    pub viewers: u32,
    /// Novo teto de um navegador que percebeu congestionamento desde a última leitura.
    pub backoff_kbps: Option<u32>,
    /// Maior fração de pacotes perdidos, de 0 a 1.
    pub loss: f32,
    /// Algum espectador conectado recebe o vídeo por um relay TURN.
    pub relayed: bool,
}

/// Cada sinal de congestionamento reduz no máximo até esta fração.
const MAX_STEP_DOWN: f32 = 0.7;

pub struct Controller {
    /// O limite escolhido por quem transmite; os tetos temporários não o alteram.
    max_kbps: u32,
    /// O teto da última leitura.
    ceiling: u32,
    current: f32,
}

impl Controller {
    pub fn new(max_kbps: u32) -> Self {
        Self { max_kbps, ceiling: max_kbps, current: max_kbps.min(START_KBPS) as f32 }
    }

    /// Chamado uma vez por segundo.
    pub fn update(&mut self, feedback: Feedback) -> u32 {
        let relay = if feedback.relayed { RELAY_CEILING_KBPS } else { u32::MAX };
        let ceiling = self.max_kbps.min(UPLOAD_BUDGET_KBPS / feedback.viewers.max(1)).min(relay);
        let floor = FLOOR_KBPS.min(self.max_kbps);
        self.ceiling = ceiling.max(floor);
        let ceiling = self.ceiling as f32;

        let limit = feedback.backoff_kbps.map(|kbps| kbps as f32).filter(|&l| l < self.current);
        if feedback.loss > 0.10 {
            self.current *= 1.0 - 0.5 * feedback.loss.min(1.0);
        } else if feedback.loss < 0.02 && limit.is_none() {
            self.current *= 1.08;
        }
        if let Some(limit) = limit {
            self.current = self.current.min(limit.max(self.current * MAX_STEP_DOWN));
        }
        self.current = self.current.clamp(floor as f32, ceiling);
        self.current as u32
    }

    /// O valor que um encoder em `encoder_kbps` deve passar a usar, se valer o ajuste.
    /// Pequenas oscilações não valem, mas passar do teto ou chegar nele vale sempre.
    pub fn adjustment(&self, encoder_kbps: u32) -> Option<u32> {
        let target = self.current as u32;
        let worth = encoder_kbps > self.ceiling
            || (target == self.ceiling && target != encoder_kbps)
            || target.abs_diff(encoder_kbps) * 20 > encoder_kbps;
        worth.then_some(target)
    }
}

/// Com pouca banda, menos quadros deixam cada um mais nítido e poupam trabalho dos
/// dois lados.
#[derive(Default)]
pub struct FrameRate {
    reduced: bool,
    streak: u32,
}

impl FrameRate {
    /// Chamado uma vez por segundo. Devolve o teto de quadros por segundo; 0 usa o
    /// configurado.
    pub fn update(&mut self, kbps: u32) -> u32 {
        let (crossed, needed) = if self.reduced {
            (kbps >= RESTORE_FROM_KBPS, RESTORE_AFTER_SECONDS)
        } else {
            (kbps < REDUCE_BELOW_KBPS, REDUCE_AFTER_SECONDS)
        };
        self.streak = if crossed { self.streak + 1 } else { 0 };
        if self.streak >= needed {
            self.reduced = !self.reduced;
            self.streak = 0;
        }
        if self.reduced { REDUCED_FPS } else { 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(controller: &mut Controller, feedback: Feedback, seconds: u32) -> u32 {
        (0..seconds).map(|_| controller.update(feedback)).last().unwrap()
    }

    #[test]
    fn fewer_frames_only_after_a_lasting_drop() {
        let mut rate = FrameRate::default();
        let mut feed = |kbps, seconds| (0..seconds).map(|_| rate.update(kbps)).last().unwrap();
        assert_eq!(feed(1_500, 4), 0);
        assert_eq!(feed(5_000, 1), 0, "uma melhora zera a contagem");
        assert_eq!(feed(1_500, 5), 30);
        // Entre os dois limites, nada muda.
        assert_eq!(feed(2_500, 60), 30);
        assert_eq!(feed(4_000, 9), 30);
        assert_eq!(feed(4_000, 1), 0);
    }

    #[test]
    fn climbs_to_the_maximum_on_a_clean_network() {
        let mut c = Controller::new(8_000);
        let clean = Feedback { viewers: 2, ..Default::default() };
        assert!(c.update(clean) < 8_000);
        assert_eq!(run(&mut c, clean, 30), 8_000);
    }

    #[test]
    fn shares_the_upload_budget() {
        let mut c = Controller::new(8_000);
        let crowd = Feedback { viewers: 10, ..Default::default() };
        assert_eq!(run(&mut c, crowd, 30), 3_200);
    }

    #[test]
    fn backs_off_on_loss_but_keeps_a_floor() {
        let mut c = Controller::new(8_000);
        run(&mut c, Feedback { viewers: 1, ..Default::default() }, 30);
        let lossy = Feedback { viewers: 1, loss: 0.3, ..Default::default() };
        assert!(c.update(lossy) < 7_000);
        assert_eq!(run(&mut c, lossy, 60), FLOOR_KBPS);
    }

    #[test]
    fn steps_down_gradually_when_a_browser_sees_congestion() {
        let clean = Feedback { viewers: 1, ..Default::default() };
        let mut c = Controller::new(8_000);
        run(&mut c, clean, 30);
        let congested = Feedback { backoff_kbps: Some(100), ..clean };
        assert_eq!(c.update(congested), 5_600);
        // E volta a subir quando o aviso para.
        assert!(c.update(clean) > 5_600);
        assert_eq!(run(&mut c, clean, 30), 8_000);
    }

    #[test]
    fn an_estimate_above_the_current_rate_changes_nothing() {
        let mut c = Controller::new(8_000);
        let feedback = Feedback { viewers: 1, backoff_kbps: Some(50_000), ..Default::default() };
        assert_eq!(run(&mut c, feedback, 30), 8_000);
    }

    const DIRECT: Feedback = Feedback { viewers: 1, backoff_kbps: None, loss: 0.0, relayed: false };
    const RELAYED: Feedback = Feedback { relayed: true, ..DIRECT };

    #[test]
    fn direct_viewers_get_the_chosen_limit() {
        let mut c = Controller::new(20_000);
        assert_eq!(run(&mut c, DIRECT, 40), 20_000);
    }

    #[test]
    fn a_relay_caps_the_video_at_once_and_its_end_releases_it_gradually() {
        let mut c = Controller::new(20_000);
        run(&mut c, DIRECT, 40);
        assert_eq!(c.update(RELAYED), RELAY_CEILING_KBPS);
        assert_eq!(run(&mut c, RELAYED, 60), RELAY_CEILING_KBPS);
        // Sem relay, sobe um passo por segundo até o limite escolhido, que não mudou.
        assert_eq!(c.update(DIRECT), 8_640);
        assert_eq!(run(&mut c, DIRECT, 40), 20_000);
    }

    #[test]
    fn a_limit_below_the_relay_ceiling_stays() {
        let mut c = Controller::new(5_000);
        assert_eq!(run(&mut c, RELAYED, 30), 5_000);
        assert_eq!(run(&mut c, DIRECT, 30), 5_000);
    }

    #[test]
    fn congestion_and_the_upload_budget_still_apply_through_a_relay() {
        let mut c = Controller::new(20_000);
        let crowd = Feedback { viewers: 10, ..RELAYED };
        assert_eq!(run(&mut c, crowd, 30), 3_200);
        run(&mut c, RELAYED, 40);
        assert!(c.update(Feedback { loss: 0.3, ..RELAYED }) < 7_000);
        run(&mut c, RELAYED, 40);
        assert_eq!(c.update(Feedback { backoff_kbps: Some(100), ..RELAYED }), 5_600);
    }

    #[test]
    fn small_changes_wait_but_the_ceiling_is_always_applied() {
        let mut c = Controller::new(15_000);
        run(&mut c, DIRECT, 40);
        // No topo, o encoder chega ao limite mesmo estando perto dele.
        assert_eq!(c.adjustment(14_600), Some(15_000));
        assert_eq!(c.adjustment(15_000), None);
        c.update(RELAYED);
        // Pouco acima do teto: menos de 5% de diferença, mas precisa baixar.
        assert_eq!(c.adjustment(8_300), Some(8_000));
        assert_eq!(c.adjustment(8_000), None);
        // Abaixo do teto, uma oscilação pequena não mexe no encoder.
        c.update(Feedback { loss: 0.11, ..RELAYED });
        let target = c.update(Feedback { loss: 0.05, ..RELAYED });
        assert!(target < 8_000);
        assert_eq!(c.adjustment(target + target / 50), None);
        assert_eq!(c.adjustment(target * 2 / 3), Some(target));
    }
}
