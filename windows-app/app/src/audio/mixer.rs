//! Junta várias fontes em um único fluxo estéreo de 48 kHz.

use std::{collections::VecDeque, sync::Mutex};

use super::{CHANNELS, SAMPLE_RATE};

const fn millis(ms: usize) -> usize {
    SAMPLE_RATE as usize / 1000 * ms * CHANNELS
}

/// Folga exigida antes de começar a consumir uma fonte, para absorver a variação do WASAPI.
const PRIME_EXTRA: usize = millis(10);
/// Acima disso a fonte está adiantada demais e é cortada para não acumular atraso.
const MAX_BUFFERED: usize = millis(120);
const TRIM_TO: usize = millis(50);

#[derive(Default)]
struct State {
    queue: VecDeque<f32>,
    primed: bool,
}

/// Fila entre a thread de captura de uma fonte e a thread do mixer.
#[derive(Default)]
pub struct SourceBuffer {
    state: Mutex<State>,
}

impl SourceBuffer {
    pub fn push(&self, samples: &[f32]) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.queue.extend(samples.iter().copied());
        trim(&mut state.queue);
    }

    pub fn push_silence(&self, len: usize) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.queue.extend(std::iter::repeat_n(0.0, len));
        trim(&mut state.queue);
    }

    /// Soma o que houver desta fonte em `out`. Fontes sem dados contribuem com silêncio.
    pub fn mix_into(&self, out: &mut [f32]) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.primed {
            if state.queue.len() < out.len() + PRIME_EXTRA {
                return;
            }
            state.primed = true;
        }
        let available = state.queue.len().min(out.len());
        for (slot, sample) in out.iter_mut().zip(state.queue.drain(..available)) {
            *slot += sample;
        }
        if available < out.len() {
            state.primed = false;
        }
    }
}

fn trim(queue: &mut VecDeque<f32>) {
    if queue.len() > MAX_BUFFERED {
        // Sempre em múltiplos de um quadro, para não trocar os canais.
        let excess = (queue.len() - TRIM_TO) / CHANNELS * CHANNELS;
        queue.drain(..excess);
    }
}

/// Pico máximo que o reforço de volume pode produzir.
const BOOST_CEILING: f32 = 0.95;
/// Quanto do caminho de volta ao volume pedido é percorrido a cada bloco de 20 ms.
const RELEASE: f32 = 0.05;
/// Amostras usadas para baixar o ganho sem estalo (2 ms).
const ATTACK: usize = millis(2);

/// Volume da transmissão. Acima de 100% funciona como limitador: um trecho alto reduz o
/// reforço na hora, que volta aos poucos, em vez de distorcer.
pub struct Gain {
    applied: f32,
}

impl Default for Gain {
    fn default() -> Self {
        Self { applied: 1.0 }
    }
}

impl Gain {
    pub fn apply(&mut self, frame: &mut [f32], wanted: f32) {
        let peak = frame.iter().fold(0f32, |peak, s| peak.max(s.abs()));
        // O limitador só reduz o reforço, nunca abaixo do volume original.
        let safe = if wanted > 1.0 && peak * wanted > BOOST_CEILING {
            (BOOST_CEILING / peak).max(1.0)
        } else {
            wanted
        };
        let start = self.applied;
        let falling = safe < start;
        // Pedidos do usuário (para baixo) e picos agem rápido; a volta é gradual.
        let end = if falling || wanted <= 1.0 { safe } else { start + (safe - start) * RELEASE };
        let ramp = if falling { ATTACK.min(frame.len()) } else { frame.len() };
        if start != 1.0 || end != 1.0 {
            for (index, sample) in frame.iter_mut().enumerate() {
                let progress = ((index / CHANNELS * CHANNELS) as f32 / ramp as f32).min(1.0);
                *sample *= start + (end - start) * progress;
            }
        }
        self.applied = end;
    }
}

