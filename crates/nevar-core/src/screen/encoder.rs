//! H.264 encoding through Media Foundation: the graphics card's own encoder (NVENC, AMD AMF,
//! Intel Quick Sync) when there is one, reading frames straight from GPU memory; Windows'
//! software encoder otherwise.
//!
//! Hardware encoders work asynchronously: they say when they want a frame and when one is
//! ready ([`Encoder::poll`] collects what's ready). The software one answers right away.

use std::{
    mem::ManuallyDrop,
    sync::Once,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use tracing::{info, warn};
use windows::{
    Win32::{
        Graphics::Direct3D11::ID3D11Texture2D,
        Media::MediaFoundation::*,
        System::{
            Com::CoTaskMemFree,
            Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4},
        },
    },
    core::{Interface, PWSTR},
};

use super::gpu::Gpu;

/// How long [`Encoder::encode`] waits for a hardware encoder to accept a frame or hand
/// one back. A frame it can't take in time is skipped.
const WAIT: Duration = Duration::from_millis(25);
/// A keyframe at least this often anyway, in frames (viewers also ask for one when needed).
const GOP_SECONDS: u32 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
}

/// An encoded frame, Annex B (start codes; SPS and PPS before keyframes).
pub struct Encoded {
    pub data: Vec<u8>,
    pub key: bool,
    /// Capture time, microseconds.
    pub at_us: u64,
}

pub struct Encoder {
    transform: IMFTransform,
    /// Set for asynchronous (hardware) encoders.
    events: Option<IMFMediaEventGenerator>,
    codec: Option<ICodecAPI>,
    gpu: Gpu,
    pub settings: Settings,
    /// Frames the encoder asked for and hasn't been given yet.
    wanted: u32,
    /// Whether the last [`Encoder::encode`] took its frame, or skipped it because the
    /// encoder was busy (a keyframe asked for then has to be asked for again).
    pub accepted: bool,
    /// The stream's SPS and PPS. Some encoders send them only once, but a viewer who joins
    /// later can't start without them, so keyframes that lack them get this copy.
    parameters: Vec<u8>,
    /// The encoder allocates its own output samples.
    provides_samples: bool,
    out_size: u32,
    /// Which encoder, for the log.
    pub name: String,
    _manager: Option<IMFDXGIDeviceManager>,
}

