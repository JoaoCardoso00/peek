//! Registro em `keep.log`, na pasta de dados, recomeçado a cada abertura.

use std::{
    fs::File,
    io::Write,
    sync::Mutex,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use keep::config;
use log::{Level, LevelFilter, Log, Metadata, Record};

/// Bibliotecas de rede que avisam sobre coisas normais o tempo todo.
const NOISY: [&str; 6] = ["webrtc", "dtls", "interceptor", "stun", "turn", "rtc"];
const MAX_LINES: u32 = 20_000;

struct FileLog {
    file: Mutex<(File, u32)>,
    started: Instant,
}

impl Log for FileLog {
    fn enabled(&self, metadata: &Metadata) -> bool {
        let target = metadata.target();
        let limit = if target.starts_with("keep") {
            Level::Info
        } else if NOISY.iter().any(|name| target.starts_with(name)) {
            Level::Error
        } else {
            Level::Warn
        };
        metadata.level() <= limit
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let mut guard = self.file.lock().unwrap_or_else(|e| e.into_inner());
        let (file, lines) = &mut *guard;
        if *lines < MAX_LINES {
            *lines += 1;
            let _ = writeln!(
                file,
                "{:9.3} {} {}: {}",
                self.started.elapsed().as_secs_f64(),
                record.level(),
                record.target(),
                record.args()
            );
        }
    }

    fn flush(&self) {}
}

/// Sem acesso ao disco, o app segue sem registro.
pub fn init() {
    let Ok(file) = config::data_dir().and_then(|dir| Ok(File::create(dir.join("keep.log"))?))
    else {
        return;
    };
    let logger = FileLog { file: Mutex::new((file, 0)), started: Instant::now() };
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        log::set_max_level(LevelFilter::Info);
        let unix = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        log::info!("Keep {} iniciado em {unix}", env!("CARGO_PKG_VERSION"));
        let default = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            log::error!("falha interna: {info}");
            default(info);
        }));
    }
}
