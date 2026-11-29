//! Captura WASAPI: áudio de um processo, do sistema inteiro ou do microfone.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        Media::Audio::*,
        System::{
            Com::{
                BLOB, CLSCTX_ALL, CoCreateInstance, CoTaskMemFree,
                StructuredStorage::{
                    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
                },
            },
            Threading::{CreateEventW, WaitForSingleObject},
            Variant::VT_BLOB,
        },
    },
    core::{Interface, Ref, implement},
};

use super::{CHANNELS, SAMPLE_RATE, mixer::SourceBuffer};
use crate::com::ComGuard;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CaptureKind {
    /// Som de um processo e dos filhos dele.
    Process(u32),
    /// Som do sistema, menos o de um processo e dos filhos dele.
    AllExcept(u32),
    /// Som da saída padrão.
    System,
    /// Entrada padrão.
    Microphone,
}

/// Uma captura em andamento. Parar é largar o valor.
pub struct Capture {
    pub buffer: Arc<SourceBuffer>,
    stop: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    /// Dispositivo padrão em uso, para perceber quando o usuário troca de fone.
    pub device_id: Option<String>,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    pub fn start(kind: CaptureKind) -> Result<Self> {
        let buffer = Arc::new(SourceBuffer::default());
        let stop = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = {
            let (buffer, stop, alive) = (buffer.clone(), stop.clone(), alive.clone());
            std::thread::Builder::new().name(format!("audio-{kind:?}")).spawn(move || {
                let mut started = false;
                if let Err(error) = run(kind, &buffer, &stop, &ready_tx, &mut started) {
                    // Uma falha ao abrir é registrada por quem pediu a captura.
                    if started {
                        log::warn!("captura {kind:?} encerrada: {error:#}");
                    }
                    let _ = ready_tx.send(Err(error));
                }
                alive.store(false, Ordering::Release);
            })?
        };
        // Criado antes da espera: se ela falhar, largar o valor encerra a thread.
        let mut capture = Self { buffer, stop, alive, device_id: None, thread: Some(thread) };
        capture.device_id = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| anyhow!("a captura de áudio não respondeu"))??;
        Ok(capture)
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// `false` em versões do Windows sem captura por processo.
pub fn process_loopback_supported() -> bool {
    Capture::start(CaptureKind::Process(std::process::id()))
        .inspect_err(|error| log::warn!("sem captura por programa: {error:#}"))
        .is_ok()
}

/// Identificador da saída ou entrada padrão no momento.
pub fn default_device_id(kind: CaptureKind) -> Option<String> {
    let flow = match kind {
        CaptureKind::System => eRender,
        CaptureKind::Microphone => eCapture,
        _ => return None,
    };
    let _com = ComGuard::new().ok()?;
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator.GetDefaultAudioEndpoint(flow, eConsole).ok()?;
        device_id(&device)
    }
}

unsafe fn device_id(device: &IMMDevice) -> Option<String> {
    unsafe {
        let raw = device.GetId().ok()?;
        let id = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0 as *const _));
        id
    }
}

struct Event(HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn run(
    kind: CaptureKind,
    buffer: &SourceBuffer,
    stop: &AtomicBool,
    ready: &mpsc::Sender<Result<Option<String>>>,
    started: &mut bool,
) -> Result<()> {
    let _com = ComGuard::new()?;
    unsafe {
        let (client, id) = match kind {
            CaptureKind::Process(pid) => (
                activate_process_loopback(pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE)?,
                None,
            ),
            CaptureKind::AllExcept(pid) => (
                activate_process_loopback(pid, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE)?,
                None,
            ),
            CaptureKind::System | CaptureKind::Microphone => {
                let enumerator: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let flow = if kind == CaptureKind::System { eRender } else { eCapture };
                let device = enumerator
                    .GetDefaultAudioEndpoint(flow, eConsole)
                    .context("nenhum dispositivo de áudio padrão")?;
                (device.Activate::<IAudioClient>(CLSCTX_ALL, None)?, device_id(&device))
            }
        };

        const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
        let block = (CHANNELS * size_of::<f32>()) as u16;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
            nChannels: CHANNELS as u16,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * u32::from(block),
            nBlockAlign: block,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        let mut flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if kind != CaptureKind::Microphone {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }
        // 200 ms em unidades de 100 ns.
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format, None)?;
        let event = Event(CreateEventW(None, false, false, None)?);
        client.SetEventHandle(event.0)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        *started = true;
        let _ = ready.send(Ok(id));

        let mut samples = Vec::<f32>::new();
        while !stop.load(Ordering::Acquire) {
            WaitForSingleObject(event.0, 20);
            while capture.GetNextPacketSize()? > 0 {
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut packet_flags = 0u32;
                capture.GetBuffer(&mut data, &mut frames, &mut packet_flags, None, None)?;
                let len = frames as usize * CHANNELS;
                if packet_flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    buffer.push_silence(len);
                } else {
                    // O WASAPI não garante alinhamento de f32.
                    samples.resize(len, 0.0);
                    std::ptr::copy_nonoverlapping(data, samples.as_mut_ptr().cast::<u8>(), len * 4);
                    buffer.push(&samples);
                }
                capture.ReleaseBuffer(frames)?;
            }
        }
        let _ = client.Stop();
    }
    Ok(())
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Completion(mpsc::Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Completion_Impl {
    fn ActivateCompleted(
        &self,
        _operation: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

unsafe fn activate_process_loopback(pid: u32, mode: PROCESS_LOOPBACK_MODE) -> Result<IAudioClient> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: mode,
            },
        },
    };
    // `ManuallyDrop`: o destrutor do PROPVARIANT tentaria liberar um ponteiro que está na pilha.
    let prop = std::mem::ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: (&raw mut params).cast(),
                    },
                },
            }),
        },
    });

    let (done_tx, done_rx) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Completion(done_tx).into();
    unsafe {
        let operation = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*prop),
            &handler,
        )?;
        done_rx
            .recv_timeout(Duration::from_secs(3))
            .context("o Windows não ativou a captura por processo")?;
        let mut status = windows::core::HRESULT(0);
        let mut interface = None;
        operation.GetActivateResult(&mut status, &mut interface)?;
        status.ok().context("captura por processo recusada pelo Windows")?;
        Ok(interface.context("o Windows não devolveu o cliente de áudio")?.cast()?)
    }
}
