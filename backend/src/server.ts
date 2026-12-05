import Fastify from "fastify";
import { Pool } from "pg";
import { Redis } from "ioredis";
import { randomUUID } from "node:crypto";
import type { Readable } from "node:stream";
import { S3Client, CreateBucketCommand, GetObjectCommand } from "@aws-sdk/client-s3";
import type { Task } from "./generated/Task";

const env = process.env;

const pool = new Pool({
    connectionString: env.DATABASE_URL ?? "postgres://render:render@127.0.0.1:5432/render",
});
const redis = new Redis(env.REDIS_URL ?? "redis://127.0.0.1:6379");
const s3 = new S3Client({
    endpoint: env.S3_ENDPOINT ?? "http://127.0.0.1:9000",
    region: "us-east-1",
    forcePathStyle: true,
    credentials: {
        accessKeyId: env.S3_ACCESS_KEY ?? "rustfsadmin",
        secretAccessKey: env.S3_SECRET_KEY ?? "rustfsadmin",
    },
});

// Create the schema and buckets on startup. Fine for now.
async function init() {
    await pool.query(`
    CREATE TABLE IF NOT EXISTS jobs (
      id         TEXT PRIMARY KEY,
      width      INTEGER NOT NULL,
      height     INTEGER NOT NULL,
      tile_size  INTEGER NOT NULL,
      total      INTEGER NOT NULL,
      done       INTEGER NOT NULL DEFAULT 0,
      status     TEXT NOT NULL DEFAULT 'running',
      created_at TIMESTAMPTZ NOT NULL DEFAULT now()
    )`);

    await pool.query(`
    CREATE TABLE IF NOT EXISTS tiles_done (
      job_id TEXT    NOT NULL,
      x      INTEGER NOT NULL,
      y      INTEGER NOT NULL,
      PRIMARY KEY (job_id, x, y)
    )`);

    for (const Bucket of ["tiles", "results"]) {
        try {
            await s3.send(new CreateBucketCommand({ Bucket }));
        } catch (e: any) {
            if (!["BucketAlreadyOwnedByYou", "BucketAlreadyExists"].includes(e.name)) throw e;
        }
    }
}

async function main() {
    await init();
    const app = Fastify({ logger: true });

    app.post("/jobs", async (req, reply) => {
        const body = (req.body ?? {}) as Partial<{ width: number; height: number; size: number }>;
        const width = body.width ?? 1280;
        const height = body.height ?? 720;
        const size = body.size ?? 64;

        const valid =
            [width, height, size].every(Number.isInteger) &&
            width >= 64 && width <= 16384 &&
            height >= 64 && height <= 16384 &&
            size >= 16 && size <= 512;
        if (!valid) return reply.code(400).send({ error: "width/height 64-16384, size 16-512, integers" });

        const cols = Math.ceil(width / size);
        const rows = Math.ceil(height / size);
        const total = cols * rows;
        if (total > 20000) return reply.code(400).send({ error: "too many tiles (max 20000)" });

        const jobId = randomUUID();

        // The row must exist BEFORE any task does, or a fast worker would find nothing to update.
        await pool.query(
            "INSERT INTO jobs (id, width, height, tile_size, total) VALUES ($1, $2, $3, $4, $5)",
            [jobId, width, height, size, total],
        );

        const pipeline = redis.pipeline();
        for (let tileY = 0; tileY < rows; tileY++) {
            for (let tileX = 0; tileX < cols; tileX++) {
                const task: Task = { jobId, tileX, tileY, size, width, height, seed: 0 };
                pipeline.xadd("tiles", "*", "task", JSON.stringify(task));
            }
        }
        await pipeline.exec();

        return reply.code(201).send({ id: jobId, total });
    });

    app.get<{ Params: { id: string } }>("/jobs/:id", async (req, reply) => {
        const { rows } = await pool.query(
            "SELECT id, status, done, total, width, height, tile_size, created_at FROM jobs WHERE id = $1",
            [req.params.id],
        );
        if (rows.length === 0) return reply.code(404).send({ error: "no such job" });
        const j = rows[0];
        return { ...j, progress: j.done / j.total };
    });

    app.get<{ Params: { id: string } }>("/jobs/:id/result", async (req, reply) => {
        const { rows } = await pool.query("SELECT status FROM jobs WHERE id = $1", [req.params.id]);
        if (rows.length === 0) return reply.code(404).send({ error: "no such job" });
        if (rows[0].status !== "complete") {
            return reply.code(409).send({ error: `job is ${rows[0].status}, not complete` });
        }
        const obj = await s3.send(new GetObjectCommand({ Bucket: "results", Key: `${req.params.id}.png` }));
        reply.type("image/png");
        return reply.send(obj.Body as Readable);
    });

    await app.listen({ port: 3000, host: "0.0.0.0" });
}

main().catch((e) => {
    console.error(e);
    process.exit(1);
});
