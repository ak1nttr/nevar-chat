//! "Playing now": notices which game is running, to show friends.
//!
//! Only games count, never other apps: a browser or editor tells friends nothing they need
//! and may say more than you'd like. A game is a program installed by a game launcher (see
//! [`catalog`]). The check runs every few seconds on its own thread and costs about a
//! millisecond: one process list, and each program's path looked up once.

pub mod catalog;
pub mod system;

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use catalog::Catalog;
use system::{Foreground, Process};

/// How often running programs are checked.
const POLL: Duration = Duration::from_secs(5);
/// How often launcher records are read again, to notice new installs.
const REFRESH: Duration = Duration::from_secs(10 * 60);
/// Minecraft Java runs as plain Java, so only its window title gives it away.
const JAVA: &[&str] = &["javaw.exe", "java.exe"];

/// The game being played: its main process and its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playing {
    pub pid: u32,
    pub name: String,
}

/// Picks the game to show: the one in front if any, else the one shown before while it
/// still runs, else any game running.
pub fn pick(catalog: &Catalog, processes: &[Process], front: Option<&Foreground>, before: Option<&Playing>) -> Option<Playing> {
    let game_of = |p: &Process| -> Option<String> {
        if let Some(name) = catalog.game_of(p.path.as_deref(), &p.exe) {
            return Some(name.to_string());
        }
        let java = JAVA.iter().any(|j| p.exe.eq_ignore_ascii_case(j));
        let titled = front.is_some_and(|f| f.pid == p.pid && f.title.starts_with("Minecraft"));
        (java && titled).then(|| "Minecraft".to_string())
    };
    let running = |pid: u32| processes.iter().any(|p| p.pid == pid);

    if let Some(front) = front
        && let Some(p) = processes.iter().find(|p| p.pid == front.pid)
        && let Some(name) = game_of(p)
    {
        return Some(Playing { pid: p.pid, name });
    }
    if let Some(before) = before
        && running(before.pid)
    {
        return Some(before.clone());
    }
    processes.iter().find_map(|p| game_of(p).map(|name| Playing { pid: p.pid, name }))
}

/// Watches for games on a background thread, while turned on.
pub struct Watcher {
    enabled: Arc<AtomicBool>,
}

impl Watcher {
    /// Calls `on_change` with the game's name whenever it changes, and with `None` when
    /// play stops or the watcher is turned off.
    pub fn start(enabled: bool, on_change: impl Fn(Option<String>) + Send + 'static) -> Self {
        let flag = Arc::new(AtomicBool::new(enabled));
        let watching = flag.clone();
        std::thread::Builder::new()
            .name("activity".into())
            .spawn(move || {
                let mut catalog: Option<(Catalog, Instant)> = None;
                let mut processes = system::Processes::default();
                let mut playing: Option<Playing> = None;
                loop {
                    let now = if watching.load(Ordering::Relaxed) {
                        if catalog.as_ref().is_none_or(|(_, at)| at.elapsed() > REFRESH) {
                            let found = Catalog::discover();
                            tracing::debug!(games = found.len(), "read the game launchers' records");
                            catalog = Some((found, Instant::now()));
                        }
                        let (games, _) = catalog.as_ref().expect("just filled");
                        pick(games, &processes.list(), system::foreground().as_ref(), playing.as_ref())
                    } else {
                        catalog = None;
                        None
                    };
                    if now.as_ref().map(|p| &p.name) != playing.as_ref().map(|p| &p.name) {
                        on_change(now.as_ref().map(|p| p.name.clone()));
                    }
                    playing = now;
                    std::thread::sleep(POLL);
                }
            })
            .expect("spawning activity thread");
        Self { enabled: flag }
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn process(pid: u32, path: &str) -> Process {
        let exe = path.rsplit('\\').next().unwrap().to_string();
        Process { pid, exe, path: Some(path.into()) }
    }

    #[test]
    fn prefers_the_game_in_front_then_the_one_before() {
        let catalog = Catalog::new([
            (PathBuf::from(r"C:\Games\steamapps\common\Rust"), "Rust".to_string()),
            (PathBuf::from(r"C:\Games\steamapps\common\Dota 2 beta"), "Dota 2".to_string()),
        ]);
        let procs = [
            process(1, r"C:\Windows\explorer.exe"),
            process(2, r"C:\Games\steamapps\common\Rust\RustClient.exe"),
            process(3, r"C:\Games\steamapps\common\Dota 2 beta\game\bin\win64\dota2.exe"),
        ];
        let front = |pid| Foreground { pid, title: String::new() };

        let dota = pick(&catalog, &procs, Some(&front(3)), None).unwrap();
        assert_eq!(dota.name, "Dota 2");
        // Alt-tabbed to the desktop: still playing Dota, not the other game that's open.
        let still = pick(&catalog, &procs, Some(&front(1)), Some(&dota)).unwrap();
        assert_eq!(still.name, "Dota 2");
        // Dota closed: the other running game.
        assert_eq!(pick(&catalog, &procs[..2], Some(&front(1)), Some(&dota)).unwrap().name, "Rust");
        assert_eq!(pick(&catalog, &procs[..1], Some(&front(1)), None), None);
    }

    #[test]
    fn minecraft_java_by_its_window() {
        let catalog = Catalog::new([]);
        let java = [process(7, r"C:\Users\x\AppData\Roaming\.minecraft\runtime\bin\javaw.exe")];
        let titled = Foreground { pid: 7, title: "Minecraft 1.21.4".into() };
        let mc = pick(&catalog, &java, Some(&titled), None).unwrap();
        assert_eq!(mc.name, "Minecraft");
        // Behind another window, it stays Minecraft while that Java runs.
        let other = Foreground { pid: 9, title: "nevar".into() };
        assert_eq!(pick(&catalog, &java, Some(&other), Some(&mc)), Some(mc));
        // Some other Java program is not a game.
        let ide = Foreground { pid: 7, title: "IntelliJ IDEA".into() };
        assert_eq!(pick(&catalog, &java, Some(&ide), None), None);
    }
}

/// On a real PC: `cargo test -p nevar-core --lib activity::here -- --ignored --nocapture`.
#[cfg(test)]
mod here {
    use super::*;

    #[test]
    #[ignore = "reads this computer's games"]
    fn shows_what_this_pc_has() {
        let start = Instant::now();
        let catalog = Catalog::discover();
        let read = start.elapsed();
        let start = Instant::now();
        let procs = system::Processes::default().list();
        let now = pick(&catalog, &procs, system::foreground().as_ref(), None);
        println!("{} games in {read:?}; {} processes in {:?}; playing: {now:?}", catalog.len(), procs.len(), start.elapsed());
    }
}
