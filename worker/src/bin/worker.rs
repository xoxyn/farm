use redis::streams::StreamReadReply;
use std::{fs, path::PathBuf, thread, time::{Duration, Instant}};
use worker::{mandelbrot, task::Task, tile::Tile};

const STREAM: &str = "tiles";
const GROUP: &str = "workers";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let redis_url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".into());
    let out_dir = std::env::var("OUT_DIR").unwrap_or_else(|_| "../data/tiles".into());
    let name = std::env::var("WORKER_NAME")
        .unwrap_or_else(|_| format!("worker-{}", std::process::id()));
    // Artificial delay so you have time to watch and kill workers.
    let slow_ms: u64 = std::env::var("SLOW_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(0);

    let client = redis::Client::open(redis_url)?;
    let mut con = client.get_connection()?;

    // Create the consumer group (and the stream if it doesn't exist yet).
    // Starting at "0" means the group sees tasks that were added before it existed.
    // If the group already exists, Redis answers BUSYGROUP, which is fine.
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
        // Block up to 5s waiting for a new task.
        let reply: Option<StreamReadReply> = redis::cmd("XREADGROUP")
            .arg("GROUP").arg(GROUP).arg(&name)
            .arg("COUNT").arg(1)
            .arg("BLOCK").arg(5000)
            .arg("STREAMS").arg(STREAM).arg(">")
            .query(&mut con)?;

        let Some(reply) = reply else { continue }; // timed out, poll again

        for key in reply.keys {
            for entry in key.ids {
                let parsed: Option<Task> = entry
                    .get::<String>("task")
                    .and_then(|s| serde_json::from_str(&s).ok());

                match parsed {
                    Some(task) => process(&task, &out_dir, &name, slow_ms)?,
                    None => eprintln!("{name}: unreadable entry {}, skipping", entry.id),
                }

                // Confirm the entry so Redis removes it from the pending list.
                let _: i64 = redis::cmd("XACK")
                    .arg(STREAM).arg(GROUP).arg(&entry.id)
                    .query(&mut con)?;
            }
        }
    }
}

fn process(task: &Task, out_dir: &str, name: &str, slow_ms: u64)
    -> Result<(), Box<dyn std::error::Error>>
{
    let start = Instant::now();
    let tile = Tile::at(task.tile_x, task.tile_y, task.width, task.height, task.size);
    let pixels = mandelbrot::render_tile(task.width, task.height, &tile, task.seed as u64);

    if slow_ms > 0 {
        thread::sleep(Duration::from_millis(slow_ms));
    }

    let dir = PathBuf::from(out_dir).join(&task.job_id);
    fs::create_dir_all(&dir)?;
    let final_path = dir.join(format!("{}_{}.png", task.tile_x, task.tile_y));
    let temp_path = dir.join(format!("{}_{}.tmp.png", task.tile_x, task.tile_y));

    // Write to a temp file, then rename. Rename is atomic, so a reader (or a crash)
    // never sees a half-written tile.
    image::save_buffer(&temp_path, &pixels, tile.w, tile.h, image::ColorType::Rgba8)?;
    fs::rename(&temp_path, &final_path)?;

    println!(
        "{name} rendered job={} tile=({},{}) in {:?}",
        &task.job_id[..8.min(task.job_id.len())], task.tile_x, task.tile_y, start.elapsed()
    );
    Ok(())
}
