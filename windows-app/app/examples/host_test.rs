//! Transmite para uma sala sem passar pelo Discord. Serve para testar contra um
//! Worker local (`pnpm dev` no projeto do servidor).
//!
//! ```text
//! cargo run --release --example host_test -- http://localhost:5173 [test|monitor|window:<id>] [segundos] [--software] [--audio=jogo.exe]
//! ```

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use keep::{
    config::{AudioMode, AudioSelection, Resolution},
    server::{Room, Server},
    session::{Options, Phase, Session},
    video::{
        pipeline::VideoSettings,
        sources::{self, SourceId},
    },
};
use rand::distr::{Alphanumeric, SampleString};

struct Print;

impl log::Log for Print {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        let target = metadata.target();
        // `KEEP_TRACE=1` mostra os detalhes de ICE e DTLS.
        let trace = std::env::var_os("KEEP_TRACE").is_some()
            && (target.starts_with("webrtc") || target.starts_with("dtls"));
        metadata.level() <= log::Level::Error || target.starts_with("keep") || trace
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            eprintln!("[{}] {}: {}", record.level(), record.target(), record.args());
        }
    }

    fn flush(&self) {}
}

fn main() -> Result<()> {
    log::set_logger(&Print).ok();
    let trace = std::env::var_os("KEEP_TRACE").is_some();
    log::set_max_level(if trace { log::LevelFilter::Trace } else { log::LevelFilter::Info });
    let args: Vec<String> = std::env::args().skip(1).collect();
    let url = args.first().context("informe o endereço do servidor")?;
    let source = match args.get(1).map(String::as_str) {
        None | Some("test") => SourceId::TestPattern,
        Some("monitor") => sources::monitors().first().context("nenhum monitor")?.id,
        Some(other) => match other.strip_prefix("window:") {
            Some(handle) => SourceId::Window(handle.parse()?),
            None => bail!("fonte desconhecida: {other}"),
        },
    };
    let seconds: u64 = args.get(2).map_or(Ok(60), |s| s.parse())?;
    let server = Server::new(url)?;

    let room_id = Alphanumeric.sample_string(&mut rand::rng(), 10).to_lowercase();
    let room = Room {
        room_url: format!("{}/s/{room_id}", server.url()),
        room_id,
        token: Alphanumeric.sample_string(&mut rand::rng(), 32),
        host_name: "Teste do app".to_owned(),
    };
    // `--audio=programa.exe` transmite só esse programa; sem isso, o sistema inteiro.
    let audio = match args.iter().find_map(|a| a.strip_prefix("--audio=")) {
        Some(exe) => AudioSelection { apps: [exe.to_lowercase()].into(), ..Default::default() },
        None => AudioSelection { mode: AudioMode::System, ..Default::default() },
    };
    let options = Options {
        server,
        video: VideoSettings {
            resolution: Resolution::P1080,
            fps: 60,
            stretch: args.iter().any(|a| a == "--stretch"),
            force_software: args.iter().any(|a| a == "--software"),
        },
        source,
        max_bitrate_kbps: 8_000,
        audio: Arc::new(Mutex::new(audio)),
    };
    let session = Session::start(options, move || Ok(room))?;
    println!("ASSISTA: {}", session.link);

    for step in 0..seconds / 2 {
        std::thread::sleep(Duration::from_secs(2));
        // `--switch` troca para o monitor principal na metade do tempo.
        if args.iter().any(|a| a == "--switch") && step == seconds / 4 {
            let monitor = sources::monitors().first().context("nenhum monitor")?.id;
            session.set_source(monitor);
            println!("trocando de fonte");
        }
        let s = session.status();
        println!(
            "{:?} | {} | {}x{}@{} | {} quadros | {} kbps | {} conectados {:?} | áudio {:.3} {}",
            s.phase,
            s.video.encoder,
            s.video.width,
            s.video.height,
            s.video.fps,
            s.video.frames,
            s.bitrate_kbps,
            s.connected,
            s.viewers,
            s.audio_level,
            s.video.problem.or(s.audio_problem).unwrap_or_default(),
        );
        if let Phase::Ended(reason) = s.phase {
            bail!(reason);
        }
    }
    drop(session);
    println!("encerrado");
    Ok(())
}
