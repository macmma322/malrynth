#!/usr/bin/env node
/**
 * Deterministic headless Chromium/Edge evidence capture & performance profiler
 * for Malrynth Boot & Recovery Offline Preview.
 *
 * Uses zero third-party packages:
 * - Node 24 built-in http, fs, child_process, fetch, WebSocket (CDP)
 * - Locally installed Chrome or Edge (headless)
 * - Locally installed ffmpeg (for palette-optimized GIF assembly)
 */

import fs from "node:fs";
import path from "node:path";
import http from "node:http";
import { spawn, spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PREVIEW_DIR = __dirname;

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".svg": "image/svg+xml",
  ".json": "application/json; charset=utf-8",
  ".png": "image/png",
};

function startStaticServer() {
  return new Promise((resolve) => {
    const server = http.createServer((req, res) => {
      const cleanPath = (req.url || "/").split("?")[0];
      const rel = cleanPath === "/" ? "index.html" : cleanPath.replace(/^\/+/, "");
      const filePath = path.resolve(PREVIEW_DIR, rel);
      if (!filePath.startsWith(PREVIEW_DIR) || !fs.existsSync(filePath)) {
        res.writeHead(404);
        res.end("Not found");
        return;
      }
      const ext = path.extname(filePath);
      res.writeHead(200, {
        "Content-Type": MIME[ext] || "application/octet-stream",
        "Cache-Control": "no-store",
      });
      fs.createReadStream(filePath).pipe(res);
    });
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      resolve({ server, baseUrl: `http://127.0.0.1:${port}` });
    });
  });
}

function findBrowser() {
  const candidates = [
    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
    "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
    "/usr/bin/google-chrome",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/usr/bin/microsoft-edge",
  ];
  for (const p of candidates) {
    if (fs.existsSync(p)) return p;
  }
  throw new Error("No local Chrome or Edge binary found.");
}

class CdpClient {
  constructor(wsUrl) {
    this.wsUrl = wsUrl;
    this.nextId = 1;
    this.pending = new Map();
    this.ws = null;
  }

  async connect() {
    await new Promise((resolve, reject) => {
      const ws = new WebSocket(this.wsUrl);
      this.ws = ws;
      ws.addEventListener("open", () => resolve());
      ws.addEventListener("error", (err) => reject(err));
      ws.addEventListener("message", (evt) => {
        const msg = JSON.parse(String(evt.data));
        if (msg.id && this.pending.has(msg.id)) {
          const { resolve: res, reject: rej } = this.pending.get(msg.id);
          this.pending.delete(msg.id);
          if (msg.error) rej(new Error(msg.error.message));
          else res(msg.result);
        }
      });
    });
  }

  send(method, params = {}) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  close() {
    try {
      this.ws?.close();
    } catch {
      // ignore
    }
  }
}

async function waitForDebugEndpoint(port, timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const resp = await fetch(`http://127.0.0.1:${port}/json/list`);
      if (resp.ok) {
        const list = await resp.json();
        const page = list.find((t) => t.type === "page" && t.webSocketDebuggerUrl);
        if (page) return page.webSocketDebuggerUrl;
      }
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error("Timed out waiting for headless browser CDP endpoint");
}

function parseRes(resStr) {
  const [w, h] = resStr.split("x").map(Number);
  return { width: w, height: h };
}