// SAFETY: Media Foundation transforms are free-threaded COM objects; the encoder is used
// from one thread at a time.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(gpu: &Gpu, settings: Settings) -> Result<Self> {
        startup()?;
        for activate in encoders(true) {
            match Self::hardware(gpu, &activate, settings) {
                Ok(e) => {
                    info!(encoder = %e.name, w = settings.width, h = settings.height, fps = settings.fps, "hardware video encoder");
                    return Ok(e);
                }
                Err(e) => warn!("hardware encoder {} failed: {e:#}", friendly_name(&activate)),
            }
        }
        let activate = encoders(false).into_iter().next().context("Windows has no H.264 encoder")?;
        let e = Self::software(gpu, &activate, settings)?;
        info!(encoder = %e.name, "software video encoder (no usable hardware encoder)");
        Ok(e)
    }

    /// Whether frames go in as GPU textures (hardware) or memory (software).
    pub fn is_hardware(&self) -> bool {
        self.events.is_some()
    }

    fn hardware(gpu: &Gpu, activate: &IMFActivate, settings: Settings) -> Result<Self> {
        // SAFETY: COM calls on objects created here; the manager outlives the transform's use.
        unsafe {
            let transform: IMFTransform = activate.ActivateObject()?;
            let attrs = transform.GetAttributes()?;
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            let mut token = 0;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.context("no DXGI device manager")?;
            manager.ResetDevice(&gpu.device, token)?;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
            let events: IMFMediaEventGenerator = transform.cast()?;
            Self::finish(transform, Some(events), Some(manager), gpu, settings, friendly_name(activate))
        }
    }

    fn software(gpu: &Gpu, activate: &IMFActivate, settings: Settings) -> Result<Self> {
        // SAFETY: COM calls on objects created here.
        unsafe {
            let transform: IMFTransform = activate.ActivateObject()?;
            Self::finish(transform, None, None, gpu, settings, friendly_name(activate))
        }
    }

    unsafe fn finish(
        transform: IMFTransform,
        events: Option<IMFMediaEventGenerator>,
        manager: Option<IMFDXGIDeviceManager>,
        gpu: &Gpu,
        settings: Settings,
        name: String,
    ) -> Result<Self> {
        // SAFETY: COM calls on a live transform, with media types built here.
        unsafe {
            let codec: Option<ICodecAPI> = transform.cast().ok();
            if let Some(codec) = &codec {
                let _ = codec.SetValue(&CODECAPI_AVEncCommonRateControlMode, &u32_variant(eAVEncCommonRateControlMode_CBR.0 as u32));
                let _ = codec.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &u32_variant(settings.bitrate));
                let _ = codec.SetValue(&CODECAPI_AVLowLatencyMode, &bool_variant(true));
                let _ = codec.SetValue(&CODECAPI_AVEncMPVGOPSize, &u32_variant(settings.fps * GOP_SECONDS));
                let _ = codec.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &u32_variant(0));
            }
            transform.SetOutputType(0, &media_type(&MFVideoFormat_H264, settings)?, 0)?;
            transform.SetInputType(0, &media_type(&MFVideoFormat_NV12, settings)?, 0)?;
            let info = transform.GetOutputStreamInfo(0)?;
            let provides_samples = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32
                != 0;
            transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                transform,
                events,
                codec,
                gpu: gpu.clone(),
                settings,
                wanted: 0,
                accepted: false,
                parameters: Vec::new(),
                provides_samples,
                out_size: info.cbSize.max(settings.width * settings.height),
                name,
                _manager: manager,
            })
        }
    }

    /// Changes the bitrate on the fly (the size and frame rate need a new encoder).
    pub fn set_bitrate(&mut self, bitrate: u32) {
        self.settings.bitrate = bitrate;
        if let Some(codec) = &self.codec {
            // SAFETY: a plain value set on a live encoder.
            let _ = unsafe { codec.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &u32_variant(bitrate)) };
        }
    }

    /// Encodes an NV12 frame of the encoder's size. Returns what's ready, which may be
    /// earlier frames, or nothing yet. `key` asks for a keyframe.
    pub fn encode(&mut self, nv12: &ID3D11Texture2D, at_us: u64, key: bool) -> Result<Vec<Encoded>> {
        let mut out = Vec::new();
        self.accepted = false;
        if self.events.is_some() {
            let deadline = Instant::now() + WAIT;
            self.pump(&mut out, |e, _| e.wanted > 0, deadline)?;
            if self.wanted == 0 {
                return Ok(out); // Still busy: skip this frame.
            }
        }
        // SAFETY: COM calls with a sample built here around our own texture or memory.
        unsafe {
            if key && let Some(codec) = &self.codec {
                let _ = codec.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &u32_variant(1));
            }
            let buffer = if self.is_hardware() {
                MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, nv12, 0, false)?
            } else {
                let bytes = self.gpu.read_nv12(nv12, self.settings.width, self.settings.height)?;
                memory_buffer(&bytes)?
            };
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(at_us as i64 * 10)?;
            sample.SetSampleDuration(10_000_000 / self.settings.fps.max(1) as i64)?;
            self.transform.ProcessInput(0, &sample, 0)?;
        }
        self.accepted = true;
        if self.events.is_some() {
            self.wanted -= 1;
            // Low-latency encoders finish a frame within a few milliseconds: wait for it.
            let target = out.len() + 1;
            self.pump(&mut out, |_, n| n >= target, Instant::now() + WAIT)?;
        } else {
            while let Some(e) = self.pull()? {
                out.push(e);
            }
        }
        Ok(out)
    }

    /// Collects frames a hardware encoder finished since the last call. Call it regularly
    /// while the picture stands still, or the last frame waits inside the encoder.
    pub fn poll(&mut self) -> Result<Vec<Encoded>> {
        let mut out = Vec::new();
        if self.events.is_some() {
            self.pump(&mut out, |_, _| false, Instant::now())?;
        }
        Ok(out)
    }

    /// Handles the encoder's events until `done` or the deadline, whichever comes first.
    fn pump(&mut self, out: &mut Vec<Encoded>, done: impl Fn(&Self, usize) -> bool, deadline: Instant) -> Result<()> {
        let events = self.events.clone().expect("only for asynchronous encoders");
        loop {
            // SAFETY: a non-blocking event query on a live generator.
            match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(event) => {
                    // SAFETY: reading a live event's type.
                    let kind = MF_EVENT_TYPE(unsafe { event.GetType()? } as i32);
                    if kind == METransformNeedInput {
                        self.wanted += 1;
                    } else if kind == METransformHaveOutput {
                        if let Some(e) = self.pull()? {
                            out.push(e);
                        }
                    }
                }
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if done(self, out.len()) || Instant::now() >= deadline {
                        return Ok(());
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Takes one finished frame out of the encoder, if there is one.
    fn pull(&mut self) -> Result<Option<Encoded>> {
        // SAFETY: the output buffer's sample and events are taken back out after the call,
        // so nothing leaks; the locked buffer is read within its length and unlocked.
        unsafe {
            let sample = if self.provides_samples {
                None
            } else {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(self.out_size)?)?;
                Some(s)
            };
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(sample),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0;
            let result = self.transform.ProcessOutput(0, &mut buffers, &mut status);
            let sample = ManuallyDrop::take(&mut buffers[0].pSample);
            drop(ManuallyDrop::take(&mut buffers[0].pEvents));
            match result {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // The encoder settled its output format: take what it offers.
                    let offered = self.transform.GetOutputAvailableType(0, 0)?;
                    self.transform.SetOutputType(0, &offered, 0)?;
                    return Ok(None);
                }
                Err(e) => return Err(e.into()),
            }
            let Some(sample) = sample else { return Ok(None) };
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0;
            buffer.Lock(&mut ptr, None, Some(&mut len))?;
            let mut data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            buffer.Unlock()?;
            let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0 || has_idr(&data);
            let at_us = (sample.GetSampleTime().unwrap_or(0) / 10).max(0) as u64;
            if data.is_empty() {
                return Ok(None);
            }
            if key {
                let own = parameter_sets(&data);
                if own.is_empty() {
                    data.splice(0..0, self.parameters.iter().copied());
                } else {
                    self.parameters = own;
                }
            }
            Ok(Some(Encoded { data, key, at_us }))
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: plain messages to a live transform.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if self.is_hardware() {
                let _ = self.transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
            }
        }
    }
}

