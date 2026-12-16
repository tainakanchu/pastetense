/*
 * Sample images for the harness (`?scenario=images`): small thumbnails drawn
 * on a canvas at load, standing in for the backend's `<key>.thumb.png` files.
 */
import type { ImageInfo } from "../lib/api";

type Draw = (g: CanvasRenderingContext2D, w: number, h: number) => void;

interface Sample {
  width: number;
  height: number;
  bytes: number;
  draw: Draw;
}

/** A window screenshot: title bar, sidebar, a few lines of text. */
const screenshot: Draw = (g, w, h) => {
  g.fillStyle = "#f4f5f7";
  g.fillRect(0, 0, w, h);
  g.fillStyle = "#e3e5ea";
  g.fillRect(0, 0, w, 14);
  ["#ff5f57", "#febc2e", "#28c840"].forEach((c, i) => {
    g.fillStyle = c;
    g.beginPath();
    g.arc(9 + i * 9, 7, 3, 0, Math.PI * 2);
    g.fill();
  });
  g.fillStyle = "#e9ebf0";
  g.fillRect(0, 14, 46, h - 14);
  g.fillStyle = "#c9cdd6";
  for (let i = 0; i < 6; i++) g.fillRect(8, 24 + i * 12, 28 - (i % 3) * 5, 4);
  g.fillStyle = "#0a60e0";
  g.fillRect(58, 24, 70, 7);
  g.fillStyle = "#b9bec9";
  for (let i = 0; i < 7; i++) g.fillRect(58, 40 + i * 10, 120 - ((i * 37) % 50), 4);
  g.fillStyle = "#ff2d95";
  g.fillRect(58, 112, 30, 7);
};

/** A photo: dusk sky, sun, two mountain ridges, a lake. */
const photo: Draw = (g, w, h) => {
  const sky = g.createLinearGradient(0, 0, 0, h * 0.62);
  sky.addColorStop(0, "#2b3a67");
  sky.addColorStop(0.55, "#d9735b");
  sky.addColorStop(1, "#f6c27a");
  g.fillStyle = sky;
  g.fillRect(0, 0, w, h);
  g.fillStyle = "#ffe2a8";
  g.beginPath();
  g.arc(w * 0.68, h * 0.5, h * 0.09, 0, Math.PI * 2);
  g.fill();
  const ridge = (base: number, amp: number, color: string, seed: number) => {
    g.fillStyle = color;
    g.beginPath();
    g.moveTo(0, h);
    for (let x = 0; x <= w; x += 4) {
      const y = base - amp * (0.6 * Math.sin(x / 23 + seed) + 0.4 * Math.sin(x / 9 + seed * 2));
      g.lineTo(x, y);
    }
    g.lineTo(w, h);
    g.fill();
  };
  ridge(h * 0.58, h * 0.12, "#6b4a63", 1);
  ridge(h * 0.66, h * 0.08, "#3b2d45", 4);
  const lake = g.createLinearGradient(0, h * 0.7, 0, h);
  lake.addColorStop(0, "#c77d6a");
  lake.addColorStop(1, "#2b3a67");
  g.fillStyle = lake;
  g.fillRect(0, h * 0.72, w, h * 0.28);
};

/** A logo on a transparent background (shows the checkerboard). */
const logo: Draw = (g, w, h) => {
  const r = Math.min(w, h) * 0.38;
  g.lineWidth = r * 0.34;
  g.strokeStyle = "#ff2d95";
  g.beginPath();
  g.arc(w / 2, h / 2, r, Math.PI * 0.15, Math.PI * 1.85);
  g.stroke();
  g.fillStyle = "#1c1c1e";
  g.beginPath();
  g.arc(w / 2, h / 2, r * 0.36, 0, Math.PI * 2);
  g.fill();
};

/** A tall chart. */
const chart: Draw = (g, w, h) => {
  g.fillStyle = "#ffffff";
  g.fillRect(0, 0, w, h);
  const bars = [0.42, 0.66, 0.55, 0.9, 0.74, 0.31, 0.58, 0.8];
  const bh = (h - 20) / bars.length;
  bars.forEach((v, i) => {
    g.fillStyle = i === 3 ? "#0a60e0" : "#9db8e8";
    g.fillRect(8, 10 + i * bh + 2, (w - 16) * v, bh - 5);
  });
};

const SAMPLES: Record<string, Sample> = {
  screenshot: { width: 1440, height: 900, bytes: 251_904, draw: screenshot },
  photo: { width: 3024, height: 2016, bytes: 4_718_592, draw: photo },
  logo: { width: 512, height: 512, bytes: 18_841, draw: logo },
  chart: { width: 800, height: 1600, bytes: 61_440, draw: chart },
};

export type SampleName = keyof typeof SAMPLES;

const THUMB = 192;

/** Image info with a canvas-drawn data-URL thumbnail (≤192 px, like the backend's). */
export function sampleImage(name: SampleName): ImageInfo {
  const s = SAMPLES[name]!;
  const scale = Math.min(THUMB / s.width, THUMB / s.height, 1);
  const w = Math.max(1, Math.round(s.width * scale));
  const h = Math.max(1, Math.round(s.height * scale));
  let thumbUrl = "";
  if (typeof document !== "undefined") {
    const canvas = document.createElement("canvas");
    canvas.width = w;
    canvas.height = h;
    const g = canvas.getContext("2d");
    if (g) {
      s.draw(g, w, h);
      thumbUrl = canvas.toDataURL("image/png");
    }
  }
  return { width: s.width, height: s.height, bytes: s.bytes, thumbUrl };
}
