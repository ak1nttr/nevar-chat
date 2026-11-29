//! Files people share in chats: images, sounds, anything.
//!
//! A file is known by the BLAKE3 hash of its bytes. Whoever has a file can hand it to
//! anyone who asks by that hash, so a file someone shared in a room still reaches you
//! after they've gone offline, from anyone who already got it. Files sit in one folder,
//! as plain files with their own names, so they can be opened and shown in Explorer.
//!
//! Transfers resume: a half-received file stays in `.partial` and the next try asks for
//! the rest. The whole file is checked against its hash before it's kept.

use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use iroh::endpoint::{RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tracing::warn;

/// Largest file anyone can share.
pub const MAX_FILE: u64 = 2 * 1024 * 1024 * 1024;
/// Images and sounds up to this size come in by themselves; bigger ones wait for a click.
pub const AUTO_DOWNLOAD: u64 = 25 * 1024 * 1024;
/// Once the folder holds more than this, the files used longest ago go.
pub const KEEP_BYTES: u64 = 5 * 1024 * 1024 * 1024;
/// Previews are at most this many pixels on their long side.
const PREVIEW_SIDE: u32 = 200;
/// ... and at most this many bytes, so a chat full of pictures stays small to sync.
const PREVIEW_BYTES: usize = 12 * 1024;
const MAX_NAME: usize = 120;

pub type FileHash = [u8; 32];

pub fn hex(hash: &FileHash) -> String {
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn parse_hex(text: &str) -> Option<FileHash> {
    if text.len() != 64 {
        return None;
    }
    let mut hash = [0u8; 32];
    for (i, byte) in hash.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(hash)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FileKind {
    Image,
    Audio,
    Video,
    File,
}

impl FileKind {
    pub fn of(name: &str) -> Self {
        let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" => FileKind::Image,
            "mp3" | "ogg" | "oga" | "opus" | "wav" | "m4a" | "aac" | "flac" => FileKind::Audio,
            "mp4" | "webm" | "mov" | "mkv" => FileKind::Video,
            _ => FileKind::File,
        }
    }

    /// Comes in by itself when small enough.
    pub fn auto(self, size: u64) -> bool {
        matches!(self, FileKind::Image | FileKind::Audio) && size <= AUTO_DOWNLOAD
    }
}

/// A file attached to a message: enough to show it, and to fetch it by its hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub hash: FileHash,
    pub name: String,
    pub size: u64,
    pub kind: FileKind,
    /// For images: a small JPEG, base64, shown until the real one is here.
    pub preview: Option<String>,
    /// For images: width and height, so the chat doesn't jump when it arrives.
    pub dims: Option<(u32, u32)>,
}

impl Attachment {
    /// Whether what a peer sent is sane enough to keep.
    pub fn is_sane(&self) -> bool {
        self.size <= MAX_FILE
            && clean_file_name(&self.name).as_deref() == Some(self.name.as_str())
            && self.preview.as_ref().is_none_or(|p| p.len() <= PREVIEW_BYTES * 2)
    }
}

/// Keeps a file name safe to write on Windows; `None` if nothing is left.
pub fn clean_file_name(name: &str) -> Option<String> {
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let name: String = name
        .chars()
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
        .take(MAX_NAME)
        .collect();
    let name = name.trim().trim_end_matches(['.', ' ']).to_string();
    (!name.is_empty() && name != "..").then_some(name)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    /// Relative to the folder.
    path: PathBuf,
    size: u64,
    /// Unix milliseconds the file last came in or was asked for.
    used_ms: u64,
}

/// The folder of shared files, and which file is which hash.
pub struct Files {
    dir: PathBuf,
    index: Mutex<BTreeMap<String, Entry>>,
}

impl Files {
    pub fn open(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir.join(".partial"))?;
        let index = match fs::read_to_string(dir.join("index.json")) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                warn!("file index unreadable, starting fresh: {e:#}");
                BTreeMap::new()
            }),
            Err(_) => BTreeMap::new(),
        };
        Ok(Self { dir: dir.to_path_buf(), index: Mutex::new(index) })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where the file is, if we have it.
    pub fn path_of(&self, hash: &FileHash) -> Option<PathBuf> {
        let index = self.index.lock().unwrap();
        let entry = index.get(&hex(hash))?;
        let path = self.dir.join(&entry.path);
        path.exists().then_some(path)
    }

    pub fn has(&self, hash: &FileHash) -> bool {
        self.path_of(hash).is_some()
    }

    /// Copies a file into the folder, hashing it on the way. Slow for big files: call off the runtime.
    pub fn import(&self, src: &Path) -> Result<Attachment> {
        let name = src.file_name().and_then(|n| n.to_str()).and_then(clean_file_name).context("that file has no usable name")?;
        let size = fs::metadata(src).with_context(|| format!("reading {}", src.display()))?.len();
        if size > MAX_FILE {
            bail!("file is too large");
        }
        let tmp = self.dir.join(".partial").join(format!("import-{}", unix_ms()));
        let mut hasher = blake3::Hasher::new();
        {
            let mut from = fs::File::open(src).with_context(|| format!("opening {}", src.display()))?;
            let mut to = fs::File::create(&tmp)?;
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                let n = from.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                to.write_all(&buf[..n])?;
            }
        }
        let hash: FileHash = *hasher.finalize().as_bytes();
        self.keep(&tmp, &hash, &name, size)?;
        Ok(self.describe(hash, name, size))
    }

    /// Like [`Files::import`], for bytes pasted in (a screenshot).
    pub fn import_bytes(&self, name: &str, bytes: &[u8]) -> Result<Attachment> {
        let name = clean_file_name(name).unwrap_or_else(|| "dosya".into());
        if bytes.len() as u64 > MAX_FILE {
            bail!("file is too large");
        }
        let hash: FileHash = *blake3::hash(bytes).as_bytes();
        let tmp = self.dir.join(".partial").join(format!("import-{}", unix_ms()));
        fs::write(&tmp, bytes)?;
        self.keep(&tmp, &hash, &name, bytes.len() as u64)?;
        Ok(self.describe(hash, name, bytes.len() as u64))
    }

    fn describe(&self, hash: FileHash, name: String, size: u64) -> Attachment {
        let kind = FileKind::of(&name);
        let (preview, dims) = match (kind, self.path_of(&hash)) {
            (FileKind::Image, Some(path)) => match preview_of(&path) {
                Ok((preview, dims)) => (Some(preview), Some(dims)),
                Err(e) => {
                    warn!("no preview for {name}: {e:#}");
                    (None, None)
                }
            },
            _ => (None, None),
        };
        Attachment { hash, name, size, kind, preview, dims }
    }

    /// Moves a complete, checked file into place under its name and remembers it.
    fn keep(&self, tmp: &Path, hash: &FileHash, name: &str, size: u64) -> Result<()> {
        let key = hex(hash);
        if self.has(hash) {
            let _ = fs::remove_file(tmp);
            self.touch(hash);
            return Ok(());
        }
        // One folder per file, so two files with the same name never clash.
        let rel = PathBuf::from(&key[..16]).join(name);
        let path = self.dir.join(&rel);
        fs::create_dir_all(path.parent().expect("has a folder"))?;
        let _ = fs::remove_file(&path);
        fs::rename(tmp, &path).with_context(|| format!("moving into {}", path.display()))?;
        self.index.lock().unwrap().insert(key, Entry { path: rel, size, used_ms: unix_ms() });
        self.prune(KEEP_BYTES);
        self.save();
        Ok(())
    }

    fn touch(&self, hash: &FileHash) {
        if let Some(e) = self.index.lock().unwrap().get_mut(&hex(hash)) {
            e.used_ms = unix_ms();
        }
    }

    /// Lets go of the files used longest ago until the folder fits in `limit`.
    pub fn prune(&self, limit: u64) {
        let mut index = self.index.lock().unwrap();
        let mut total: u64 = index.values().map(|e| e.size).sum();
        if total <= limit {
            return;
        }
        let mut oldest: Vec<(String, u64, u64)> = index.iter().map(|(k, e)| (k.clone(), e.used_ms, e.size)).collect();
        oldest.sort_by_key(|(_, used, _)| *used);
        for (key, _, size) in oldest {
            if total <= limit {
                break;
            }
            if let Some(e) = index.remove(&key) {
                let path = self.dir.join(&e.path);
                let _ = fs::remove_file(&path);
                if let Some(folder) = path.parent() {
                    let _ = fs::remove_dir(folder);
                }
                total -= size;
            }
        }
    }

    fn save(&self) {
        let index = self.index.lock().unwrap().clone();
        let tmp = self.dir.join("index.json.tmp");
        let result = serde_json::to_vec(&index)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| Ok(fs::write(&tmp, bytes)?))
            .and_then(|()| Ok(fs::rename(&tmp, self.dir.join("index.json"))?));
        if let Err(e) = result {
            warn!("saving the file index failed: {e:#}");
        }
    }

    fn partial(&self, hash: &FileHash) -> PathBuf {
        self.dir.join(".partial").join(hex(hash))
    }

    /// How much of a file we've received so far.
    pub fn partial_len(&self, hash: &FileHash) -> u64 {
        fs::metadata(self.partial(hash)).map_or(0, |m| m.len())
    }

    // ----- moving files between peers -----

    /// Answers one request on a fresh stream: the file from where they left off, or "don't have it".
    pub async fn serve(&self, mut send: SendStream, mut recv: RecvStream) -> Result<()> {
        let mut request = [0u8; 40];
        recv.read_exact(&mut request).await?;
        let hash: FileHash = request[..32].try_into().expect("32 bytes");
        let offset = u64::from_le_bytes(request[32..].try_into().expect("8 bytes"));
        let Some(path) = self.path_of(&hash) else {
            send.write_all(&[0]).await?;
            send.finish()?;
            return Ok(());
        };
        self.touch(&hash);
        let mut file = tokio::fs::File::open(&path).await?;
        let size = file.metadata().await?.len();
        send.write_all(&[1]).await?;
        send.write_all(&size.to_le_bytes()).await?;
        use tokio::io::AsyncSeekExt;
        file.seek(std::io::SeekFrom::Start(offset.min(size))).await?;
        tokio::io::copy(&mut file, &mut send).await?;
        send.finish()?;
        Ok(())
    }

    /// Asks one peer for the file, continuing whatever we already have. `progress` hears
    /// the bytes held so far. Returns `false` if they don't have it.
    pub async fn fetch(
        &self,
        mut send: SendStream,
        mut recv: RecvStream,
        attachment: &Attachment,
        progress: impl Fn(u64),
    ) -> Result<bool> {
        let hash = attachment.hash;
        let partial = self.partial(&hash);
        let mut have = self.partial_len(&hash);
        if have > attachment.size {
            tokio::fs::remove_file(&partial).await?;
            have = 0;
        }
        let mut request = [0u8; 40];
        request[..32].copy_from_slice(&hash);
        request[32..].copy_from_slice(&have.to_le_bytes());
        send.write_all(&request).await?;
        send.finish()?;

        let mut status = [0u8; 1];
        recv.read_exact(&mut status).await?;
        if status[0] != 1 {
            return Ok(false);
        }
        let mut size = [0u8; 8];
        recv.read_exact(&mut size).await?;
        if u64::from_le_bytes(size) != attachment.size {
            bail!("they have a different size for that file");
        }
        let mut out = tokio::fs::OpenOptions::new().create(true).append(true).open(&partial).await?;
        let mut buf = vec![0u8; 64 * 1024];
        progress(have);
        while have < attachment.size {
            let Some(n) = recv.read(&mut buf).await? else { break };
            out.write_all(&buf[..n]).await?;
            have += n as u64;
            progress(have);
        }
        out.flush().await?;
        drop(out);
        if have != attachment.size {
            bail!("the transfer stopped early");
        }

        // Check the whole thing before keeping it.
        let checked = {
            let partial = partial.clone();
            tokio::task::spawn_blocking(move || -> Result<FileHash> {
                let mut hasher = blake3::Hasher::new();
                hasher.update_mmap(&partial)?;
                Ok(*hasher.finalize().as_bytes())
            })
            .await??
        };
        if checked != hash {
            let _ = tokio::fs::remove_file(&partial).await;
            bail!("the file didn't match its hash");
        }
        self.keep(&partial, &hash, &attachment.name, attachment.size)?;
        Ok(true)
    }
}