/// An IDR picture (NAL type 5) inside Annex B data.
pub fn has_idr(data: &[u8]) -> bool {
    nal_types(data).any(|t| t == 5)
}

/// The SPS and PPS in Annex B data, start codes included; empty when it has no SPS.
fn parameter_sets(data: &[u8]) -> Vec<u8> {
    let starts: Vec<usize> = (0..data.len().saturating_sub(3)).filter(|&i| data[i..i + 3] == [0, 0, 1]).collect();
    let mut sets = Vec::new();
    let mut has_sps = false;
    for (n, &at) in starts.iter().enumerate() {
        let kind = data[at + 3] & 0x1f;
        if kind == 7 || kind == 8 {
            has_sps |= kind == 7;
            let mut end = starts.get(n + 1).copied().unwrap_or(data.len());
            // The next start code's leading zero isn't ours. (A NAL unit never ends in zero.)
            while data[end - 1] == 0 {
                end -= 1;
            }
            sets.push(0);
            sets.extend_from_slice(&data[at..end]);
        }
    }
    if has_sps { sets } else { Vec::new() }
}

/// The NAL unit types in Annex B data, in order.
pub fn nal_types(data: &[u8]) -> impl Iterator<Item = u8> + '_ {
    data.windows(4).enumerate().filter_map(move |(i, w)| {
        let start = if w[..3] == [0, 0, 1] {
            i + 3
        } else if w == [0, 0, 0, 1] {
            i + 4
        } else {
            return None;
        };
        // A 4-byte start code also matches as 3 bytes one later; count it once.
        if w[..3] == [0, 0, 1] && i > 0 && data[i - 1] == 0 {
            return None;
        }
        data.get(start).map(|b| b & 0x1f)
    })
}

fn startup() -> Result<()> {
    static START: Once = Once::new();
    let mut result = Ok(());
    START.call_once(|| {
        // SAFETY: called once per process; Media Foundation stays up until exit.
        result = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.map_err(anyhow::Error::from);
    });
    result
}

/// H.264 encoders that take NV12, hardware or software, best first.
fn encoders(hardware: bool) -> Vec<IMFActivate> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
    let flags = if hardware { MFT_ENUM_FLAG_HARDWARE } else { MFT_ENUM_FLAG_SYNCMFT } | MFT_ENUM_FLAG_SORTANDFILTER;
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: Media Foundation allocates the list; each entry is taken out, then the list freed.
    unsafe {
        if MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &mut list, &mut count).is_err()
            || list.is_null()
        {
            return Vec::new();
        }
        let found = std::slice::from_raw_parts_mut(list, count as usize).iter_mut().filter_map(Option::take).collect();
        CoTaskMemFree(Some(list as _));
        found
    }
}

fn friendly_name(activate: &IMFActivate) -> String {
    let mut name = PWSTR::null();
    let mut len = 0;
    // SAFETY: Media Foundation allocates the string; it's copied, then freed.
    unsafe {
        if activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut name, &mut len).is_err() {
            return "?".into();
        }
        let s = name.to_string().unwrap_or_default();
        CoTaskMemFree(Some(name.0 as _));
        s
    }
}