/// Mantém sinais normais intactos e arredonda os picos em vez de estourar.
pub fn soft_clip(samples: &mut [f32]) {
    const KNEE: f32 = 0.9;
    for sample in samples {
        let magnitude = sample.abs();
        if magnitude > KNEE {
            let room = 1.0 - KNEE;
            *sample = (KNEE + room * ((magnitude - KNEE) / room).tanh()).copysign(*sample);
        } else if !sample.is_finite() {
            *sample = 0.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_headroom_then_sums_sources() {
        let a = SourceBuffer::default();
        let b = SourceBuffer::default();
        a.push(&vec![0.25; millis(40)]);
        b.push(&vec![0.5; millis(20)]); // ainda sem folga
        let mut out = vec![0.0; millis(20)];
        a.mix_into(&mut out);
        b.mix_into(&mut out);
        assert!(out.iter().all(|&s| s == 0.25));

        b.push(&vec![0.5; millis(20)]);
        out.fill(0.0);
        a.mix_into(&mut out);
        b.mix_into(&mut out);
        assert!(out.iter().all(|&s| s == 0.75));
    }

    #[test]
    fn drops_old_audio_instead_of_growing_latency() {
        let source = SourceBuffer::default();
        source.push(&vec![0.1; millis(500)]);
        assert_eq!(source.state.lock().unwrap().queue.len(), TRIM_TO);
    }

    #[test]
    fn underrun_fills_with_silence_and_reprimes() {
        let source = SourceBuffer::default();
        source.push(&vec![0.5; millis(35)]);
        let mut out = vec![0.0; millis(20)];
        source.mix_into(&mut out);
        out.fill(0.0);
        source.mix_into(&mut out);
        assert_eq!(out[millis(15) - 1], 0.5);
        assert_eq!(out[millis(15)], 0.0);
        assert!(!source.state.lock().unwrap().primed);
    }

    fn settle(gain: &mut Gain, level: f32, wanted: f32, frames: usize) -> f32 {
        let mut frame = vec![level; millis(20)];
        for _ in 0..frames {
            frame.fill(level);
            gain.apply(&mut frame, wanted);
        }
        *frame.last().unwrap()
    }

    #[test]
    fn full_volume_changes_nothing() {
        let mut frame = [0.99, -0.99, 0.2, -0.2];
        Gain::default().apply(&mut frame, 1.0);
        assert_eq!(frame, [0.99, -0.99, 0.2, -0.2]);
    }

    #[test]
    fn boosts_quiet_sound_and_lowers_on_request() {
        let mut gain = Gain::default();
        assert!((settle(&mut gain, 0.1, 3.0, 200) - 0.3).abs() < 0.001);
        assert!((settle(&mut gain, 0.1, 0.5, 2) - 0.05).abs() < 0.001);
        assert_eq!(settle(&mut gain, 0.1, 0.0, 2), 0.0);
    }

    #[test]
    fn limits_loud_sound_then_recovers_gradually() {
        let mut gain = Gain::default();
        settle(&mut gain, 0.1, 3.0, 200);
        // Um trecho alto reduz o reforço em 2 ms.
        let mut loud = vec![0.5; millis(20)];
        gain.apply(&mut loud, 3.0);
        assert!(loud[ATTACK..].iter().all(|&s| s <= BOOST_CEILING + 0.001));
        let next = settle(&mut gain, 0.1, 3.0, 1);
        assert!(next < 0.22, "{next}");
        assert!((settle(&mut gain, 0.1, 3.0, 200) - 0.3).abs() < 0.001);
        // Som que já era alto não é atenuado.
        assert!((settle(&mut gain, 0.98, 3.0, 5) - 0.98).abs() < 0.001);
    }

    #[test]
    fn soft_clip_limits_peaks_only() {
        let mut samples = [0.5, -0.9, 3.0, -3.0, f32::NAN];
        soft_clip(&mut samples);
        assert_eq!(&samples[..2], &[0.5, -0.9]);
        assert!(samples[2] > 0.9 && samples[2] <= 1.0);
        assert!(samples[3] < -0.9 && samples[3] >= -1.0);
        assert_eq!(samples[4], 0.0);
    }
}