/// A small JPEG of an image, base64, and its full size.
fn preview_of(path: &Path) -> Result<(String, (u32, u32))> {
    let img = image::ImageReader::open(path)?.with_guessed_format()?.decode()?;
    let dims = (img.width(), img.height());
    let small = img.thumbnail(PREVIEW_SIDE, PREVIEW_SIDE).to_rgb8();
    // Lower the quality until it's small enough.
    for quality in [70, 55, 40, 25] {
        let mut out = Cursor::new(Vec::new());
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality).encode_image(&small)?;
        let bytes = out.into_inner();
        if bytes.len() <= PREVIEW_BYTES {
            return Ok((BASE64.encode(bytes), dims));
        }
    }
    bail!("preview stays too big")
}

fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nevar-files-{name}-{}-{}", std::process::id(), unix_ms()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn names_are_safe_for_windows() {
        assert_eq!(clean_file_name(r"C:\Users\x\Desktop\ekran görüntüsü.png").as_deref(), Some("ekran görüntüsü.png"));
        assert_eq!(clean_file_name("a<b>:c?.txt").as_deref(), Some("a_b__c_.txt"));
        assert_eq!(clean_file_name("..").as_deref(), None);
        assert_eq!(clean_file_name("  .  ").as_deref(), None);
        assert_eq!(FileKind::of("Şarkı.MP3"), FileKind::Audio);
        assert_eq!(FileKind::of("notlar"), FileKind::File);
    }

    #[test]
    fn imports_hash_and_preview() {
        let dir = temp("import");
        let files = Files::open(&dir.join("files")).unwrap();
        let src = dir.join("kare.png");
        image::RgbImage::from_fn(640, 480, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, 90]))
            .save(&src)
            .unwrap();
        let a = files.import(&src).unwrap();
        assert_eq!(a.kind, FileKind::Image);
        assert_eq!(a.dims, Some((640, 480)));
        assert!(a.preview.as_ref().is_some_and(|p| p.len() <= PREVIEW_BYTES * 2));
        assert_eq!(a.hash, *blake3::hash(&fs::read(&src).unwrap()).as_bytes());
        let kept = files.path_of(&a.hash).unwrap();
        assert!(kept.ends_with("kare.png"));
        assert!(a.is_sane());
        // Same bytes again: nothing new.
        let again = files.import_bytes("başka.png", &fs::read(&src).unwrap()).unwrap();
        assert_eq!(again.hash, a.hash);
        // Survives a restart.
        let reopened = Files::open(&dir.join("files")).unwrap();
        assert!(reopened.has(&a.hash));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prunes_the_oldest() {
        let dir = temp("prune");
        let files = Files::open(&dir).unwrap();
        let a = files.import_bytes("a.txt", &[1; 100]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let b = files.import_bytes("b.txt", &[2; 100]).unwrap();
        files.prune(150);
        assert!(!files.has(&a.hash));
        assert!(files.has(&b.hash));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hex_round_trips() {
        let hash = *blake3::hash(b"x").as_bytes();
        assert_eq!(parse_hex(&hex(&hash)), Some(hash));
        assert_eq!(parse_hex("zz"), None);
    }
}
