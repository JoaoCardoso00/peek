//! Encoder H.264 pelo Media Foundation: o da placa de vídeo (NVIDIA, AMD ou Intel)
//! ou, na falta dele, o encoder por software que vem com o Windows.

use std::{
    mem::ManuallyDrop,
    sync::mpsc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use windows::{
    Win32::{
        Foundation::E_NOTIMPL,
        Graphics::{Direct3D11::*, Dxgi::Common::DXGI_FORMAT_NV12},
        Media::MediaFoundation::*,
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree},
            Variant::VARIANT,
        },
    },
    core::{GUID, IUnknownImpl, Interface, PWSTR, Ref, implement},
};

use super::{gpu::Gpu, h264};

/// Espera máxima para o encoder aceitar um quadro.
const INPUT_TIMEOUT: Duration = Duration::from_secs(1);
/// Se ele pede mais entrada sem devolver nada nesse tempo, está acumulando quadros.
const BUFFERING_AFTER: Duration = Duration::from_millis(8);
const OUTPUT_TIMEOUT: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug)]
pub struct Format {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
}

pub struct Packet {
    /// Annex B; quadros completos já vêm com SPS e PPS.
    pub data: Vec<u8>,
    pub keyframe: bool,
    /// Instante informado ao codificar este quadro.
    pub time: Duration,
}

/// Tipos dos eventos do encoder da placa, na ordem em que acontecem.
type Events = mpsc::Receiver<windows::core::Result<u32>>;

#[implement(IMFAsyncCallback)]
struct EventPump {
    source: IMFMediaEventGenerator,
    events: mpsc::Sender<windows::core::Result<u32>>,
}

impl IMFAsyncCallback_Impl for EventPump_Impl {
    fn GetParameters(&self, _flags: *mut u32, _queue: *mut u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Invoke(&self, result: Ref<IMFAsyncResult>) -> windows::core::Result<()> {
        let event = unsafe {
            self.source.EndGetEvent(result.ok()?).and_then(|event| {
                event.GetStatus()?.ok()?;
                event.GetType()
            })
        };
        let failed = event.is_err();
        // Sem ninguém ouvindo, ou com o encoder encerrado, para de pedir eventos.
        if self.events.send(event).is_ok() && !failed {
            let callback: IMFAsyncCallback = self.to_interface();
            unsafe { self.source.BeginGetEvent(&callback, None)? };
        }
        Ok(())
    }
}

enum Input {
    /// Encoder da placa: recebe a textura direto e avisa por eventos.
    Gpu { events: Events, wanted: u32, _manager: IMFDXGIDeviceManager, activate: IMFActivate },
    /// Encoder por software: a imagem é copiada para a memória.
    Memory { staging: ID3D11Texture2D, context: ID3D11DeviceContext },
}

pub struct Encoder {
    transform: IMFTransform,
    codec: ICodecAPI,
    input: Input,
    input_id: u32,
    output_id: u32,
    format: Format,
    sequence_header: Vec<u8>,
    /// Instante do último quadro entregue ao encoder.
    submitted: Duration,
    /// Amostra de saída criada e não usada, no encoder que não traz as próprias.
    spare: Option<IMFSample>,
    pub name: String,
}

/// Inicia o Media Foundation (uma vez por processo é suficiente).
pub fn startup() -> Result<()> {
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE).context("o Media Foundation não iniciou") }
}

impl Encoder {
    pub fn is_hardware(&self) -> bool {
        matches!(self.input, Input::Gpu { .. })
    }

    /// Primeiro encoder da placa de vídeo em uso que aceitar o formato.
    pub fn hardware(gpu: &Gpu, format: Format) -> Result<Self> {
        let mut failure = anyhow!("nenhum encoder de vídeo na placa");
        for activate in hardware_encoders(gpu)? {
            let name = friendly_name(&activate).unwrap_or_else(|| "Placa de vídeo".to_owned());
            match Self::open_hardware(gpu, &activate, &name, format) {
                Ok(encoder) => return Ok(encoder),
                Err(error) => {
                    log::warn!("encoder {name} recusado: {error:#}");
                    unsafe {
                        let _ = activate.ShutdownObject();
                    }
                    failure = error;
                }
            }
        }
        Err(failure)
    }

