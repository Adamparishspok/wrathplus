//! MCAL to one 64×64 RGBA alpha map, ported from wow-adt's `CombinedAlphaMap`: R, G, B are the
//! opacity of texture layers 1, 2, 3 and A is 255. Layers go in MCLY order after the opaque base.
//! Ours (docs/terrain-paint-layers.md in the lab repo): a chunk may carry up to 8 layers; layers 4 to 7
//! go into a second RGBA map (`hi_slice`), R, G, B, A = layers 4, 5, 6, 7, each the same "covers what
//! is under it" opacity as the first three. A
//! layer is 4-bit packed (×17: the reference packs it into an RGBA4444 texel, read as `n / 15`),
//! 8-bit raw, or RLE (token bit 7 fill, else copy; the low 7 bits are the count).

use crate::McnkChunk;

/// The combined 64×64 RGBA alpha map, `y`-major.
pub struct CombinedAlphaMap {
    map: Vec<u8>, // 64*64*4, [y][x][rgba]
    hi: Vec<u8>,  // 64*64*4, layers 4..7 (empty until a fifth layer arrives)
    x: usize,
    y: usize,
    layer: usize,
    has_big_alpha: bool,
    fix_alpha: bool,
}

const W: usize = 64;
/// Alpha maps a chunk can carry: layers 1 to 7 of at most 8.
pub const MAX_ALPHA_LAYERS: usize = 7;

impl CombinedAlphaMap {
    /// Decode `chunk`'s alpha layers. `has_big_alpha` makes uncompressed layers 8-bit, and
    /// `fix_alpha` fills the last row and column from their neighbours (a 63×63 source); vanilla
    /// is `false`, `true`.
    pub fn new(chunk: &McnkChunk, has_big_alpha: bool, fix_alpha: bool) -> Self {
        let mut map = vec![0u8; W * W * 4];
        for px in map.as_chunks_mut::<4>().0 {
            px[3] = 255; // A is unused; opaque, so a dump shows the channels
        }
        let mut s = Self {
            map,
            hi: Vec::new(),
            x: 0,
            y: 0,
            layer: 0,
            has_big_alpha,
            fix_alpha,
        };
        s.ingest_chunk_layers(chunk);
        s
    }

    /// The combined RGBA bytes (64×64×4).
    pub fn as_slice(&self) -> &[u8] {
        &self.map
    }

    /// Layers 4 to 7 (64×64×4, R = layer 4 … A = layer 7), `None` when the chunk has 4 layers or fewer.
    pub fn hi_slice(&self) -> Option<&[u8]> {
        (!self.hi.is_empty()).then_some(self.hi.as_slice())
    }

    fn ingest_chunk_layers(&mut self, chunk: &McnkChunk) {
        let (Some(mcly), Some(mcal)) = (&chunk.layers, &chunk.alpha) else {
            return;
        };
        for layer in mcly.layers.iter().skip(1).take(MAX_ALPHA_LAYERS) {
            let offset = layer.offset_in_mcal as usize;
            if layer.flags.alpha_map_compressed() {
                self.ingest_compressed(&mcal.data, offset);
            } else if self.has_big_alpha {
                self.ingest_big(&mcal.data, offset);
            } else {
                self.ingest_small(&mcal.data, offset);
            }
        }
    }

    fn ingest_big(&mut self, raw: &[u8], offset: usize) {
        const LAYER: usize = W * W;
        if offset + LAYER <= raw.len() {
            for &a in &raw[offset..offset + LAYER] {
                if !self.set_next(a) {
                    break;
                }
            }
        }
        self.next_layer();
    }

    fn ingest_small(&mut self, raw: &[u8], offset: usize) {
        const PACKED: usize = W * W / 2;
        if offset + PACKED <= raw.len() {
            for &p in &raw[offset..offset + PACKED] {
                if !self.set_next((p & 0x0F) * 17) {
                    break;
                }
                if !self.set_next(((p >> 4) & 0x0F) * 17) {
                    break;
                }
            }
        }
        self.next_layer();
    }

    fn ingest_compressed(&mut self, raw: &[u8], mut offset: usize) {
        const TARGET: usize = W * W;
        let mut out = Vec::with_capacity(TARGET);
        while out.len() < TARGET {
            if offset >= raw.len() {
                break;
            }
            let token = raw[offset];
            offset += 1;
            let count = (token & 0x7F) as usize;
            if count == 0 {
                continue;
            }
            if token & 0x80 != 0 {
                // fill
                if offset >= raw.len() {
                    break;
                }
                let v = raw[offset];
                offset += 1;
                for _ in 0..count {
                    if out.len() >= TARGET {
                        break;
                    }
                    out.push(v);
                }
            } else {
                // copy
                for _ in 0..count {
                    if offset >= raw.len() || out.len() >= TARGET {
                        break;
                    }
                    out.push(raw[offset]);
                    offset += 1;
                }
            }
        }
        out.resize(TARGET, 0);
        for &a in &out {
            if !self.set_next(a) {
                break;
            }
        }
        self.next_layer();
    }

