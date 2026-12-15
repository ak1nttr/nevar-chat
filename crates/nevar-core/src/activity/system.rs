//! What Windows tells us: running programs, the window in front, and launcher records in the
//! registry. Elsewhere these find nothing.

use std::path::PathBuf;

/// A running program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    /// File name, e.g. `cs2.exe`.
    pub exe: String,
    /// Full path, when Windows lets us read it.
    pub path: Option<String>,
}

/// The program whose window is in front, and that window's title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Foreground {
    pub pid: u32,
    pub title: String,
}

#[cfg(windows)]
pub use imp::*;

#[cfg(not(windows))]
mod stub {
    use super::*;
    pub fn steam_dir() -> Option<PathBuf> {
        None
    }
    pub fn registry_games() -> Vec<(PathBuf, String)> {
        Vec::new()
    }
    #[derive(Default)]
    pub struct Processes;
    impl Processes {
        pub fn list(&mut self) -> Vec<Process> {
            Vec::new()
        }
    }
    pub fn foreground() -> Option<Foreground> {
        None
    }
}
#[cfg(not(windows))]
pub use stub::*;

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;

    use windows::{
        Win32::{
            Foundation::{CloseHandle, ERROR_SUCCESS},
            System::{
                Diagnostics::ToolHelp::{
                    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
                },
                Registry::{
                    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW,
                    RegGetValueW, RegOpenKeyExW,
                },
                Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
            },
            UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId},
        },
        core::{HSTRING, PWSTR},
    };

    use super::*;

    pub fn steam_dir() -> Option<PathBuf> {
        reg_string(HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath")
            .map(|p| PathBuf::from(p.replace('/', "\\")))
            .or_else(|| {
                let default = PathBuf::from(r"C:\Program Files (x86)\Steam");
                default.exists().then_some(default)
            })
    }

    /// Games GOG Galaxy and Ubisoft Connect wrote into the registry.
    pub fn registry_games() -> Vec<(PathBuf, String)> {
        let mut games = Vec::new();
        let gog = r"SOFTWARE\WOW6432Node\GOG.com\Games";
        for id in subkeys(HKEY_LOCAL_MACHINE, gog) {
            let key = format!(r"{gog}\{id}");
            if let (Some(path), Some(name)) =
                (reg_string(HKEY_LOCAL_MACHINE, &key, "path"), reg_string(HKEY_LOCAL_MACHINE, &key, "gameName"))
            {
                games.push((PathBuf::from(path), name));
            }
        }
        let ubisoft = r"SOFTWARE\WOW6432Node\Ubisoft\Launcher\Installs";
        for id in subkeys(HKEY_LOCAL_MACHINE, ubisoft) {
            if let Some(dir) = reg_string(HKEY_LOCAL_MACHINE, &format!(r"{ubisoft}\{id}"), "InstallDir") {
                let dir = PathBuf::from(dir.replace('/', "\\"));
                if let Some(name) = dir.file_name().map(|n| n.to_string_lossy().to_string()) {
                    games.push((dir, name));
                }
            }
        }
        games
    }

    fn reg_string(root: HKEY, key: &str, value: &str) -> Option<String> {
        let mut buf = [0u16; 1024];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: the buffer and its byte size match; RegGetValueW null-terminates REG_SZ.
        let status = unsafe {
            RegGetValueW(
                root,
                &HSTRING::from(key),
                &HSTRING::from(value),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        (status == ERROR_SUCCESS).then(|| utf16(&buf)).filter(|s| !s.is_empty())
    }

    fn subkeys(root: HKEY, key: &str) -> Vec<String> {
        let mut names = Vec::new();
        let mut handle = HKEY::default();
        // SAFETY: the handle is closed below; names are read into a sized buffer.
        unsafe {
            if RegOpenKeyExW(root, &HSTRING::from(key), None, KEY_READ, &mut handle) != ERROR_SUCCESS {
                return names;
            }
            for i in 0.. {
                let mut buf = [0u16; 256];
                let mut len = buf.len() as u32;
                let status =
                    RegEnumKeyExW(handle, i, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None);
                if status != ERROR_SUCCESS {
                    break;
                }
                names.push(String::from_utf16_lossy(&buf[..len as usize]));
            }
            let _ = RegCloseKey(handle);
        }
        names
    }

    /// Lists running programs. Remembers paths between calls, so each program is opened once.
    #[derive(Default)]
    pub struct Processes {
        paths: HashMap<(u32, String), Option<String>>,
    }

    impl Processes {
        pub fn list(&mut self) -> Vec<Process> {
            let running = snapshot();
            self.paths.retain(|key, _| running.contains(key));
            running
                .into_iter()
                .map(|(pid, exe)| {
                    let path = self.paths.entry((pid, exe.clone())).or_insert_with(|| image_path(pid)).clone();
                    Process { pid, exe, path }
                })
                .collect()
        }
    }

    fn snapshot() -> Vec<(u32, String)> {
        let mut out = Vec::new();
        // SAFETY: plain Win32 snapshot walk; the entry struct is sized as required.
        unsafe {
            let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
            let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut ok = Process32FirstW(snapshot, &mut entry).is_ok();
            while ok {
                if entry.th32ProcessID > 4 {
                    out.push((entry.th32ProcessID, utf16(&entry.szExeFile)));
                }
                ok = Process32NextW(snapshot, &mut entry).is_ok();
            }
            let _ = CloseHandle(snapshot);
        }
        out
    }

    fn image_path(pid: u32) -> Option<String> {
        // SAFETY: the handle is closed below; the buffer's length is passed in and updated.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
            let _ = CloseHandle(process);
            ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
        }
    }

    pub fn foreground() -> Option<Foreground> {
        // SAFETY: read-only window queries; the title buffer's length is passed in.
        unsafe {
            let window = GetForegroundWindow();
            if window.is_invalid() {
                return None;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(window, Some(&mut pid));
            let mut buf = [0u16; 256];
            let len = GetWindowTextW(window, &mut buf).max(0) as usize;
            Some(Foreground { pid, title: String::from_utf16_lossy(&buf[..len]) })
        }
    }

    fn utf16(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }
}