    fn open_hardware(
        gpu: &Gpu,
        activate: &IMFActivate,
        name: &str,
        format: Format,
    ) -> Result<Self> {
        unsafe {
            let transform: IMFTransform = activate.ActivateObject()?;
            let attributes = transform.GetAttributes()?;
            attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);

            let mut reset = 0;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut reset, &mut manager)?;
            let manager = manager.context("sem gerenciador de dispositivo")?;
            manager.ResetDevice(&gpu.device, reset)?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;

            let source: IMFMediaEventGenerator = transform.cast()?;
            let (sender, events) = mpsc::channel();
            let pump: IMFAsyncCallback =
                EventPump { source: source.clone(), events: sender }.into();
            source.BeginGetEvent(&pump, None)?;
            let input =
                Input::Gpu { events, wanted: 0, _manager: manager, activate: activate.clone() };
            Self::configure(transform, input, name.to_owned(), format)
        }
    }

    pub fn software(gpu: &Gpu, format: Format) -> Result<Self> {
        unsafe {
            let transform: IMFTransform =
                CoCreateInstance(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER).context(
                    "o Windows não tem o encoder H.264 (edições N precisam do Media Feature Pack)",
                )?;
            let staging = gpu.texture(
                format.width,
                format.height,
                DXGI_FORMAT_NV12,
                D3D11_USAGE_STAGING,
                0,
                D3D11_CPU_ACCESS_READ.0 as u32,
            )?;
            let input = Input::Memory { staging, context: gpu.context.clone() };
            Self::configure(transform, input, "Software (processador)".to_owned(), format)
        }
    }

    unsafe fn configure(
        transform: IMFTransform,
        input: Input,
        name: String,
        format: Format,
    ) -> Result<Self> {
        unsafe {
            let mut inputs = [0u32];
            let mut outputs = [0u32];
            // E_NOTIMPL significa fluxos 0 e 0.
            if transform.GetStreamIDs(&mut inputs, &mut outputs).is_err() {
                (inputs, outputs) = ([0], [0]);
            }
            let codec: ICodecAPI = transform.cast()?;
            let bitrate = format.bitrate_kbps.saturating_mul(1000);
            let optional = [
                (
                    &CODECAPI_AVEncCommonRateControlMode,
                    VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32),
                ),
                (&CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(bitrate)),
                // Baixa latência e o perfil Baseline já excluem quadros B.
                (&CODECAPI_AVLowLatencyMode, VARIANT::from(true)),
                // Quadros completos extras são pedidos pelos espectadores quando preciso.
                (&CODECAPI_AVEncMPVGOPSize, VARIANT::from(format.fps * 4)),
            ];
            for (key, value) in &optional {
                if let Err(error) = codec.SetValue(*key, value) {
                    log::debug!("{name}: opção {key:?} não aceita: {error}");
                }
            }

            // A saída é definida antes da entrada.
            let mut accepted = Err(anyhow!("sem perfil aceito"));
            for profile in [eAVEncH264VProfile_ConstrainedBase, eAVEncH264VProfile_Base] {
                let output = media_type(&MFVideoFormat_H264, format)?;
                output.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
                output.SetUINT32(&MF_MT_MPEG2_PROFILE, profile.0 as u32)?;
                accepted =
                    transform.SetOutputType(outputs[0], &output, 0).map_err(anyhow::Error::from);
                if accepted.is_ok() {
                    break;
                }
            }
            accepted.context("formato de saída recusado")?;
            transform
                .SetInputType(inputs[0], &media_type(&MFVideoFormat_NV12, format)?, 0)
                .context("formato de entrada recusado")?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            let mut encoder = Self {
                transform,
                codec,
                input,
                input_id: inputs[0],
                output_id: outputs[0],
                format,
                sequence_header: Vec::new(),
                submitted: Duration::ZERO,
                spare: None,
                name,
            };
            encoder.read_sequence_header();
            Ok(encoder)
        }
    }

    pub fn bitrate_kbps(&self) -> u32 {
        self.format.bitrate_kbps
    }

    pub fn set_bitrate(&mut self, kbps: u32) {
        self.format.bitrate_kbps = kbps;
        let value = VARIANT::from(kbps.saturating_mul(1000));
        if let Err(error) = unsafe { self.codec.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &value) }
        {
            log::debug!("bitrate não alterado: {error}");
        }
    }

    pub fn force_keyframe(&self) {
        let value = VARIANT::from(1u32);
        if let Err(error) =
            unsafe { self.codec.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &value) }
        {
            log::debug!("quadro completo não forçado: {error}");
        }
    }

    /// Codifica um quadro NV12. Pode devolver nada, se o encoder ainda estiver trabalhando.
    pub fn encode(&mut self, texture: &ID3D11Texture2D, time: Duration) -> Result<Vec<Packet>> {
        let mut packets = Vec::new();
        let ticks = |d: Duration| (d.as_nanos() / 100) as i64;
        let duration = Duration::from_secs(1) / self.format.fps;
        self.submitted = time;
        match &self.input {
            Input::Gpu { .. } => {
                let started = Instant::now();
                while self.next_event(Duration::ZERO, &mut packets)? {}
                while !self.wants_input() {
                    let left = INPUT_TIMEOUT
                        .checked_sub(started.elapsed())
                        .context("o encoder parou de responder")?;
                    self.next_event(left, &mut packets)?;
                }
                let produced = packets.len();
                unsafe {
                    let buffer =
                        MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)?;
                    let length = buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?;
                    buffer.SetCurrentLength(length)?;
                    let sample = sample_with(&buffer, ticks(time), ticks(duration))?;
                    self.transform.ProcessInput(self.input_id, &sample, 0)?;
                }
                if let Input::Gpu { wanted, .. } = &mut self.input {
                    *wanted -= 1;
                }
                let submitted = Instant::now();
                while packets.len() == produced {
                    let limit = if self.wants_input() { BUFFERING_AFTER } else { OUTPUT_TIMEOUT };
                    let Some(left) = limit.checked_sub(submitted.elapsed()) else {
                        break;
                    };
                    self.next_event(left, &mut packets)?;
                }
            }
            Input::Memory { staging, context } => {
                let buffer = unsafe { read_back(context, staging, texture, self.format)? };
                unsafe {
                    let sample = sample_with(&buffer, ticks(time), ticks(duration))?;
                    self.transform.ProcessInput(self.input_id, &sample, 0)?;
                }
                while self.pull(&mut packets)? {}
            }
        }
        Ok(packets)
    }

    fn wants_input(&self) -> bool {
        matches!(self.input, Input::Gpu { wanted: 1.., .. })
    }

    /// Espera até `wait` pelo próximo evento do encoder da placa e o trata.
    /// `false` se nada chegou.
    fn next_event(&mut self, wait: Duration, packets: &mut Vec<Packet>) -> Result<bool> {
        let Input::Gpu { events, wanted, .. } = &mut self.input else {
            return Ok(false);
        };
        let kind = match events.recv_timeout(wait) {
            Ok(event) => event.context("o encoder relatou um erro")?,
            Err(mpsc::RecvTimeoutError::Timeout) => return Ok(false),
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("o encoder parou de responder"),
        };
        if kind == METransformNeedInput.0 as u32 {
            *wanted += 1;
        } else if kind == METransformHaveOutput.0 as u32 {
            self.pull(packets)?;
        }
        Ok(true)
    }
    /// Retira um quadro pronto. `false` quando não há mais nada.
    fn pull(&mut self, packets: &mut Vec<Packet>) -> Result<bool> {
        unsafe {
            let info = self.transform.GetOutputStreamInfo(self.output_id)?;
            let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
            let ours = if info.dwFlags & provides == 0 {
                match self.spare.take() {
                    Some(sample) => Some(sample),
                    None => {
                        let sample = MFCreateSample()?;
                        let size = info.cbSize.max(self.format.width * self.format.height * 2);
                        sample.AddBuffer(&MFCreateMemoryBuffer(size)?)?;
                        Some(sample)
                    }
                }
            } else {
                None
            };
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: self.output_id,
                pSample: ManuallyDrop::new(ours),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0;
            let result = self.transform.ProcessOutput(0, &mut buffers, &mut status);
            let sample = ManuallyDrop::take(&mut buffers[0].pSample);
            drop(ManuallyDrop::take(&mut buffers[0].pEvents));
            match result {
                Ok(()) => {}
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                    // A amostra nossa não foi usada: serve para a próxima chamada.
                    if info.dwFlags & provides == 0 {
                        self.spare = sample;
                    }
                    return Ok(false);
                }
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // O tamanho pedido pode ter mudado.
                    self.spare = None;
                    let output = self.transform.GetOutputAvailableType(self.output_id, 0)?;
                    self.transform.SetOutputType(self.output_id, &output, 0)?;
                    self.read_sequence_header();
                    return Ok(true);
                }
                Err(error) => return Err(error.into()),
            }
            let sample = sample.context("o encoder não devolveu o quadro")?;
            // Com atraso interno, a saída pode ser de um quadro anterior ao último.
            let time = sample
                .GetSampleTime()
                .map_or(self.submitted, |t| Duration::from_nanos(t.max(0) as u64 * 100));
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut start = std::ptr::null_mut();
            let mut length = 0;
            buffer.Lock(&mut start, None, Some(&mut length))?;
            let mut data = std::slice::from_raw_parts(start, length as usize).to_vec();
            buffer.Unlock()?;
            if data.is_empty() {
                return Ok(false);
            }

            let keyframe = h264::is_keyframe(&data);
            if keyframe && !h264::has_parameter_sets(&data) {
                if self.sequence_header.is_empty() {
                    self.read_sequence_header();
                }
                data.splice(0..0, self.sequence_header.iter().copied());
            }
            packets.push(Packet { data, keyframe, time });
            Ok(true)
        }
    }

    fn read_sequence_header(&mut self) {
        unsafe {
            let Ok(current) = self.transform.GetOutputCurrentType(self.output_id) else {
                return;
            };
            let Ok(size) = current.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else {
                return;
            };
            let mut header = vec![0; size as usize];
            if current.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut header, None).is_ok() {
                self.sequence_header = header;
            }
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Input::Gpu { activate, .. } = &self.input {
                let _ = activate.ShutdownObject();
            }
        }
    }
}

