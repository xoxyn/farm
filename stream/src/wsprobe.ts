import { WebSocket } from "ws";

const N = Number(process.argv[2] ?? 5);
const WS_URL = process.env.WS_URL ?? "ws://localhost:3000/ws";
// 4x4 visible tiles at level 5, near the middle of the map
const view = { t: "view", z: 5, x0: 14, x1: 17, y0: 14, y1: 17 };

const start = Date.now();
const got: Set<string>[] = [];
const lastAt: number[] = [];

for (let i = 0; i < N; i++) {
  const seen = new Set<string>();
  got.push(seen);
  lastAt.push(0);
  const ws = new WebSocket(WS_URL);
  ws.on("open", () => ws.send(JSON.stringify(view)));
  ws.on("message", (data) => {
    const msg = JSON.parse(data.toString());
    if (msg.t !== "ready") return;
    for (const k of msg.tiles as string[]) seen.add(k);
    lastAt[i] = Date.now() - start;
  });
}

setTimeout(() => {
  const sizes = got.map((s) => s.size);
  const identical = got.every((s) => s.size === got[0].size && [...s].every((k) => got[0].has(k)));
  console.log(`connections: ${N}`);
  console.log(`tiles received per connection: min ${Math.min(...sizes)}, max ${Math.max(...sizes)}`);
  console.log(`every connection got the same tiles: ${identical}`);
  console.log(`time of last tile (ms): min ${Math.min(...lastAt)}, max ${Math.max(...lastAt)}`);
  process.exit(0);
}, 15000);
