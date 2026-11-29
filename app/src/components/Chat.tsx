import { useEffect, useState } from "react";
import { api, AppState, describeError, Message } from "../api";
import { Icon } from "./Icon";
import { TopBar } from "./Mark";
import { useDropFiles } from "./Files";
import { Composer, MessageList } from "./Messages";

interface Props {
  state: AppState;
  id: string;
  onBack: () => void;
  toast: (text: string) => void;
  /** Inside the quick menu: no window bar. */
  embedded?: boolean;
}

/** Messages with one friend, wherever they're shown: their page, or under a call with them. */
export function FriendChatPanel({ state, id, toast }: { state: AppState; id: string; toast: (text: string) => void }) {
  const friend = state.contacts.find((c) => c.id === id && c.state === "friend");
  const [messages, setMessages] = useState<Message[]>([]);

  // The state is refetched on every backend change, including a new message.
  useEffect(() => {
    api.getMessages(id).then(setMessages).catch(() => {});
  }, [state, id]);

  const unread = friend?.unread ?? 0;
  useEffect(() => {
    if (unread > 0) api.markRead(id).catch(() => {});
  }, [unread, id]);
  const dropping = useDropFiles(friend ? { to: id } : null, toast);

  if (!friend) return null;
  const lines = messages.map((m) => ({
    key: m.key,
    kind: "message",
    author: m.fromMe ? "Sen" : friend.name,
    authorId: m.fromMe ? state.me.id : friend.id,
    text: m.text,
    atMs: m.atMs,
    file: m.file,
    waiting: m.waiting,
  }));

  return (
    <div className="chat-panel">
      <MessageList
        lines={lines}
        toast={toast}
        empty="Henüz mesaj yok. Kapalıyken yazdıkların, ikiniz de açık olduğunuzda gider. Mesajlar yalnızca sizin bilgisayarlarınızda durur."
      />
      <Composer
        onSend={(text) =>
          api.sendMessage(id, text).catch((e) => {
            toast(describeError(e));
            throw e;
          })
        }
        placeholder={friend.online ? "Mesaj yaz" : `${friend.name} çevrimdışı, açınca gider`}
        target={{ to: id }}
        toast={toast}
      />
      {dropping && <div className="drop-hint">Bırak, {friend.name} kişisine gönderilsin</div>}
    </div>
  );
}

/** Messages with one friend. They only go through while both of you are online. */
export function ChatPage({ state, id, onBack, toast, embedded }: Props) {
  const friend = state.contacts.find((c) => c.id === id && c.state === "friend");
  const run = (p: Promise<unknown>) => p.catch((e) => toast(describeError(e)));

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onBack();
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onBack]);

  // They removed us, or we removed them from somewhere else.
  useEffect(() => {
    if (!friend) onBack();
  }, [friend, onBack]);
  if (!friend) return null;

  const status = friend.inCall ? "Görüşmede" : friend.online ? "Çevrimiçi" : "Çevrimdışı";

  return (
    <main className="screen chat">
      {!embedded && (
        <TopBar>
          {friend.online && !friend.inCall && (
            <button
              className="icon-btn"
              onClick={() => run(api.startCall(id))}
              title={`${friend.name} kişisini ara`}
              aria-label={`${friend.name} kişisini ara`}
            >
              <Icon name="phone" size={16} />
            </button>
          )}
        </TopBar>
      )}

      <div className="chat-head">
        <button className="crumb" onClick={onBack} title="Geri (Esc)">
          <Icon name="back" size={14} />
          Arkadaşlar
        </button>
        <h1 className="title">{friend.name}</h1>
        <p className="status-line">
          <span className={friend.online ? "dot online" : "dot"} />
          {status}
        </p>
      </div>

      <FriendChatPanel state={state} id={id} toast={toast} />
    </main>
  );
}
