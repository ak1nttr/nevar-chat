// Watching someone's screen: the picture, and everything a viewer can tune for themselves.
// Brightness, contrast and saturation are CSS filters on the canvas, applied by the graphics
// card when the page is drawn: they cost nothing and change nothing for anyone else.

import { getCurrentWindow } from "@tauri-apps/api/window";
import { useEffect, useRef, useState } from "react";
import { api, AppState, describeError, ScreenShare } from "../api";
import { ScreenPlayer } from "../video";
import { Loader } from "./Bits";
import { Icon } from "./Icon";

interface Look {
  brightness: number;
  contrast: number;
  saturation: number;
  /** Fill the area (cropping) instead of showing the whole picture. */
  fill: boolean;
}

const LOOK_KEY = "nevar.screenLook";
const PLAIN: Look = { brightness: 1, contrast: 1, saturation: 1, fill: false };

function savedLook(): Look {
  try {
    return { ...PLAIN, ...JSON.parse(localStorage.getItem(LOOK_KEY) ?? "{}") };
  } catch {
    return PLAIN;
  }
}

/** `?scene=screen-watch` paints a stand-in picture (the dev mock has no video). */
const mockPicture = new URLSearchParams(location.search).get("scene")?.startsWith("screen-watch") ?? false;

export function ScreenViewer(props: { state: AppState; share: ScreenShare; toast: (text: string) => void }) {
  const { state, share, toast } = props;
  const canvas = useRef<HTMLCanvasElement>(null);
  const [size, setSize] = useState<[number, number] | null>(null);
  const [look, setLook] = useState(savedLook);
  const [tuning, setTuning] = useState(mockPicture && location.search.includes("tune"));
  const [full, setFull] = useState(false);
  const id = share.person.id;

  useEffect(() => {
    const c = canvas.current;
    if (!c) return;
    if (mockPicture) return paintStandIn(c, setSize);
    const player = new ScreenPlayer(
      c,
      (w, h) => setSize([w, h]),
      // A fresh request makes the sharer send a keyframe.
      () => api.watchScreen(id, true).catch(() => {}),
      (why) => toast(`Görüntü çözülemedi, yeniden deneniyor: ${why}`),
    );
    player.start().catch((e) => toast(describeError(e)));
    return () => player.stop();
  }, [id, toast]);

  // Esc leaves fullscreen before anything else reacts to it.
  useEffect(() => {
    if (!full) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.stopImmediatePropagation();
      setFull(false);
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [full]);
  useEffect(() => {
    getCurrentWindow()
      .setFullscreen(full)
      .catch(() => {});
  }, [full]);
  useEffect(() => () => void getCurrentWindow().setFullscreen(false).catch(() => {}), []);

  const change = (patch: Partial<Look>) => {
    const next = { ...look, ...patch };
    setLook(next);
    localStorage.setItem(LOOK_KEY, JSON.stringify(next));
  };
  const volume = state.settings.music_volume;
  const filter = `brightness(${look.brightness}) contrast(${look.contrast}) saturate(${look.saturation})`;

  return (
    <section className={full ? "screen-viewer full" : "screen-viewer"} aria-label={`${share.person.name} ekranı`}>
      <div className={look.fill ? "sv-stage fill" : "sv-stage"} onDoubleClick={() => setFull(!full)}>
        <canvas ref={canvas} style={{ filter }} />
        {!size && (
          <p className="sv-wait">
            <Loader />
            görüntü bekleniyor
          </p>
        )}
      </div>

      <div className="sv-bar">
        <span className="sv-title">
          {share.person.name}
          <small>
            {share.title}
            {size ? ` · ${size[0]}×${size[1]}` : ""}
          </small>
        </span>
        {share.audio && (
          <label className="sv-volume" title="Paylaşılan sesin seviyesi">
            <Icon name={volume === 0 ? "volumeOff" : "volume"} size={16} />
            <input
              className="slider"
              type="range"
              min={0}
              max={1}
              step={0.05}
              value={volume}
              style={{ "--fill": `${volume * 100}%` } as React.CSSProperties}
              onChange={(e) =>
                api.setSettings({ ...state.settings, music_volume: Number(e.target.value) }).catch((er) => toast(describeError(er)))
              }
              aria-label="Ses"
            />
          </label>
        )}
        <button
          className={tuning ? "icon-btn on" : "icon-btn"}
          onClick={() => setTuning(!tuning)}
          title="Görüntü ayarları"
          aria-expanded={tuning}
        >
          <Icon name="sliders" size={16} />
        </button>
        <button className="icon-btn" onClick={() => setFull(!full)} title={full ? "Tam ekrandan çık (Esc)" : "Tam ekran"}>
          <Icon name={full ? "shrink" : "expand"} size={16} />
        </button>
        <button
          className="icon-btn"
          onClick={() => api.watchScreen(id, false).catch((e) => toast(describeError(e)))}
          title="İzlemeyi bırak"
        >
          <Icon name="close" size={16} />
        </button>
      </div>

      {tuning && (
        <div className="sv-tune">
          <LookSlider label="Parlaklık" value={look.brightness} min={0.5} max={1.5} onChange={(brightness) => change({ brightness })} />
          <LookSlider label="Kontrast" value={look.contrast} min={0.5} max={1.5} onChange={(contrast) => change({ contrast })} />
          <LookSlider label="Doygunluk" value={look.saturation} min={0} max={2} onChange={(saturation) => change({ saturation })} />
          <div className="segmented small" role="group" aria-label="Sığdırma">
            <button className={!look.fill ? "selected" : ""} onClick={() => change({ fill: false })}>
              sığdır
            </button>
            <button className={look.fill ? "selected" : ""} onClick={() => change({ fill: true })}>
              doldur
            </button>
          </div>
          <button className="link" onClick={() => change({ ...PLAIN, fill: look.fill })}>
            sıfırla
          </button>
        </div>
      )}
    </section>
  );
}

function LookSlider(props: { label: string; value: number; min: number; max: number; onChange: (v: number) => void }) {
  const { label, value, min, max, onChange } = props;
  return (
    <label className="look">
      <span className="sq-label">
        {label}
        <span className="sq-value">%{Math.round(value * 100)}</span>
      </span>
      <input
        className="slider"
        type="range"
        min={min}
        max={max}
        step={0.05}
        value={value}
        style={{ "--fill": `${((value - min) / (max - min)) * 100}%` } as React.CSSProperties}
        onChange={(e) => onChange(Number(e.target.value))}
        onDoubleClick={() => onChange(1)}
      />
    </label>
  );
}

/** For the dev mock: a made-up screen, so the layout can be looked at. */
function paintStandIn(c: HTMLCanvasElement, setSize: (s: [number, number]) => void) {
  c.width = 1280;
  c.height = 720;
  const ctx = c.getContext("2d")!;
  const g = ctx.createLinearGradient(0, 0, 1280, 720);
  g.addColorStop(0, "#1d3b6e");
  g.addColorStop(1, "#c85a2e");
  ctx.fillStyle = g;
  ctx.fillRect(0, 0, 1280, 720);
  ctx.fillStyle = "rgba(255,255,255,0.85)";
  ctx.font = "bold 64px sans-serif";
  ctx.fillText("Bir video", 80, 380);
  setSize([1280, 720]);
}
