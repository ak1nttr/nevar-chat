// Plays the screen we watch. Frames come from the core over a binary channel: an 18-byte
// header (see crates/nevar-core/src/screen/wire.rs) and H.264 in Annex B form. The engine's
// own decoder (WebCodecs, on the graphics card where it can) turns them into pictures, drawn
// onto a canvas only when a new one arrives: a still screen costs nothing.

import { Channel } from "@tauri-apps/api/core";
import { api } from "./api";

export const HEADER = 18;

export interface FrameHeader {
  key: boolean;
  seq: number;
  /** Capture time, microseconds since sharing started. */
  atUs: number;
  width: number;
  height: number;
}

export function parseHeader(view: DataView): FrameHeader | null {
  if (view.byteLength < HEADER || view.getUint8(0) !== 1) return null;
  return {
    key: (view.getUint8(1) & 1) !== 0,
    seq: view.getUint32(2, true),
    atUs: Number(view.getBigUint64(6, true)),
    width: view.getUint16(14, true),
    height: view.getUint16(16, true),
  };
}

/** The decoder's name for the stream ("avc1.4d0028"), from the SPS before a keyframe. */
export function codecOf(data: Uint8Array): string | null {
  for (let i = 0; i + 4 < data.length; i++) {
    if (data[i] !== 0 || data[i + 1] !== 0) continue;
    const start = data[i + 2] === 1 ? i + 3 : data[i + 2] === 0 && data[i + 3] === 1 ? i + 4 : -1;
    if (start < 0 || start + 3 >= data.length) continue;
    if ((data[start] & 0x1f) === 7) {
      const hex = (b: number) => b.toString(16).padStart(2, "0");
      return `avc1.${hex(data[start + 1])}${hex(data[start + 2])}${hex(data[start + 3])}`;
    }
  }
  return null;
}

/** At most one request for a fresh keyframe this often, in milliseconds. */
const ASK_EVERY = 1000;

/** Decodes frames onto `canvas`. Tell it to stop when the viewer closes. */
export class ScreenPlayer {
  private decoder: VideoDecoder | null = null;
  private codec: string | null = null;
  private waitingForKey = true;
  private stopped = false;
  private lastAsk = -Infinity;
  private toldFailure = false;
  private readonly ctx: CanvasRenderingContext2D | null;

  constructor(
    private readonly canvas: HTMLCanvasElement,
    /** The first picture arrived, or its size changed. */
    private readonly onPicture: (width: number, height: number) => void,
    /** The picture broke and needs a fresh keyframe. */
    private readonly onBroken: () => void,
    /** This computer can't decode the stream. Told once. */
    private readonly onFailure: (why: string) => void,
  ) {
    this.ctx = canvas.getContext("2d", { alpha: false, desynchronized: true });
  }

  async start() {
    const channel = new Channel<ArrayBuffer | number[]>();
    // Tauri hands bytes over as a plain array when its fast path is blocked (see `connect-src`
    // in tauri.conf.json): slow, but still a picture.
    channel.onmessage = (bytes) => this.push(Array.isArray(bytes) ? new Uint8Array(bytes).buffer : bytes);
    await api.videoChannel(channel);
    // Watching started before the channel was there, so the first keyframe may have come and
    // gone. On a still screen no other would follow: ask for one now.
    this.askForKey();
  }

  stop() {
    this.stopped = true;
    if (this.decoder && this.decoder.state !== "closed") this.decoder.close();
    this.decoder = null;
  }

  private askForKey() {
    const now = performance.now();
    if (this.stopped || now - this.lastAsk < ASK_EVERY) return;
    this.lastAsk = now;
    this.onBroken();
  }

  private push(bytes: ArrayBuffer) {
    if (this.stopped || !(bytes instanceof ArrayBuffer)) return;
    const header = parseHeader(new DataView(bytes));
    if (!header) return;
    const data = new Uint8Array(bytes, HEADER);
    if (header.key) {
      const codec = codecOf(data);
      if (codec && (codec !== this.codec || !this.decoder || this.decoder.state === "closed")) this.configure(codec);
      this.waitingForKey = this.decoder?.state !== "configured";
    }
    const decoder = this.decoder;
    if (this.waitingForKey || !decoder || decoder.state !== "configured") {
      this.waitingForKey = true;
      this.askForKey();
      return;
    }
    // Falling behind (a slow machine): skip to the next keyframe rather than lag.
    if (!header.key && decoder.decodeQueueSize > 6) {
      this.waitingForKey = true;
      this.askForKey();
      return;
    }
    decoder.decode(new EncodedVideoChunk({ type: header.key ? "key" : "delta", timestamp: header.atUs, data }));
  }

  private configure(codec: string) {
    if (this.decoder && this.decoder.state !== "closed") this.decoder.close();
    this.codec = codec;
    this.decoder = new VideoDecoder({
      output: (frame) => this.draw(frame),
      error: (e) => {
        // A broken stream or a decoder that gave up: start over at the next keyframe.
        console.error("video decoder:", codec, e);
        this.decoder = null;
        this.waitingForKey = true;
        if (!this.stopped && !this.toldFailure) {
          this.toldFailure = true;
          this.onFailure(e.message);
        }
        this.askForKey();
      },
    });
    // No hardware preference: the engine uses the graphics card when it can, and software
    // otherwise ("prefer-hardware" refuses outright where there is no hardware decoder).
    this.decoder.configure({ codec, optimizeForLatency: true });
  }

  private draw(frame: VideoFrame) {
    const { displayWidth: w, displayHeight: h } = frame;
    if (this.canvas.width !== w || this.canvas.height !== h) {
      this.canvas.width = w;
      this.canvas.height = h;
      this.onPicture(w, h);
    } else if (!this.canvas.dataset.live) {
      this.onPicture(w, h);
    }
    this.canvas.dataset.live = "1";
    this.ctx?.drawImage(frame, 0, 0, w, h);
    frame.close();
  }
}
