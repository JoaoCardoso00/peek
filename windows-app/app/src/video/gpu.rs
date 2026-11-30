//! Dispositivo Direct3D 11 compartilhado entre captura, conversão e encoder.

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::{HMODULE, LUID},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP},
            Direct3D11::*,
            Dxgi::{Common::*, IDXGIDevice},
        },
    },
    core::Interface,
};

/// De -7 a 7; zero é o normal, o mesmo dos jogos.
const GPU_PRIORITY: i32 = -2;

#[derive(Clone)]
pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
}

impl Gpu {
    /// Usa a placa de vídeo; sem uma, cai no renderizador por software do Windows.
    pub fn new() -> Result<Self> {
        let mut last = None;
        for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
            let mut device = None;
            let mut context = None;
            let result = unsafe {
                D3D11CreateDevice(
                    None,
                    driver,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
            };
            match (result, device, context) {
                (Ok(()), Some(device), Some(context)) => {
                    // O encoder usa o dispositivo em threads próprias.
                    let protected: ID3D11Multithread = device.cast()?;
                    unsafe {
                        let _ = protected.SetMultithreadProtected(true);
                    }
                    return Ok(Self { device, context });
                }
                (result, ..) => last = result.err(),
            }
        }
        Err(last.map_or_else(|| anyhow::anyhow!("sem dispositivo"), Into::into))
            .context("não foi possível iniciar o Direct3D 11")
    }

    /// Quando a placa estiver no limite, o jogo é atendido antes do Keep.
    pub fn yield_to_games(&self) {
        let lowered = self
            .device
            .cast::<IDXGIDevice>()
            .and_then(|device| unsafe { device.SetGPUThreadPriority(GPU_PRIORITY) });
        if let Err(error) = lowered {
            log::warn!("prioridade na placa de vídeo não ajustada: {error}");
        }
    }

    pub fn adapter_luid(&self) -> Result<LUID> {
        unsafe {
            let dxgi: IDXGIDevice = self.device.cast()?;
            Ok(dxgi.GetAdapter()?.GetDesc()?.AdapterLuid)
        }
    }

    pub fn texture(
        &self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
        usage: D3D11_USAGE,
        bind: u32,
        cpu_access: u32,
    ) -> Result<ID3D11Texture2D> {
        let description = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: usage,
            BindFlags: bind,
            CPUAccessFlags: cpu_access,
            MiscFlags: 0,
        };
        let mut texture = None;
        unsafe { self.device.CreateTexture2D(&description, None, Some(&mut texture))? };
        texture.context("a placa de vídeo não criou a textura")
    }

    /// Textura BGRA que pode alimentar o conversor.
    pub fn bgra_texture(&self, width: u32, height: u32) -> Result<ID3D11Texture2D> {
        self.texture(
            width,
            height,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            D3D11_USAGE_DEFAULT,
            (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            0,
        )
    }
}
