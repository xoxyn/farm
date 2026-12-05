use image::{imageops, RgbaImage};
use postgres::{Client as Pg, NoTls};
use redis::streams::{StreamAutoClaimReply, StreamId, StreamReadReply};
use std::{thread, time::{Duration, Instant}};
use worker::{
    mandelbrot,
    storage::{self, Store},
    task::Task,
    tile::{tiles, Tile},
};

type BoxErr = Box<dyn std::error::Error>;

const STREAM: &str = "tiles";
const GROUP: &str = "workers";
const DEAD: &str = "tiles:dead";
const MAX_DELIVERIES: i64 = 3; // a task gets at most 3 attempts

struct Ctx {
    con: redis::Connection,
    pg: Pg,
    store: Store,
    name: String,
    slow_ms: u64,
}

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key).ok().and_then(|s| s.parse().ok()).unwrap_or(default)
}

fn main() -> Result<(), BoxErr> {
    let redis_url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".into());
    let db_url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://render:render@127.0.0.1:5432/render".into());
    let name = std::env::var("WORKER_NAME")
        .unwrap_or_else(|_| format!("worker-{}", std::process::id()));
    let slow_ms = env_u64("SLOW_MS", 0);
    let lease_ms = env_u64("LEASE_MS", 30_000);

    let client = redis::Client::open(redis_url)?;
    let mut ctx = Ctx {
        con: client.get_connection()?,
        pg: Pg::connect(&db_url, NoTls)?,
        store: Store::from_env()?,
        name: name.clone(),
        slow_ms,
    };

    let created: redis::RedisResult<()> = redis::cmd("XGROUP")
        .arg("CREATE").arg(STREAM).arg(GROUP).arg("0").arg("MKSTREAM")
        .query(&mut ctx.con);
    if let Err(e) = created {
        if e.code() != Some("BUSYGROUP") {
            return Err(e.into());
        }
    }

    println!("{name} ready (lease {lease_ms}ms)");

    loop {
        // 1. First, take over any task whose lease has expired.
        let claimed: StreamAutoClaimReply = redis::cmd("XAUTOCLAIM")
            .arg(STREAM).arg(GROUP).arg(&name)
            .arg(lease_ms).arg("0-0").arg("COUNT").arg(1)
            .query(&mut ctx.con)?;

        if let Some(entry) = claimed.claimed.into_iter().next() {
            println!("{name}: reclaimed {}", entry.id);
            handle_entry(&entry, true, &mut ctx)?;
            continue; // there may be more expired tasks
        }

        // 2. Otherwise wait for new work.
        let reply: Option<StreamReadReply> = redis::cmd("XREADGROUP")
            .arg("GROUP").arg(GROUP).arg(&name)
            .arg("COUNT").arg(1)
            .arg("BLOCK").arg(2000)
            .arg("STREAMS").arg(STREAM).arg(">")
            .query(&mut ctx.con)?;

        let Some(reply) = reply else { continue };
        for key in reply.keys {
            for entry in key.ids {
                handle_entry(&entry, false, &mut ctx)?;
            }
        }
    }
}

fn handle_entry(entry: &StreamId, reclaimed: bool, ctx: &mut Ctx) -> Result<(), BoxErr> {
    let raw: Option<String> = entry.get("task");
    let Some(raw) = raw else {
        return dead_letter(ctx, entry, "", "missing task field");
    };

    // A reclaimed task has been delivered before. Check how many times.
    if reclaimed {
        let deliveries = delivery_count(&mut ctx.con, &entry.id)?;
        if deliveries > MAX_DELIVERIES {
            return dead_letter(ctx, entry, &raw, &format!("gave up after {} deliveries", deliveries - 1));
        }
    }

    let task: Task = match serde_json::from_str(&raw) {
        Ok(t) => t,
        Err(e) => return dead_letter(ctx, entry, &raw, &format!("unparseable: {e}")),
    };

    match process(&task, ctx) {
        Ok(()) => ack(&mut ctx.con, &entry.id),
        Err(e) => {
            // Not acked. The lease will expire, and someone will reclaim it.
            eprintln!("{}: task {} failed: {e}", ctx.name, entry.id);
            Ok(())
        }
    }
}

fn ack(con: &mut redis::Connection, id: &str) -> Result<(), BoxErr> {
    let _: i64 = redis::cmd("XACK").arg(STREAM).arg(GROUP).arg(id).query(con)?;
    Ok(())
}

