//! Fontes de imagem: Windows.Graphics.Capture ou um padrão de teste.

use anyhow::{Context, Result};
use windows::{
    Foundation::TimeSpan,
    Graphics::{
        Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
            GraphicsCaptureSession,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Graphics::{
            Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Texture2D},
            Dxgi::IDXGIDevice,
            Gdi::HMONITOR,
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
    },
    core::{Interface, factory},
};

use super::{
    gpu::Gpu,
    sources::{SourceId, hwnd},
};

/// Um quadro novo. `width` e `height` são a área útil da textura. Converta e descarte
/// logo: enquanto existir, o Windows não pode reaproveitar a imagem.
pub struct Picture {
    pub texture: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    _frame: Option<FrameGuard>,
}

impl Picture {
    /// Uma imagem preta, para mostrar enquanto a fonte não entrega nenhuma.
    pub fn black(gpu: &Gpu) -> Result<Self> {
        const SIDE: u32 = 64;
        let texture = gpu.bgra_texture(SIDE, SIDE)?;
        let pixels = [0u8; (SIDE * SIDE * 4) as usize];
        unsafe {
            gpu.context.UpdateSubresource(&texture, 0, None, pixels.as_ptr().cast(), SIDE * 4, 0);
        }
        Ok(Self { texture, width: SIDE, height: SIDE, _frame: None })
    }
}

/// Devolve o quadro ao Windows.
struct FrameGuard(Direct3D11CaptureFrame);

impl Drop for FrameGuard {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

pub enum Grabber {
    Screen(Box<ScreenCapture>),
    Test(TestPattern),
}

impl Grabber {
    pub fn open(gpu: &Gpu, source: SourceId) -> Result<Self> {
        Ok(match source {
            SourceId::TestPattern => Self::Test(TestPattern::new(gpu)?),
            other => Self::Screen(Box::new(ScreenCapture::new(gpu, other)?)),
        })
    }

    pub fn size(&self) -> (u32, u32) {
        match self {
            Self::Screen(screen) => (screen.size.Width as u32, screen.size.Height as u32),
            Self::Test(_) => (TestPattern::WIDTH, TestPattern::HEIGHT),
        }
    }

    /// Pede ao Windows menos imagens do que a tela mostra: cada uma custa uma cópia na
    /// placa de vídeo. Só o Windows 11 24H2 ou mais novo atende; nos outros, nada muda.
    pub fn limit_rate(&self, fps: u32) {
        if let Self::Screen(screen) = self {
            let _ = screen.session.SetMinUpdateInterval(update_interval(fps));
        }
    }

    /// `None` enquanto a imagem não muda.
    pub fn picture(&mut self) -> Result<Option<Picture>> {
        match self {
            Self::Screen(screen) => screen.picture(),
            Self::Test(test) => Ok(Some(test.next())),
        }
    }
}

/// Um pouco menos que meio quadro do vídeo: há sempre uma imagem recente para cada
/// quadro, mesmo sem a tela e o vídeo andarem no mesmo compasso.
fn update_interval(fps: u32) -> TimeSpan {
    // Em unidades de 100 ns.
    TimeSpan { Duration: 4_500_000 / i64::from(fps.max(1)) }
}

pub struct ScreenCapture {
    device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    /// A fonte mudou de tamanho; o reservatório é refeito na próxima leitura.
    resized: bool,
}

impl ScreenCapture {
    fn new(gpu: &Gpu, source: SourceId) -> Result<Self> {
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .context("este Windows não tem captura de tela moderna")?;
        let item: GraphicsCaptureItem = unsafe {
            match source {
                SourceId::Monitor(handle) => interop.CreateForMonitor(HMONITOR(handle as *mut _)),
                SourceId::Window(handle) => interop.CreateForWindow(hwnd(handle)),
                SourceId::TestPattern => unreachable!("tratado por Grabber::open"),
            }
        }
        .context("não foi possível capturar essa tela ou janela")?;
        let dxgi: IDXGIDevice = gpu.device.cast()?;
        let device: IDirect3DDevice =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        // Opcionais: versões antigas do Windows não têm essas opções.
        let _ = session.SetIsCursorCaptureEnabled(true);
        let _ = session.SetIsBorderRequired(false);
        session.StartCapture()?;
        Ok(Self { device, pool, session, size, resized: false })
    }

