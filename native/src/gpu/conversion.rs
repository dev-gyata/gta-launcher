//! Bounded CPU texture conversion. Validate the whole upload before writing any tiles.
use super::bc_decode::{BcKind, decode_bc};
use anyhow::{Result, ensure};

pub const SCRATCH_LIMIT: usize = 4 * 1024 * 1024;
#[derive(Clone, Copy)]
pub enum Conversion {
    Bc(BcKind),
    Alpha,
}
#[derive(Default)]
pub struct Scratch {
    data: Vec<u8>,
    pub peak: usize,
}
impl Scratch {
    pub fn convert(
        &mut self,
        kind: Conversion,
        source: &[u8],
        pitch_rows: (usize, usize),
        extent: (u32, u32, u32),
        mut upload: impl FnMut(u32, u32, u32, u32, u32, &[u8], u32),
    ) -> Result<()> {
        let (pitch, rows) = pitch_rows;
        let (width, height, depth) = extent;
        ensure!(
            width > 0 && height > 0 && depth > 0,
            "empty texture conversion"
        );
        let (block, bytes, texel) = match kind {
            Conversion::Bc(k) => (4usize, k.block_bytes(), k.texel_bytes()),
            Conversion::Alpha => (1, 1, 4),
        };
        let columns = (width as usize).div_ceil(block);
        let needed_rows = (height as usize).div_ceil(block);
        ensure!(
            pitch
                >= columns
                    .checked_mul(bytes)
                    .ok_or_else(|| anyhow::anyhow!("texture pitch overflow"))?
                && rows >= needed_rows,
            "texture source pitch too small"
        );
        let slice = pitch
            .checked_mul(rows)
            .ok_or_else(|| anyhow::anyhow!("texture slice overflow"))?;
        let end = (depth as usize - 1)
            .checked_mul(slice)
            .and_then(|n| n.checked_add((needed_rows - 1).checked_mul(pitch)?))
            .and_then(|n| n.checked_add(columns.checked_mul(bytes)?));
        ensure!(
            end.is_some_and(|n| n <= source.len()),
            "texture source truncated"
        );
        let tile_width = (width as usize).min(SCRATCH_LIMIT / (block * texel));
        let tile_width = if tile_width < width as usize {
            tile_width / block * block
        } else {
            tile_width
        };
        let tile_height = ((SCRATCH_LIMIT / (tile_width * texel)) / block * block)
            .max(block)
            .min(height as usize);
        for z in 0..depth {
            for y in (0..height as usize).step_by(tile_height) {
                for x in (0..width as usize).step_by(tile_width) {
                    let w = tile_width.min(width as usize - x);
                    let h = tile_height.min(height as usize - y);
                    let out_pitch = w * texel;
                    let size = out_pitch * h;
                    if self.data.capacity() < size {
                        self.data.reserve_exact(size - self.data.len());
                    }
                    self.data.resize(size, 0);
                    self.peak = self.peak.max(self.data.capacity());
                    let offset = z as usize * slice + y / block * pitch + x / block * bytes;
                    match kind {
                        Conversion::Bc(k) => decode_bc(
                            k,
                            source,
                            offset,
                            pitch,
                            w as u32,
                            h as u32,
                            &mut self.data,
                            out_pitch,
                        )?,
                        Conversion::Alpha => {
                            self.data.fill(0);
                            for row in 0..h {
                                for col in 0..w {
                                    self.data[row * out_pitch + col * 4 + 3] =
                                        source[offset + row * pitch + col];
                                }
                            }
                        }
                    }
                    upload(
                        x as u32,
                        y as u32,
                        z,
                        w as u32,
                        h as u32,
                        &self.data,
                        out_pitch as u32,
                    );
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tiled_matches_all_bc_formats_and_small_mips() {
        for kind in [
            BcKind::Bc1,
            BcKind::Bc2,
            BcKind::Bc3,
            BcKind::Bc4,
            BcKind::Bc5,
            BcKind::Bc6h,
            BcKind::Bc7,
        ] {
            for (w, h) in [(1u32, 1u32), (7, 9), (1031, 1041), (300001, 5)] {
                let pitch = w.div_ceil(4) as usize * kind.block_bytes() + 16;
                let rows = h.div_ceil(4) as usize + 2;
                let source: Vec<u8> = (0..pitch * rows * 2)
                    .map(|i| i.wrapping_mul(71) as u8)
                    .collect();
                let out_pitch = w as usize * kind.texel_bytes();
                let mut expected = vec![0; out_pitch * h as usize * 2];
                let mut actual = expected.clone();
                for z in 0..2 {
                    decode_bc(
                        kind,
                        &source,
                        z * pitch * rows,
                        pitch,
                        w,
                        h,
                        &mut expected[z * out_pitch * h as usize..],
                        out_pitch,
                    )
                    .unwrap();
                }
                let mut scratch = Scratch::default();
                scratch
                    .convert(
                        Conversion::Bc(kind),
                        &source,
                        (pitch, rows),
                        (w, h, 2),
                        |x, y, z, tw, th, data, bpr| {
                            for row in 0..th as usize {
                                let dst = (z as usize * h as usize + y as usize + row) * out_pitch
                                    + x as usize * kind.texel_bytes();
                                let n = tw as usize * kind.texel_bytes();
                                actual[dst..dst + n].copy_from_slice(
                                    &data[row * bpr as usize..row * bpr as usize + n],
                                );
                            }
                        },
                    )
                    .unwrap();
                assert_eq!(actual, expected);
                assert!(scratch.peak <= SCRATCH_LIMIT);
            }
        }
    }
    #[test]
    fn alpha_slices_and_invalid_bounds() {
        let mut s = Scratch::default();
        let mut actual = Vec::new();
        s.convert(
            Conversion::Alpha,
            &[1, 2, 0, 3, 4, 0, 5, 6, 0, 7, 8],
            (3, 2),
            (2, 2, 2),
            |_, _, _, _, _, data, _| actual.extend_from_slice(data),
        )
        .unwrap();
        assert_eq!(
            actual
                .as_chunks::<4>()
                .0
                .iter()
                .map(|v| v[3])
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5, 6, 7, 8]
        );
        for (pitch, rows, length) in [(1, 2, 12), (3, 1, 12), (3, 2, 10), (usize::MAX, 2, 12)] {
            let mut called = false;
            assert!(
                s.convert(
                    Conversion::Alpha,
                    &vec![0; length],
                    (pitch, rows),
                    (2, 2, 2),
                    |_, _, _, _, _, _, _| called = true
                )
                .is_err()
            );
            assert!(!called);
        }
    }
}
