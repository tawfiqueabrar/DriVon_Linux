//! Captured pixels to the frame that is sent, pure: X11 or PipeWire rows to a
//! packed BGRA image, windows painted over each other, black covers, what
//! changed, downscaling and the JPEG.

/// How one pixel is laid out in the source image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelFormat {
    /// 24 or 32 (X11 depth 24 and 32 visuals use 32; some servers pack 24).
    pub bits_per_pixel: u8,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
    /// Image byte order: true for LSBFirst (little endian).
    pub lsb_first: bool,
}

impl PixelFormat {
    /// The common X11 TrueColor layout on little-endian machines (BGRX bytes).
    pub const BGRX: PixelFormat = PixelFormat {
        bits_per_pixel: 32,
        red_mask: 0x00ff_0000,
        green_mask: 0x0000_ff00,
        blue_mask: 0x0000_00ff,
        lsb_first: true,
    };
    /// PipeWire `RGBx` / `RGBA` (bytes R, G, B, X).
    pub const RGBX: PixelFormat = PixelFormat {
        bits_per_pixel: 32,
        red_mask: 0x0000_00ff,
        green_mask: 0x0000_ff00,
        blue_mask: 0x00ff_0000,
        lsb_first: true,
    };
}

fn channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = (mask >> shift).count_ones();
    let v = (pixel & mask) >> shift;
    if bits >= 8 {
        (v >> (bits - 8)) as u8
    } else {
        ((v * 255) / ((1 << bits) - 1)) as u8
    }
}

/// Rows of `stride` bytes to a packed image. `alpha`: the fourth byte means
/// something (a window that is partly see-through); else every pixel is solid.
pub fn from_rows(
    data: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    f: PixelFormat,
    alpha: bool,
) -> Result<Bgra, String> {
    let bytes = match f.bits_per_pixel {
        32 => 4,
        24 => 3,
        other => return Err(format!("unsupported pixel size: {other} bits")),
    };
    let (w, h) = (width as usize, height as usize);
    if stride < w * bytes || data.len() < stride * h.saturating_sub(1) + w * bytes {
        return Err("short image".into());
    }
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        let row = &data[y * stride..y * stride + w * bytes];
        // The common layouts already have byte-sized channels.
        if f == PixelFormat::BGRX {
            out.extend_from_slice(row);
        } else if f == PixelFormat::RGBX {
            out.extend(row.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], p[3]]));
        } else {
            for px in row.chunks_exact(bytes) {
                let mut v = 0u32;
                for (i, b) in px.iter().enumerate() {
                    let shift = if f.lsb_first { 8 * i } else { 8 * (bytes - 1 - i) };
                    v |= u32::from(*b) << shift;
                }
                out.extend_from_slice(&[
                    channel(v, f.blue_mask),
                    channel(v, f.green_mask),
                    channel(v, f.red_mask),
                    if bytes == 4 { (v >> 24) as u8 } else { 255 },
                ]);
            }
        }
    }
    if !alpha {
        for p in out.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
    }
    Ok(Bgra {
        width,
        height,
        data: out,
    })
}

/// X11 scanline length in bytes for a ZPixmap row.
pub fn x11_stride(width: u32, bits_per_pixel: u8, scanline_pad: u8) -> usize {
    let bits = width as usize * bits_per_pixel as usize;
    let pad = scanline_pad.max(8) as usize;
    bits.div_ceil(pad) * pad / 8
}

/// Paint `src` over `dst` with its top-left corner at `at`, only inside
/// `clip` (`[x, y, w, h]` in `dst`). Colours are multiplied by their alpha
/// already, as X11 windows have them.
pub fn over(dst: &mut Bgra, src: &Bgra, at: [i64; 2], clip: [i64; 4]) {
    let x0 = clip[0].max(at[0]).max(0);
    let y0 = clip[1].max(at[1]).max(0);
    let x1 = (clip[0] + clip[2])
        .min(at[0] + i64::from(src.width))
        .min(i64::from(dst.width));
    let y1 = (clip[1] + clip[3])
        .min(at[1] + i64::from(src.height))
        .min(i64::from(dst.height));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let n = (x1 - x0) as usize * 4;
    for y in y0..y1 {
        let s = (((y - at[1]) * i64::from(src.width) + x0 - at[0]) * 4) as usize;
        let d = ((y * i64::from(dst.width) + x0) * 4) as usize;
        let (from, to) = (&src.data[s..s + n], &mut dst.data[d..d + n]);
        for (t, f) in to.as_chunks_mut::<4>().0.iter_mut().zip(from.as_chunks::<4>().0) {
            if f[3] == 255 {
                *t = *f;
            } else {
                let left = 255 - u32::from(f[3]);
                for c in 0..3 {
                    t[c] = (u32::from(f[c]) + u32::from(t[c]) * left / 255).min(255) as u8;
                }
            }
        }
    }
}

