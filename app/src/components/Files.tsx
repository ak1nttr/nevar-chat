// Files in chats: how one looks in a message, the big-picture viewer, the media list,
// and getting files in by drag-and-drop or pasting.

import { useEffect, useState } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { api, ChatTarget, describeError, FileView } from "../api";
import { Icon } from "./Icon";

type Run = (p: Promise<unknown>) => void;

export function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1).replace(".", ",")} MB`;
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2).replace(".", ",")} GB`;
}

/** The file itself once it's here, else the small preview that came in the message. */
function imageSrc(f: FileView): string | null {
  if (f.state === "ready" && f.path) return convertFileSrc(f.path);
  return f.preview ? `data:image/jpeg;base64,${f.preview}` : null;
}

/** One file in a message: a picture, a player, or a card to fetch and open it. */
export function FileBlock({ file: f, run, onView }: { file: FileView; run: Run; onView: (f: FileView) => void }) {
  const src = f.kind === "image" ? imageSrc(f) : null;
  if (src) {
    // Keep the space the picture will take, so the chat doesn't jump when it arrives.
    const ratio = f.width && f.height ? `${f.width} / ${f.height}` : undefined;
    return (
      <button className="file-image" onClick={() => onView(f)} title={f.name} style={{ aspectRatio: ratio }}>
        <img src={src} alt={f.name} className={f.state === "ready" ? "" : "blurred"} />
        {f.state !== "ready" && <span className="file-image-state">{stateNote(f)}</span>}
      </button>
    );
  }
  if (f.kind === "audio" && f.state === "ready" && f.path) {
    return (
      <div className="file-audio">
        <span className="file-name" title={f.name}>
          {f.name}
        </span>
        <audio controls preload="metadata" src={convertFileSrc(f.path)} />
      </div>
    );
  }
  return <FileCard file={f} run={run} />;
}

function stateNote(f: FileView): string {
  if (f.state === "downloading") return `${Math.floor((f.done / Math.max(1, f.size)) * 100)}%`;
  if (f.state === "failed") return "şu an kimsede yok";
  return formatSize(f.size);
}

/** Name, size, and what can be done with it right now. */
export function FileCard({ file: f, run }: { file: FileView; run: Run }) {
  const percent = Math.floor((f.done / Math.max(1, f.size)) * 100);
  return (
    <div className="file-card">
      <Icon name={f.kind === "audio" ? "music" : "file"} size={18} />
      <span className="file-text">
        <span className="file-name" title={f.name}>
          {f.name}
        </span>
        <span className="file-meta">
          {formatSize(f.size)}
          {f.state === "downloading" && ` · %${percent}`}
          {f.state === "failed" && " · şu an kimsede yok"}
        </span>
        {f.state === "downloading" && (
          <span className="file-progress">
            <span style={{ width: `${percent}%` }} />
          </span>
        )}
      </span>
      {f.state === "ready" ? (
        <span className="file-actions">
          <button className="row-btn" onClick={() => run(api.openFile(f.hash))}>
            aç
          </button>
          <button className="row-btn square" onClick={() => run(api.revealFile(f.hash))} title="Klasörde göster" aria-label="Klasörde göster">
            <Icon name="folder" size={14} />
          </button>
        </span>
      ) : f.state === "downloading" ? null : (
        <button className="row-btn" onClick={() => run(api.downloadFile(f.hash))}>
          {f.state === "failed" ? "tekrar dene" : "indir"}
        </button>
      )}
    </div>
  );
}

/** A picture over the whole window. Esc or a click outside closes it. */
export function Viewer({ file: f, run, onClose }: { file: FileView; run: Run; onClose: () => void }) {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopImmediatePropagation();
        onClose();
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);
  const src = imageSrc(f);

  return (
    <div className="viewer" role="dialog" aria-label={f.name} onClick={onClose}>
      <div className="viewer-bar" onClick={(e) => e.stopPropagation()}>
        <span className="file-name">{f.name}</span>
        {f.state === "ready" ? (
          <>
            <button className="row-btn" onClick={() => run(api.openFile(f.hash))}>
              aç
            </button>
            <button className="row-btn square" onClick={() => run(api.revealFile(f.hash))} title="Klasörde göster" aria-label="Klasörde göster">
              <Icon name="folder" size={14} />
            </button>
          </>
        ) : (
          <span className="file-meta">{stateNote(f)}</span>
        )}
        <button className="icon-btn" onClick={onClose} title="Kapat (Esc)" aria-label="Kapat">
          <Icon name="close" size={16} />
        </button>
      </div>
      {src && <img src={src} alt={f.name} onClick={(e) => e.stopPropagation()} />}
    </div>
  );
}

