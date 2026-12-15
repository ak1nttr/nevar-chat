//! What can be shared: whole screens (monitors) and app windows.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SourceKind {
    Screen,
    Window,
}

/// A screen or window to share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    /// Opaque; hand it back to start sharing. Only valid while the screen or window exists.
    pub id: String,
    pub kind: SourceKind,
    /// "Ekran 1" or the window's title.
    pub name: String,
    /// The app a window belongs to, e.g. "chrome.exe". Its sound can be shared along.
    pub app: Option<String>,
    /// The window's process, for sharing its sound.
    #[serde(skip)]
    pub pid: Option<u32>,
    pub width: u32,
    pub height: u32,
    /// The main screen.
    pub primary: bool,
}

impl Source {
    pub(crate) fn handle(&self) -> Option<(SourceKind, isize)> {
        let (kind, n) = self.id.split_once(':')?;
        let kind = match kind {
            "s" => SourceKind::Screen,
            "w" => SourceKind::Window,
            _ => return None,
        };
        Some((kind, n.parse().ok()?))
    }
}

pub(crate) fn source_id(kind: SourceKind, handle: isize) -> String {
    match kind {
        SourceKind::Screen => format!("s:{handle}"),
        SourceKind::Window => format!("w:{handle}"),
    }
}

/// Screens first (the main one on top), then windows, front to back.
#[cfg(windows)]
pub fn list() -> Vec<Source> {
    let mut all = imp::screens();
    all.extend(imp::windows());
    all
}

#[cfg(not(windows))]
pub fn list() -> Vec<Source> {
    Vec::new()
}

#[cfg(windows)]
mod imp {
    use windows::{
        Win32::{
            Foundation::{HWND, LPARAM, RECT},
            Graphics::{
                Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
                Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
            },
            UI::WindowsAndMessaging::{
                EnumWindows, GWL_EXSTYLE, GW_OWNER, GetClientRect, GetWindow, GetWindowLongW, GetWindowTextW,
                GetWindowThreadProcessId, IsIconic, IsWindowVisible, MONITORINFOF_PRIMARY, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
            },
        },
        core::BOOL,
    };

    use super::*;
    use crate::activity::system::Processes;

    pub fn screens() -> Vec<Source> {
        let mut monitors: Vec<HMONITOR> = Vec::new();
        unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
            // SAFETY: `data` is the Vec passed below, alive for the whole enumeration.
            unsafe { (*(data.0 as *mut Vec<HMONITOR>)).push(m) };
            true.into()
        }
        // SAFETY: the callback only pushes into the Vec behind `data`.
        unsafe {
            let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut monitors as *mut _ as isize));
        }
        let mut screens: Vec<Source> = monitors
            .into_iter()
            .filter_map(|m| {
                let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                // SAFETY: `info` is sized as required.
                unsafe { GetMonitorInfoW(m, &mut info) }.ok().ok()?;
                let r = info.rcMonitor;
                Some(Source {
                    id: source_id(SourceKind::Screen, m.0 as isize),
                    kind: SourceKind::Screen,
                    name: String::new(),
                    app: None,
                    pid: None,
                    width: (r.right - r.left) as u32,
                    height: (r.bottom - r.top) as u32,
                    primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
                })
            })
            .collect();
        screens.sort_by_key(|s| !s.primary);
        for (i, s) in screens.iter_mut().enumerate() {
            s.name = format!("Ekran {}", i + 1);
        }
        screens
    }

    pub fn windows() -> Vec<Source> {
        let mut handles: Vec<HWND> = Vec::new();
        unsafe extern "system" fn each(w: HWND, data: LPARAM) -> BOOL {
            // SAFETY: `data` is the Vec passed below, alive for the whole enumeration.
            unsafe { (*(data.0 as *mut Vec<HWND>)).push(w) };
            true.into()
        }
        // SAFETY: the callback only pushes into the Vec behind `data`.
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&mut handles as *mut _ as isize));
        }
        let me = std::process::id();
        let processes = Processes::default().list();
        handles
            .into_iter()
            .filter_map(|w| {
                let (title, pid, width, height) = shareable(w)?;
                if pid == me {
                    return None;
                }
                let app = processes.iter().find(|p| p.pid == pid).map(|p| p.exe.clone());
                Some(Source {
                    id: source_id(SourceKind::Window, w.0 as isize),
                    kind: SourceKind::Window,
                    name: title,
                    app,
                    pid: Some(pid),
                    width,
                    height,
                    primary: false,
                })
            })
            .collect()
    }

    /// A window someone would want to share: visible, titled, not minimized, a real app window.
    fn shareable(w: HWND) -> Option<(String, u32, u32, u32)> {
        // SAFETY: read-only queries on a window handle; buffers are sized as passed.
        unsafe {
            if !IsWindowVisible(w).as_bool() || IsIconic(w).as_bool() {
                return None;
            }
            if GetWindow(w, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                return None;
            }
            let ex = GetWindowLongW(w, GWL_EXSTYLE) as u32;
            if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
                return None;
            }
            // Store apps that are "open" but suspended stay visible yet cloaked.
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(w, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
            if cloaked != 0 {
                return None;
            }
            let mut buf = [0u16; 256];
            let len = GetWindowTextW(w, &mut buf).max(0) as usize;
            let title = String::from_utf16_lossy(&buf[..len]).trim().to_string();
            if title.is_empty() || title == "Program Manager" {
                return None;
            }
            let mut rect = RECT::default();
            GetClientRect(w, &mut rect).ok()?;
            let (width, height) = ((rect.right - rect.left) as u32, (rect.bottom - rect.top) as u32);
            if width < 120 || height < 80 {
                return None;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(w, Some(&mut pid));
            Some((title, pid, width, height))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip() {
        let id = source_id(SourceKind::Window, 0x1a2b);
        let s = Source {
            id,
            kind: SourceKind::Window,
            name: "x".into(),
            app: None,
            pid: None,
            width: 1,
            height: 1,
            primary: false,
        };
        assert_eq!(s.handle(), Some((SourceKind::Window, 0x1a2b)));
    }
}
