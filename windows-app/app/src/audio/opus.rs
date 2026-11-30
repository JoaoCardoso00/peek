//! Encoder Opus (libopus).

use std::ptr::NonNull;

use anyhow::{Result, bail};
use opusic_sys as ffi;

use super::{CHANNELS, FRAME_LEN, SAMPLE_RATE};

pub const BITRATE: i32 = 128_000;
/// De 0 a 10. A partir de 8 o libopus liga uma análise que custa mais de três vezes mais
/// e não se percebe nesse bitrate.
const COMPLEXITY: i32 = 5;
/// Maior pacote recomendado pela documentação do Opus.
const MAX_PACKET: usize = 4000;

pub struct OpusEncoder {
    encoder: NonNull<ffi::OpusEncoder>,
    packet: Box<[u8; MAX_PACKET]>,
}

// O estado do encoder pertence a um único dono e não usa dados da thread.
unsafe impl Send for OpusEncoder {}

impl OpusEncoder {
    pub fn new() -> Result<Self> {
        let mut error = 0;
        let raw = unsafe {
            ffi::opus_encoder_create(
                SAMPLE_RATE as _,
                CHANNELS as _,
                ffi::OPUS_APPLICATION_AUDIO,
                &mut error,
            )
        };
        let Some(encoder) = NonNull::new(raw).filter(|_| error == ffi::OPUS_OK) else {
            bail!("não foi possível criar o encoder Opus (código {error})");
        };
        unsafe {
            ffi::opus_encoder_ctl(encoder.as_ptr(), ffi::OPUS_SET_BITRATE_REQUEST, BITRATE);
            ffi::opus_encoder_ctl(encoder.as_ptr(), ffi::OPUS_SET_COMPLEXITY_REQUEST, COMPLEXITY);
            // Recupera pacotes perdidos sem retransmissão.
            ffi::opus_encoder_ctl(encoder.as_ptr(), ffi::OPUS_SET_INBAND_FEC_REQUEST, 1i32);
            ffi::opus_encoder_ctl(encoder.as_ptr(), ffi::OPUS_SET_PACKET_LOSS_PERC_REQUEST, 5i32);
        }
        Ok(Self { encoder, packet: Box::new([0; MAX_PACKET]) })
    }

    /// Codifica exatamente 20 ms de áudio estéreo intercalado.
    pub fn encode(&mut self, frame: &[f32]) -> Result<Vec<u8>> {
        if frame.len() != FRAME_LEN {
            bail!("bloco de áudio com tamanho inesperado: {}", frame.len());
        }
        let written = unsafe {
            ffi::opus_encode_float(
                self.encoder.as_ptr(),
                frame.as_ptr(),
                (FRAME_LEN / CHANNELS) as _,
                self.packet.as_mut_ptr(),
                MAX_PACKET as _,
            )
        };
        if written < 0 {
            bail!("falha ao codificar áudio (código {written})");
        }
        Ok(self.packet[..written as usize].to_vec())
    }
}

impl Drop for OpusEncoder {
    fn drop(&mut self) {
        unsafe { ffi::opus_encoder_destroy(self.encoder.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_a_frame() {
        let mut encoder = OpusEncoder::new().unwrap();
        let tone: Vec<f32> = (0..FRAME_LEN)
            .map(|i| ((i / 2) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        let packet = encoder.encode(&tone).unwrap();
        assert!(packet.len() > 10 && packet.len() < 1000, "{}", packet.len());
        assert!(encoder.encode(&tone[..10]).is_err());
    }
}