const SHOTS = [
  // Preview studio full UI (showing controls + display together)
  { name: "00-studio-overview-1280x800", query: "scenario=B_normal_boot&dir=satin_reveal&mode=standard&res=1280x720&t=720&chrome=1", viewW: 1440, viewH: 900 },
  // All 3 animation directions (mid-motion comparison)
  { name: "01-dir-a-precision-assembly-mid", query: "scenario=B_normal_boot&dir=precision_assembly&mode=standard&res=1280x720&t=240&chrome=0", res: "1280x720" },
  { name: "02-dir-b-satin-reveal-primary-mid", query: "scenario=B_normal_boot&dir=satin_reveal&mode=standard&res=1280x720&t=320&chrome=0", res: "1280x720" },
  { name: "03-dir-c-minimal-signature", query: "scenario=B_normal_boot&dir=minimal_signature&mode=standard&res=1280x720&t=420&chrome=0", res: "1280x720" },
  // Modes & accessibility
  { name: "04-mode-standard-normal-init", query: "scenario=B_normal_boot&dir=satin_reveal&mode=standard&res=1280x720&t=960&chrome=0", res: "1280x720" },
  { name: "05-mode-diagnostic-boot", query: "scenario=B_normal_boot&dir=satin_reveal&mode=diagnostic&res=1280x720&t=1350&chrome=0", res: "1280x720" },
  { name: "06-mode-accessible-boot", query: "scenario=B_normal_boot&dir=satin_reveal&mode=accessible&res=1280x720&t=960&chrome=0", res: "1280x720" },
  { name: "07-theme-high-contrast-standard", query: "scenario=B_normal_boot&dir=satin_reveal&mode=standard&theme=high_contrast&res=1280x720&t=960&chrome=0", res: "1280x720" },
  { name: "08-motion-static-mode", query: "scenario=B_normal_boot&dir=satin_reveal&mode=standard&motion=static&res=1280x720&t=960&chrome=0", res: "1280x720" },
  // Required scenarios A-J
  { name: "09-scenario-a-fast-boot-ready", query: "scenario=A_fast_boot&dir=satin_reveal&mode=standard&res=1280x720&t=140&chrome=0", res: "1280x720" },
  { name: "10-scenario-b-successful-startup", query: "scenario=B_normal_boot&dir=satin_reveal&mode=standard&res=1280x720&t=2950&chrome=0", res: "1280x720" },
  { name: "11-scenario-c-slow-init", query: "scenario=C_slow_init&dir=satin_reveal&mode=standard&res=1280x720&t=2600&chrome=0", res: "1280x720" },
  { name: "12-scenario-d-recoverable-warning", query: "scenario=D_recoverable_warning&dir=satin_reveal&mode=standard&res=1280x720&t=2200&chrome=0", res: "1280x720" },
  { name: "13-scenario-e-unsupported-hardware", query: "scenario=E_unsupported_hardware&dir=satin_reveal&mode=standard&res=1280x720&t=1200&chrome=0", res: "1280x720" },
  { name: "14-scenario-f-fatal-failure", query: "scenario=F_fatal_boot_failure&dir=satin_reveal&mode=standard&res=1280x720&t=950&chrome=0", res: "1280x720" },
  { name: "15-scenario-g-kernel-panic", query: "scenario=G_kernel_panic&dir=satin_reveal&mode=standard&res=1280x720&t=1050&details=1&chrome=0", res: "1280x720" },
  { name: "16-scenario-h-recovery-en", query: "scenario=H_recovery_mode&dir=satin_reveal&mode=standard&res=1280x720&t=500&chrome=0", res: "1280x720" },
  { name: "17-scenario-i-reduced-motion", query: "scenario=I_reduced_motion&dir=satin_reveal&mode=standard&motion=reduced&res=1280x720&t=960&chrome=0", res: "1280x720" },
  { name: "18-scenario-j-renderer-unavailable", query: "scenario=J_renderer_unavailable&dir=satin_reveal&mode=diagnostic&res=1280x720&t=1700&chrome=0", res: "1280x720" },
  // Bulgarian localization validation (standard, diagnostic, panic, recovery)
  { name: "19-bg-standard-boot", query: "scenario=B_normal_boot&dir=satin_reveal&mode=standard&lang=bg&res=1280x720&t=960&chrome=0", res: "1280x720" },
  { name: "20-bg-diagnostic-boot", query: "scenario=B_normal_boot&dir=satin_reveal&mode=diagnostic&lang=bg&res=1280x720&t=1350&chrome=0", res: "1280x720" },
  { name: "21-bg-kernel-panic", query: "scenario=G_kernel_panic&dir=satin_reveal&mode=standard&lang=bg&res=1280x720&t=1050&details=1&chrome=0", res: "1280x720" },
  { name: "22-bg-recovery", query: "scenario=H_recovery_mode&dir=satin_reveal&mode=standard&lang=bg&res=1280x720&t=500&chrome=0", res: "1280x720" },
  // Representative small, large, scaled, ultrawide, portrait resolutions
  { name: "23-res-640x480-standard", query: "scenario=B_normal_boot&dir=satin_reveal&mode=standard&res=640x480&t=960&chrome=0", res: "640x480" },
  { name: "24-res-640x480-panic", query: "scenario=G_kernel_panic&dir=satin_reveal&mode=standard&res=640x480&t=1050&chrome=0", res: "640x480" },
  { name: "25-res-1920x1080-diagnostic", query: "scenario=D_recoverable_warning&dir=satin_reveal&mode=diagnostic&res=1920x1080&t=2200&chrome=0", res: "1920x1080" },
  { name: "26-res-3840x2160-standard", query: "scenario=B_normal_boot&dir=satin_reveal&mode=standard&res=3840x2160&t=960&chrome=0", res: "3840x2160", captureScale: 0.5 },
  { name: "27-res-2560x1080-ultrawide", query: "scenario=H_recovery_mode&dir=satin_reveal&mode=standard&res=2560x1080&t=500&chrome=0", res: "2560x1080", captureScale: 0.5 },
  { name: "28-res-1080x1920-portrait", query: "scenario=B_normal_boot&dir=satin_reveal&mode=diagnostic&res=1080x1920&t=1350&chrome=0", res: "1080x1920", captureScale: 0.5 },
  { name: "29-text-scale-150-bg", query: "scenario=E_unsupported_hardware&dir=satin_reveal&mode=accessible&lang=bg&scale=1.5&res=1280x720&t=1200&chrome=0", res: "1280x720" },
];

