//! Which installed programs are games, and what they're called.
//!
//! Built from the game launchers' own records (Steam, Epic, GOG, Ubisoft, EA, Xbox), plus a
//! short list of popular games that install on their own. Nothing is guessed from window size
//! or GPU use: a browser playing a video in fullscreen is not a game.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use super::system;

/// Steam apps that are installed like games but aren't played: they'd show all day.
const NOT_GAMES_ON_STEAM: &[&str] = &[
    "228980",  // Steamworks Common Redistributables
    "431960",  // Wallpaper Engine
    "993090",  // Lossless Scaling
    "629520",  // Soundpad
    "250820",  // SteamVR
    "1905180", // OBS Studio
    "480",     // Spacewar (Steam's test app)
];

/// Games that install outside any launcher we read, by their main program's file name.
const KNOWN_EXES: &[(&str, &str)] = &[
    ("valorant-win64-shipping.exe", "VALORANT"),
    ("league of legends.exe", "League of Legends"),
    ("minecraft.windows.exe", "Minecraft"),
    ("robloxplayerbeta.exe", "Roblox"),
    ("overwatch.exe", "Overwatch 2"),
    ("wow.exe", "World of Warcraft"),
    ("diablo iv.exe", "Diablo IV"),
    ("osu!.exe", "osu!"),
    ("gta5.exe", "Grand Theft Auto V"),
    ("eldenring.exe", "ELDEN RING"),
];

/// Installed games: folders and well-known program names.
#[derive(Debug, Default, Clone)]
pub struct Catalog {
    /// Lowercase install folder, ending in `\`, with the game's name. Longest first, so a
    /// game installed inside another's folder still gets its own name.
    dirs: Vec<(String, String)>,
    exes: HashMap<String, String>,
}

impl Catalog {
    /// Reads every launcher's records on this computer. Takes a few milliseconds.
    pub fn discover() -> Self {
        let mut games: Vec<(PathBuf, String)> = Vec::new();
        if let Some(steam) = system::steam_dir() {
            games.extend(steam_games(&steam));
        }
        if let Ok(data) = std::env::var("PROGRAMDATA") {
            games.extend(epic_games(&Path::new(&data).join(r"Epic\EpicGamesLauncher\Data\Manifests")));
        }
        games.extend(system::registry_games());
        games.extend(folder_games());
        Self::new(games)
    }

    pub fn new(games: impl IntoIterator<Item = (PathBuf, String)>) -> Self {
        let mut dirs: Vec<(String, String)> = games
            .into_iter()
            .filter(|(dir, name)| dir.components().count() > 2 && !name.trim().is_empty())
            .map(|(dir, name)| (folder_key(&dir), name.trim().to_string()))
            .collect();
        dirs.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        dirs.dedup_by(|a, b| a.0 == b.0);
        let exes = KNOWN_EXES.iter().map(|(exe, name)| (exe.to_string(), name.to_string())).collect();
        Self { dirs, exes }
    }

    /// The game a program belongs to, by its full path or, failing that, its file name.
    pub fn game_of(&self, path: Option<&str>, exe: &str) -> Option<&str> {
        if let Some(path) = path {
            let path = path.to_lowercase();
            if let Some((_, name)) = self.dirs.iter().find(|(dir, _)| path.starts_with(dir.as_str())) {
                return Some(name);
            }
        }
        self.exes.get(&exe.to_lowercase()).map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.dirs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.dirs.is_empty()
    }
}

fn folder_key(dir: &Path) -> String {
    let mut key = dir.to_string_lossy().to_lowercase().replace('/', "\\");
    if !key.ends_with('\\') {
        key.push('\\');
    }
    key
}

// ----- Steam -----

fn steam_games(steam: &Path) -> Vec<(PathBuf, String)> {
    let mut libraries = vec![steam.to_path_buf()];
    if let Ok(text) = std::fs::read_to_string(steam.join(r"steamapps\libraryfolders.vdf")) {
        libraries.extend(vdf_values(&text, "path").into_iter().map(PathBuf::from));
    }
    libraries.sort();
    libraries.dedup_by(|a, b| folder_key(a) == folder_key(b));

    let mut games = Vec::new();
    for library in libraries {
        let apps = library.join("steamapps");
        let Ok(entries) = std::fs::read_dir(&apps) else { continue };
        for entry in entries.flatten() {
            let file = entry.file_name().to_string_lossy().to_lowercase();
            if !(file.starts_with("appmanifest_") && file.ends_with(".acf")) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
            if let Some((dir, name)) = steam_app(&text) {
                games.push((apps.join("common").join(dir), name));
            }
        }
    }
    games
}

/// The install folder (inside `steamapps\common`) and name in one `appmanifest_*.acf`.
fn steam_app(acf: &str) -> Option<(String, String)> {
    let first = |key: &str| vdf_values(acf, key).into_iter().next();
    let id = first("appid")?;
    if NOT_GAMES_ON_STEAM.contains(&id.as_str()) {
        return None;
    }
    let name = first("name")?;
    if name.to_lowercase().contains("redistributable") {
        return None;
    }
    Some((first("installdir")?, name))
}

