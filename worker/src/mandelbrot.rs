//! Deep-zoom Mandelbrot renderer. Tile (z, x, y) follows web-map conventions:
//! level z is a 2^z x 2^z grid of 256-px tiles, and y grows downward.

pub const TILE_PX: u32 = 256;
pub const MAX_Z: u32 = 40;

// The whole map is one square of the complex plane.
// MUST match the constants in web/src/App.svelte.
const WORLD_RE_MIN: f64 = -2.5;
const WORLD_IM_MIN: f64 = -1.75;
const WORLD_SPAN: f64 = 3.5;

const BAILOUT_SQ: f64 = 65536.0; // large radius makes smooth coloring accurate

/// Deeper levels have finer structure, so they need more iterations.
pub fn max_iter(z: u32) -> u32 {
    (200 + 40 * z).min(4000)
}

/// Width of one pixel in the complex plane at level z.
fn pixel_size(z: u32) -> f64 {
    WORLD_SPAN / (1u64 << (z + 8)) as f64 // 2^z tiles * 256 px = 2^(z+8) pixels
}

/// Complex-plane coordinate of the center of global pixel `g` along one axis.
fn coord(z: u32, g: u64, origin: f64) -> f64 {
    origin + (g as f64 + 0.5) * pixel_size(z)
}

/// Color of one GLOBAL pixel. It depends only on (z, gx, gy), never on which tile
/// asked, which is what makes seams impossible.
fn pixel(z: u32, gx: u64, gy: u64, limit: u32, shift: f64) -> [u8; 4] {
    let cx = coord(z, gx, WORLD_RE_MIN);
    let cy = coord(z, gy, WORLD_IM_MIN);
    color(escape_time(cx, cy, limit), shift)
}

/// Returns RGBA bytes for tile (z, tx, ty): 256 * 256 * 4 bytes, row by row.
pub fn render_tile(z: u32, tx: u64, ty: u64, seed: u32) -> Vec<u8> {
    let limit = max_iter(z);
    let shift = (seed % 256) as f64 / 256.0; // the seed shifts the palette
    let px = TILE_PX as u64;
    let (x0, y0) = (tx * px, ty * px);

    let mut out = Vec::with_capacity((TILE_PX * TILE_PX * 4) as usize);
    for row in 0..px {
        for col in 0..px {
            out.extend_from_slice(&pixel(z, x0 + col, y0 + row, limit, shift));
        }
    }
    out
}

/// Smoothed escape time. Negative means the point is inside the set.
fn escape_time(cx: f64, cy: f64, limit: u32) -> f64 {
    // Skip the two big blobs known to be inside the set (main cardioid and
    // period-2 bulb). The result is identical, but much faster.
    let q = (cx - 0.25) * (cx - 0.25) + cy * cy;
    if q * (q + (cx - 0.25)) < 0.25 * cy * cy || (cx + 1.0) * (cx + 1.0) + cy * cy < 0.0625 {
        return -1.0;
    }

    let (mut x, mut y) = (0.0_f64, 0.0_f64);
    let mut i = 0;
    while i < limit && x * x + y * y <= BAILOUT_SQ {
        let t = x * x - y * y + cx;
        y = 2.0 * x * y + cy;
        x = t;
        i += 1;
    }
    if i == limit {
        return -1.0;
    }
    let log_zn = (x * x + y * y).ln() / 2.0;
    let nu = (log_zn / std::f64::consts::LN_2).ln() / std::f64::consts::LN_2;
    i as f64 + 1.0 - nu
}

fn color(t: f64, shift: f64) -> [u8; 4] {
    if t < 0.0 {
        return [0, 0, 0, 255];
    }
    let a = std::f64::consts::TAU * (t * 0.03 + shift);
    let r = 0.5 + 0.5 * a.cos();
    let g = 0.5 + 0.5 * (a + 2.0).cos();
    let b = 0.5 + 0.5 * (a + 4.0).cos();
    [(r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8, 255]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pixel at level z must sit exactly between its two children at level z+1,
    /// otherwise zoom levels would drift apart.
    #[test]
    fn levels_align() {
        for z in 0..10 {
            for g in [0u64, 1, 7, 100, 255] {
                let parent = coord(z, g, WORLD_RE_MIN);
                let kids = (coord(z + 1, 2 * g, WORLD_RE_MIN) + coord(z + 1, 2 * g + 1, WORLD_RE_MIN)) / 2.0;
                assert!((parent - kids).abs() < 1e-12, "z={z} g={g}");
            }
        }
    }

    /// Retries are only safe if the same tile always gives the same bytes.
    #[test]
    fn same_tile_same_bytes() {
        assert_eq!(render_tile(3, 2, 3, 0), render_tile(3, 2, 3, 0));
    }
}
