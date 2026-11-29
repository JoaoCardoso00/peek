//! Mede o custo do vídeo (e opcionalmente do áudio) sem rede.
//!
//! ```text
//! cargo run --release --example video_bench -- still   # janela de teste parada
//! cargo run --release --example video_bench -- moving  # janela de teste animada
//! cargo run --release --example video_bench -- test    # padrão gerado pelo app
//! cargo run --release --example video_bench -- resize  # janela que muda de tamanho
//! cargo run --release --example video_bench -- --paint=pulse  # só a janela de teste
//! opções: --seconds=15 --software --fps=60 --limit=30 --bitrate=8000 --audio
//!         --threads (custo de cada thread)
//!         --restarts=40 (troca de fonte repetidas vezes, para achar vazamentos)
//! `-- watch --pid=1234` mostra o custo das threads de um processo já aberto.
//! ```
//!
//! A janela de teste roda em outro processo, para o custo dela não entrar na conta.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use keep::{
    audio::{engine::AudioEngine, opus::OpusEncoder},
    config::{AudioMode, AudioSelection, Resolution},
    video::{
        pipeline::{VideoPipeline, VideoSettings},
        sources::SourceId,
    },
};
use windows::{
    Win32::{
        Foundation::{COLORREF, CloseHandle, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::*,
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
                Thread32Next,
            },
            LibraryLoader::GetModuleHandleW,
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::{
                GetCurrentProcess, GetThreadDescription, OpenThread,
                THREAD_QUERY_LIMITED_INFORMATION,
            },
            WindowsProgramming::{QueryProcessCycleTime, QueryThreadCycleTime},
        },
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

const WIDTH: i32 = 1920;
const HEIGHT: i32 = 1080;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().map(String::as_str).unwrap_or("moving");
    if let Some(kind) = mode.strip_prefix("--paint=") {
        return paint(kind);
    }
    let option = |name: &str| args.iter().find_map(|a| a.strip_prefix(name));
    let seconds: u64 = option("--seconds=").map_or(Ok(15), str::parse)?;
    if mode == "watch" {
        let pid = option("--pid=").context("falta --pid=")?.parse()?;
        let before = thread_cycles(pid);
        std::thread::sleep(Duration::from_secs(seconds));
        print_threads(&before, &thread_cycles(pid), seconds);
        return Ok(());
    }
    let fps: u32 = option("--fps=").map_or(Ok(60), str::parse)?;

    let mut window = None;
    let source = if mode == "test" {
        SourceId::TestPattern
    } else {
        let (child, handle) = spawn_window(mode)?;
        window = Some(child);
        SourceId::Window(handle)
    };

    let bytes = Arc::new(AtomicU64::new(0));
    let frames = Arc::new(AtomicU64::new(0));
    let (sink_bytes, sink_frames) = (bytes.clone(), frames.clone());
    let settings = VideoSettings {
        resolution: Resolution::P1080,
        fps,
        stretch: args.iter().any(|a| a == "--stretch"),
        force_software: args.iter().any(|a| a == "--software"),
    };
    let bitrate: u32 = option("--bitrate=").map_or(Ok(8_000), str::parse)?;
    let video = VideoPipeline::start(settings, source, bitrate, move |frame| {
        sink_bytes.fetch_add(frame.data.len() as u64, Ordering::Relaxed);
        sink_frames.fetch_add(1, Ordering::Relaxed);
        true
    })?;
    let limit: u32 = option("--limit=").map_or(Ok(0), str::parse)?;
    video.control.fps_limit.store(limit, Ordering::Relaxed);
    let _audio = if args.iter().any(|a| a == "--audio") {
        let selection = AudioSelection { mode: AudioMode::System, ..Default::default() };
        let mut opus = OpusEncoder::new()?;
        Some(AudioEngine::start(Arc::new(Mutex::new(selection)), move |samples| {
            let _ = std::hint::black_box(opus.encode(samples));
        })?)
    } else {
        None
    };

    std::thread::sleep(Duration::from_secs(3));
    let (cycles_before, bytes_before, frames_before, started) =
        (cycles(), bytes.load(Ordering::Relaxed), frames.load(Ordering::Relaxed), Instant::now());
    let threads_before = thread_cycles(std::process::id());
    println!("medindo pid={}", std::process::id());
    if let Some(count) = option("--restarts=").map(str::parse::<u32>).transpose()? {
        // Cada troca recria captura, conversor e encoder.
        let before = private_megabytes();
        for turn in 0..count {
            video.control.set_source(if turn % 2 == 0 { SourceId::TestPattern } else { source });
            std::thread::sleep(Duration::from_millis(700));
            if turn % 10 == 9 {
                let status = video.control.status();
                println!(
                    "trocas={} memoria={} MB (inicio {before} MB) placa={} falha={:?} aviso={:?}",
                    turn + 1,
                    private_megabytes(),
                    status.hardware,
                    status.failure,
                    status.problem,
                );
            }
        }
    }
    std::thread::sleep(Duration::from_secs(seconds));
    if args.iter().any(|a| a == "--threads") {
        print_threads(&threads_before, &thread_cycles(std::process::id()), seconds);
    }
    let elapsed = started.elapsed().as_secs_f64();
    let status = video.control.status();
    println!(
        "resultado cpu={:.0}Mciclos/s fps={:.1} kbps={:.0} saida={}x{} encoder=\"{}\" falha={:?}",
        (cycles() - cycles_before) as f64 / elapsed / 1e6,
        (frames.load(Ordering::Relaxed) - frames_before) as f64 / elapsed,
        (bytes.load(Ordering::Relaxed) - bytes_before) as f64 * 8.0 / 1000.0 / elapsed,
        status.width,
        status.height,
        status.encoder,
        status.failure,
    );
    drop(video);
    if let Some(mut child) = window {
        let _ = child.kill();
        let _ = child.wait();
    }
    Ok(())
}