    fn get(&self, x: usize, y: usize, layer: usize) -> u8 {
        if x >= W || y >= W {
            return 0;
        }
        if layer < 3 {
            self.map[(y * W + x) * 4 + layer]
        } else if layer < MAX_ALPHA_LAYERS && !self.hi.is_empty() {
            self.hi[(y * W + x) * 4 + layer - 3]
        } else {
            0
        }
    }

    fn set(&mut self, x: usize, y: usize, layer: usize, a: u8) {
        if x >= W || y >= W {
            return;
        }
        if layer < 3 {
            self.map[(y * W + x) * 4 + layer] = a;
        } else if layer < MAX_ALPHA_LAYERS {
            if self.hi.is_empty() {
                self.hi = vec![0u8; W * W * 4];
            }
            self.hi[(y * W + x) * 4 + layer - 3] = a;
        }
    }

    fn set_next(&mut self, mut a: u8) -> bool {
        if self.fix_alpha {
            if self.x == 63 {
                a = self.get(self.x - 1, self.y, self.layer);
            }
            if self.y == 63 {
                a = self.get(self.x, self.y - 1, self.layer);
            }
        }
        self.set(self.x, self.y, self.layer, a);
        self.x += 1;
        if self.x >= W {
            self.x = 0;
            self.y += 1;
        }
        self.y < W
    }

    fn next_layer(&mut self) {
        self.layer += 1;
        self.x = 0;
        self.y = 0;
    }
}

#[cfg(test)]
impl CombinedAlphaMap {
    fn new_blank_for_test() -> Self {
        let mut map = vec![0u8; W * W * 4];
        for px in map.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Self { map, hi: Vec::new(), x: 0, y: 0, layer: 0, has_big_alpha: true, fix_alpha: false }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blank() -> CombinedAlphaMap {
        CombinedAlphaMap {
            map: vec![0; W * W * 4],
            hi: Vec::new(),
            x: 0,
            y: 0,
            layer: 0,
            has_big_alpha: false,
            fix_alpha: true,
        }
    }

    /// The reference packs a 4-bit weight into an RGBA4444 texel (64×64 `0x6b03d0`, 32×32
    /// `0x6b08d0`), read as `n / 15`, so nibble 15 is full coverage.
    #[test]
    fn four_bit_alpha_reads_as_n_over_15() {
        let mut m = blank();
        // Low nibble first: texel 0 = 0xF, texel 1 = 0x8.
        m.ingest_small(&[0x8F; W * W / 2], 0);
        assert_eq!(m.get(0, 0, 0), 255, "nibble 15 is full coverage");
        assert_eq!(m.get(1, 0, 0), 136, "nibble 8 is 8/15");
        let mut z = blank();
        z.ingest_small(&[0x00; W * W / 2], 0);
        assert_eq!(z.get(0, 0, 0), 0);
    }

    /// Wrath RLE is byte alpha regardless of an uncompressed map's WDT-selected bit depth. Runs
    /// are bounded at 4096 even when corrupt input asks for more output.
    #[test]
    fn rle_big_alpha_stops_at_one_layer_and_handles_truncation() {
        let mut encoded = Vec::new();
        for _ in 0..32 {
            encoded.extend_from_slice(&[0xff, 0x7b]); // fill 127
        }
        encoded.extend_from_slice(&[0xff, 0x55]); // the final run is clipped to 32 texels
        let mut m = blank();
        m.has_big_alpha = true;
        m.fix_alpha = false;
        m.ingest_compressed(&encoded, 0);
        assert_eq!(m.get(0, 0, 0), 0x7b);
        assert_eq!(m.get(31, 63, 0), 0x7b);
        assert_eq!(m.get(32, 63, 0), 0x55);
        assert_eq!(m.get(63, 63, 0), 0x55);

        let mut truncated = blank();
        truncated.fix_alpha = false;
        truncated.ingest_compressed(&[0x84], 0); // fill token without its value
        assert_eq!(truncated.get(0, 0, 0), 0);
        assert_eq!(truncated.get(63, 63, 0), 0);
    }

    /// Layers 4 to 7 land in the second map, R to A; the first map keeps A = 255 and its three.
    #[test]
    fn layers_past_three_go_to_the_hi_map() {
        let mut m = CombinedAlphaMap::new_blank_for_test();
        for v in [10u8, 20, 30, 40, 50, 60, 70] {
            let mut enc = Vec::new();
            for _ in 0..32 {
                enc.extend_from_slice(&[0xff, v]);
            }
            enc.extend_from_slice(&[0xa0, v]);
            m.ingest_compressed(&enc, 0);
        }
        assert_eq!(&m.as_slice()[..4], &[10, 20, 30, 255]);
        assert_eq!(&m.hi_slice().unwrap()[..4], &[40, 50, 60, 70]);
        let mut four = CombinedAlphaMap::new_blank_for_test();
        four.ingest_compressed(&[0xff, 1, 0xff, 1], 0);
        assert!(four.hi_slice().is_none(), "four layers or fewer carry no second map");
    }
}
