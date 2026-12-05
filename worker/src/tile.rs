/// One rectangular piece of the final image.
#[derive(Debug, Clone)]
pub struct Tile {
    pub tx: u32, // tile column index (0, 1, 2...)
    pub ty: u32, // tile row index
    pub x: u32,  // left edge in pixels
    pub y: u32,  // top edge in pixels
    pub w: u32,  // width in pixels (smaller on the right edge)
    pub h: u32,  // height in pixels (smaller on the bottom edge)
}

impl Tile {
    /// Build the tile at column `tx`, row `ty` for an image of the given size.
    pub fn at(tx: u32, ty: u32, width: u32, height: u32, size: u32) -> Tile {
        let x = tx * size;
        let y = ty * size;
        Tile {
            tx,
            ty,
            x,
            y,
            w: size.min(width - x),
            h: size.min(height - y),
        }
    }
}

pub fn tiles(width: u32, height: u32, size: u32) -> Vec<Tile> {
    let cols = width.div_ceil(size);
    let rows = height.div_ceil(size);
    let mut out = Vec::new();
    for ty in 0..rows {
        for tx in 0..cols {
            out.push(Tile::at(tx, ty, width, height, size));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_every_pixel_exactly_once() {
        let ts = tiles(1280, 720, 64);
        assert_eq!(ts.len(), 240); // 20 columns x 12 rows
        let total: u32 = ts.iter().map(|t| t.w * t.h).sum();
        assert_eq!(total, 1280 * 720);
    }
}
