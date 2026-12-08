import Fastify from "fastify";
import { Redis } from "ioredis";
import { WebSocketServer, WebSocket } from "ws";
import type { Readable } from "node:stream";
import { S3Client, CreateBucketCommand, GetObjectCommand } from "@aws-sdk/client-s3";
import type { Task } from "./generated/Task";

// ---- tuning knobs ----------------------------------------------------------
const MAX_Z = 40;               // must match the worker
const MAX_VIEW_TILES = 400;     // largest viewport we accept
const ANCESTOR_LEVELS = 3;      // coarser levels pushed with the viewport (must match the web app)
const INFLIGHT_TTL_S = 30;      // how long "already requested" is remembered
const REFRESH_MS = 3000;        // how often we re-check what clients still wait for
const FLUSH_MS = 30;            // batching window for outgoing messages
const MAX_BUFFERED = 1_000_000; // drop a client this many bytes behind
const MAX_VIEWS_PER_SEC = 20;
const HEARTBEAT_MS = 30_000;

type Tile = { z: number; x: number; y: number };
type View = { z: number; x0: number; x1: number; y0: number; y1: number };
type Lane = "hot" | "cold";

const keyOf = (t: Tile) => `${t.z}/${t.x}/${t.y}`;
const parseKey = (k: string): Tile => {
    const [z, x, y] = k.split("/").map(Number);
    return { z, x, y };
};

const env = process.env;
const redisUrl = env.REDIS_URL ?? "redis://127.0.0.1:6379";
const redis = new Redis(redisUrl);
const sub = new Redis(redisUrl); // a connection in subscribe mode can't run other commands
const s3 = new S3Client({
    endpoint: env.S3_ENDPOINT ?? "http://127.0.0.1:9000",
    region: "us-east-1",
    forcePathStyle: true,
    credentials: {
        accessKeyId: env.S3_ACCESS_KEY ?? "rustfsadmin",
        secretAccessKey: env.S3_SECRET_KEY ?? "rustfsadmin",
    },
});

// ---- Redis helpers ----------------------------------------------------------

/** For each tile: does the existence index say it has been rendered? One round trip. */
async function haveMany(tiles: Tile[]): Promise<boolean[]> {
    const byLevel = new Map<number, number[]>(); // level -> positions in `tiles`
    tiles.forEach((t, i) => {
        const list = byLevel.get(t.z) ?? [];
        list.push(i);
        byLevel.set(t.z, list);
    });
    const levels = [...byLevel.keys()];
    const p = redis.pipeline();
    for (const z of levels) {
        p.call("SMISMEMBER", `have:${z}`, ...byLevel.get(z)!.map((i) => `${tiles[i].x}:${tiles[i].y}`));
    }
    const res = await p.exec();
    const out = new Array<boolean>(tiles.length).fill(false);
    levels.forEach((z, li) => {
        const flags = (res?.[li]?.[1] ?? []) as number[];
        byLevel.get(z)!.forEach((ti, j) => {
            out[ti] = flags[j] === 1;
        });
    });
    return out;
}

/**
 * Ask for tiles to be rendered, once each. The "inflight" key is a claim ticket:
 * only the first requester per lane enqueues a task. Tiles are enqueued in the order given.
 */
async function requestRenders(tiles: Tile[], lane: Lane): Promise<void> {
    if (tiles.length === 0) return;
    const claim = redis.pipeline();
    for (const t of tiles) claim.set(`inflight:${lane}:${keyOf(t)}`.replaceAll("/", ":"), "1", "EX", INFLIGHT_TTL_S, "NX");
    const results = await claim.exec();
    const add = redis.pipeline();
    let n = 0;
    tiles.forEach((t, i) => {
        if (results?.[i]?.[1] === "OK") {
            const task: Task = { z: t.z, x: t.x, y: t.y, seed: 0 };
            add.xadd(`tiles:${lane}`, "*", "task", JSON.stringify(task));
            n++;
        }
    });
    if (n > 0) await add.exec();
}

// ---- connections and who is waiting for what ---------------------------------

interface Conn {
    ws: WebSocket;
    view?: View;
    missing: Set<string>; // tiles this client is still waiting for
    outbox: string[]; // "ready" keys waiting to be flushed
    timer?: NodeJS.Timeout;
    views: number; // view messages this second (rate limit)
    alive: boolean; // heartbeat
}

const conns = new Set<Conn>();
const waiting = new Map<string, Set<Conn>>(); // tile key -> connections waiting for it

function wait(conn: Conn, key: string) {
    conn.missing.add(key);
    let set = waiting.get(key);
    if (!set) waiting.set(key, (set = new Set()));
    set.add(conn);
}