fn media_type(subtype: &GUID, format: Format) -> Result<IMFMediaType> {
    let pair = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
    unsafe {
        let media = MFCreateMediaType()?;
        media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        media.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        media.SetUINT64(&MF_MT_FRAME_SIZE, pair(format.width, format.height))?;
        media.SetUINT64(&MF_MT_FRAME_RATE, pair(format.fps, 1))?;
        media.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        media.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        media.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        media.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        media.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        media.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(media)
    }
}

unsafe fn sample_with(buffer: &IMFMediaBuffer, time: i64, duration: i64) -> Result<IMFSample> {
    unsafe {
        let sample = MFCreateSample()?;
        sample.AddBuffer(buffer)?;
        sample.SetSampleTime(time)?;
        sample.SetSampleDuration(duration)?;
        Ok(sample)
    }
}

/// Copia a textura NV12 para um bloco contíguo na memória.
unsafe fn read_back(
    context: &ID3D11DeviceContext,
    staging: &ID3D11Texture2D,
    texture: &ID3D11Texture2D,
    format: Format,
) -> Result<IMFMediaBuffer> {
    let width = format.width as usize;
    let height = format.height as usize;
    let size = width * height * 3 / 2;
    unsafe {
        let buffer = MFCreateMemoryBuffer(size as u32)?;
        context.CopyResource(staging, texture);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let mut target = std::ptr::null_mut();
        let locked = buffer.Lock(&mut target, None, None);
        if locked.is_ok() {
            let source = mapped.pData.cast::<u8>();
            let pitch = mapped.RowPitch as usize;
            // Plano de luminância seguido do plano de cor, com metade das linhas.
            for row in 0..height * 3 / 2 {
                std::ptr::copy_nonoverlapping(
                    source.add(row * pitch),
                    target.add(row * width),
                    width,
                );
            }
        }
        context.Unmap(staging, 0);
        locked?;
        buffer.Unlock()?;
        buffer.SetCurrentLength(size as u32)?;
        Ok(buffer)
    }
}

fn hardware_encoders(gpu: &Gpu) -> Result<Vec<IMFActivate>> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let luid = gpu.adapter_luid()?;
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.context("sem atributos")?;
        let mut bytes = [0u8; 8];
        bytes[..4].copy_from_slice(&luid.LowPart.to_le_bytes());
        bytes[4..].copy_from_slice(&luid.HighPart.to_le_bytes());
        attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, &bytes)?;

        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0;
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &attributes,
            &mut list,
            &mut count,
        )?;
        let found = (0..count as usize).filter_map(|i| std::ptr::read(list.add(i))).collect();
        CoTaskMemFree(Some(list as *const _));
        Ok(found)
    }
}

fn friendly_name(activate: &IMFActivate) -> Option<String> {
    unsafe {
        let mut text = PWSTR::null();
        let mut length = 0;
        activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut text, &mut length).ok()?;
        let name = text.to_string().ok();
        CoTaskMemFree(Some(text.0 as *const _));
        name
    }
}
