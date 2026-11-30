//! Diagnóstico de áudio.
//!
//! ```text
//! cargo run --example audio_probe                        # lista os apps com áudio
//! cargo run --example audio_probe -- chrome.exe 5 a.wav  # grava 5 s só do Chrome
//! cargo run --example audio_probe -- pid:1234 5 a.wav    # grava só um processo
//! cargo run --example audio_probe -- system 5 a.wav      # grava o sistema inteiro
//! ```

use std::{
    fs,
    io::Write,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result};
use keep::{
    audio::{
        SAMPLE_RATE,
        capture::{Capture, CaptureKind, process_loopback_supported},
        engine::AudioEngine,
        sessions,
    },
    config::{AudioMode, AudioSelection},
};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(target) = args.first() else {
        println!("captura por app suportada: {}", process_loopback_supported());
        for app in sessions::audio_apps()? {
            println!("{} {}", if app.playing { "▶" } else { " " }, app.exe);
        }
        return Ok(());
    };
    let seconds: u64 = args.get(1).context("faltam os segundos")?.parse()?;
    let path = args.get(2).context("falta o arquivo de saída")?;

    let recorded = Arc::new(Mutex::new(Vec::<f32>::new()));
    if let Some(pid) = target.strip_prefix("pid:").map(str::parse::<u32>).transpose()? {
        // Captura direta de um PID, sem o gerenciador.
        let capture = Capture::start(CaptureKind::Process(pid))?;
        let mut out = vec![0f32; keep::audio::FRAME_LEN];
        for _ in 0..seconds * 50 {
            std::thread::sleep(Duration::from_millis(20));
            out.fill(0.0);
            capture.buffer.mix_into(&mut out);
            recorded.lock().unwrap().extend_from_slice(&out);
        }
    } else {
        let mut selection = AudioSelection::default();
        if target == "system" {
            selection.mode = AudioMode::System;
        } else {
            selection.apps.insert(target.to_lowercase());
        }
        let sink = recorded.clone();
        let engine = AudioEngine::start(Arc::new(Mutex::new(selection)), move |frame| {
            sink.lock().unwrap().extend_from_slice(frame);
        })?;
        std::thread::sleep(Duration::from_secs(seconds));
        if let Some(problem) = engine.problem() {
            println!("aviso: {problem}");
        }
    }

    let samples = recorded.lock().unwrap();
    let peak = samples.iter().fold(0f32, |peak, s| peak.max(s.abs()));
    let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt();
    write_wav(path, &samples)?;
    println!("{} amostras, pico {peak:.4}, rms {rms:.4} -> {path}", samples.len());
    Ok(())
}

fn write_wav(path: &str, samples: &[f32]) -> Result<()> {
    let mut file = std::io::BufWriter::new(fs::File::create(path)?);
    let data = samples.len() as u32 * 2;
    file.write_all(b"RIFF")?;
    file.write_all(&(36 + data).to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&16u32.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?; // PCM
    file.write_all(&2u16.to_le_bytes())?;
    file.write_all(&SAMPLE_RATE.to_le_bytes())?;
    file.write_all(&(SAMPLE_RATE * 4).to_le_bytes())?;
    file.write_all(&4u16.to_le_bytes())?;
    file.write_all(&16u16.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&data.to_le_bytes())?;
    for sample in samples {
        file.write_all(&((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes())?;
    }
    Ok(())
}
