use redis::streams::{StreamAutoClaimReply, StreamId, StreamReadReply};
use std::{thread, time::{Duration, Instant}};
use worker::{
    mandelbrot::{self, TILE_PX},
    storage::{self, Store},
    task::Task,
};

type BoxErr = Box<dyn std::error::Error>;

const STREAM: &str = "tiles";
const GROUP: &str = "workers";
const DEAD: &str = "tiles:dead";
const MAX_DELIVERIES: i64 = 3; // a task gets at most 3 attempts

struct Ctx {
    con: redis::Connection,
    store: Store,
    name: String,
    slow_ms: u64,
}

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key).ok().and_then(|s| s.parse().ok()).unwrap_or(default)
}

fn main() -> Result<(), BoxErr> {
    let redis_url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".into());
    let name = std::env::var("WORKER_NAME")
        .unwrap_or_else(|_| format!("worker-{}", std::process::id()));
    let slow_ms = env_u64("SLOW_MS", 0);
    let lease_ms = env_u64("LEASE_MS", 30_000);

    let client = redis::Client::open(redis_url)?;
    let mut ctx = Ctx {
        con: client.get_connection()?,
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
        // 1. Take over any task whose lease has expired.
        let claimed: StreamAutoClaimReply = redis::cmd("XAUTOCLAIM")
            .arg(STREAM).arg(GROUP).arg(&name)
            .arg(lease_ms).arg("0-0").arg("COUNT").arg(1)
            .query(&mut ctx.con)?;

        if let Some(entry) = claimed.claimed.into_iter().next() {
            println!("{name}: reclaimed {}", entry.id);
            handle_entry(&entry, true, &mut ctx)?;
            continue;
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
    if !task.is_valid() {
        return dead_letter(ctx, entry, &raw, "tile address out of range");
    }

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

    let pixels = mandelbrot::render_tile(task.z, task.x, task.y, task.seed);
    let render = start.elapsed();
    if ctx.slow_ms > 0 {
        thread::sleep(Duration::from_millis(ctx.slow_ms));
    }

    // Same address -> same key -> same bytes, so doing this twice is harmless.
    let png = storage::encode_png(&pixels, TILE_PX, TILE_PX)?;
    let key = format!("{}/{}/{}.png", task.z, task.x, task.y);
    ctx.store.put("tiles", &key, png)?;

    println!(
        "{} rendered z={} x={} y={} (render {:?}, total {:?})",
        ctx.name, task.z, task.x, task.y, render, start.elapsed()
    );
    Ok(())
}
