<script lang="ts">
  import { onMount } from "svelte";

  const TILE = 256;
  const MAX_Z = 40;
  const ANCESTOR_LEVELS = 3; // must match the gateway
  // MUST match worker/src/mandelbrot.rs
  const WORLD_RE_MIN = -2.5;
  const WORLD_IM_MIN = -1.75;
  const WORLD_SPAN = 3.5;

  type Entry = { state: "fetching" | "ready"; bitmap?: ImageBitmap };
  type View = { z: number; x0: number; x1: number; y0: number; y1: number };

  let canvas: HTMLCanvasElement;
  let showGrid = $state(false);
  let live = $state(false);
  let fillMs = $state<number | null>(null);
  let hud = $state({ zoom: 2, re: -0.75, im: 0, ready: 0, total: 0 });

  // The view: center in normalized world coordinates (0..1) plus a fractional zoom level.
  let cx = 0.5;
  let cy = 0.5;
  let zoom = 2;
  let width = 0;
  let height = 0;
  let dpr = 1;
  let raf = 0;
  let hashTimer: ReturnType<typeof setTimeout> | undefined;

  const cache = new Map<string, Entry>();
  let keep = new Set<string>(); // visible tiles and their ancestors: never evict these

  const clamp = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, v));

  function schedule() {
    if (!raf) raf = requestAnimationFrame(draw);
  }

  // ---- WebSocket: tell the server what we see, hear what is ready ----------

  let ws: WebSocket | undefined;
  let retry = 0;
  let closed = false;
  let currentView: View | null = null;
  let lastViewMsg = "";
  let viewTimer: ReturnType<typeof setTimeout> | undefined;
  let viewStart = 0; // when the current view began (for the "last fill" timer)

  function connect() {
    const proto = location.protocol === "https:" ? "wss" : "ws";
    const sock = new WebSocket(`${proto}://${location.host}/ws`);
    ws = sock;
    sock.onopen = () => {
      live = true;
      retry = 0;
      flushView(); // a fresh connection knows nothing about us, so say what we are looking at
    };
    sock.onmessage = (e) => {
      try {
        const msg = JSON.parse(e.data);
        if (msg.t === "ready") for (const key of msg.tiles as string[]) fetchTile(key);
      } catch {
        /* ignore garbage */
      }
    };
    sock.onclose = () => {
      live = false;
      if (closed) return;
      // Exponential backoff with jitter, so a restarted server isn't stampeded by every client at once.
      const delay = Math.min(10_000, 500 * 2 ** retry++) * (0.5 + Math.random() / 2);
      setTimeout(connect, delay);
    };
  }

  function flushView() {
    const sock = ws;
    if (!currentView || !sock || sock.readyState !== WebSocket.OPEN) return;
    sock.send(JSON.stringify({ t: "view", ...currentView }));
  }

  /** Report the viewport, but only when the set of visible tiles changed, and at most ~12 times a second. */
  function sendView(v: View) {
    currentView = v;
    const msg = JSON.stringify(v);
    if (msg === lastViewMsg) return;
    lastViewMsg = msg;
    viewStart = performance.now();
    if (viewTimer) return; // a send is already scheduled, and it will carry the latest view
    viewTimer = setTimeout(() => {
      viewTimer = undefined;
      flushView();
    }, 80);
  }

  // ---- tile loading: only when the server says a tile exists ---------------

  async function fetchTile(key: string) {
    if (cache.has(key)) return;
    cache.set(key, { state: "fetching" });
    try {
      const res = await fetch(`/tiles/${key}`);
      if (res.status === 200) {
        const bitmap = await createImageBitmap(await res.blob());
        cache.set(key, { state: "ready", bitmap });
        schedule();
        return;
      }
    } catch {
      /* fall through */
    }
    cache.delete(key); // the next "ready" message or view will try again
  }

  /** While a tile is missing, show the blurry version from a coarser level. */
  function drawFallback(
    ctx: CanvasRenderingContext2D,
    z: number, tx: number, ty: number,
    dx: number, dy: number, dw: number, dh: number,
  ) {
    for (let k = 1; k <= Math.min(z, 8); k++) {
      const parent = cache.get(`${z - k}/${Math.floor(tx / 2 ** k)}/${Math.floor(ty / 2 ** k)}`);
      if (parent?.state === "ready" && parent.bitmap) {
        const size = TILE / 2 ** k; // the part of the parent that this tile covers
        ctx.drawImage(parent.bitmap, (tx % 2 ** k) * size, (ty % 2 ** k) * size, size, size, dx, dy, dw, dh);
        return;
      }
    }
  }

  function evict() {
    if (cache.size <= 800) return;
    for (const [key, entry] of cache) {
      if (cache.size <= 600) break;
      if (keep.has(key)) continue;
      entry.bitmap?.close();
      cache.delete(key);
    }
  }

  // ---- drawing ------------------------------------------------------------

  function draw() {
    raf = 0;
    const ctx = canvas.getContext("2d");
    if (!ctx || width === 0) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.fillStyle = "#111";
    ctx.fillRect(0, 0, width, height);
    ctx.imageSmoothingEnabled = true;

    const z = clamp(Math.round(zoom), 0, MAX_Z);
    const n = 2 ** z;
    const tilePx = TILE * 2 ** (zoom - z); // on-screen size of one tile (0.7x to 1.4x)
    const cxT = cx * n; // view center, measured in tiles at level z
    const cyT = cy * n;
    const x0 = Math.max(0, Math.floor(cxT - width / 2 / tilePx));
    const x1 = Math.min(n - 1, Math.floor(cxT + width / 2 / tilePx));
    const y0 = Math.max(0, Math.floor(cyT - height / 2 / tilePx));
    const y1 = Math.min(n - 1, Math.floor(cyT + height / 2 / tilePx));

    const nextKeep = new Set<string>();
    let ready = 0;
    let total = 0;

    for (let ty = y0; ty <= y1; ty++) {
      for (let tx = x0; tx <= x1; tx++) {
        // Snap to whole pixels and overlap slightly, so no hairline gaps show between tiles.
        const sx = width / 2 + (tx - cxT) * tilePx;
        const sy = height / 2 + (ty - cyT) * tilePx;
        const dx = Math.floor(sx);
        const dy = Math.floor(sy);
        const dw = Math.ceil(sx + tilePx) - dx;
        const dh = Math.ceil(sy + tilePx) - dy;

        const key = `${z}/${tx}/${ty}`;
        nextKeep.add(key);
        total++;

        const entry = cache.get(key);
        if (entry?.state === "ready" && entry.bitmap) {
          ctx.drawImage(entry.bitmap, dx, dy, dw, dh);
          ready++;
        } else {
          drawFallback(ctx, z, tx, ty, dx, dy, dw, dh);
        }

        if (showGrid) {
          ctx.strokeStyle = entry?.state === "ready" ? "rgba(255,255,255,.35)" : "rgba(255,80,80,.7)";
          ctx.strokeRect(dx + 0.5, dy + 0.5, dw - 1, dh - 1);
          ctx.fillStyle = "#fff";
          ctx.font = "11px ui-monospace, monospace";
          ctx.fillText(key, dx + 6, dy + 14);
        }
      }
    }

    // Keep the coarser tiles that serve as fallbacks, too.
    for (let k = 1; k <= Math.min(ANCESTOR_LEVELS, z); k++) {
      const f = 2 ** k;
      for (let ay = Math.floor(y0 / f); ay <= Math.floor(y1 / f); ay++)
        for (let ax = Math.floor(x0 / f); ax <= Math.floor(x1 / f); ax++) nextKeep.add(`${z - k}/${ax}/${ay}`);
    }
    keep = nextKeep;

    sendView({ z, x0, x1, y0, y1 });
    if (total > 0 && ready === total && viewStart > 0) {
      fillMs = Math.round(performance.now() - viewStart);
      viewStart = 0;
    }
    evict();

    hud = {
      zoom,
      re: WORLD_RE_MIN + cx * WORLD_SPAN,
      im: WORLD_IM_MIN + cy * WORLD_SPAN,
      ready,
      total,
    };
    scheduleHashWrite();
  }

  // ---- permalinks: #zoom/re/im --------------------------------------------

  function readHash() {
    const [z, re, im] = location.hash.slice(1).split("/").map(Number);
    if ([z, re, im].every(Number.isFinite)) {
      zoom = clamp(z, 0, MAX_Z);
      cx = clamp((re - WORLD_RE_MIN) / WORLD_SPAN, 0, 1);
      cy = clamp((im - WORLD_IM_MIN) / WORLD_SPAN, 0, 1);
    }
  }

  function scheduleHashWrite() {
    clearTimeout(hashTimer);
    hashTimer = setTimeout(() => {
      const re = WORLD_RE_MIN + cx * WORLD_SPAN;
      const im = WORLD_IM_MIN + cy * WORLD_SPAN;
      history.replaceState(null, "", `#${zoom.toFixed(3)}/${re.toPrecision(17)}/${im.toPrecision(17)}`);
    }, 300);
  }

  // ---- interaction --------------------------------------------------------

  let dragging = false;
  let lastX = 0;
  let lastY = 0;

  function onPointerDown(e: PointerEvent) {
    dragging = true;
    lastX = e.clientX;
    lastY = e.clientY;
    canvas.setPointerCapture(e.pointerId);
  }

  function onPointerMove(e: PointerEvent) {
    if (!dragging) return;
    const scale = TILE * 2 ** zoom; // screen pixels per world width
    cx = clamp(cx - (e.clientX - lastX) / scale, 0, 1);
    cy = clamp(cy - (e.clientY - lastY) / scale, 0, 1);
    lastX = e.clientX;
    lastY = e.clientY;
    schedule();
  }

  function onPointerUp() {
    dragging = false;
  }

  function onWheel(e: WheelEvent) {
    e.preventDefault();
    const rect = canvas.getBoundingClientRect();
    const px = e.clientX - rect.left;
    const py = e.clientY - rect.top;

    // The world point under the cursor must stay under the cursor while zooming.
    const before = TILE * 2 ** zoom;
    const wx = cx + (px - width / 2) / before;
    const wy = cy + (py - height / 2) / before;
    zoom = clamp(zoom - e.deltaY * 0.0015, 0, MAX_Z);
    const after = TILE * 2 ** zoom;
    cx = clamp(wx - (px - width / 2) / after, 0, 1);
    cy = clamp(wy - (py - height / 2) / after, 0, 1);
    schedule();
  }

  function onGridToggle(e: Event) {
    showGrid = (e.currentTarget as HTMLInputElement).checked;
    schedule();
  }

  function resize() {
    dpr = window.devicePixelRatio || 1;
    width = canvas.clientWidth;
    height = canvas.clientHeight;
    canvas.width = Math.round(width * dpr);
    canvas.height = Math.round(height * dpr);
    schedule();
  }

  onMount(() => {
    readHash();
    connect();
    const onHash = () => { readHash(); schedule(); };
    const ro = new ResizeObserver(resize);
    ro.observe(canvas);
    // Not passive, so preventDefault can stop the page from scrolling.
    canvas.addEventListener("wheel", onWheel, { passive: false });
    window.addEventListener("hashchange", onHash);
    resize();
    return () => {
      closed = true;
      ws?.close();
      clearTimeout(viewTimer);
      ro.disconnect();
      canvas.removeEventListener("wheel", onWheel);
      window.removeEventListener("hashchange", onHash);
    };
  });
</script>

<canvas
  bind:this={canvas}
  onpointerdown={onPointerDown}
  onpointermove={onPointerMove}
  onpointerup={onPointerUp}
  onpointercancel={onPointerUp}
></canvas>

<div class="hud">
  <div>{live ? "● live" : "○ reconnecting"}</div>
  <div>zoom {hud.zoom.toFixed(2)} &middot; level {Math.round(hud.zoom)}</div>
  <div>re {hud.re.toPrecision(15)}</div>
  <div>im {hud.im.toPrecision(15)}</div>
  <div>tiles {hud.ready}/{hud.total}</div>
  <div>last fill {fillMs ?? "…"} ms</div>
  <label><input type="checkbox" checked={showGrid} onchange={onGridToggle} /> tile grid</label>
</div>

<style>
  canvas {
    position: fixed;
    inset: 0;
    width: 100%;
    height: 100%;
    display: block;
    cursor: grab;
    touch-action: none;
  }
  .hud {
    position: fixed;
    top: 12px;
    left: 12px;
    padding: 8px 12px;
    background: rgba(0, 0, 0, 0.6);
    color: #eee;
    font: 12px/1.5 ui-monospace, monospace;
    border-radius: 6px;
  }
</style>
