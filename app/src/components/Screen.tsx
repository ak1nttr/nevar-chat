// Screen sharing in a call: picking what to share and how, and the strip that says who
// shares what. Watching happens in ScreenViewer.

import { useEffect, useState } from "react";
import { api, CallInfo, describeError, MusicApp, ScreenAudioChoice, ScreenQuality, ScreenSource } from "../api";
import { Icon } from "./Icon";

const QUALITY_KEY = "nevar.screenQuality";
export const DEFAULT_QUALITY: ScreenQuality = { maxHeight: 1080, fps: 30, bitrateKbps: 0, cursor: true };

/** The quality picked last time, so sharing again starts the same way. */
export function savedQuality(): ScreenQuality {
  try {
    return { ...DEFAULT_QUALITY, ...JSON.parse(localStorage.getItem(QUALITY_KEY) ?? "{}") };
  } catch {
    return DEFAULT_QUALITY;
  }
}

function saveQuality(q: ScreenQuality) {
  localStorage.setItem(QUALITY_KEY, JSON.stringify(q));
}

const HEIGHTS: [number, string][] = [
  [720, "720p"],
  [1080, "1080p"],
  [1440, "1440p"],
  [0, "orijinal"],
];
const RATES = [15, 30, 60];

/** Size, smoothness, bitrate and pointer: the same controls before and while sharing. */
export function QualityControls({ quality, onChange }: { quality: ScreenQuality; onChange: (q: ScreenQuality) => void }) {
  const set = (patch: Partial<ScreenQuality>) => {
    const next = { ...quality, ...patch };
    saveQuality(next);
    onChange(next);
  };
  const manual = quality.bitrateKbps > 0;
  const mbps = manual ? quality.bitrateKbps / 1000 : 6;
  return (
    <div className="share-quality">
      <span className="sq-label">Çözünürlük</span>
      <div className="segmented small" role="group" aria-label="Çözünürlük">
        {HEIGHTS.map(([h, label]) => (
          <button key={h} className={quality.maxHeight === h ? "selected" : ""} onClick={() => set({ maxHeight: h })}>
            {label}
          </button>
        ))}
      </div>
      <span className="sq-label">Akıcılık</span>
      <div className="segmented small" role="group" aria-label="Kare hızı">
        {RATES.map((fps) => (
          <button key={fps} className={quality.fps === fps ? "selected" : ""} onClick={() => set({ fps })}>
            {fps} fps
          </button>
        ))}
      </div>
      <span className="sq-label">
        Bit hızı
        <span className="sq-value">{manual ? `${mbps} Mbps` : "otomatik"}</span>
      </span>
      <div className="sq-row">
        <label className="check">
          <input type="checkbox" checked={!manual} onChange={(e) => set({ bitrateKbps: e.target.checked ? 0 : 6000 })} />
          otomatik
        </label>
        <input
          className="slider"
          type="range"
          min={1}
          max={20}
          step={1}
          disabled={!manual}
          value={mbps}
          style={{ "--fill": `${((mbps - 1) / 19) * 100}%` } as React.CSSProperties}
          onChange={(e) => set({ bitrateKbps: Number(e.target.value) * 1000 })}
          aria-label="Bit hızı, Mbps"
        />
      </div>
      <label className="check">
        <input type="checkbox" checked={quality.cursor} onChange={(e) => set({ cursor: e.target.checked })} />
        fare imlecini göster
      </label>
    </div>
  );
}