/// Packed 8-bit BGRA, `width * 4` bytes per row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bgra {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Limit the longer edge before encoding: enough to read, small enough to be
/// quick. A second resize by the model can put its pixel coordinates in a
/// different space than the sent frame.
pub const MAX_EDGE: u32 = 1440;
pub const JPEG_QUALITY: u8 = 75;

/// Finds what changed between frames, on a coarse grid of average brightness.
#[derive(Debug, Default)]
pub struct Changes {
    size: (u32, u32),
    grid: Vec<u8>,
    /// The places that differed last time, each `[x, y, w, h]`. The box around
    /// them all also holds much that did not change.
    pub spots: Vec<[i64; 4]>,
}

/// One grid cell is this many pixels wide and high.
const CELL: usize = 16;

impl Changes {
    /// The box around what differs from the previous frame, `[x, y, w, h]`:
    /// empty when nothing does, everything for a first or resized frame.
    pub fn next(&mut self, img: &Bgra) -> Vec<i64> {
        let (w, h) = (img.width as usize, img.height as usize);
        let (cols, rows) = (w.div_ceil(CELL), h.div_ceil(CELL));
        let mut sums = vec![(0u32, 0u32); cols * rows];
        // Every second pixel of every second row is enough to notice text.
        for y in (0..h).step_by(2) {
            let row = &img.data[y * w * 4..(y + 1) * w * 4];
            let line = &mut sums[y / CELL * cols..(y / CELL + 1) * cols];
            for (x, px) in row.chunks_exact(8).enumerate() {
                let cell = &mut line[x * 2 / CELL];
                cell.0 += (u32::from(px[0]) + 2 * u32::from(px[1]) + u32::from(px[2])) / 4;
                cell.1 += 1;
            }
        }
        let grid: Vec<u8> = sums.iter().map(|(s, n)| (s / (*n).max(1)) as u8).collect();
        let old = std::mem::replace(&mut self.grid, grid);
        if std::mem::replace(&mut self.size, (img.width, img.height)) != (img.width, img.height) {
            self.spots = vec![[0, 0, w as i64, h as i64]];
            return vec![0, 0, w as i64, h as i64];
        }
        self.spots.clear();
        let mut hit: Option<[usize; 4]> = None;
        for (i, (a, b)) in old.iter().zip(&self.grid).enumerate() {
            if a.abs_diff(*b) > 2 {
                let (x, y) = (i % cols, i / cols);
                let (left, top) = ((x * CELL) as i64, (y * CELL) as i64);
                match self.spots.last_mut() {
                    Some(s) if s[1] == top && s[0] + s[2] == left => s[2] += CELL as i64,
                    _ => self.spots.push([left, top, CELL as i64, CELL as i64]),
                }
                let r = hit.get_or_insert([x, y, x, y]);
                *r = [r[0].min(x), r[1].min(y), r[2].max(x), r[3].max(y)];
            }
        }
        hit.map_or(vec![], |[x1, y1, x2, y2]| {
            let (l, t) = (x1 * CELL, y1 * CELL);
            let (r, b) = (((x2 + 1) * CELL).min(w), ((y2 + 1) * CELL).min(h));
            vec![l as i64, t as i64, (r - l) as i64, (b - t) as i64]
        })
    }
}

/// Scale down until neither edge is over `max_edge` (box filter, aspect kept).
pub fn fit(src: Bgra, max_edge: u32) -> Bgra {
    let edge = max_edge.max(1);
    if src.height <= src.width.max(edge) || src.width == 0 {
        return downscale(src, edge);
    }
    // Fix the height directly. A narrow crop may already be one pixel wide.
    let width = ((src.width as u64 * edge as u64) / src.height as u64).max(1) as u32;
    resize(src, width, edge)
}

impl Bgra {
    pub fn black(width: u32, height: u32) -> Bgra {
        let mut data = vec![0u8; width as usize * height as usize * 4];
        for px in data.chunks_exact_mut(4) {
            px[3] = 255;
        }
        Bgra { width, height, data }
    }

    fn px(&self, x: u32, y: u32) -> &[u8] {
        let i = (y as usize * self.width as usize + x as usize) * 4;
        &self.data[i..i + 4]
    }
}

