// The message list and the box to write in, shared by chats with a friend and room chats.

import { useLayoutEffect, useRef, useState } from "react";
import { api, ChatTarget, describeError, FileView } from "../api";
import { FileBlock, pasteHandler, Viewer } from "./Files";
import { Icon } from "./Icon";

/** Must match the core's limit. */
const MAX_CHARS = 2000;
/** Messages closer together than this, from the same person, share one name line. */
const GROUP_MS = 5 * 60 * 1000;

export interface ChatLine {
  key: string;
  /** "message", or in rooms: "joined", "left", "removed". */
  kind: string;
  /** Who wrote it, or whom it's about; "Sen" for us. */
  author: string;
  authorId: string;
  text: string;
  atMs: number;
  file?: FileView | null;
  /** Ours and not delivered yet. */
  waiting?: boolean;
}

interface ListProps {
  lines: ChatLine[];
  /** For opening and fetching files; reports failures. */
  toast: (text: string) => void;
  /** Shown above everything, e.g. a room's welcome. */
  header?: React.ReactNode;
  /** Shown when there are no lines. */
  empty: string;
}

/** Day labels, one name line per run of messages, and a hairline wherever the speaker changes. */
export function MessageList({ lines, header, empty, toast }: ListProps) {
  const list = useRef<HTMLDivElement>(null);
  const [viewing, setViewing] = useState<FileView | null>(null);
  const run = (p: Promise<unknown>) => p.catch((e) => toast(describeError(e)));

  // Keep the newest line in view.
  useLayoutEffect(() => {
    const el = list.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [lines.length]);

  return (
    <div className="messages" ref={list}>
      {header}
      {lines.length === 0 ? (
        <p className="messages-empty">{empty}</p>
      ) : (
        lines.map((m, i) => {
          const prev = lines[i - 1];
          const newDay = !prev || dayKey(prev.atMs) !== dayKey(m.atMs);
          const day = newDay && <p className="day">{dayLabel(m.atMs)}</p>;
          if (m.kind !== "message") {
            return (
              <div key={m.key}>
                {day}
                <p className="happening">
                  <span className="happening-time">{timeLabel(m.atMs)}</span>
                  {happening(m)}
                </p>
              </div>
            );
          }
          const prevSpeaker = prev?.kind === "message" ? prev.authorId : null;
          // A line only where the speaker changes, so two people's messages never run together.
          const switched = !newDay && prevSpeaker !== null && prevSpeaker !== m.authorId;
          const showName = newDay || prevSpeaker !== m.authorId || m.atMs - prev.atMs > GROUP_MS;
          return (
            <div key={m.key}>
              {day}
              <div className={["msg", showName && "first", switched && "switched"].filter(Boolean).join(" ")}>
                {showName && (
                  <p className="msg-head">
                    <span className="msg-name">{m.author}</span>
                    <span className="msg-time">{timeLabel(m.atMs)}</span>
                  </p>
                )}
                {m.text && <p className="msg-text">{m.text}</p>}
                {m.file && <FileBlock file={m.file} run={run} onView={setViewing} />}
                {m.waiting && (
                  <p className="msg-waiting" title="Karşı taraf açınca gider">
                    bekliyor
                  </p>
                )}
              </div>
            </div>
          );
        })
      )}
      {viewing && (
        <Viewer
          file={lines.find((l) => l.file?.hash === viewing.hash)?.file ?? viewing}
          run={run}
          onClose={() => setViewing(null)}
        />
      )}
    </div>
  );
}

function happening(m: ChatLine): string {
  const me = m.author === "Sen";
  switch (m.kind) {
    case "joined":
      return me ? "odaya katıldın" : `${m.author} odaya katıldı`;
    case "left":
      return me ? "odadan ayrıldın" : `${m.author} odadan ayrıldı`;
    case "removed":
      return me ? "odadan çıkarıldın" : `${m.author} odadan çıkarıldı`;
    default:
      return m.text;
  }
}

interface ComposerProps {
  onSend: (text: string) => Promise<void>;
  disabled?: boolean;
  placeholder: string;
  /** Where files picked, pasted or dropped go. */
  target: ChatTarget;
  toast: (text: string) => void;
}

/** Enter sends, Shift+Enter breaks the line. The text stays if sending fails.
 *  The clip picks files; a pasted picture goes straight out. */
export function Composer({ onSend, disabled, placeholder, target, toast }: ComposerProps) {
  const [draft, setDraft] = useState("");
  const [sending, setSending] = useState(false);

  const send = async () => {
    const text = draft.trim();
    if (!text || sending) return;
    setSending(true);
    try {
      await onSend(text);
      setDraft("");
    } catch {
      // The caller already said why; the text stays for another try.
    } finally {
      setSending(false);
    }
  };

  return (
    <form
      className="composer"
      onSubmit={(e) => {
        e.preventDefault();
        send();
      }}
    >
      <button
        type="button"
        className="attach"
        disabled={disabled}
        onClick={() =>
          api
            .pickFiles()
            .then((paths) => (paths.length > 0 ? api.sendFiles(target, paths) : undefined))
            .catch((e) => toast(describeError(e)))
        }
        title="Dosya gönder (sürükleyip bırakabilir, Ctrl+V ile yapıştırabilirsin)"
        aria-label="Dosya gönder"
      >
        <Icon name="paperclip" size={18} />
      </button>
      <textarea
        className="input composer-input"
        value={draft}
        onPaste={disabled ? undefined : pasteHandler(target, toast)}
        onChange={(e) => setDraft(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && !e.shiftKey) {
            e.preventDefault();
            send();
          }
        }}
        rows={Math.min(5, Math.max(1, draft.split("\n").length))}
        maxLength={MAX_CHARS}
        placeholder={placeholder}
        disabled={disabled}
        aria-label="Mesaj"
        autoFocus
      />
      <button className="send" disabled={disabled || !draft.trim() || sending} title="Gönder (Enter)" aria-label="Gönder">
        <Icon name="send" size={16} />
      </button>
    </form>
  );
}

function dayKey(ms: number): string {
  return new Date(ms).toDateString();
}

function dayLabel(ms: number): string {
  const day = new Date(ms);
  const today = new Date();
  const yesterday = new Date(today);
  yesterday.setDate(today.getDate() - 1);
  if (day.toDateString() === today.toDateString()) return "Bugün";
  if (day.toDateString() === yesterday.toDateString()) return "Dün";
  return day.toLocaleDateString("tr-TR", { day: "numeric", month: "long", year: "numeric" });
}

function timeLabel(ms: number): string {
  return new Date(ms).toLocaleTimeString("tr-TR", { hour: "2-digit", minute: "2-digit" });
}
