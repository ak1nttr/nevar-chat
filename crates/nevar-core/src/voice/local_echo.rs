//! Sound this computer plays outside the call: the app we share (Spotify, a video).
//!
//! The echo canceller only removes what it's told the speakers play. Without this, someone
//! sharing music on speakers sends it back into the call through their mic, a beat late.
//! Shared frames are queued here and mixed into the echo reference, never into the speakers
//! (the app plays itself).

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use crate::audio::Frame;

/// Frames kept waiting for the speakers (80 ms). The capture and the speakers run on
/// nearly the same clock; a longer backlog means one stalled, and old sound is useless.
const MAX_BACKLOG: usize = 4;

#[derive(Clone, Default)]
pub struct LocalEcho(Arc<Mutex<VecDeque<Frame>>>);

impl LocalEcho {
    /// Called with each shared frame, as it's captured.
    pub fn push(&self, frame: Frame) {
        let mut queue = self.0.lock().unwrap();
        if queue.len() >= MAX_BACKLOG {
            queue.pop_front();
        }
        queue.push_back(frame);
    }

    /// Called by the speakers for each frame they play.
    pub fn pop(&self) -> Option<Frame> {
        self.0.lock().unwrap().pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::FRAME_SAMPLES;

    #[test]
    fn keeps_only_recent_sound() {
        let echo = LocalEcho::default();
        for i in 0..10 {
            echo.push([i as f32; FRAME_SAMPLES]);
        }
        assert_eq!(echo.pop().map(|f| f[0]), Some(6.0));
        for _ in 0..3 {
            assert!(echo.pop().is_some());
        }
        assert!(echo.pop().is_none());
    }
}