fn clamp_rect(r: [f64; 4], w: u32, h: u32) -> Option<[u32; 4]> {
    let x0 = r[0].floor().max(0.0) as i64;
    let y0 = r[1].floor().max(0.0) as i64;
    let x1 = ((r[0] + r[2]).ceil() as i64).min(w as i64);
    let y1 = ((r[1] + r[3]).ceil() as i64).min(h as i64);
    (x1 > x0 && y1 > y0).then_some([x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32])
}

/// The part of `src` (whose top-left pixel is at global `origin`) inside
/// `region` (global pixels).
pub fn crop(src: &Bgra, origin: [f64; 2], region: [f64; 4]) -> Result<Bgra, String> {
    let local = [region[0] - origin[0], region[1] - origin[1], region[2], region[3]];
    let [x, y, w, h] = clamp_rect(local, src.width, src.height).ok_or("capture: region outside the display")?;
    let mut data = Vec::with_capacity(w as usize * h as usize * 4);
    for row in y..y + h {
        let start = (row as usize * src.width as usize + x as usize) * 4;
        data.extend_from_slice(&src.data[start..start + w as usize * 4]);
    }
    Ok(Bgra {
        width: w,
        height: h,
        data,
    })
}

/// Paint `rects` black. They are global pixels, like `region`, which `img` shows.
pub fn cover(img: &mut Bgra, region: [f64; 4], rects: &[[f64; 4]]) {
    for r in rects {
        let local = [r[0] - region[0], r[1] - region[1], r[2], r[3]];
        let Some([x, y, w, h]) = clamp_rect(local, img.width, img.height) else {
            continue; // on another screen
        };
        for row in y..y + h {
            let start = (row as usize * img.width as usize + x as usize) * 4;
            for px in img.data[start..start + w as usize * 4].chunks_exact_mut(4) {
                px.copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    }
}

/// Scale down to at most `max_width` wide (box filter), keeping the aspect.
pub fn downscale(src: Bgra, max_width: u32) -> Bgra {
    if src.width <= max_width {
        return src;
    }
    let w = max_width;
    let h = ((src.height as u64 * w as u64) / src.width as u64).max(1) as u32;
    resize(src, w, h)
}

fn resize(src: Bgra, w: u32, h: u32) -> Bgra {
    let mut data = vec![0u8; w as usize * h as usize * 4];
    for y in 0..h {
        let y0 = y as u64 * src.height as u64 / h as u64;
        let y1 = ((y as u64 + 1) * src.height as u64 / h as u64).max(y0 + 1);
        for x in 0..w {
            let x0 = x as u64 * src.width as u64 / w as u64;
            let x1 = ((x as u64 + 1) * src.width as u64 / w as u64).max(x0 + 1);
            let mut acc = [0u64; 4];
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let p = src.px(sx as u32, sy as u32);
                    for c in 0..4 {
                        acc[c] += p[c] as u64;
                    }
                }
            }
            let n = (y1 - y0) * (x1 - x0);
            let i = (y as usize * w as usize + x as usize) * 4;
            for c in 0..4 {
                data[i + c] = (acc[c] / n) as u8;
            }
        }
    }
    Bgra {
        width: w,
        height: h,
        data,
    }
}

