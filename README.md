# renderfarm

A distributed, deep-zoom **Mandelbrot tile server**. Drag and zoom around an endless fractal while
Rust workers render only the tiles you actually look at, on demand.

<p align="center">
  <img src="as/farm.gif" width="600" alt="renderfarm demo">
</p>

```text
        browser (Svelte + canvas)
                │  viewport over WebSocket        ▲  PNG tiles over HTTP
                ▼                                 │
        ┌──────────────────────────────┐          │
        │ stream (Fastify + ws)        │──────────┘
        │  • viewport → tile requests  │
        │  • cache-miss detection      │
        │  • in-flight de-duplication  │
        │  • tile_ready fan-out        │
        └───────┬──────────────┬───────┘
       XADD hot │              │ S3 GET/PUT
                ▼              ▼
        ┌──────────────┐   ┌────────────────┐
        │ Redis Streams│   │ RustFS (S3)    │
        │  hot + cold  │   │ tiles/z/x/y.png│
        └──────┬───────┘   └────────────────┘
               │ XREADGROUP / XAUTOCLAIM
               ▼
        ┌──────────────────────────────┐
        │ N × Rust workers             │
        │  render → PNG → upload → SADD│
        └──────────────────────────────┘
```

## What's inside

| Path      | What it is | Stack |
|-----------|------------|-------|
| `worker/` | Renders tiles, uploads them to S3, reclaims abandoned tasks | Rust, `aws-sdk-s3`, `redis`, `rayon` |
| `stream/` | HTTP tile API + WebSocket viewport gateway | Node, TypeScript, Fastify, `ws`, `ioredis` |
| `browser/` | Pan/zoom viewer that requests tiles over WebSocket | Svelte 5, Vite, canvas |
| `chart/`   | Helm chart: StatefulSets, Deployments, probes, PVCs | Kubernetes |
| `scripts/` | `kind-deploy.sh`: build → `kind load` → `helm upgrade --install` | kind, Helm |
| `Makefile` | Shortcuts for deploying and managing the Helm release (`make help`) | make, Helm, kubectl |
| `data/`    | Scratch space for local tiles | — |

Tiles are addressed Google-Maps style: level `z` is a `2^z × 2^z` grid of 256 px tiles, `z` from 0 to
40. Level `z` has `2^(z+8)` pixels across, so the whole complex plane
`[-2.5, 1.0] × [-1.75, 1.75]` is a single square. Every pixel is colored from global coordinates, so
neighbouring tiles always line up with no seams.

## Quick start (Docker Compose)

Requires Docker with Compose. Nothing else, and no `.env` is needed — credentials default to
`rustfsadmin`/`rustfsadmin`. With 5 workers it renders comfortably on a laptop.

```bash
docker compose up --build
```

| URL | |
|---|---|
| http://localhost:8080 | the viewer |
| http://localhost:9001 | RustFS console |
| http://localhost:3000/healthz | backend health |

The first view starts rendering immediately: coarse ancestor tiles first, then the visible tiles
outward from the viewport center, then a one-tile prefetch ring around the view.

## Local development

Run the infrastructure in containers, the code on the host:

```bash
docker compose up redis rustfs
```

Then in separate terminals:

```bash
# 1. backend
cd stream
pnpm install
pnpm start                    # http://localhost:3000

# 2. one or more workers
cd worker
cargo run --release --bin worker
# or several at once:
./run-workers.sh 4

# 3. viewer (proxies /tiles and /ws to :3000)
cd browser
pnpm install
pnpm dev                      # http://localhost:5173
```

If you change the message types in `worker/src/task.rs`, regenerate the TypeScript:

```bash
cd stream && pnpm gen:types   # cargo test in ../worker, via ts-rs
```

There is also a standalone renderer for checking the math without any infrastructure — it renders a
whole level and stitches it into `out.png`:

```bash
cd worker && cargo run --release --bin local 2
```

## HTTP API

### `GET /tiles/:z/:x/:y`