fn media_type(subtype: &windows::core::GUID, s: Settings) -> Result<IMFMediaType> {
    let pair = |hi: u32, lo: u32| ((hi as u64) << 32) | lo as u64;
    // SAFETY: attribute sets on a fresh media type.
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pair(s.width, s.height))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pair(s.fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        if *subtype == MFVideoFormat_H264 {
            t.SetUINT32(&MF_MT_AVG_BITRATE, s.bitrate)?;
            t.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)?;
        }
        Ok(t)
    }
}

fn memory_buffer(bytes: &[u8]) -> Result<IMFMediaBuffer> {
    // SAFETY: the buffer is locked for exactly `bytes.len()` bytes, written, then unlocked.
    unsafe {
        let buffer = MFCreateMemoryBuffer(bytes.len() as u32)?;
        let mut ptr = std::ptr::null_mut();
        buffer.Lock(&mut ptr, None, None)?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(bytes.len() as u32)?;
        Ok(buffer)
    }
}

fn u32_variant(v: u32) -> VARIANT {
    variant(VT_UI4, VARIANT_0_0_0 { ulVal: v })
}

fn bool_variant(v: bool) -> VARIANT {
    variant(VT_BOOL, VARIANT_0_0_0 { boolVal: windows::Win32::Foundation::VARIANT_BOOL(if v { -1 } else { 0 }) })
}

fn variant(vt: windows::Win32::System::Variant::VARENUM, value: VARIANT_0_0_0) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 { vt, wReserved1: 0, wReserved2: 0, wReserved3: 0, Anonymous: value }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_nal_types() {
        let data = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 9];
        assert_eq!(nal_types(&data).collect::<Vec<_>>(), [7, 8, 5]);
        assert!(has_idr(&data));
        assert!(!has_idr(&[0, 0, 1, 0x41, 7]));
    }

    #[test]
    fn finds_the_parameter_sets() {
        let data = [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 9];
        assert_eq!(parameter_sets(&data), [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3]);
        assert!(parameter_sets(&data[13..]).is_empty(), "a bare keyframe has none");
        assert!(parameter_sets(&[]).is_empty());
    }
}

/// Converts and encodes made-up frames on this computer's graphics card. Set NEVAR_DUMP_H264
/// to a file path to keep the stream.
#[cfg(test)]
mod gpu_tests {
    use windows::Win32::Graphics::{Direct3D11::D3D11_BIND_RENDER_TARGET, Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM};

    use super::*;
    use crate::screen::gpu::{Converter, Gpu};

    #[test]
    fn encodes_frames_on_the_gpu() {
        let Ok(gpu) = Gpu::new() else { return eprintln!("no GPU here, skipped") };
        let (w, h) = (1280u32, 720u32);
        let source = gpu.texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET).unwrap();
        let mut converter = Converter::new(&gpu, (w, h), (w, h)).unwrap();
        let settings = Settings { width: w, height: h, fps: 30, bitrate: 4_000_000 };
        let mut encoder = Encoder::new(&gpu, settings).unwrap();
        eprintln!("encoder: {} (hardware: {})", encoder.name, encoder.is_hardware());

        let mut frames = Vec::new();
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for i in 0..60u32 {
            // A bar sliding across a gradient.
            for y in 0..h {
                for x in 0..w {
                    let p = ((y * w + x) * 4) as usize;
                    let bar = (x + i * 20) % w < 80;
                    pixels[p] = if bar { 255 } else { (x * 255 / w) as u8 };
                    pixels[p + 1] = (y * 255 / h) as u8;
                    pixels[p + 2] = if bar { 255 } else { 60 };
                    pixels[p + 3] = 255;
                }
            }
            // SAFETY: the data covers the whole texture at the given pitch.
            unsafe { gpu.context.UpdateSubresource(&source, 0, None, pixels.as_ptr() as _, w * 4, 0) };
            let nv12 = converter.convert(&source).unwrap();
            frames.extend(encoder.encode(&nv12, i as u64 * 33_333, i == 30).unwrap());
        }
        for _ in 0..20 {
            frames.extend(encoder.poll().unwrap());
            std::thread::sleep(Duration::from_millis(5));
        }
        eprintln!("{} frames out, {} bytes", frames.len(), frames.iter().map(|f| f.data.len()).sum::<usize>());
        assert!(frames.len() >= 50, "most frames come out");
        let first: Vec<u8> = nal_types(&frames[0].data).collect();
        assert!(frames[0].key && first.contains(&7) && first.contains(&8), "starts with SPS, PPS and a keyframe: {first:?}");
        assert!(frames[1..].iter().any(|f| f.key), "the keyframe asked for at frame 30");
        if let Ok(path) = std::env::var("NEVAR_DUMP_H264") {
            std::fs::write(path, frames.iter().flat_map(|f| f.data.clone()).collect::<Vec<u8>>()).unwrap();
        }
    }
}
