use redis::streams::{StreamAutoClaimReply, StreamId, StreamReadReply};
use std::{
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use worker::{
    mandelbrot::{self, TILE_PX},
    storage::{self, Store},
    task::Task,
};

type BoxErr = Box<dyn std::error::Error>;

const HOT: &str = "tiles:hot"; // tiles on screen, plus coarse ancestors
const COLD: &str = "tiles:cold"; // prefetch
const GROUP: &str = "workers";
const DEAD: &str = "tiles:dead";
const MAX_DELIVERIES: i64 = 3; // a task gets at most 3 attempts

struct Ctx {
    con: redis::Connection,
    store: Store,
    name: String,
    slow_ms: u64,
    hot_ttl_ms: u64,
    cold_ttl_ms: u64,
}

fn env_u64(key: &str, default: u64) -> u64 {
    std::env::var(key).ok().and_then(|s| s.parse().ok()).unwrap_or(default)
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
}

/// The first half of a stream ID ("1733600000000-0") is the time Redis accepted the entry.
fn id_ms(id: &str) -> u64 {
    id.split('-').next().and_then(|s| s.parse().ok()).unwrap_or(0)
}

fn inflight_key(lane: &str, t: &Task) -> String {
    format!("inflight:{}:{}:{}:{}", lane.trim_start_matches("tiles:"), t.z, t.x, t.y)
}

fn main() -> Result<(), BoxErr> {
    let redis_url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".into());
    let name = std::env::var("WORKER_NAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| format!("worker-{}", std::process::id()));
    let lease_ms = env_u64("LEASE_MS", 30_000);

    let client = redis::Client::open(redis_url)?;
    let mut ctx = Ctx {
        con: client.get_connection()?,
        store: Store::from_env()?,
        name: name.clone(),
        slow_ms: env_u64("SLOW_MS", 0),
        hot_ttl_ms: env_u64("HOT_TTL_MS", 20_000),
        cold_ttl_ms: env_u64("COLD_TTL_MS", 5_000),
    };

    for lane in [HOT, COLD] {
        let created: redis::RedisResult<()> = redis::cmd("XGROUP")
            .arg("CREATE").arg(lane).arg(GROUP).arg("0").arg("MKSTREAM")
            .query(&mut ctx.con);
        if let Err(e) = created {
            if e.code() != Some("BUSYGROUP") {
                return Err(e.into());
            }
        }
    }

    println!("{name} ready (lease {lease_ms}ms)");

    'outer: loop {
        // 1. Take over any task whose lease has expired, hot lane first.
        for lane in [HOT, COLD] {
            let claimed: StreamAutoClaimReply = redis::cmd("XAUTOCLAIM")
                .arg(lane).arg(GROUP).arg(&name)
                .arg(lease_ms).arg("0-0").arg("COUNT").arg(1)
                .query(&mut ctx.con)?;
            if let Some(entry) = claimed.claimed.into_iter().next() {
                println!("{name}: reclaimed {} from {lane}", entry.id);
                handle_entry(lane, &entry, true, &mut ctx)?;
                continue 'outer;
            }
        }

        // 2. Wait for new work on both lanes at once. Streams come back in the order
        //    listed, so hot entries are handled before cold ones.
        let reply: Option<StreamReadReply> = redis::cmd("XREADGROUP")
            .arg("GROUP").arg(GROUP).arg(&name)
            .arg("COUNT").arg(1)
            .arg("BLOCK").arg(1000)
            .arg("STREAMS").arg(HOT).arg(COLD).arg(">").arg(">")
            .query(&mut ctx.con)?;

        let Some(reply) = reply else { continue };
        for key in reply.keys {
            let lane = key.key.clone();
            for entry in key.ids {
                handle_entry(&lane, &entry, false, &mut ctx)?;
            }
        }
    }
}

fn handle_entry(lane: &str, entry: &StreamId, reclaimed: bool, ctx: &mut Ctx) -> Result<(), BoxErr> {
    let raw: Option<String> = entry.get("task");
    let Some(raw) = raw else {
        return dead_letter(ctx, lane, entry, "", "missing task field");
    };

    if reclaimed {
        let deliveries = delivery_count(&mut ctx.con, lane, &entry.id)?;
        if deliveries > MAX_DELIVERIES {
            return dead_letter(ctx, lane, entry, &raw, &format!("gave up after {} deliveries", deliveries - 1));
        }
    }

    let task: Task = match serde_json::from_str(&raw) {
        Ok(t) => t,
        Err(e) => return dead_letter(ctx, lane, entry, &raw, &format!("unparseable: {e}")),
    };
    if !task.is_valid() {
        return dead_letter(ctx, lane, entry, &raw, "tile address out of range");
    }

    // How long did this task sit in the queue? Free instrumentation.
    // (This assumes the worker's clock agrees with Redis's. True on one machine,
    // not guaranteed across machines.)
    let queue_wait = now_ms().saturating_sub(id_ms(&entry.id));

    // Rule 2: never compute a tile nobody will see. A reclaimed task is exempt,
    // since its age includes crash recovery, not neglect.
    let ttl = if lane == HOT { ctx.hot_ttl_ms } else { ctx.cold_ttl_ms };
    if !reclaimed && queue_wait > ttl {
        // Free the inflight key so a viewer who still cares can re-request it.
        let _: i64 = redis::cmd("DEL").arg(inflight_key(lane, &task)).query(&mut ctx.con)?;
        println!("{}: dropped stale {lane} z={} x={} y={} (waited {queue_wait}ms)",
            ctx.name, task.z, task.x, task.y);
        return ack(&mut ctx.con, lane, &entry.id);
    }

    // Rule 1: never compute a tile twice. A tile can sit in both lanes, and the
    // second copy is free.
    let have: bool = redis::cmd("SISMEMBER")
        .arg(format!("have:{}", task.z))
        .arg(format!("{}:{}", task.x, task.y))
        .query(&mut ctx.con)?;
    if have {
        return ack(&mut ctx.con, lane, &entry.id);
    }

    match process(&task, lane, queue_wait, ctx) {
        Ok(()) => ack(&mut ctx.con, lane, &entry.id),
        Err(e) => {
            // Not acked. The lease will expire, and someone will reclaim it.
            eprintln!("{}: task {} failed: {e}", ctx.name, entry.id);
            Ok(())
        }
    }
}

fn ack(con: &mut redis::Connection, lane: &str, id: &str) -> Result<(), BoxErr> {
    // Confirm the entry, then delete it so the stream doesn't grow forever.
    redis::pipe()
        .cmd("XACK").arg(lane).arg(GROUP).arg(id).ignore()
        .cmd("XDEL").arg(lane).arg(id).ignore()
        .query::<()>(con)?;
    Ok(())
}

/// How many times Redis has delivered this entry (1 = first delivery).
fn delivery_count(con: &mut redis::Connection, lane: &str, id: &str) -> Result<i64, BoxErr> {
    let rows: Vec<(String, String, i64, i64)> = redis::cmd("XPENDING")
        .arg(lane).arg(GROUP).arg(id).arg(id).arg(1)
        .query(con)?;
    Ok(rows.first().map(|r| r.3).unwrap_or(0))
}

fn dead_letter(ctx: &mut Ctx, lane: &str, entry: &StreamId, raw: &str, reason: &str) -> Result<(), BoxErr> {
    eprintln!("{}: dead-lettering {}: {reason}", ctx.name, entry.id);
    let _: String = redis::cmd("XADD").arg(DEAD).arg("*")
        .arg("task").arg(raw)
        .arg("reason").arg(reason)
        .arg("origId").arg(&entry.id)
        .query(&mut ctx.con)?;
    ack(&mut ctx.con, lane, &entry.id)
}

fn process(task: &Task, lane: &str, queue_wait: u64, ctx: &mut Ctx) -> Result<(), BoxErr> {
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

    // Update the index FIRST, then announce. Anyone who hears the announcement
    // can rely on the index already being correct.
    redis::pipe()
        .cmd("SADD").arg(format!("have:{}", task.z)).arg(format!("{}:{}", task.x, task.y)).ignore()
        .cmd("PUBLISH").arg("ready").arg(format!("{}/{}/{}", task.z, task.x, task.y)).ignore()
        .query::<()>(&mut ctx.con)?;

    println!(
        "{} [{}] z={} x={} y={} wait {}ms render {:?} total {:?}",
        ctx.name, lane.trim_start_matches("tiles:"), task.z, task.x, task.y,
        queue_wait, render, start.elapsed()
    );
    Ok(())
}
