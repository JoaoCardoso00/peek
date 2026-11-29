//! Áudio: listar apps, capturar, mixar e codificar.

use std::time::Duration;

pub mod capture;
pub mod engine;
pub mod mixer;
pub mod opus;
pub mod sessions;

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
pub const FRAME_DURATION: Duration = Duration::from_millis(20);
/// Amostras intercaladas em um bloco de 20 ms.
pub const FRAME_LEN: usize = SAMPLE_RATE as usize / 50 * CHANNELS;