    fn picture(&mut self) -> Result<Option<Picture>> {
        if self.resized {
            // Só agora o quadro anterior já foi devolvido.
            self.resized = false;
            self.pool.Recreate(
                &self.device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                self.size,
            )?;
        }
        let mut newest = None;
        // Só o quadro mais novo interessa. Sem quadro, a chamada devolve erro.
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            newest = Some(FrameGuard(frame));
        }
        let Some(frame) = newest else {
            return Ok(None);
        };
        let content = frame.0.ContentSize()?;
        let access: IDirect3DDxgiInterfaceAccess = frame.0.Surface()?.cast()?;
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let mut description = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut description) };
        if content != self.size && content.Width > 0 && content.Height > 0 {
            self.size = content;
            self.resized = true;
        }
        Ok(Some(Picture {
            texture,
            width: (content.Width.max(1) as u32).min(description.Width),
            height: (content.Height.max(1) as u32).min(description.Height),
            _frame: Some(frame),
        }))
    }
}
impl Drop for ScreenCapture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// Barras coloridas com um marcador em movimento.
pub struct TestPattern {
    gpu: Gpu,
    texture: ID3D11Texture2D,
    pixels: Vec<u8>,
    frame: u32,
}

impl TestPattern {
    pub const WIDTH: u32 = 1280;
    pub const HEIGHT: u32 = 720;

    fn new(gpu: &Gpu) -> Result<Self> {
        Ok(Self {
            gpu: gpu.clone(),
            texture: gpu.bgra_texture(Self::WIDTH, Self::HEIGHT)?,
            pixels: vec![0; (Self::WIDTH * Self::HEIGHT * 4) as usize],
            frame: 0,
        })
    }

    fn next(&mut self) -> Picture {
        const BARS: [[u8; 3]; 6] = [
            [40, 40, 220],
            [40, 200, 40],
            [220, 80, 40],
            [40, 200, 220],
            [200, 60, 200],
            [210, 210, 210],
        ];
        let marker = (self.frame * 8) % Self::WIDTH;
        for (index, pixel) in self.pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = index as u32 % Self::WIDTH;
            let color = if x.abs_diff(marker) < 24 {
                [0, 0, 0]
            } else {
                BARS[(x * BARS.len() as u32 / Self::WIDTH) as usize]
            };
            *pixel = [color[0], color[1], color[2], 255];
        }
        self.frame = self.frame.wrapping_add(1);
        unsafe {
            self.gpu.context.UpdateSubresource(
                &self.texture,
                0,
                None,
                self.pixels.as_ptr().cast(),
                Self::WIDTH * 4,
                0,
            );
        }
        Picture {
            texture: self.texture.clone(),
            width: Self::WIDTH,
            height: Self::HEIGHT,
            _frame: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_shown_while_waiting_is_black() {
        use crate::video::convert::Converter;
        use windows::Win32::Graphics::{
            Direct3D11::{
                D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
                D3D11_USAGE_STAGING,
            },
            Dxgi::Common::DXGI_FORMAT_NV12,
        };

        const WIDTH: u32 = 640;
        const HEIGHT: u32 = 360;
        // Alguns servidores sem placa não oferecem dispositivo ou processamento de vídeo:
        // lá não há o que conferir.
        let Ok(gpu) = Gpu::new() else {
            return;
        };
        let Ok(mut converter) = Converter::new(&gpu, WIDTH, HEIGHT, false) else {
            return;
        };
        let Ok(image) = converter.convert(&Picture::black(&gpu).unwrap()) else {
            return;
        };
        let staging = gpu
            .texture(
                WIDTH,
                HEIGHT,
                DXGI_FORMAT_NV12,
                D3D11_USAGE_STAGING,
                0,
                D3D11_CPU_ACCESS_READ.0 as u32,
            )
            .unwrap();
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let (mut brightest, mut tint) = (0, 0);
        unsafe {
            gpu.context.CopyResource(&staging, &image);
            gpu.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).unwrap();
            let pitch = mapped.RowPitch as usize;
            let data = mapped.pData.cast::<u8>();
            for row in 0..HEIGHT as usize {
                let line = std::slice::from_raw_parts(data.add(row * pitch), WIDTH as usize);
                brightest = brightest.max(*line.iter().max().unwrap());
            }
            // Depois do brilho vêm as cores, com metade das linhas.
            for row in HEIGHT as usize..HEIGHT as usize * 3 / 2 {
                let line = std::slice::from_raw_parts(data.add(row * pitch), WIDTH as usize);
                tint = tint.max(line.iter().map(|value| value.abs_diff(128)).max().unwrap());
            }
            gpu.context.Unmap(&staging, 0);
        }
        // Na faixa de TV, preto é 16, sem cor (128).
        assert!(brightest <= 20, "brilho {brightest}");
        assert!(tint <= 3, "cor {tint}");
    }

    #[test]
    fn asks_for_at_least_two_pictures_per_video_frame() {
        for (fps, frame) in [(30, 333_333), (60, 166_666)] {
            let interval = update_interval(fps).Duration;
            assert!(interval * 2 < frame && interval * 3 > frame, "{fps} fps: {interval}");
        }
    }
}
