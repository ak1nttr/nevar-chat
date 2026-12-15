//! The graphics card side of sharing: one D3D11 device for capture, conversion and the
//! encoder, and a converter that scales a captured BGRA frame into the encoder's NV12 on the
//! GPU (the video processor), so a frame never passes through the CPU.

use anyhow::{Context, Result};
use windows::{
    Win32::{
        Foundation::{HMODULE, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::*,
            Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC},
        },
    },
    core::Interface,
};

/// Converted frames kept in turn: a hardware encoder may still be reading an older one.
const RING: usize = 4;

#[derive(Clone)]
pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
}

// SAFETY: the device is created multithread-protected (below), as Media Foundation requires
// when it shares the device with its own threads.
unsafe impl Send for Gpu {}

impl Gpu {
    pub fn new() -> Result<Self> {
        let mut device = None;
        let mut context = None;
        // SAFETY: out-pointers to locals; flags as documented for video processing.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("no Direct3D 11 graphics card")?;
        }
        let device: ID3D11Device = device.context("no D3D11 device")?;
        let context = context.context("no D3D11 context")?;
        // SAFETY: plain COM call on a live device.
        unsafe {
            let mt: ID3D11Multithread = device.cast()?;
            let _ = mt.SetMultithreadProtected(true);
        }
        Ok(Self { device, context })
    }

    pub fn texture(&self, width: u32, height: u32, format: DXGI_FORMAT, bind: D3D11_BIND_FLAG) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        // SAFETY: a plain texture description; out-pointer to a local.
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        texture.context("no texture")
    }

    /// Copies an NV12 texture to memory (Y rows, then interleaved UV rows), for encoders
    /// that can't read GPU memory. Slow path: only the software encoder needs it.
    pub fn read_nv12(&self, texture: &ID3D11Texture2D, width: u32, height: u32) -> Result<Vec<u8>> {
        let staging = {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut t = None;
            // SAFETY: a staging texture description; out-pointer to a local.
            unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut t))? };
            t.context("no staging texture")?
        };
        let (w, h) = (width as usize, height as usize);
        let mut out = vec![0u8; w * h * 3 / 2];
        // SAFETY: the mapped rows are read within the texture's pitch and height, then unmapped.
        unsafe {
            self.context.CopyResource(&staging, texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData as *const u8;
            for row in 0..h {
                std::ptr::copy_nonoverlapping(base.add(row * pitch), out.as_mut_ptr().add(row * w), w);
            }
            // NV12's chroma plane follows the luma rows, at the same pitch.
            let uv = base.add(pitch * h);
            for row in 0..h / 2 {
                std::ptr::copy_nonoverlapping(uv.add(row * pitch), out.as_mut_ptr().add(w * h + row * w), w);
            }
            self.context.Unmap(&staging, 0);
        }
        Ok(out)
    }
}

/// The size to encode a `width`×`height` picture at, at most `max_height` tall: the same
/// shape, never larger than the original, even sides (NV12 needs them).
pub fn fit(width: u32, height: u32, max_height: u32) -> (u32, u32) {
    let even = |n: u32| (n & !1).max(2);
    if height <= max_height || max_height == 0 {
        return (even(width), even(height));
    }
    let w = (width as u64 * max_height as u64 / height as u64) as u32;
    (even(w), even(max_height))
}

/// Scales and converts BGRA frames into NV12 frames of one size.
pub struct Converter {
    gpu: Gpu,
    video_context: ID3D11VideoContext,
    /// Kept alive for the processor and views made from them.
    _video_device: ID3D11VideoDevice,
    _enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    /// Where a captured frame is copied first: capture textures belong to the capture.
    input: ID3D11Texture2D,
    input_view: ID3D11VideoProcessorInputView,
    outputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
    pub in_size: (u32, u32),
    pub out_size: (u32, u32),
}

impl Converter {
    pub fn new(gpu: &Gpu, in_size: (u32, u32), out_size: (u32, u32)) -> Result<Self> {
        let video_device: ID3D11VideoDevice = gpu.device.cast().context("the GPU has no video processor")?;
        let video_context: ID3D11VideoContext = gpu.context.cast()?;
        let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: in_size.0,
            InputHeight: in_size.1,
            OutputFrameRate: rate,
            OutputWidth: out_size.0,
            OutputHeight: out_size.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        // SAFETY: COM calls on live objects with descriptions built here; views keep their
        // textures alive.
        unsafe {
            let enumerator = video_device.CreateVideoProcessorEnumerator(&content)?;
            let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;

            let input = gpu.texture(in_size.0, in_size.1, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET)?;
            let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
                },
            };
            let mut input_view = None;
            video_device.CreateVideoProcessorInputView(&input, &enumerator, &in_desc, Some(&mut input_view))?;

            let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            let mut outputs = Vec::with_capacity(RING);
            for _ in 0..RING {
                let t = gpu.texture(out_size.0, out_size.1, DXGI_FORMAT_NV12, D3D11_BIND_RENDER_TARGET)?;
                let mut view = None;
                video_device.CreateVideoProcessorOutputView(&t, &enumerator, &out_desc, Some(&mut view))?;
                outputs.push((t, view.context("no output view")?));
            }

            // Screens are full-range RGB; video is BT.709 limited range, as decoders expect.
            let rgb_full = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            let bt709_limited = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) };
            video_context.VideoProcessorSetStreamColorSpace(&processor, 0, &rgb_full);
            video_context.VideoProcessorSetOutputColorSpace(&processor, &bt709_limited);
            video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            let whole = |(w, h): (u32, u32)| RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
            video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&whole(in_size)));
            video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&whole(out_size)));
            video_context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&whole(out_size)));

            Ok(Self {
                gpu: gpu.clone(),
                video_context,
                _video_device: video_device,
                _enumerator: enumerator,
                processor,
                input,
                input_view: input_view.context("no input view")?,
                outputs,
                next: 0,
                in_size,
                out_size,
            })
        }
    }

    /// Converts the top-left `in_size` of `frame` (a capture texture, possibly larger) and
    /// returns the NV12 result. It stays valid until this is called [`RING`] more times.
    pub fn convert(&mut self, frame: &ID3D11Texture2D) -> Result<ID3D11Texture2D> {
        let (texture, view) = self.outputs[self.next].clone();
        self.next = (self.next + 1) % self.outputs.len();
        let region = D3D11_BOX { left: 0, top: 0, front: 0, right: self.in_size.0, bottom: self.in_size.1, back: 1 };
        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: std::mem::ManuallyDrop::new(Some(self.input_view.clone())),
            ..Default::default()
        };
        // SAFETY: copies within both textures' bounds; the stream's view reference is
        // released right after the call.
        unsafe {
            self.gpu.context.CopySubresourceRegion(&self.input, 0, 0, 0, 0, frame, 0, Some(&region));
            let result = self.video_context.VideoProcessorBlt(&self.processor, &view, 0, std::slice::from_ref(&stream));
            drop(std::mem::ManuallyDrop::into_inner(stream.pInputSurface));
            result?;
        }
        Ok(texture)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_without_growing_or_odd_sides() {
        assert_eq!(fit(2560, 1440, 1080), (1920, 1080));
        assert_eq!(fit(1280, 720, 1080), (1280, 720));
        assert_eq!(fit(1001, 667, 1080), (1000, 666));
        assert_eq!(fit(3440, 1440, 720), (1720, 720));
    }
}