/** Sends files dropped on the window into `target` while `on`. Returns whether something is held over it. */
export function useDropFiles(target: ChatTarget | null, toast: (text: string) => void): boolean {
  const [over, setOver] = useState(false);
  const key = target ? JSON.stringify(target) : null;
  useEffect(() => {
    if (!key) return;
    const where = JSON.parse(key) as ChatTarget;
    let stop: (() => void) | undefined;
    let alive = true;
    getCurrentWebview()
      .onDragDropEvent(({ payload }) => {
        if (payload.type === "enter" || payload.type === "over") setOver(true);
        else if (payload.type === "leave") setOver(false);
        else if (payload.type === "drop") {
          setOver(false);
          if (payload.paths.length > 0) api.sendFiles(where, payload.paths).catch((e) => toast(describeError(e)));
        }
      })
      .then((unlisten) => {
        if (alive) stop = unlisten;
        else unlisten();
      })
      .catch(() => {});
    return () => {
      alive = false;
      stop?.();
    };
  }, [key, toast]);
  return over;
}

/** Ctrl+V with a picture on the clipboard sends it. Text pastes as usual. */
export function pasteHandler(target: ChatTarget, toast: (text: string) => void) {
  return (e: React.ClipboardEvent) => {
    const file = Array.from(e.clipboardData.files)[0];
    if (!file) return;
    e.preventDefault();
    const name = file.name && file.name !== "image.png" ? file.name : `ekran-${stamp()}.png`;
    file
      .arrayBuffer()
      .then((buf) => api.sendPasted(target, new Uint8Array(buf), asciiName(name)))
      .catch((err) => toast(describeError(err)));
  };
}

function stamp(): string {
  const d = new Date();
  const two = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}${two(d.getMonth() + 1)}${two(d.getDate())}-${two(d.getHours())}${two(d.getMinutes())}${two(d.getSeconds())}`;
}

/** Headers carry only plain ASCII. */
function asciiName(name: string): string {
  const map: Record<string, string> = { ç: "c", ğ: "g", ı: "i", ö: "o", ş: "s", ü: "u", Ç: "C", Ğ: "G", İ: "I", Ö: "O", Ş: "S", Ü: "U" };
  return name.replace(/[^\x20-\x7e]/g, (c) => map[c] ?? "_");
}

export interface MediaItem {
  file: FileView;
  author: string;
  atMs: number;
}

/** Everything shared in a chat: pictures as a grid, the rest as a list. Newest first. */
export function MediaList({ items, run }: { items: MediaItem[]; run: Run }) {
  const [viewing, setViewing] = useState<FileView | null>(null);
  const newest = [...items].reverse();
  const pictures = newest.filter((i) => i.file.kind === "image");
  const others = newest.filter((i) => i.file.kind !== "image");

  if (items.length === 0) {
    return <p className="empty-note wide">Henüz kimse bir şey paylaşmadı. Sohbete atılan görseller, sesler ve dosyalar burada toplanır.</p>;
  }
  return (
    <>
      {pictures.length > 0 && (
        <div className="media-grid">
          {pictures.map((i) => {
            const src = imageSrc(i.file);
            return (
              <button key={i.file.hash + i.atMs} className="media-tile" onClick={() => setViewing(i.file)} title={`${i.file.name} · ${i.author}`}>
                {src ? <img src={src} alt={i.file.name} className={i.file.state === "ready" ? "" : "blurred"} /> : <Icon name="file" />}
              </button>
            );
          })}
        </div>
      )}
      {others.length > 0 && (
        <div className="media-files">
          {others.map((i) => (
            <div key={i.file.hash + i.atMs} className="media-file">
              <p className="media-who">
                {i.author} · {new Date(i.atMs).toLocaleDateString("tr-TR", { day: "numeric", month: "short" })}
              </p>
              <FileBlock file={i.file} run={run} onView={setViewing} />
            </div>
          ))}
        </div>
      )}
      {viewing && <Viewer file={viewing} run={run} onClose={() => setViewing(null)} />}
    </>
  );
}