/// Ciclos de processador gastos por este processo. Mais preciso que o tempo de CPU,
/// que o Windows conta em fatias de 15 ms.
fn cycles() -> u64 {
    let mut total = 0;
    let _ = unsafe { QueryProcessCycleTime(GetCurrentProcess(), &mut total) };
    total
}
type Threads = HashMap<u32, (u64, String)>;

fn print_threads(before: &Threads, after: &Threads, seconds: u64) {
    let mut costs: Vec<(u64, &str)> = after
        .iter()
        .map(|(id, (total, name))| {
            (total.saturating_sub(before.get(id).map_or(0, |t| t.0)), name.as_str())
        })
        .collect();
    costs.sort_unstable_by(|a, b| b.cmp(a));
    let sum: u64 = costs.iter().map(|c| c.0).sum();
    println!("total  {:>7.1} Mciclos/s", sum as f64 / seconds as f64 / 1e6);
    for (total, name) in costs.into_iter().take(14) {
        println!("thread {:>7.1} Mciclos/s  {name}", total as f64 / seconds as f64 / 1e6);
    }
}

/// Ciclos e nome de cada thread de um processo.
fn thread_cycles(pid: u32) -> Threads {
    let mut threads = HashMap::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else {
            return threads;
        };
        let mut entry =
            THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut more = Thread32First(snapshot, &mut entry).is_ok();
        while more {
            if entry.th32OwnerProcessID == pid
                && let Ok(thread) =
                    OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, entry.th32ThreadID)
            {
                let mut total = 0;
                let _ = QueryThreadCycleTime(thread, &mut total);
                let name = GetThreadDescription(thread)
                    .ok()
                    .and_then(|n| n.to_string().ok())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| "(sistema/driver)".to_owned());
                threads.insert(entry.th32ThreadID, (total, name));
                let _ = CloseHandle(thread);
            }
            more = Thread32Next(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    threads
}

fn private_megabytes() -> usize {
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let _ = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    counters.PagefileUsage / (1024 * 1024)
}

fn spawn_window(mode: &str) -> Result<(Child, isize)> {
    let mut child = Command::new(std::env::current_exe()?)
        .arg(format!("--paint={mode}"))
        .stdout(Stdio::piped())
        .spawn()?;
    let mut line = String::new();
    BufReader::new(child.stdout.take().context("sem saída")?).read_line(&mut line)?;
    let handle = line.trim().parse().context("a janela de teste não abriu")?;
    std::thread::sleep(Duration::from_millis(500));
    Ok((child, handle))
}

unsafe extern "system" fn procedure(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if message == WM_PAINT {
            let mut paint = PAINTSTRUCT::default();
            let context = BeginPaint(window, &mut paint);
            draw(context, 0);
            let _ = EndPaint(window, &paint);
            return LRESULT(0);
        }
        DefWindowProcW(window, message, w, l)
    }
}

/// Faixas coloridas com um bloco que se move.
unsafe fn draw(context: HDC, frame: i32) {
    unsafe {
        let brush = GetStockObject(DC_BRUSH);
        for stripe in 0..48 {
            let shade = ((stripe * 37) % 200) as u32;
            SetDCBrushColor(context, COLORREF(shade | ((255 - shade) << 8) | (120 << 16)));
            let left = (stripe * WIDTH / 48 + frame * 7) % WIDTH;
            let area = RECT { left, top: 0, right: left + WIDTH / 48, bottom: HEIGHT };
            FillRect(context, &area, HBRUSH(brush.0));
        }
        SetDCBrushColor(context, COLORREF(0x00FF_FFFF));
        let x = (frame * 13) % (WIDTH - 300);
        let y = (frame * 9) % (HEIGHT - 300);
        FillRect(
            context,
            &RECT { left: x, top: y, right: x + 300, bottom: y + 300 },
            HBRUSH(brush.0),
        );
    }
}

/// Processo da janela de teste. Não rouba o foco; a animada fica atrás das outras.
fn paint(kind: &str) -> Result<()> {
    // "pulse" alterna 4 s animada e 4 s parada.
    let pulse = kind == "pulse";
    let resize = kind == "resize";
    let moving = pulse || resize || kind == "moving";
    let mut size = 0;
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance.into(),
            lpszClassName: w!("KeepBench"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WS_EX_NOACTIVATE,
            w!("KeepBench"),
            w!("Keep: janela de teste"),
            WS_POPUP,
            // Parada: quase toda fora da tela, para o mouse não passar por cima e gerar
            // quadros. Animada: na tela, pois o Windows não desenha o que está fora dela.
            if moving { 0 } else { 2 - WIDTH },
            0,
            WIDTH,
            HEIGHT,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        SetWindowPos(
            window,
            Some(if moving { HWND_BOTTOM } else { HWND_TOPMOST }),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )?;
        println!("{}", window.0 as isize);
        // Se quem mede morrer, a janela não fica para trás.
        let started = Instant::now();
        let mut message = MSG::default();
        let mut frame = 0;
        while started.elapsed() < Duration::from_secs(120) {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            if resize && started.elapsed().as_secs() / 2 != size {
                size = started.elapsed().as_secs() / 2;
                let shrink = (size % 3) as i32 * 300;
                let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
                SetWindowPos(window, None, 0, 0, WIDTH - shrink, HEIGHT - shrink / 2, flags)?;
            }
            if moving && !(pulse && started.elapsed().as_secs() % 8 >= 4) {
                frame += 1;
                let context = GetDC(Some(window));
                draw(context, frame);
                ReleaseDC(Some(window), context);
                std::thread::sleep(Duration::from_millis(3));
            } else {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    Ok(())
}