/** Pick a screen or window, its sound and quality, then share. */
export function ScreenPicker(props: { onClose: () => void; toast: (text: string) => void }) {
  const { onClose, toast } = props;
  const [sources, setSources] = useState<ScreenSource[] | null>(null);
  const [apps, setApps] = useState<MusicApp[]>([]);
  // The dev mock's picker scene starts with a window chosen, to show the options.
  const [chosen, setChosen] = useState<string | null>(location.search.includes("scene=screen-pick") ? "w:1" : null);
  const [tab, setTab] = useState<"window" | "screen">("window");
  const [quality, setQuality] = useState(savedQuality);
  const [windowSound, setWindowSound] = useState(true);
  const [appSound, setAppSound] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    api
      .screenSources()
      .then(setSources)
      .catch((e) => {
        toast(describeError(e));
        setSources([]);
      });
    api.musicApps().then(setApps).catch(() => {});
  }, [toast]);

  const shown = (sources ?? []).filter((s) => s.kind === tab);
  const source = sources?.find((s) => s.id === chosen) ?? null;

  const share = async () => {
    if (!source) return;
    const audio: ScreenAudioChoice =
      source.kind === "window"
        ? windowSound
          ? { kind: "window" }
          : { kind: "none" }
        : appSound != null
          ? { kind: "app", pid: appSound }
          : { kind: "none" };
    setBusy(true);
    try {
      await api.shareScreen(source.id, quality, audio);
      onClose();
    } catch (e) {
      toast(describeError(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="picker wide" role="dialog" aria-label="Ekran paylaş">
      <div className="picker-head">
        <span>Ekran paylaş</span>
        <button className="icon-btn" onClick={onClose} aria-label="Kapat" title="Kapat">
          <Icon name="close" size={14} />
        </button>
      </div>
      <div className="segmented small" role="tablist">
        <button className={tab === "window" ? "selected" : ""} onClick={() => setTab("window")}>
          Pencereler
        </button>
        <button className={tab === "screen" ? "selected" : ""} onClick={() => setTab("screen")}>
          Ekranlar
        </button>
      </div>
      {sources == null ? (
        <p className="picker-empty">Pencerelere bakılıyor…</p>
      ) : shown.length === 0 ? (
        <p className="picker-empty">Paylaşılacak açık bir pencere yok.</p>
      ) : (
        <ul className="source-list">
          {shown.map((s) => (
            <li key={s.id}>
              <button className={chosen === s.id ? "picker-row selected" : "picker-row"} onClick={() => setChosen(s.id)}>
                <span className={chosen === s.id ? "dot live" : "dot"} />
                <span className="picker-name">{s.name}</span>
                <span className="picker-action">
                  {s.kind === "screen" ? `${s.width}×${s.height}${s.primary ? " · ana" : ""}` : (s.app ?? "")}
                </span>
              </button>
            </li>
          ))}
        </ul>
      )}

      {source && (
        <>
          {source.kind === "window" ? (
            <label className="check">
              <input type="checkbox" checked={windowSound} onChange={(e) => setWindowSound(e.target.checked)} />
              pencerenin sesini de paylaş
            </label>
          ) : (
            <label className="field-inline">
              <span className="sq-label">Ses</span>
              <select
                className="select"
                value={appSound ?? ""}
                onChange={(e) => setAppSound(e.target.value ? Number(e.target.value) : null)}
              >
                <option value="">ses yok</option>
                {apps.map((a) => (
                  <option key={a.pid} value={a.pid}>
                    {a.name}
                  </option>
                ))}
              </select>
            </label>
          )}
          <QualityControls quality={quality} onChange={setQuality} />
          <button className="picker-go" disabled={busy} onClick={share}>
            Paylaş
          </button>
        </>
      )}
      <p className="picker-note">
        Görüntü sadece “izle” diyenlere gider. Ses görüşmedeki herkese gider. Netflix gibi korumalı videolar siyah görünür.
      </p>
    </div>
  );
}

/** While sharing: change quality on the fly, or stop. */
export function MyScreenPanel(props: { call: CallInfo; onClose: () => void; toast: (text: string) => void }) {
  const { call, onClose, toast } = props;
  const mine = call.myScreen;
  if (!mine) return null;
  return (
    <div className="picker wide" role="dialog" aria-label="Ekran paylaşımı">
      <div className="picker-head">
        <span>{mine.title}</span>
        <button className="icon-btn" onClick={onClose} aria-label="Kapat" title="Kapat">
          <Icon name="close" size={14} />
        </button>
      </div>
      <QualityControls
        quality={mine.quality}
        onChange={(q) => api.setScreenQuality(q).catch((e) => toast(describeError(e)))}
      />
      <button
        className="picker-stop"
        onClick={() => {
          api.stopScreen().catch((e) => toast(describeError(e)));
          onClose();
        }}
      >
        Paylaşmayı durdur
      </button>
    </div>
  );
}

/** Who shares a screen in the call, with a button to watch; and ours, with who watches. */
export function ScreenStrip(props: { call: CallInfo; onSettings: () => void; toast: (text: string) => void }) {
  const { call, onSettings, toast } = props;
  const run = (p: Promise<unknown>) => p.catch((e) => toast(describeError(e)));
  const mine = call.myScreen;
  if (!mine && call.screens.length === 0) return null;
  return (
    <div className="screen-strip">
      {mine && (
        <div className="screen-row mine">
          <Icon name="screen" size={16} />
          <span className="screen-text">
            <strong>Ekranını paylaşıyorsun</strong>
            <small>
              {mine.title}
              {mine.audio ? " · sesiyle" : ""} ·{" "}
              {mine.viewers.length === 0
                ? "kimse izlemiyor"
                : `${mine.viewers.map((v) => v.name).join(", ")} izliyor`}
            </small>
          </span>
          <button className="row-btn" onClick={onSettings}>
            ayarlar
          </button>
          <button className="row-btn" onClick={() => run(api.stopScreen())}>
            durdur
          </button>
        </div>
      )}
      {call.screens.map((s) => (
        <div className={s.watching ? "screen-row watching" : "screen-row"} key={s.person.id}>
          <Icon name="screen" size={16} />
          <span className="screen-text">
            <strong>{s.person.name} ekranını paylaşıyor</strong>
            <small>
              {s.title}
              {s.audio ? " · sesiyle" : ""}
            </small>
          </span>
          <button
            className={s.watching ? "row-btn live" : "row-btn"}
            onClick={() => run(api.watchScreen(s.person.id, !s.watching))}
          >
            {s.watching ? "izlemeyi bırak" : "izle"}
          </button>
        </div>
      ))}
    </div>
  );
}