/// How many times Redis has delivered this entry (1 = first delivery).
fn delivery_count(con: &mut redis::Connection, id: &str) -> Result<i64, BoxErr> {
    let rows: Vec<(String, String, i64, i64)> = redis::cmd("XPENDING")
        .arg(STREAM).arg(GROUP).arg(id).arg(id).arg(1)
        .query(con)?;
    Ok(rows.first().map(|r| r.3).unwrap_or(0))
}

fn dead_letter(ctx: &mut Ctx, entry: &StreamId, raw: &str, reason: &str) -> Result<(), BoxErr> {
    eprintln!("{}: dead-lettering {}: {reason}", ctx.name, entry.id);
    let _: String = redis::cmd("XADD").arg(DEAD).arg("*")
        .arg("task").arg(raw)
        .arg("reason").arg(reason)
        .arg("origId").arg(&entry.id)
        .query(&mut ctx.con)?;
    ack(&mut ctx.con, &entry.id)
}

fn process(task: &Task, ctx: &mut Ctx) -> Result<(), BoxErr> {
    let start = Instant::now();

    // TEST HOOK: a task that always fails, to exercise the dead-letter path.
    if task.seed == 999 {
        return Err("poison pill (test hook)".into());
    }

    // 1. Render
    let tile = Tile::at(task.tile_x, task.tile_y, task.width, task.height, task.size);
    let pixels = mandelbrot::render_tile(task.width, task.height, &tile, task.seed as u64);
    if ctx.slow_ms > 0 {
        thread::sleep(Duration::from_millis(ctx.slow_ms));
    }

    // 2. Upload. Same key and same bytes every time, so repeating it is harmless.
    let png = storage::encode_png(&pixels, tile.w, tile.h)?;
    let key = format!("{}/{}_{}.png", task.job_id, task.tile_x, task.tile_y);
    ctx.store.put("tiles", &key, png)?;

    // 3. Record the tile and bump the counter in ONE statement.
    //    The INSERT succeeds only the first time this tile is seen, so `counted`
    //    is 1 for a first completion and 0 for a duplicate.
    let row = ctx.pg.query_opt(
        "WITH ins AS (
            INSERT INTO tiles_done (job_id, x, y) VALUES ($1, $2, $3)
            ON CONFLICT DO NOTHING
            RETURNING 1
         )
         UPDATE jobs
            SET done = done + (SELECT count(*) FROM ins)::int,
                status = CASE
                    WHEN status = 'running'
                     AND done + (SELECT count(*) FROM ins)::int = total
                    THEN 'stitching' ELSE status END
          WHERE id = $1
      RETURNING done, total, width, height, tile_size, status,
                (SELECT count(*) FROM ins)::int AS counted",
        &[&task.job_id, &(task.tile_x as i32), &(task.tile_y as i32)],
    )?;

    let Some(row) = row else {
        eprintln!("{}: no job row for {}, ignoring orphan task", ctx.name, task.job_id);
        return Ok(());
    };

    let done: i32 = row.get("done");
    let total: i32 = row.get("total");
    let counted: i32 = row.get("counted");
    let status: String = row.get("status");
    println!(
        "{} job={} tile=({},{}) {done}/{total}{} in {:?}",
        ctx.name,
        &task.job_id[..8.min(task.job_id.len())],
        task.tile_x, task.tile_y,
        if counted == 0 { " (duplicate, not counted)" } else { "" },
        start.elapsed()
    );

    // 4. Stitch if the job is ready. Stitching is idempotent too, so if the worker
    //    that began it died, a retry of its task finds status 'stitching' and finishes.
    if status == "stitching" {
        let (w, h, size): (i32, i32, i32) = (row.get("width"), row.get("height"), row.get("tile_size"));
        println!("{}: stitching job {}", ctx.name, task.job_id);
        stitch(&ctx.store, &task.job_id, w as u32, h as u32, size as u32)?;
        ctx.pg.execute(
            "UPDATE jobs SET status = 'complete' WHERE id = $1 AND status = 'stitching'",
            &[&task.job_id],
        )?;
        println!("{}: job {} complete", ctx.name, task.job_id);
    }
    Ok(())
}

fn stitch(store: &Store, job_id: &str, w: u32, h: u32, size: u32) -> Result<(), BoxErr> {
    let mut canvas = RgbaImage::new(w, h);
    for t in tiles(w, h, size) {
        let bytes = store.get("tiles", &format!("{job_id}/{}_{}.png", t.tx, t.ty))?;
        let img = image::load_from_memory(&bytes)?.to_rgba8();
        imageops::replace(&mut canvas, &img, t.x as i64, t.y as i64);
    }
    let png = storage::encode_png(canvas.as_raw(), w, h)?;
    store.put("results", &format!("{job_id}.png"), png)
}
