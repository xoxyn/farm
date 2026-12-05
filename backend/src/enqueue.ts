import { Redis } from "ioredis";
import { randomUUID } from "node:crypto";
import type { Task } from "./generated/Task";

async function main() {
  const width = Number(process.argv[2] ?? 1280);
  const height = Number(process.argv[3] ?? 720);
  const size = Number(process.argv[4] ?? 64);

  const redis = new Redis(process.env.REDIS_URL ?? "redis://127.0.0.1:6379");

  const jobId = randomUUID();
  const cols = Math.ceil(width / size);
  const rows = Math.ceil(height / size);
  const total = cols * rows;

  // Job metadata, which we'll use for progress tracking in Phase 3.
  await redis.hset(`job:${jobId}`, { width, height, size, total, createdAt: Date.now() });

  // A pipeline sends all the commands in one network round trip.
  const pipeline = redis.pipeline();
  for (let tileY = 0; tileY < rows; tileY++) {
    for (let tileX = 0; tileX < cols; tileX++) {
      const task: Task = { jobId, tileX, tileY, size, width, height, seed: 0 };
      pipeline.xadd("tiles", "*", "task", JSON.stringify(task));
    }
  }
  await pipeline.exec();

  console.log(`job ${jobId}: enqueued ${total} tiles (${cols}x${rows})`);
  await redis.quit();
}

main();