function unwait(conn: Conn, key: string) {
    conn.missing.delete(key);
    const set = waiting.get(key);
    if (set) {
        set.delete(conn);
        if (set.size === 0) waiting.delete(key);
    }
}

/** Queue "ready" keys for a client. Messages are batched so a burst is one frame, not fifty. */
function send(conn: Conn, keys: string[]) {
    conn.outbox.push(...keys);
    if (!conn.timer) conn.timer = setTimeout(() => flush(conn), FLUSH_MS);
}

function flush(conn: Conn) {
    conn.timer = undefined;
    const keys = conn.outbox;
    conn.outbox = [];
    if (conn.ws.readyState !== WebSocket.OPEN || keys.length === 0) return;
    // Backpressure: a client that can't keep up must not make us hold memory forever.
    if (conn.ws.bufferedAmount > MAX_BUFFERED) {
        conn.ws.terminate();
        return;
    }
    conn.ws.send(JSON.stringify({ t: "ready", tiles: keys }));
}

/** A tile just became available: tell everyone who was waiting for it. */
function deliver(key: string) {
    const set = waiting.get(key);
    if (!set) return;
    waiting.delete(key);
    for (const conn of set) {
        conn.missing.delete(key);
        send(conn, [key]);
    }
}

// ---- viewport geometry ---------------------------------------------------------

function parseView(raw: any): View | null {
    if (!raw || raw.t !== "view") return null;
    const { z, x0, x1, y0, y1 } = raw;
    if (![z, x0, x1, y0, y1].every(Number.isInteger)) return null;
    if (z < 0 || z > MAX_Z) return null;
    const n = 2 ** z;
    if (x0 < 0 || y0 < 0 || x1 >= n || y1 >= n || x0 > x1 || y0 > y1) return null;
    if ((x1 - x0 + 1) * (y1 - y0 + 1) > MAX_VIEW_TILES) return null;
    return { z, x0, x1, y0, y1 };
}

/** Visible tiles, nearest the center first. */
function visible(v: View): Tile[] {
    const cx = (v.x0 + v.x1) / 2;
    const cy = (v.y0 + v.y1) / 2;
    const out: (Tile & { d: number })[] = [];
    for (let y = v.y0; y <= v.y1; y++)
        for (let x = v.x0; x <= v.x1; x++) out.push({ z: v.z, x, y, d: (x - cx) ** 2 + (y - cy) ** 2 });
    return out.sort((a, b) => a.d - b.d);
}

/** Coarser tiles covering the viewport, coarsest first. They give a blurry preview almost instantly. */
function ancestors(v: View): Tile[] {
    const out: Tile[] = [];
    for (let k = Math.min(ANCESTOR_LEVELS, v.z); k >= 1; k--) {
        const f = 2 ** k;
        for (let y = Math.floor(v.y0 / f); y <= Math.floor(v.y1 / f); y++)
            for (let x = Math.floor(v.x0 / f); x <= Math.floor(v.x1 / f); x++) out.push({ z: v.z - k, x, y });
    }
    return out;
}

/** A one-tile ring just outside the viewport: where the user is likely to pan next. */
function prefetch(v: View): Tile[] {
    const n = 2 ** v.z;
    const out: Tile[] = [];
    for (let y = Math.max(0, v.y0 - 1); y <= Math.min(n - 1, v.y1 + 1); y++)
        for (let x = Math.max(0, v.x0 - 1); x <= Math.min(n - 1, v.x1 + 1); x++)
            if (x < v.x0 || x > v.x1 || y < v.y0 || y > v.y1) out.push({ z: v.z, x, y });
    return out;
}

// ---- the heart of it: a client reports what it is looking at -------------------

async function onView(conn: Conn, v: View) {
    const wanted = [...ancestors(v), ...visible(v)]; // the order here IS the priority
    const wantedKeys = new Set(wanted.map(keyOf));

    // 1. Stop waiting for tiles the client has moved away from.
    for (const k of conn.missing) if (!wantedKeys.has(k)) unwait(conn, k);

    // 2. Register interest BEFORE checking the index, so a tile finishing in between
    //    can't slip past us.
    for (const t of wanted) wait(conn, keyOf(t));

    // 3. Tell the client what already exists.
    const have = await haveMany(wanted);
    const ready: string[] = [];
    const missing: Tile[] = [];
    wanted.forEach((t, i) => {
        if (have[i]) ready.push(keyOf(t));
        else missing.push(t);
    });
    for (const k of ready) unwait(conn, k);
    if (ready.length) send(conn, ready);

    // 4. The client may have moved on while we were awaiting. Don't queue work for a stale view.
    if (conn.view !== v) return;
    await requestRenders(missing, "hot");

    // 5. Prefetch the ring around the viewport, at low priority.
    const ring = prefetch(v);
    const haveRing = await haveMany(ring);
    await requestRenders(ring.filter((_, i) => !haveRing[i]), "cold");
}