Returns `image/png` on a cache hit (`Cache-Control: public, max-age=3600`).

On a miss it returns **`202 Accepted`** with `Retry-After: 1` and asks the queue for a render. This
endpoint exists so `curl` and scripts work without a WebSocket; the viewer never polls.

`400` if the address is not a valid tile (`z` 0–40, `x`/`y` below `2^z`).

### `GET /stats`

`{ connections, waitingTiles }` — live gateway counters.

### `GET /healthz`

Pings Redis; used as the container health check.

### `WS /ws`

The client reports what it can see, the server tells it what has finished.

```jsonc
// client → server
{ "t": "view", "z": 5, "x0": 14, "x1": 17, "y0": 14, "y1": 17 }

// server → client
{ "t": "ready", "tiles": ["5/14/14", "5/15/14", "4/7/7"] }
```

"Ready" only means *fetch it* — bytes always travel over plain HTTP so responses stay cacheable.
Limits: at most 400 tiles per view, 20 views/s per connection. Messages are batched in a 30 ms
window; a client more than 1 MB behind is dropped rather than buffered forever.

## How it stays correct

These are the interesting parts, all in `stream/src/server.ts` and `worker/src/bin/worker.rs`:

- **Priority lanes.** `tiles:hot` is for tiles on screen and their coarse ancestors; `tiles:cold` is
  for the prefetch ring. Workers block on both streams at once and always serve hot first.
- **In-flight de-duplication.** A request claims `inflight:{lane}:{z}:{x}:{y}` with `SET NX EX 30`.
  A hundred viewers on the same tile enqueue exactly one render.
- **Idempotency.** A tile's bytes depend only on `(z, x, y, seed)`, and the S3 key is
  `{z}/{x}/{y}.png`. Re-rendering is always safe.
- **The index is `have:{z}`**, a Redis set of `x:y`. Workers `SADD` *before* publishing `ready`, so
  anyone who hears the announcement can trust the index. If S3 and the index disagree, the HTTP
  endpoint treats S3 as the source of truth and repairs the index.
- **Leases and reclaim.** A worker that dies mid-task leaves a pending entry. Others pick it up with
  `XAUTOCLAIM` after `LEASE_MS` (30 s default).
- **Poison pills.** After 3 deliveries the task is moved to `tiles:dead` with a reason instead of
  blocking the lane forever.
- **Don't compute what nobody sees.** A task that waited longer than `HOT_TTL_MS` (20 s) or
  `COLD_TTL_MS` (5 s) in the queue is dropped instead of rendered. Reclaimed tasks are exempt: their
  age includes crash recovery, not neglect.
- **Connection hygiene.** Heartbeats cull dead sockets, and a 3 s refresh loop re-delivers tiles
  whose `ready` message was missed and re-requests work that may have been dropped.

## Tests and chaos

With the stack running:

```bash
# Five viewers, same viewport: one render per tile, everyone gets the same tiles
cd stream && node_modules/.bin/tsx src/wsprobe.ts 5

# Randomly kill -9 workers during a job and verify the image still matches a calm run
cd worker && ./chaos.sh 4
```

`SLOW_MS=200` slows every render so the chaos script has a window to kill things; `seed: 999` is a
poison-pill hook that always fails, to exercise the dead-letter path.

## Kubernetes (kind + Helm)

The chart lives in `chart/`. Two values files ship with it:

| File | Browser exposed via | Use for |
|---|---|---|
| `chart/values.yaml` | NodePort `30080`, no Ingress | a standalone kind cluster of your own |
| `chart/values-dev.yaml` | Ingress at `http://farm.localhost` | the shared dev cluster (kind cluster `dev`, ingress-nginx already installed) |

### Deploy

The simplest route is the Makefile, which targets the shared dev cluster by default
(`CLUSTER=dev`, `NAMESPACE=farm`, `-f chart/values-dev.yaml`):

```bash
make up          # load the newest images into kind, then helm upgrade --install
make status      # release + pods
```