const GIF_SEQUENCES = [
  { name: "anim-dir-a-precision-assembly", query: "scenario=B_normal_boot&dir=precision_assembly&mode=standard&res=1280x720&chrome=0", startMs: 0, endMs: 1200, stepMs: 40, fps: 20 },
  { name: "anim-dir-b-satin-reveal-primary", query: "scenario=B_normal_boot&dir=satin_reveal&mode=standard&res=1280x720&chrome=0", startMs: 0, endMs: 1400, stepMs: 40, fps: 20 },
  { name: "anim-dir-c-minimal-signature", query: "scenario=B_normal_boot&dir=minimal_signature&mode=standard&res=1280x720&chrome=0", startMs: 0, endMs: 1200, stepMs: 40, fps: 20 },
];

async function navigateAndReady(cdp, url) {
  await cdp.send("Page.navigate", { url });
  for (let i = 0; i < 60; i++) {
    const res = await cdp.send("Runtime.evaluate", {
      expression: "Boolean(window.__MALRYNTH_PREVIEW__ && document.querySelector('#display-viewport')?.children.length > 0)",
      returnByValue: true,
    });
    if (res?.result?.value === true) {
      await new Promise((r) => setTimeout(r, 40));
      return;
    }
    await new Promise((r) => setTimeout(r, 50));
  }
  throw new Error(`Preview failed to initialize for ${url}`);
}

