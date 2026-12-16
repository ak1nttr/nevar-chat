//! Windows Graphics Capture: the screen or window's picture straight from the compositor,
//! as GPU textures. It works with games in borderless and windowed mode and with hardware
//! accelerated apps, and costs next to nothing when the picture doesn't change (no frames).

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::{Context, Result};
use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::HWND,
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

use super::{gpu::Gpu, sources::SourceKind};

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
const BUFFERS: i32 = 2;

/// A captured picture: valid until the next one is taken.
pub struct Frame {
    pub texture: ID3D11Texture2D,
    /// The picture's size; the texture may be larger.
    pub size: (u32, u32),
    _frame: Direct3D11CaptureFrame,
}

pub struct Capture {
    device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    closed: Arc<AtomicBool>,
}

// SAFETY: the pool is free-threaded (CreateFreeThreaded) and the session and device are
// agile WinRT objects; the capture is only used from one thread at a time.
unsafe impl Send for Capture {}

impl Capture {
    pub fn start(gpu: &Gpu, kind: SourceKind, handle: isize, cursor: bool) -> Result<Self> {
        // SAFETY: WinRT/COM calls on handles the caller got from Windows; failures are errors.
        unsafe {
            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = match kind {
                SourceKind::Screen => interop.CreateForMonitor(HMONITOR(handle as _)),
                SourceKind::Window => interop.CreateForWindow(HWND(handle as _)),
            }
            .context("that screen or window can't be captured (closed?)")?;
            let dxgi: IDXGIDevice = gpu.device.cast()?;
            let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
            let size = item.Size()?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, FORMAT, BUFFERS, size)?;
            let session = pool.CreateCaptureSession(&item)?;
            let _ = session.SetIsCursorCaptureEnabled(cursor);
            // Windows 11 can skip the yellow frame around what's captured; older ones can't.
            let _ = session.SetIsBorderRequired(false);
            let closed = Arc::new(AtomicBool::new(false));
            let flag = closed.clone();
            item.Closed(&TypedEventHandler::new(move |_, _| {
                flag.store(true, Ordering::Relaxed);
                Ok(())
            }))?;
            session.StartCapture()?;
            Ok(Self { device, pool, session, size, closed })
        }
    }

    /// The window was closed, or the screen unplugged.
    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    pub fn set_cursor(&self, on: bool) {
        let _ = self.session.SetIsCursorCaptureEnabled(on);
    }

    /// The newest picture since the last call, or `None` if nothing changed on screen.
    pub fn next(&mut self) -> Result<Option<Frame>> {
        let mut newest = None;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            newest = Some(frame);
        }
        let Some(frame) = newest else { return Ok(None) };
        let content = frame.ContentSize()?;
        // SAFETY: the surface is a D3D11 texture made on our device.
        let texture: ID3D11Texture2D =
            unsafe { frame.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()? };
        if content != self.size {
            // Resized window: new buffers from the next frame on.
            self.size = content;
            self.pool.Recreate(&self.device, FORMAT, BUFFERS, content)?;
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: fills a plain struct.
        unsafe { texture.GetDesc(&mut desc) };
        let size = ((content.Width.max(2) as u32).min(desc.Width), (content.Height.max(2) as u32).min(desc.Height));
        Ok(Some(Frame { texture, size, _frame: frame }))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
