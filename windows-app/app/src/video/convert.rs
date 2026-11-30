//! Redimensiona e converte BGRA para NV12 na própria placa de vídeo.

use std::mem::ManuallyDrop;

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::RECT,
        Graphics::{
            Direct3D11::*,
            Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_RATIONAL},
        },
    },
    core::Interface,
};

use super::{capture::Picture, gpu::Gpu, layout::placement};

/// Quantos quadros o encoder pode segurar antes de uma textura ser reutilizada.
const OUTPUTS: usize = 8;
/// A captura alterna entre poucas imagens; as visões delas ficam guardadas.
const CACHED_INPUTS: usize = 4;

struct Processor {
    input: (u32, u32),
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    outputs: Vec<ID3D11VideoProcessorOutputView>,
    /// Cada visão mantém a sua textura viva, então o endereço identifica a textura.
    inputs: Vec<(usize, ID3D11VideoProcessorInputView)>,
    /// Usada se a placa não aceitar ler a imagem capturada diretamente.
    copy: Option<ID3D11Texture2D>,
}

impl Processor {
    fn input_view(
        &mut self,
        video: &ID3D11VideoDevice,
        texture: &ID3D11Texture2D,
    ) -> windows::core::Result<ID3D11VideoProcessorInputView> {
        let key = texture.as_raw() as usize;
        if let Some((_, view)) = self.inputs.iter().find(|(cached, _)| *cached == key) {
            return Ok(view.clone());
        }
        let description = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut view = None;
        unsafe {
            video.CreateVideoProcessorInputView(
                texture,
                &self.enumerator,
                &description,
                Some(&mut view),
            )?;
        }
        let view = view.ok_or_else(windows::core::Error::empty)?;
        if self.inputs.len() >= CACHED_INPUTS {
            self.inputs.remove(0);
        }
        self.inputs.push((key, view.clone()));
        Ok(view)
    }
}

pub struct Converter {
    gpu: Gpu,
    video: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    textures: Vec<ID3D11Texture2D>,
    processor: Option<Processor>,
    width: u32,
    height: u32,
    stretch: bool,
    next: usize,
}

impl Converter {
    pub fn new(gpu: &Gpu, width: u32, height: u32, stretch: bool) -> Result<Self> {
        let textures = (0..OUTPUTS)
            .map(|_| {
                gpu.texture(
                    width,
                    height,
                    DXGI_FORMAT_NV12,
                    D3D11_USAGE_DEFAULT,
                    D3D11_BIND_RENDER_TARGET.0 as u32,
                    0,
                )
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            gpu: gpu.clone(),
            video: gpu.device.cast().context("a placa não oferece processamento de vídeo")?,
            context: gpu.context.cast()?,
            textures,
            processor: None,
            width,
            height,
            stretch,
            next: 0,
        })
    }

    /// Um quadro preto no tamanho do vídeo.
    pub fn black(&mut self) -> Result<ID3D11Texture2D> {
        let black = Picture::black(&self.gpu)?;
        self.convert(&black)
    }

    pub fn convert(&mut self, picture: &Picture) -> Result<ID3D11Texture2D> {
        let mut description = D3D11_TEXTURE2D_DESC::default();
        unsafe { picture.texture.GetDesc(&mut description) };
        let input = (description.Width, description.Height);
        if self.processor.as_ref().is_none_or(|p| p.input != input) {
            self.processor = Some(self.processor(input)?);
        }
        let state = self.processor.as_mut().expect("criado acima");
        let view = match state.input_view(&self.video, &picture.texture) {
            Ok(view) => view,
            Err(error) => {
                let copy = match &state.copy {
                    Some(copy) => copy.clone(),
                    None => {
                        log::info!("convertendo a partir de uma cópia: {error}");
                        let copy = self.gpu.bgra_texture(input.0, input.1)?;
                        state.copy = Some(copy.clone());
                        copy
                    }
                };
                unsafe { self.gpu.context.CopyResource(&copy, &picture.texture) };
                state.input_view(&self.video, &copy)?
            }
        };
        self.next = (self.next + 1) % OUTPUTS;

        unsafe {
            let source = RECT {
                left: 0,
                top: 0,
                right: picture.width as i32,
                bottom: picture.height as i32,
            };
            let target =
                placement((picture.width, picture.height), (self.width, self.height), self.stretch);
            let whole =
                RECT { left: 0, top: 0, right: self.width as i32, bottom: self.height as i32 };
            self.context.VideoProcessorSetStreamSourceRect(
                &state.processor,
                0,
                true,
                Some(&source),
            );
            self.context.VideoProcessorSetStreamDestRect(&state.processor, 0, true, Some(&target));
            self.context.VideoProcessorSetOutputTargetRect(&state.processor, true, Some(&whole));

            let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(view)),
                ..Default::default()
            }];
            let result = self.context.VideoProcessorBlt(
                &state.processor,
                &state.outputs[self.next],
                0,
                &streams,
            );
            ManuallyDrop::drop(&mut streams[0].pInputSurface);
            result?;
        }
        Ok(self.textures[self.next].clone())
    }

    fn processor(&self, input: (u32, u32)) -> Result<Processor> {
        let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: input.0,
            InputHeight: input.1,
            OutputFrameRate: rate,
            OutputWidth: self.width,
            OutputHeight: self.height,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        unsafe {
            let enumerator = self.video.CreateVideoProcessorEnumerator(&content)?;
            let processor = self.video.CreateVideoProcessor(&enumerator, 0)?;
            // Entrada RGB completa; saída BT.709 em faixa de TV (bits: matriz=709, faixa=16–235).
            let rgb = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            let bt709 = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) };
            self.context.VideoProcessorSetStreamColorSpace(&processor, 0, &rgb);
            self.context.VideoProcessorSetOutputColorSpace(&processor, &bt709);
            let black = D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 {
                    RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 },
                },
            };
            self.context.VideoProcessorSetOutputBackgroundColor(&processor, false, &black);

            let description = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let outputs = self
                .textures
                .iter()
                .map(|texture| {
                    let mut view = None;
                    self.video.CreateVideoProcessorOutputView(
                        texture,
                        &enumerator,
                        &description,
                        Some(&mut view),
                    )?;
                    view.context("a placa não criou a saída de vídeo")
                })
                .collect::<Result<_>>()?;
            Ok(Processor { input, enumerator, processor, outputs, inputs: Vec::new(), copy: None })
        }
    }
}
