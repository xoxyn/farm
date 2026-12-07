import Fastify from "fastify";
import { Redis } from "ioredis";
import type { Readable } from "node:stream";
import { S3Client, CreateBucketCommand, GetObjectCommand } from "@aws-sdk/client-s3";
import type { Task } from "./generated/Task";

const MAX_Z = 40; // must match the worker

const env = process.env;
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

async function init() {
  try {
    await s3.send(new CreateBucketCommand({ Bucket: "tiles" }));
  } catch (e: any) {
    if (!["BucketAlreadyOwnedByYou", "BucketAlreadyExists"].includes(e.name)) throw e;
  }
}

async function main() {
  await init();
  const app = Fastify({ logger: true });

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

    // Hit: the tile already exists.
    try {
      const obj = await s3.send(new GetObjectCommand({ Bucket: "tiles", Key: `${z}/${x}/${y}.png` }));
      reply.header("Cache-Control", "public, max-age=3600"); // tiles never change; could be "immutable" in production
      reply.type("image/png");
      return reply.send(obj.Body as Readable);
    } catch (e: any) {
      if (e.name !== "NoSuchKey" && e.$metadata?.httpStatusCode !== 404) throw e;
    }

    // Miss: ask for a render, but only once per tile per minute.
    const first = await redis.set(`inflight:${z}:${x}:${y}`, "1", "EX", 60, "NX");
    if (first === "OK") {
      const task: Task = { z, x, y, seed: 0 };
      await redis.xadd("tiles", "*", "task", JSON.stringify(task));
    }
    reply.header("Retry-After", "1");
    reply.header("Cache-Control", "no-store");
    return reply.code(202).send({ status: "rendering" });
  });

  await app.listen({ port: 3000, host: "0.0.0.0" });
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
