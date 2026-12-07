use image::{imageops, RgbaImage};
use rayon::prelude::*;
use std::time::Instant;
use worker::mandelbrot::{self, TILE_PX};

fn main() {
    let z: u32 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(2);
    let side = (1u32 << z.min(31)) * TILE_PX;
    if z > 4 {
        eprintln!("level {z} would be {side}x{side} pixels. Pick 0-4; the web viewer handles deep levels.");
        return;
    }

    let n = 1u64 << z;
    let coords: Vec<(u64, u64)> = (0..n).flat_map(|ty| (0..n).map(move |tx| (tx, ty))).collect();

    let start = Instant::now();
    let rendered: Vec<(u64, u64, Vec<u8>)> = coords
        .par_iter()
        .map(|&(tx, ty)| (tx, ty, mandelbrot::render_tile(z, tx, ty, 0)))
        .collect();
    println!("{} tiles rendered in {:?}", rendered.len(), start.elapsed());

    let mut canvas = RgbaImage::new(side, side);
    for (tx, ty, pixels) in rendered {
        let tile = RgbaImage::from_raw(TILE_PX, TILE_PX, pixels).expect("bad buffer");
        let (px, py) = (tx * TILE_PX as u64, ty * TILE_PX as u64);
        imageops::replace(&mut canvas, &tile, px as i64, py as i64);
    }
    canvas.save("out.png").expect("could not save PNG");
    println!("saved out.png ({side}x{side})");
}
