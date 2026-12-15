//! How one encoded video frame travels: alone on its own QUIC stream, a small header first.
//!
//! A stream per frame means a lost packet only delays its own frame, and a frame that's too
//! late can be given up (the stream reset) without stalling the ones behind it.

use anyhow::{Result, bail};

/// Bumped when the header changes.
const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 18;
/// A 4K keyframe at a high bitrate stays well under this.
pub const MAX_FRAME: usize = 8 * 1024 * 1024;

const FLAG_KEY: u8 = 1;

/// One encoded H.264 frame (Annex B: start codes, SPS/PPS before keyframes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrame {
    /// Counts up by one per frame sent, so a viewer sees what's missing.
    pub seq: u32,
    /// A keyframe: decodable on its own.
    pub key: bool,
    /// Capture time in microseconds since sharing started.
    pub at_us: u64,
    pub width: u16,
    pub height: u16,
    pub data: Vec<u8>,
}

impl VideoFrame {
    pub fn header(&self) -> [u8; HEADER_LEN] {
        let mut h = [0u8; HEADER_LEN];
        h[0] = VERSION;
        h[1] = if self.key { FLAG_KEY } else { 0 };
        h[2..6].copy_from_slice(&self.seq.to_le_bytes());
        h[6..14].copy_from_slice(&self.at_us.to_le_bytes());
        h[14..16].copy_from_slice(&self.width.to_le_bytes());
        h[16..18].copy_from_slice(&self.height.to_le_bytes());
        h
    }

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < HEADER_LEN {
            bail!("video frame too short");
        }
        if bytes[0] != VERSION {
            bail!("video frame from another nevar version ({})", bytes[0]);
        }
        let u16_at = |i: usize| u16::from_le_bytes([bytes[i], bytes[i + 1]]);
        Ok(Self {
            key: bytes[1] & FLAG_KEY != 0,
            seq: u32::from_le_bytes(bytes[2..6].try_into().unwrap()),
            at_us: u64::from_le_bytes(bytes[6..14].try_into().unwrap()),
            width: u16_at(14),
            height: u16_at(16),
            data: bytes[HEADER_LEN..].to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let f = VideoFrame { seq: 7, key: true, at_us: 123_456, width: 1920, height: 1080, data: vec![0, 0, 0, 1, 0x67] };
        let mut bytes = f.header().to_vec();
        bytes.extend_from_slice(&f.data);
        assert_eq!(VideoFrame::parse(&bytes).unwrap(), f);
        assert!(VideoFrame::parse(&bytes[..5]).is_err());
    }
}