/// Every value written under `key` in Valve's text format (`"key" "value"`), at any depth.
fn vdf_values(text: &str, key: &str) -> Vec<String> {
    let strings = vdf_strings(text);
    strings
        .windows(2)
        .filter(|pair| pair[0].eq_ignore_ascii_case(key))
        .map(|pair| pair[1].clone())
        .collect()
}

/// The quoted strings in Valve's text format, unescaped, in order. Braces between them are
/// skipped; for the flat lookups above that's all the structure needed.
fn vdf_strings(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '"' {
            continue;
        }
        let mut s = String::new();
        while let Some(c) = chars.next() {
            match c {
                '"' => break,
                '\\' => {
                    if let Some(next) = chars.next() {
                        s.push(next);
                    }
                }
                c => s.push(c),
            }
        }
        out.push(s);
    }
    out
}

// ----- Epic -----

fn epic_games(manifests: &Path) -> Vec<(PathBuf, String)> {
    let Ok(entries) = std::fs::read_dir(manifests) else { return Vec::new() };
    entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("item")))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|text| epic_game(&text))
        .collect()
}

/// One Epic manifest: a game's folder and name. Engines, plugins and other non-games are skipped.
fn epic_game(json: &str) -> Option<(PathBuf, String)> {
    let item: serde_json::Value = serde_json::from_str(json).ok()?;
    let is_game = item["AppCategories"]
        .as_array()
        .is_some_and(|cats| cats.iter().any(|c| c.as_str() == Some("games")));
    if !is_game {
        return None;
    }
    Some((PathBuf::from(item["InstallLocation"].as_str()?), item["DisplayName"].as_str()?.to_string()))
}

// ----- launchers that only leave folders -----

/// Xbox app games (`X:\XboxGames\<name>`) and EA app games (`Program Files\EA Games\<name>`),
/// named after their folders.
fn folder_games() -> Vec<(PathBuf, String)> {
    let mut parents: Vec<PathBuf> = ('C'..='Z').map(|d| PathBuf::from(format!(r"{d}:\XboxGames"))).collect();
    if let Ok(pf) = std::env::var("ProgramFiles") {
        parents.push(Path::new(&pf).join("EA Games"));
    }
    let mut games = Vec::new();
    for parent in parents {
        let Ok(entries) = std::fs::read_dir(&parent) else { continue };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                let name = entry.file_name().to_string_lossy().to_string();
                if !name.eq_ignore_ascii_case("GameSave") {
                    games.push((entry.path(), name));
                }
            }
        }
    }
    games
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_steam_libraries_and_apps() {
        let folders = r#""libraryfolders"
        {
            "0" { "path" "C:\\Program Files (x86)\\Steam" "apps" { "730" "123" } }
            "1" { "path" "D:\\SteamLibrary" }
        }"#;
        assert_eq!(vdf_values(folders, "path"), [r"C:\Program Files (x86)\Steam", r"D:\SteamLibrary"]);

        let cs = r#""AppState" { "appid" "730" "name" "Counter-Strike 2" "installdir" "Counter-Strike Global Offensive" }"#;
        assert_eq!(steam_app(cs), Some(("Counter-Strike Global Offensive".into(), "Counter-Strike 2".into())));

        let wallpaper = r#""AppState" { "appid" "431960" "name" "Wallpaper Engine" "installdir" "wallpaper_engine" }"#;
        assert_eq!(steam_app(wallpaper), None);
    }

    #[test]
    fn reads_only_games_from_epic() {
        let game = r#"{"DisplayName":"Fortnite","InstallLocation":"C:\\Program Files\\Epic Games\\Fortnite","AppCategories":["public","games","applications"]}"#;
        assert_eq!(epic_game(game), Some((PathBuf::from(r"C:\Program Files\Epic Games\Fortnite"), "Fortnite".into())));
        let engine = r#"{"DisplayName":"Unreal Engine","InstallLocation":"C:\\UE_5.4","AppCategories":["engines"]}"#;
        assert_eq!(epic_game(engine), None);
    }

    #[test]
    fn matches_by_folder_then_by_program_name() {
        let catalog = Catalog::new([
            (PathBuf::from(r"D:\SteamLibrary\steamapps\common\Counter-Strike Global Offensive"), "Counter-Strike 2".into()),
            (PathBuf::from(r"D:\SteamLibrary\steamapps\common\Counter"), "Counter".into()),
        ]);
        let cs = r"d:\steamlibrary\steamapps\common\Counter-Strike Global Offensive\game\bin\win64\cs2.exe";
        assert_eq!(catalog.game_of(Some(cs), "cs2.exe"), Some("Counter-Strike 2"));
        // A folder whose name merely starts the same is a different game.
        let other = r"D:\SteamLibrary\steamapps\common\CounterAttack\x.exe";
        assert_eq!(catalog.game_of(Some(other), "x.exe"), None);
        // Protected games may hide their path; the file name still names them.
        assert_eq!(catalog.game_of(None, "VALORANT-Win64-Shipping.exe"), Some("VALORANT"));
        assert_eq!(catalog.game_of(Some(r"C:\Windows\explorer.exe"), "explorer.exe"), None);
    }
}