// ---- server ---------------------------------------------------------------------

async function main() {
    try {
        await s3.send(new CreateBucketCommand({ Bucket: "tiles" }));
    } catch (e: any) {
        if (!["BucketAlreadyOwnedByYou", "BucketAlreadyExists"].includes(e.name)) throw e;
    }

    const app = Fastify({ logger: true });

    // Plain HTTP stays the way tile bytes travel: cacheable, CDN-friendly.
    app.get<{ Params: { z: string; x: string; y: string } }>("/tiles/:z/:x/:y", async (req, reply) => {
        const { z: zs, x: xs, y: ys } = req.params;
        if (![zs, xs, ys].every((s) => /^\d{1,15}$/.test(s))) {
            return reply.code(400).send({ error: "tile address must be non-negative integers" });
        }
        const z = Number(zs), x = Number(xs), y = Number(ys);
        const n = 2 ** z;
        if (z > MAX_Z || x >= n || y >= n) {
            return reply.code(400).send({ error: `out of range: z 0-${MAX_Z}, x and y below 2^z` });
        }

        try {
            const obj = await s3.send(new GetObjectCommand({ Bucket: "tiles", Key: `${z}/${x}/${y}.png` }));
            reply.header("Cache-Control", "public, max-age=3600");
            reply.type("image/png");
            return reply.send(obj.Body as Readable);
        } catch (e: any) {
            if (e.name !== "NoSuchKey" && e.$metadata?.httpStatusCode !== 404) throw e;
        }

        // Storage is the source of truth. If the index claimed this tile existed, fix the
        // index, or workers would skip the render forever.
        await redis.srem(`have:${z}`, `${x}:${y}`);
        await requestRenders([{ z, x, y }], "hot"); // fallback for curl and scripts
        reply.header("Retry-After", "1");
        reply.header("Cache-Control", "no-store");
        return reply.code(202).send({ status: "rendering" });
    });

    app.get("/stats", async () => ({ connections: conns.size, waitingTiles: waiting.size }));
    app.get("/healthz", async () => {
        await redis.ping();
        return { ok: true };
    });

    const wss = new WebSocketServer({ server: app.server, path: "/ws", maxPayload: 4096 });

    wss.on("connection", (ws) => {
        const conn: Conn = { ws, missing: new Set(), outbox: [], views: 0, alive: true };
        conns.add(conn);

        ws.on("pong", () => (conn.alive = true));
        ws.on("error", () => ws.terminate());
        ws.on("message", (data) => {
            if (++conn.views > MAX_VIEWS_PER_SEC) return; // ignore floods
            let msg: unknown;
            try {
                msg = JSON.parse(data.toString());
            } catch {
                return;
            }
            const v = parseView(msg);
            if (!v) return;
            conn.view = v;
            onView(conn, v).catch((err) => app.log.error(err));
        });
        ws.on("close", () => {
            for (const k of [...conn.missing]) unwait(conn, k);
            if (conn.timer) clearTimeout(conn.timer);
            conns.delete(conn);
        });
    });

    // Workers announce finished tiles here.
    await sub.subscribe("ready");
    sub.on("message", (_channel, key) => deliver(key));

    // Reset per-second rate limits.
    setInterval(() => conns.forEach((c) => (c.views = 0)), 1000);

    // Heartbeat: a client that vanished without closing (wifi died, laptop slept) would
    // otherwise sit in memory forever.
    setInterval(() => {
        for (const c of conns) {
            if (!c.alive) {
                c.ws.terminate();
                continue;
            }
            c.alive = false;
            c.ws.ping();
        }
    }, HEARTBEAT_MS);

    // Interest refresh: for everything clients still wait for, (a) deliver tiles whose
    // "ready" message we missed, and (b) re-request tiles whose task may have been dropped.
    setInterval(async () => {
        try {
            const keys = [...waiting.keys()].slice(0, 2000);
            if (keys.length === 0) return;
            const tiles = keys.map(parseKey);
            const have = await haveMany(tiles);
            const missing: Tile[] = [];
            tiles.forEach((t, i) => (have[i] ? deliver(keys[i]) : missing.push(t)));
            await requestRenders(missing, "hot");
        } catch (err) {
            app.log.error(err);
        }
    }, REFRESH_MS);

    await app.listen({ port: 3000, host: "0.0.0.0" });
}

main().catch((e) => {
    console.error(e);
    process.exit(1);
});
