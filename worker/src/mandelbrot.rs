use crate::tile::Tile;

const MAX_ITER: u32 = 500;
const BAILOUT_SQ: f64 = 65536.0; // large radius makes smooth coloring accurate

/// Returns RGBA bytes for one tile: w * h * 4 bytes, row by row.
pub fn render_tile(img_w: u32, img_h: u32, tile: &Tile, seed: u64) -> Vec<u8> {
    // The visible region of the complex plane.
    let span_x = 3.5;
    let span_y = span_x * img_h as f64 / img_w as f64; // keep the aspect ratio
    let left = -0.75 - span_x / 2.0;
    let top = -span_y / 2.0;

    let shift = (seed % 256) as f64 / 256.0; // the seed changes the palette

    let mut pixels = Vec::with_capacity((tile.w * tile.h * 4) as usize);
    for row in 0..tile.h {
        for col in 0..tile.w {
            // GLOBAL pixel position, not tile-local. This is what prevents seams.
            let px = (tile.x + col) as f64 + 0.5;
            let py = (tile.y + row) as f64 + 0.5;
            let cx = left + px / img_w as f64 * span_x;
            let cy = top + py / img_h as f64 * span_y;

            pixels.extend_from_slice(&color(escape_time(cx, cy), shift));
        }
    }
    pixels
}

/// Number of iterations before the point escapes (smoothed). Negative means inside the set.
fn escape_time(cx: f64, cy: f64) -> f64 {
    let (mut x, mut y) = (0.0_f64, 0.0_f64);
    let mut i = 0;
    while i < MAX_ITER && x * x + y * y <= BAILOUT_SQ {
        let t = x * x - y * y + cx;
        y = 2.0 * x * y + cy;
        x = t;
        i += 1;
    }
    if i == MAX_ITER {
        return -1.0;
    }
    let log_zn = (x * x + y * y).ln() / 2.0;
    let nu = (log_zn / std::f64::consts::LN_2).ln() / std::f64::consts::LN_2;
    i as f64 + 1.0 - nu
}

fn color(t: f64, shift: f64) -> [u8; 4] {
    if t < 0.0 {
        return [0, 0, 0, 255]; // inside the set: black
    }
    let a = std::f64::consts::TAU * (t * 0.03 + shift);
    let r = 0.5 + 0.5 * a.cos();
    let g = 0.5 + 0.5 * (a + 2.0).cos();
    let b = 0.5 + 0.5 * (a + 4.0).cos();
    [(r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8, 255]
}
