use worker::{mandelbrot, tile};

use image::{RgbaImage, imageops};
use rayon::prelude::*;
use std::time::Instant;

fn main() {
    let width: u32 = 1280;
    let height: u32 = 720;
    let seed: u64 = 0;
    // Optional CLI argument for tile size: cargo run --release -- 50
    let size: u32 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(64);

    let tiles = tile::tiles(width, height, size);
    println!("{} tiles of up to {}x{}", tiles.len(), size, size);

    let start = Instant::now();
    let mut canvas = RgbaImage::new(width, height);

    let rendered: Vec<_> = tiles
        .par_iter()
        .map(|t| (t, mandelbrot::render_tile(width, height, t, seed)))
        .collect();

    for (t, pixels) in rendered {
        let tile_img = RgbaImage::from_raw(t.w, t.h, pixels).expect("bad buffer");
        imageops::replace(&mut canvas, &tile_img, t.x as i64, t.y as i64);
    }

    println!("rendered in {:?}", start.elapsed());
    canvas.save("out.png").expect("could not save PNG");
}