impl Bgra {
    pub fn jpeg(&self) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        let (w, h) = (self.width as u16, self.height as u16);
        jpeg_encoder::Encoder::new(&mut out, JPEG_QUALITY)
            .encode(&self.data, w, h, jpeg_encoder::ColorType::Bgra)
            .map_err(|e| format!("jpeg: {e}"))?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, bgr: [u8; 3]) -> Bgra {
        let mut b = Bgra::black(w, h);
        for px in b.data.chunks_exact_mut(4) {
            px[..3].copy_from_slice(&bgr);
        }
        b
    }

    #[test]
    fn a_covered_field_is_black_and_the_rest_stays() {
        let white = Bgra {
            width: 10,
            height: 4,
            data: vec![255; 160],
        };
        let mut img = white.clone();
        cover(
            &mut img,
            [100.0, 50.0, 10.0, 4.0],
            &[[102.0, 51.0, 3.0, 2.0], [500.0, 500.0, 9.0, 9.0]],
        );
        let black = |x: usize, y: usize| img.data[(y * 10 + x) * 4] == 0;
        assert!(black(2, 1) && black(4, 2));
        assert!(!black(1, 1) && !black(5, 1) && !black(2, 0) && !black(2, 3));
        let mut same = white.clone();
        cover(&mut same, [0.0, 0.0, 10.0, 4.0], &[]);
        assert_eq!(same, white);
    }

    #[test]
    fn fit_caps_the_height_of_portrait_frames() {
        // Capping only the width left the longer edge over the limit.
        for ((w, h), want) in [
            ((2160, 3840), (1080, 1920)), // was 1920x3413
            ((1600, 2560), (1200, 1920)), // was sent as it is
            ((1920, 2880), (1280, 1920)), // was sent as it is
            ((1, 2160), (1, 1920)),       // width cannot shrink any further
            ((2, 4096), (1, 1920)),
            ((1001, 3000), (640, 1920)), // round only the short edge
        ] {
            let out = fit(Bgra::black(w, h), 1920);
            assert_eq!((out.width, out.height), want, "{w}x{h}");
        }
        // Landscape frames keep the size the width cap gave them.
        for ((w, h), want) in [
            ((3840, 2160), (1920, 1080)),
            ((3440, 1440), (1920, 803)),
            ((1920, 1080), (1920, 1080)),
            ((1080, 1920), (1080, 1920)),
        ] {
            let out = fit(Bgra::black(w, h), 1920);
            assert_eq!((out.width, out.height), want, "{w}x{h}");
        }
    }

    #[test]
    fn changes_are_found_and_boxed() {
        let mut c = Changes::default();
        let mut img = Bgra::black(100, 50);
        assert_eq!(c.next(&img), [0, 0, 100, 50], "the first frame is all new");
        assert!(c.next(&img).is_empty());
        for y in 20..30 {
            for x in 40..60 {
                img.data[(y * 100 + x) * 4 + 1] = 255;
            }
        }
        assert_eq!(c.next(&img), [32, 16, 32, 16]);
        assert_eq!(c.spots, [[32, 16, 32, 16]], "neighbours are one spot");
        for x in [0, 90] {
            for y in 0..16 {
                for x in x..x + 8 {
                    img.data[(y * 100 + x) * 4 + 1] = 255;
                }
            }
        }
        assert_eq!(c.next(&img), [0, 0, 100, 16]);
        assert_eq!(c.spots, [[0, 0, 16, 16], [80, 0, 32, 16]], "not what lies between them");
        assert!(c.next(&img).is_empty());
        assert_eq!(c.next(&Bgra::black(60, 60)), [0, 0, 60, 60]);
    }

    #[test]
    fn fit_averages_rows_even_when_the_width_cannot_shrink() {
        let mut strip = Bgra::black(1, 4);
        for (i, px) in strip.data.chunks_exact_mut(4).enumerate() {
            px[0] = 20 * i as u8;
        }
        let out = fit(strip, 2);
        assert_eq!((out.width, out.height), (1, 2));
        assert_eq!(out.data, [10, 0, 0, 255, 50, 0, 0, 255]);
    }

    #[test]
    fn fit_keeps_both_edges_within_the_cap_and_the_aspect() {
        for w in 1..=40 {
            for h in 1..=40 {
                let src = Bgra::black(w, h);
                let out = fit(src.clone(), 16);
                let got = format!("{w}x{h} -> {}x{}", out.width, out.height);
                if w.max(h) <= 16 {
                    assert_eq!(out, src, "{got}");
                    continue;
                }
                if h <= w {
                    assert_eq!(out, downscale(src, 16), "{got}");
                }
                assert_eq!(out.width.max(out.height), 16, "{got}");
                assert!(out.width.min(out.height) >= 1, "{got}");
                let skew = (out.width * h).abs_diff(out.height * w);
                assert!(skew <= w.max(h), "{got}");
            }
        }
    }

    /// Frame pixel -> global point, the way the session maps a click on
    /// the frame it sent (`Mapping` in the core).
    fn click(region: [f64; 4], out: &Bgra, px: i64, py: i64) -> (f64, f64) {
        freefall_client_core::plan::Mapping {
            region,
            frame: [out.width, out.height],
        }
        .to_global(px, py)
        .unwrap()
    }

    #[test]
    fn clicks_on_a_fitted_portrait_frame_land_on_both_axes() {
        // A 2160x3840 portrait monitor to the right of a 1920-wide one. The
        // width-only cap sent this as 1920x3413, over the long-edge limit.
        let region = [1920.0, 0.0, 2160.0, 3840.0];
        let old = downscale(Bgra::black(2160, 3840), 1920);
        assert_eq!((old.width, old.height), (1920, 3413));
        let out = fit(Bgra::black(2160, 3840), 1920);
        assert_eq!((out.width, out.height), (1080, 1920));
        // Each frame pixel covers 2x2 screen pixels; its centre is +1.
        assert_eq!(click(region, &out, 0, 0), (1921.0, 1.0));
        assert_eq!(click(region, &out, 540, 960), (1920.0 + 1081.0, 1921.0));
        assert_eq!(click(region, &out, 1079, 1919), (1920.0 + 2159.0, 3839.0));
        // The bottom row of the frame reaches the bottom of the monitor,
        // and a point past the frame is refused rather than clamped.
        let map = freefall_client_core::plan::Mapping {
            region,
            frame: [out.width, out.height],
        };
        assert!(map.to_global(0, 1920).is_err());
        assert!(map.to_global(1080, 0).is_err());
        // A narrow crop that does not divide evenly keeps each axis on
        // its own scale: the last pixel still lands inside the region.
        let region = [0.0, 0.0, 1001.0, 3000.0];
        let out = fit(Bgra::black(1001, 3000), 1920);
        assert_eq!((out.width, out.height), (640, 1920));
        let (x, y) = click(region, &out, 639, 1919);
        assert!(
            (1000.0..1001.0).contains(&x) && (2998.0..3000.0).contains(&y),
            "{x},{y}"
        );
    }

    #[test]
    fn crop_takes_the_region_from_a_display_with_an_origin() {
        let mut d = solid(4, 2, [0, 0, 0]);
        let (x, y, width) = (3, 1, 4);
        d.data[(y * width + x) * 4] = 77; // pixel (3, 1)
        let c = crop(&d, [-4.0, 0.0], [-1.0, 1.0, 1.0, 1.0]).unwrap();
        assert_eq!((c.width, c.height, c.data[0]), (1, 1, 77));
        assert!(crop(&d, [0.0, 0.0], [10.0, 10.0, 5.0, 5.0]).is_err());
    }

    #[test]
    fn downscale_keeps_aspect_and_averages() {
        let mut b = solid(4, 2, [0, 0, 0]);
        b.data[0] = 200; // (0,0) blue 200
        let d = downscale(b.clone(), 2);
        assert_eq!((d.width, d.height), (2, 1));
        assert_eq!(d.data[0], 50, "four pixels averaged");
        assert_eq!(downscale(b.clone(), 1920), b, "small frames untouched");
    }

    #[test]
    fn rows_of_every_layout_become_bgra() {
        let data = [
            1, 2, 3, 91, 4, 5, 6, 92, 81, 82, 83, // two pixels and three padding bytes
            7, 8, 9, 93, 10, 11, 12, 94, // no padding after the last row
        ];
        let got = from_rows(&data, 2, 2, 11, PixelFormat::BGRX, false).unwrap();
        assert_eq!(got.data, [1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255]);
        let got = from_rows(&data, 2, 2, 11, PixelFormat::RGBX, true).unwrap();
        assert_eq!(got.data[..8], [3, 2, 1, 91, 6, 5, 4, 92]);
        assert!(from_rows(&data[..18], 2, 2, 11, PixelFormat::BGRX, false).is_err());
        assert!(from_rows(&data, 2, 2, 7, PixelFormat::BGRX, false).is_err());
        let packed = PixelFormat {
            bits_per_pixel: 24,
            ..PixelFormat::BGRX
        };
        let got = from_rows(&[1, 2, 3, 4, 5, 6], 2, 1, 6, packed, true).unwrap();
        assert_eq!(got.data, [1, 2, 3, 255, 4, 5, 6, 255]);
        let msb = PixelFormat {
            lsb_first: false,
            ..PixelFormat::BGRX
        };
        assert_eq!(
            from_rows(&[0, 1, 2, 3], 1, 1, 4, msb, false).unwrap().data,
            [3, 2, 1, 255]
        );
        assert_eq!((x11_stride(3, 32, 32), x11_stride(3, 24, 32)), (12, 12));
    }

    #[test]
    fn windows_are_painted_over_each_other_inside_the_clip() {
        let mut d = solid(4, 4, [0, 0, 100]);
        let mut glass = solid(3, 3, [50, 0, 0]);
        for p in glass.data.chunks_exact_mut(4) {
            p[3] = 0; // adds its colour and lets everything through
        }
        over(&mut d, &solid(3, 3, [9, 9, 9]), [2, 2], [0, 0, 4, 3]);
        over(&mut d, &glass, [-1, -1], [0, 0, 1, 4]);
        let px = |x: usize, y: usize| d.data[(y * 4 + x) * 4..][..3].to_vec();
        assert_eq!(px(0, 0), [50, 0, 100]);
        assert_eq!(px(1, 0), [0, 0, 100]);
        assert_eq!((px(3, 2), px(3, 3)), (vec![9, 9, 9], vec![0, 0, 100]));
        assert_eq!(&d.jpeg().unwrap()[..2], &[0xff, 0xd8]);
    }
}