`make up` finds the newest timestamp-tagged `renderfarm/worker` image in local Docker and deploys that
tag. Run `make tag` to see which one it will pick, or pass one explicitly with `make up TAG=<tag>`.
Run `make help` for the rest (logs, pause, teardown).

Without make, the build-and-deploy script does the same job, including the image build:

```bash
CLUSTER=dev NAMESPACE=farm ./scripts/kind-deploy.sh
```

The script tags each image with a fresh timestamp (Kubernetes can't tell a rebuilt `:dev` image
apart), loads it into kind, and runs `helm upgrade --install renderfarm ./chart --wait` with that
tag. The chart's own default is `imageTag: dev`, so if you call Helm directly you must pass the tag:

```bash
helm upgrade --install renderfarm ./chart \
  --namespace farm --create-namespace \
  -f chart/values-dev.yaml \
  --set imageTag=<tag>
```

Otherwise the pods sit in `ErrImagePull`, because `renderfarm/*:dev` exists nowhere. The images are
only ever loaded into the nodes, never pulled from a registry (`imagePullPolicy: IfNotPresent`).

Then:

```bash
kubectl -n farm get pods
open http://farm.localhost                        # via ingress-nginx on the dev cluster
```

On a standalone cluster created with `kind create cluster --config kind-cluster.yaml`, deploy with
the base `values.yaml` instead (drop the `-f chart/values-dev.yaml`) and open
`http://localhost:8080`, which is host port 8080 → NodePort 30080.

Redis and RustFS run as StatefulSets with PVCs; `stream`, `worker`, and `browser` are Deployments.
Init containers stand in for Compose's `depends_on`, so `stream` and `worker` show `Init:0/1` until
Redis and RustFS answer. The init containers use `busybox:1.37`, which kind must be able to pull (or
have loaded). A config checksum annotation on `stream` and `worker` makes changing the `config` or
`s3` values roll those pods. Scale workers during a render to watch it speed up:

```bash
kubectl -n farm scale deploy/worker --replicas=10
```

### Tear down

```bash
make down        # helm uninstall renderfarm -n farm
```

Uninstalling keeps the Redis and RustFS PVCs, so stored tiles survive a reinstall. To wipe them too:

```bash
make clean       # uninstall + delete all PVCs in the namespace
```

Only delete the cluster itself if it is yours alone. On the shared `dev` cluster, `make down` is
enough; `kind delete cluster --name dev` would destroy everyone else's workloads too. For a
standalone cluster, `kind delete cluster --name <cluster>` removes everything.

## Configuration

All settings are optional; every default works out of the box.

| Variable | Default | Used by | Meaning |
|---|---|---|---|
| `REDIS_URL` | `redis://127.0.0.1:6379` | stream, worker | Redis connection |
| `S3_ENDPOINT` | `http://127.0.0.1:9000` | stream, worker | S3-compatible endpoint (path-style) |
| `S3_ACCESS_KEY` / `S3_SECRET_KEY` | `rustfsadmin` | stream, worker | Credentials |
| `LEASE_MS` | `30000` | worker | How long before a pending task is reclaimed |
| `HOT_TTL_MS` | `20000` | worker | Max queue wait for an on-screen tile |
| `COLD_TTL_MS` | `5000` | worker | Max queue wait for a prefetch tile |
| `WORKER_NAME` | hostname / pid | worker | Identity in logs and Redis |
| `SLOW_MS` | `0` | worker | Artificial render delay, for chaos testing |

Copy `.env.example` to `.env` to override the Compose defaults. Note that `.env` is git-ignored, as
are rendered tiles and `plan.md`.

## Status and roadmap

Working today: on-demand tile rendering, viewport gateway with priority and de-duplication, crash
recovery with leases and a dead letter stream, Compose deployment, and a kind + Helm deployment.

Planned, in rough order (see `plan.md` for the full learning plan): Postgres-backed job history,
Prometheus/Grafana metrics, ClickHouse render analytics, KEDA autoscaling, and perturbation-theory
deep zoom to push well past the `f64` precision limit at `z = 40`.