async function runCapture() {
  const outDir = path.resolve(process.argv[2] || path.join(PREVIEW_DIR, "evidence"));
  const shotsDir = path.join(outDir, "screenshots");
  const gifsDir = path.join(outDir, "animations");
  const tmpFramesDir = path.join(outDir, "_frames_tmp");

  fs.mkdirSync(shotsDir, { recursive: true });
  fs.mkdirSync(gifsDir, { recursive: true });

  const { server, baseUrl } = await startStaticServer();
  const browserBin = findBrowser();
  const debugPort = 9222 + Math.floor(Math.random() * 500);
  const userDataDir = path.join(outDir, "_chrome_profile_tmp");
  fs.mkdirSync(userDataDir, { recursive: true });

  const browser = spawn(
    browserBin,
    [
      "--headless=new",
      "--disable-gpu",
      "--no-first-run",
      "--no-default-browser-check",
      `--remote-debugging-port=${debugPort}`,
      `--user-data-dir=${userDataDir}`,
      "about:blank",
    ],
    { stdio: "ignore" }
  );

  let cdp;
  const auditResults = [];
  let perfTelemetry = null;

  try {
    const wsUrl = await waitForDebugEndpoint(debugPort);
    cdp = new CdpClient(wsUrl);
    await cdp.connect();
    await cdp.send("Page.enable");
    await cdp.send("Runtime.enable");
    await cdp.send("Performance.enable");

    // 1. Capture all screenshots and inspect DOM overflow/clipping programmatically.
    for (const shot of SHOTS) {
      const dims = shot.res ? parseRes(shot.res) : { width: shot.viewW, height: shot.viewH };
      const scale = shot.captureScale || 1;
      const viewW = Math.round(dims.width * scale);
      const viewH = Math.round(dims.height * scale);

      await cdp.send("Emulation.setDeviceMetricsOverride", {
        width: viewW,
        height: viewH,
        deviceScaleFactor: 1,
        mobile: false,
      });

      const url = `${baseUrl}/index.html?${shot.query}${shot.query.includes("chrome=0") ? "&capture=1" : ""}`;
      await navigateAndReady(cdp, url);

      const inspect = await cdp.send("Runtime.evaluate", {
        expression: `(() => {
          const vp = document.getElementById('display-viewport');
          const scr = vp.querySelector('.ml-screen');
          const snap = window.__MALRYNTH_PREVIEW__.getSnapshot();
          return {
            phase: snap.phase,
            domNodes: snap.domNodesInViewport,
            handoffHoldMs: snap.handoffHoldMs,
            vpW: vp.clientWidth,
            vpH: vp.clientHeight,
            horizOverflow: scr ? (scr.scrollWidth > scr.clientWidth + 2) : false,
            vertOverflow: scr ? (scr.scrollHeight > scr.clientHeight + 2) : false,
            scrollW: scr ? scr.scrollWidth : 0,
            clientW: scr ? scr.clientWidth : 0,
            scrollH: scr ? scr.scrollHeight : 0,
            clientH: scr ? scr.clientHeight : 0
          };
        })()`,
        returnByValue: true,
      });

      const png = await cdp.send("Page.captureScreenshot", { format: "png" });
      const outFile = path.join(shotsDir, `${shot.name}.png`);
      fs.writeFileSync(outFile, Buffer.from(png.data, "base64"));

      auditResults.push({
        name: shot.name,
        file: outFile,
        resolution: shot.res || `${viewW}x${viewH}`,
        bytes: fs.statSync(outFile).size,
        ...inspect.result.value,
      });
    }

    // 2. Measure host-preview animation & memory telemetry over 60 deterministic frames.
    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 1280,
      height: 720,
      deviceScaleFactor: 1,
      mobile: false,
    });
    await navigateAndReady(cdp, `${baseUrl}/index.html?scenario=B_normal_boot&dir=satin_reveal&mode=standard&res=1280x720&t=0&chrome=0`);
    const beforeMetrics = await cdp.send("Performance.getMetrics");
    const bench = await cdp.send("Runtime.evaluate", {
      expression: `(() => {
        const times = [];
        for (let i = 0; i < 60; i++) {
          const t0 = performance.now();
          window.__MALRYNTH_PREVIEW__.seekMs(i * 20);
          const t1 = performance.now();
          times.push(t1 - t0);
        }
        times.sort((a, b) => a - b);
        const avg = times.reduce((s, v) => s + v, 0) / times.length;
        return {
          framesMeasured: times.length,
          minMs: Number(times[0].toFixed(3)),
          avgMs: Number(avg.toFixed(3)),
          p95Ms: Number(times[Math.floor(times.length * 0.95)].toFixed(3)),
          maxMs: Number(times[times.length - 1].toFixed(3)),
          domNodes: window.__MALRYNTH_PREVIEW__.getSnapshot().domNodesInViewport
        };
      })()`,
      returnByValue: true,
    });
    const afterMetrics = await cdp.send("Performance.getMetrics");
    const metricMap = (arr) => Object.fromEntries(arr.metrics.map((m) => [m.name, m.value]));
    const mBefore = metricMap(beforeMetrics);
    const mAfter = metricMap(afterMetrics);
    perfTelemetry = {
      environment: "Host Chromium Headless (Windows 11) — NOT native kernel performance",
      resolution: "1280x720",
      direction: "satin_reveal",
      ...bench.result.value,
      layoutCountDelta: (mAfter.LayoutCount || 0) - (mBefore.LayoutCount || 0),
      recalcStyleCountDelta: (mAfter.RecalcStyleCount || 0) - (mBefore.RecalcStyleCount || 0),
      jsHeapUsedBytes: Math.round(mAfter.JSHeapUsedSize || 0),
    };

    // 3. Capture deterministic animation sequences and assemble palette-optimized GIFs via ffmpeg.
    const gifResults = [];
    for (const seq of GIF_SEQUENCES) {
      const seqFramesDir = path.join(tmpFramesDir, seq.name);
      fs.rmSync(seqFramesDir, { recursive: true, force: true });
      fs.mkdirSync(seqFramesDir, { recursive: true });

      await cdp.send("Emulation.setDeviceMetricsOverride", {
        width: 960,
        height: 540,
        deviceScaleFactor: 1,
        mobile: false,
      });
      await navigateAndReady(cdp, `${baseUrl}/index.html?${seq.query}&capture=1&t=${seq.startMs}`);

      let frameIdx = 0;
      for (let t = seq.startMs; t <= seq.endMs; t += seq.stepMs) {
        await cdp.send("Runtime.evaluate", {
          expression: `window.__MALRYNTH_PREVIEW__.seekMs(${t})`,
        });
        const png = await cdp.send("Page.captureScreenshot", { format: "png" });
        const frameFile = path.join(seqFramesDir, `frame_${String(frameIdx).padStart(4, "0")}.png`);
        fs.writeFileSync(frameFile, Buffer.from(png.data, "base64"));
        frameIdx += 1;
      }

      const outGif = path.join(gifsDir, `${seq.name}.gif`);
      const ff = spawnSync(
        "ffmpeg",
        [
          "-y",
          "-framerate",
          String(seq.fps),
          "-i",
          path.join(seqFramesDir, "frame_%04d.png"),
          "-vf",
          "scale=720:-1:flags=lanczos,split[s0][s1];[s0]palettegen=max_colors=128:stats_mode=diff[p];[s1][p]paletteuse=dither=bayer:bayer_scale=3",
          outGif,
        ],
        { encoding: "utf8" }
      );
      if (ff.status !== 0) {
        throw new Error(`ffmpeg failed for ${seq.name}: ${ff.stderr}`);
      }
      gifResults.push({
        name: seq.name,
        file: outGif,
        frames: frameIdx,
        bytes: fs.statSync(outGif).size,
      });
    }

    const summary = {
      capturedAt: new Date().toISOString(),
      browser: path.basename(browserBin),
      screenshotCount: auditResults.length,
      gifCount: gifResults.length,
      perfTelemetry,
      screenshots: auditResults,
      animations: gifResults,
    };
    fs.writeFileSync(path.join(outDir, "evidence-summary.json"), JSON.stringify(summary, null, 2));
    console.log(JSON.stringify({
      screenshotCount: summary.screenshotCount,
      gifCount: summary.gifCount,
      horizOverflows: auditResults.filter((r) => r.horizOverflow).map((r) => r.name),
      vertOverflows: auditResults.filter((r) => r.vertOverflow).map((r) => r.name),
      perfTelemetry,
    }, null, 2));
  } finally {
    cdp?.close();
    browser.kill();
    server.close();
    // Clean up temporary frame/profile dirs cleanly.
    await new Promise((r) => setTimeout(r, 250));
    fs.rmSync(tmpFramesDir, { recursive: true, force: true });
    fs.rmSync(userDataDir, { recursive: true, force: true });
  }
}

runCapture().catch((err) => {
  console.error(err);
  process.exit(1);
});
