use image::{imageops, RgbaImage};
use postgres::{Client as Pg, NoTls};
use redis::streams::StreamReadReply;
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

fn main() -> Result<(), BoxErr> {
    let redis_url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".into());
    let db_url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://render:render@127.0.0.1:5432/render".into());
    let name = std::env::var("WORKER_NAME")
        .unwrap_or_else(|_| format!("worker-{}", std::process::id()));
    let slow_ms: u64 = std::env::var("SLOW_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(0);

    let client = redis::Client::open(redis_url)?;
    let mut con = client.get_connection()?;
    let mut pg = Pg::connect(&db_url, NoTls)?;
    let store = Store::from_env()?;

    let created: redis::RedisResult<()> = redis::cmd("XGROUP")
        .arg("CREATE").arg(STREAM).arg(GROUP).arg("0").arg("MKSTREAM")
        .query(&mut con);
    if let Err(e) = created {
        if e.code() != Some("BUSYGROUP") {
            return Err(e.into());
        }
    }

    println!("{name} ready, waiting for tasks");

    loop {
        let reply: Option<StreamReadReply> = redis::cmd("XREADGROUP")
            .arg("GROUP").arg(GROUP).arg(&name)
            .arg("COUNT").arg(1)
            .arg("BLOCK").arg(5000)
            .arg("STREAMS").arg(STREAM).arg(">")
            .query(&mut con)?;

        let Some(reply) = reply else { continue };

        for key in reply.keys {
            for entry in key.ids {
                let parsed: Option<Task> = entry
                    .get::<String>("task")
                    .and_then(|s| serde_json::from_str(&s).ok());

                let ok = match parsed {
                    Some(task) => match process(&task, &store, &mut pg, &name, slow_ms) {
                        Ok(()) => true,
                        Err(e) => {
                            // Do NOT ack. The entry stays pending so Phase 4 can retry it.
                            eprintln!("{name}: task {} failed: {e}", entry.id);
                            false
                        }
                    },
                    None => {
                        eprintln!("{name}: unreadable entry {}, discarding", entry.id);
                        true
                    }
                };

                if ok {
                    let _: i64 = redis::cmd("XACK")
                        .arg(STREAM).arg(GROUP).arg(&entry.id)
                        .query(&mut con)?;
                }
            }
        }
    }
}

fn process(task: &Task, store: &Store, pg: &mut Pg, name: &str, slow_ms: u64) -> Result<(), BoxErr> {
    let start = Instant::now();

    // 1. Render
    let tile = Tile::at(task.tile_x, task.tile_y, task.width, task.height, task.size);
    let pixels = mandelbrot::render_tile(task.width, task.height, &tile, task.seed as u64);
    if slow_ms > 0 {
        thread::sleep(Duration::from_millis(slow_ms));
    }

    // 2. Upload
    let png = storage::encode_png(&pixels, tile.w, tile.h)?;
    let key = format!("{}/{}_{}.png", task.job_id, task.tile_x, task.tile_y);
    store.put("tiles", &key, png)?;

    // 3. Count it, atomically. When this makes done == total, the status flips
    //    to 'stitching' in the same statement, so exactly one worker sees it.
    let row = pg.query_opt(
        "UPDATE jobs
            SET done = done + 1,
                status = CASE WHEN done + 1 = total THEN 'stitching' ELSE status END
          WHERE id = $1
      RETURNING done, total, width, height, tile_size",
        &[&task.job_id],
    )?;

    let Some(row) = row else {
        eprintln!("{name}: no job row for {}, ignoring orphan task", task.job_id);
        return Ok(());
    };

    let done: i32 = row.get("done");
    let total: i32 = row.get("total");
    println!("{name} job={} tile=({},{}) {done}/{total} in {:?}",
        &task.job_id[..8.min(task.job_id.len())], task.tile_x, task.tile_y, start.elapsed());

    // 4. The last worker stitches.
    if done == total {
        println!("{name}: finisher for job {}, stitching", task.job_id);
        let (w, h, size): (i32, i32, i32) = (row.get("width"), row.get("height"), row.get("tile_size"));
        stitch(store, &task.job_id, w as u32, h as u32, size as u32)?;
        pg.execute("UPDATE jobs SET status = 'complete' WHERE id = $1", &[&task.job_id])?;
        println!("{name}: job {} complete", task.job_id);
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
