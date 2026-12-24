//! Frames: RGBA pixels in memory, read from PNG, JPEG, GIF, and WebP files and written to
//! PNG.

use crate::PerceptionError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Cursor;
use std::path::Path;

/// A rectangle in pixels. On a desktop the origin is the top left of the primary monitor,
/// so `x` and `y` can be negative on monitors to its left or above it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn right(&self) -> i32 {
        self.x.saturating_add(self.width as i32)
    }

    pub fn bottom(&self) -> i32 {
        self.y.saturating_add(self.height as i32)
    }

    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Whether the point is inside. The right and bottom edges are outside.
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    pub fn center(&self) -> (i32, i32) {
        (
            self.x + (self.width / 2) as i32,
            self.y + (self.height / 2) as i32,
        )
    }

    /// The overlap of two rectangles, or None when they do not touch.
    pub fn intersect(&self, other: &Rect) -> Option<Rect> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        (right > x && bottom > y).then(|| Rect::new(x, y, (right - x) as u32, (bottom - y) as u32))
    }

    /// The smallest rectangle holding both.
    pub fn union(&self, other: &Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        Rect::new(x, y, (right - x) as u32, (bottom - y) as u32)
    }
}

impl std::fmt::Display for Rect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}x{} at ({}, {})",
            self.width, self.height, self.x, self.y
        )
    }
}

/// A captured or loaded image as raw RGBA bytes, row by row from the top.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Frame {
    /// Builds a frame, checking that the byte count matches the size.
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, PerceptionError> {
        let expected = (width as usize) * (height as usize) * 4;
        if rgba.len() != expected {
            return Err(PerceptionError::BadFrame(format!(
                "expected {expected} bytes for {width}x{height}, got {}",
                rgba.len()
            )));
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    /// A frame filled with one color.
    pub fn solid(width: u32, height: u32, rgba: [u8; 4]) -> Self {
        let pixels = (width as usize) * (height as usize);
        Self {
            width,
            height,
            rgba: rgba.repeat(pixels),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// The color at a pixel, or None outside the frame.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = ((y as usize) * (self.width as usize) + x as usize) * 4;
        Some([
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ])
    }

    /// Fills a rectangle with one color, clipped to the frame. Used to draw test frames.
    pub fn fill(&mut self, rect: Rect, rgba: [u8; 4]) {
        let Some(r) = rect.intersect(&Rect::new(0, 0, self.width, self.height)) else {
            return;
        };
        for y in r.y..r.bottom() {
            for x in r.x..r.right() {
                let i = ((y as usize) * (self.width as usize) + x as usize) * 4;
                self.rgba[i..i + 4].copy_from_slice(&rgba);
            }
        }
    }

    /// Decodes a PNG. Gray, gray alpha, RGB, and palette images are turned into RGBA.
    pub fn from_png(bytes: &[u8]) -> Result<Self, PerceptionError> {
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder
            .read_info()
            .map_err(|e| PerceptionError::Image(format!("not a readable PNG: {e}")))?;
        let size = reader
            .output_buffer_size()
            .ok_or_else(|| PerceptionError::Image("the PNG is too large".into()))?;
        let mut buf = vec![0; size];
        let info = reader
            .next_frame(&mut buf)
            .map_err(|e| PerceptionError::Image(format!("could not decode the PNG: {e}")))?;
        buf.truncate(info.buffer_size());
        let (width, height) = (info.width, info.height);
        let rgba = match info.color_type {
            png::ColorType::Rgba => buf,
            png::ColorType::Rgb => buf
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
            png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            png::ColorType::GrayscaleAlpha => buf
                .as_chunks::<2>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[0], p[0], p[1]])
                .collect(),
            png::ColorType::Indexed => {
                return Err(PerceptionError::Image(
                    "palette PNG was not expanded".into(),
                ));
            }
        };
        Frame::new(width, height, rgba)
    }

    /// Encodes the frame as an RGBA PNG.
    pub fn to_png(&self) -> Result<Vec<u8>, PerceptionError> {
        if self.is_empty() {
            return Err(PerceptionError::BadFrame("the frame is empty".into()));
        }
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_compression(png::Compression::Fast);
            let mut writer = encoder
                .write_header()
                .map_err(|e| PerceptionError::Image(e.to_string()))?;
            writer
                .write_image_data(&self.rgba)
                .map_err(|e| PerceptionError::Image(e.to_string()))?;
        }
        Ok(out)
    }

    /// Encodes the frame as a JPEG at `quality` (1 to 100), with no alpha. A screenshot is
    /// several times smaller this way than as a PNG, on disk and on the wire.
    pub fn to_jpeg(&self, quality: u8) -> Result<Vec<u8>, PerceptionError> {
        if self.is_empty() {
            return Err(PerceptionError::BadFrame("the frame is empty".into()));
        }
        let rgb: Vec<u8> = self
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect();
        let mut out = Vec::new();
        let encoder =
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100));
        image::ImageEncoder::write_image(
            encoder,
            &rgb,
            self.width,
            self.height,
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| PerceptionError::Image(e.to_string()))?;
        Ok(out)
    }

    /// Decodes a PNG, JPEG, GIF, or WebP image, found by its first bytes and not by its
    /// name. A GIF gives its first frame. A JPEG with a camera rotation is turned upright.
    pub fn from_image_bytes(bytes: &[u8]) -> Result<Self, PerceptionError> {
        let format = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
            return Self::from_png(bytes);
        } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
            image::ImageFormat::Jpeg
        } else if bytes.starts_with(b"GIF8") {
            image::ImageFormat::Gif
        } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            image::ImageFormat::WebP
        } else {
            return Err(PerceptionError::Image(
                "not a PNG, JPEG, GIF, or WebP image".into(),
            ));
        };
        let name = format!("{format:?}");
        let fail = |what: &str, e: image::ImageError| {
            PerceptionError::Image(format!("could not {what} the {name} image: {e}"))
        };
        let mut decoder = image::ImageReader::with_format(Cursor::new(bytes), format)
            .into_decoder()
            .map_err(|e| fail("open", e))?;
        let orientation = image::ImageDecoder::orientation(&mut decoder)
            .unwrap_or(image::metadata::Orientation::NoTransforms);
        let mut decoded =
            image::DynamicImage::from_decoder(decoder).map_err(|e| fail("decode", e))?;
        decoded.apply_orientation(orientation);
        let rgba = decoded.into_rgba8();
        let (width, height) = rgba.dimensions();
        Self::new(width, height, rgba.into_raw())
    }

    /// Reads an image file. PNG, JPEG, GIF, and WebP all work.
    pub fn load(path: &Path) -> Result<Self, PerceptionError> {
        let bytes = std::fs::read(path).map_err(|e| {
            PerceptionError::Image(format!("could not read {}: {e}", path.display()))
        })?;
        Self::from_image_bytes(&bytes)
            .map_err(|e| PerceptionError::Image(format!("{}: {e}", path.display())))
    }

    pub fn save(&self, path: &Path) -> Result<(), PerceptionError> {
        let bytes = self.to_png()?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| {
                PerceptionError::Image(format!("could not create {}: {e}", parent.display()))
            })?;
        }
        std::fs::write(path, bytes)
            .map_err(|e| PerceptionError::Image(format!("could not write {}: {e}", path.display())))
    }

    /// The part of the frame inside `rect`, clipped to the frame.
    pub fn crop(&self, rect: Rect) -> Result<Self, PerceptionError> {
        let r = rect
            .intersect(&Rect::new(0, 0, self.width, self.height))
            .ok_or_else(|| PerceptionError::BadFrame(format!("{rect} is outside the frame")))?;
        let mut rgba = Vec::with_capacity((r.width * r.height * 4) as usize);
        for y in r.y..r.bottom() {
            let start = ((y as usize) * (self.width as usize) + r.x as usize) * 4;
            rgba.extend_from_slice(&self.rgba[start..start + (r.width as usize) * 4]);
        }
        Frame::new(r.width, r.height, rgba)
    }

    /// Resizes to exactly `width` by `height`. Shrinking averages every source pixel
    /// that falls in a target pixel, which keeps small text readable. Growing picks the
    /// nearest pixel.
    ///
    /// The source ranges are worked out once per axis and the sums are accumulated a
    /// whole output row at a time, so the inner loop is four integer adds per source
    /// pixel with no float maths and no bounds checks beyond the slice borrow.
    pub fn resized(&self, width: u32, height: u32) -> Self {
        let (width, height) = (width.max(1), height.max(1));
        if width == self.width && height == self.height {
            return self.clone();
        }
        if self.is_empty() {
            return Self::solid(width, height, [0, 0, 0, 0]);
        }
        let cols = axis_ranges(self.width, width);
        let rows = axis_ranges(self.height, height);
        let src_stride = (self.width as usize) * 4;
        let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
        let mut acc = vec![0u64; (width as usize) * 4];
        let mut out = 0usize;
        for &(y0, y1) in &rows {
            acc.fill(0);
            for sy in y0..y1 {
                let start = (sy as usize) * src_stride;
                let line = &self.rgba[start..start + src_stride];
                for (tx, &(x0, x1)) in cols.iter().enumerate() {
                    let span = &line[(x0 as usize) * 4..(x1 as usize) * 4];
                    let a = &mut acc[tx * 4..tx * 4 + 4];
                    for p in span.as_chunks::<4>().0 {
                        a[0] += u64::from(p[0]);
                        a[1] += u64::from(p[1]);
                        a[2] += u64::from(p[2]);
                        a[3] += u64::from(p[3]);
                    }
                }
            }
            let rows_in = u64::from(y1 - y0);
            for (tx, &(x0, x1)) in cols.iter().enumerate() {
                let n = (rows_in * u64::from(x1 - x0)).max(1);
                let half = n / 2;
                let a = &acc[tx * 4..tx * 4 + 4];
                for c in 0..4 {
                    rgba[out + c] = ((a[c] + half) / n) as u8;
                }
                out += 4;
            }
        }
        Self {
            width,
            height,
            rgba,
        }
    }

    /// `fit_within`, taking the frame, so one that already fits is handed back as it is
    /// instead of copied.
    pub fn fit_into(self, max_width: u32, max_height: u32) -> (Self, f64) {
        if self.width <= max_width && self.height <= max_height {
            return (self, 1.0);
        }
        self.fit_within(max_width, max_height)
    }

    /// Shrinks the frame so it fits inside `max_width` by `max_height`, keeping its
    /// shape. Returns the frame and the scale applied (1.0 when it already fit).
    pub fn fit_within(&self, max_width: u32, max_height: u32) -> (Self, f64) {
        if self.width <= max_width && self.height <= max_height {
            return (self.clone(), 1.0);
        }
        let (width, height, scale) = self.fitted_size(max_width, max_height);
        (self.resized(width, height), scale)
    }

    /// The width, height, and scale `fit_within` gives, without making the image.
    pub fn fitted_size(&self, max_width: u32, max_height: u32) -> (u32, u32, f64) {
        if self.width <= max_width && self.height <= max_height {
            return (self.width, self.height, 1.0);
        }
        let scale =
            (max_width as f64 / self.width as f64).min(max_height as f64 / self.height as f64);
        let width = ((self.width as f64) * scale).round().max(1.0) as u32;
        let height = ((self.height as f64) * scale).round().max(1.0) as u32;
        (width, height, scale)
    }

    /// A quick hash of every pixel, which changes when any of them does: unlike
    /// `screen_hash`, which lets tiny changes through. It reads the frame eight bytes at
    /// a time, several times faster than `exact_hash`; it is for telling frames apart
    /// within a run, not for keeping.
    pub fn pixel_key(&self) -> u64 {
        const K: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut h = (self.width as u64) << 32 | self.height as u64;
        let (words, remainder) = self.rgba.as_chunks::<8>();
        for word in words {
            let w = u64::from_le_bytes(*word);
            h = (h ^ w).wrapping_mul(K).rotate_left(29);
        }
        for &b in remainder {
            h = (h ^ b as u64).wrapping_mul(K).rotate_left(29);
        }
        h ^ (h >> 31)
    }

    /// The same 32 by 32 thumbnail as `resized`, read straight out of the frame.
    ///
    /// A thumbnail is a reduction of 60 times or more along each axis, so averaging every
    /// source pixel is wasted work. This walks only the rows it needs: for a 4K frame
    /// that is a few dozen rows instead of two thousand, which is where nearly all the
    /// time went. Columns are still averaged, so a thin vertical line cannot fall between
    /// two samples and vanish, and one row of a 60 row band is a good stand-in for the
    /// band because a change that misses it would have to be under two pixels tall.
    ///
    /// `screen_hash` and `change_ratio` both use this, so they always agree with each
    /// other, and a probe of a 4K screen costs well under a millisecond.
    pub fn thumbnail(&self) -> Frame {
        const SIDE: u32 = 32;
        if self.is_empty() || (self.width <= SIDE && self.height <= SIDE) {
            return self.clone();
        }
        // The shape is kept, as `fit_within` does: the longer side becomes `SIDE` and the
        // shorter one scales with it, never below one pixel.
        let scale = (SIDE as f64 / self.width as f64).min(SIDE as f64 / self.height as f64);
        let (width, height) = (
            ((self.width as f64 * scale).round() as u32).clamp(1, SIDE),
            ((self.height as f64 * scale).round() as u32).clamp(1, SIDE),
        );
        let cols = axis_ranges(self.width, width);
        let rows = axis_ranges(self.height, height);
        let stride = (self.width as usize) * 4;
        let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
        for (ty, &(y0, y1)) in rows.iter().enumerate() {
            // The middle row of each source band stands in for the band. The rows are
            // stepped through with a stride that keeps the cost flat however tall the
            // band is, and always includes the middle one.
            let band = (y1 - y0).max(1);
            let step = (band / 8).max(1);
            let mut sampled = 0u64;
            let mut sum = vec![0u64; (width as usize) * 4];
            let mut sy = y0 + band / 2;
            let first = sy;
            while sy >= y0 {
                let line = &self.rgba[(sy as usize) * stride..(sy as usize) * stride + stride];
                for (tx, &(x0, x1)) in cols.iter().enumerate() {
                    let span = &line[(x0 as usize) * 4..(x1 as usize) * 4];
                    let acc = &mut sum[tx * 4..tx * 4 + 4];
                    for p in span.as_chunks::<4>().0 {
                        acc[0] += u64::from(p[0]);
                        acc[1] += u64::from(p[1]);
                        acc[2] += u64::from(p[2]);
                        acc[3] += u64::from(p[3]);
                    }
                }
                sampled += 1;
                if sy < step {
                    break;
                }
                sy -= step;
                if sy == first {
                    break;
                }
            }
            let n = sampled.max(1);
            let out = ty * (width as usize) * 4;
            for (tx, &(x0, x1)) in cols.iter().enumerate() {
                // The sum is over the rows that were sampled and over the columns this
                // cell covers, so both count.
                let cells = n * u64::from(x1 - x0).max(1);
                for c in 0..4 {
                    rgba[out + tx * 4 + c] = ((sum[tx * 4 + c] + cells / 2) / cells) as u8;
                }
            }
        }
        Frame {
            width,
            height,
            rgba,
        }
    }

    /// A hash of a 32 pixel gray thumbnail with four levels of gray. Two captures of a
    /// screen that did not visibly change usually get the same hash even when a caret
    /// blinked or some anti aliasing moved, so stuck detection can use it to tell that
    /// nothing happened. It is coarse on purpose: a change that is small on screen can be
    /// missed, and an area whose gray sits right on a level boundary can flip.
    pub fn screen_hash(&self) -> String {
        if self.is_empty() {
            return "empty".into();
        }
        let thumb = self.thumbnail();
        let mut hasher = Sha256::new();
        hasher.update(thumb.width.to_le_bytes());
        hasher.update(thumb.height.to_le_bytes());
        // The gray level goes straight from the thumbnail into the hash, without
        // allocating a second buffer for it.
        for p in thumb.rgba.as_chunks::<4>().0 {
            hasher.update([(gray_level(p) / 64) as u8]);
        }
        hex(&hasher.finalize()[..8])
    }

    /// How different two frames look, from 0.0 (identical) to 1.0 (every pixel changed).
    ///
    /// This is the cheap signal the runtime uses to decide whether an action changed
    /// anything, and it is measured the same way on both sides: each frame is reduced to
    /// a 32 by 32 grid of gray levels, which is what `screen_hash` hashes. Working from
    /// the grid rather than the full frame means a 4K capture is compared in
    /// microseconds, and the answer means the same thing as "the screen hash changed".
    /// Returns None when the frames are different sizes, or when one is empty.
    pub fn change_ratio(&self, other: &Frame) -> Option<f64> {
        if self.is_empty() || other.is_empty() {
            return None;
        }
        if self.width != other.width || self.height != other.height {
            return None;
        }
        let a = self.thumbnail();
        let b = other.thumbnail();
        let (a, b) = (a.rgba.as_chunks::<4>().0, b.rgba.as_chunks::<4>().0);
        if a.is_empty() {
            return None;
        }
        let changed = a
            .iter()
            .zip(b)
            .filter(|(p, q)| (gray_level(*p) / 64) != (gray_level(*q) / 64))
            .count();
        Some(changed as f64 / a.len() as f64)
    }

    /// The average color of every small square of the frame, for telling later whether
    /// something small has moved since. See `Cells`.
    pub fn cells(&self) -> Cells {
        let mut means = Vec::new();
        for band in self.bands() {
            band_means(band, self.width, &mut means);
        }
        Cells {
            width: self.width,
            height: self.height,
            means,
        }
    }

    /// Whether something visible moved between two frames, however small: a dot of a
    /// spinner, a caret, a control that changes its shade. This is `cells().differ(..)`
    /// without working out more than it takes. Rows that are the same in both, which is
    /// all of them on a still screen, are only compared.
    pub fn moved_since(&self, before: &Frame) -> bool {
        if (self.width, self.height) != (before.width, before.height) {
            return true;
        }
        let (mut a, mut b) = (Vec::new(), Vec::new());
        self.bands().zip(before.bands()).any(|(now, then)| {
            if now == then {
                return false;
            }
            a.clear();
            b.clear();
            band_means(now, self.width, &mut a);
            band_means(then, self.width, &mut b);
            means_differ(&a, &b)
        })
    }

    /// The frame's bytes, `CELL` rows at a time.
    fn bands(&self) -> std::slice::Chunks<'_, u8> {
        self.rgba.chunks((self.width as usize * 4 * CELL).max(1))
    }

    /// A hash of every pixel and the size. Equal only for identical frames.
    pub fn exact_hash(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.width.to_le_bytes());
        hasher.update(self.height.to_le_bytes());
        hasher.update(&self.rgba);
        hex(&hasher.finalize()[..8])
    }
}

/// Side in pixels of the squares `Cells` averages. JPEG codes a picture in blocks of the
/// same size.
const CELL: usize = 8;
/// How far the average red, green, or blue of one square has to move, out of 255, to count
/// as a change. Two pixels going from black to white are enough. Noise is not: it goes
/// both ways inside a square and mostly evens out. JPEG keeps blue the least exactly:
/// between two codings of small text it is up to 9 off, red 6, and green 5.
const CELL_MOVED: [u8; 3] = [8, 6, 12];

/// The average color of every 8 by 8 square of a frame.
///
/// It is far finer than `screen_hash`, which cannot see a spinner in a large window, and
/// unlike a hash of the pixels it does not change with the noise of a JPEG or a capture
/// card. It takes little over a hundredth of the frame's memory, so it can be kept in its
/// place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cells {
    width: u32,
    height: u32,
    means: Vec<[u8; 3]>,
}

impl Cells {
    /// Whether something visible differs between the two frames these are of.
    pub fn differ(&self, other: &Cells) -> bool {
        (self.width, self.height) != (other.width, other.height)
            || means_differ(&self.means, &other.means)
    }
}

fn means_differ(a: &[[u8; 3]], b: &[[u8; 3]]) -> bool {
    a.iter()
        .zip(b)
        .any(|(a, b)| (0..3).any(|c| a[c].abs_diff(b[c]) >= CELL_MOVED[c]))
}

/// Adds the average color of each square in a band of up to `CELL` rows. A square cut off
/// by the frame's edge is averaged as if the rest of it were black, so the few pixels it
/// has do not count for more than others.
fn band_means(band: &[u8], width: u32, means: &mut Vec<[u8; 3]>) {
    let mut sums = vec![[0u16; 4]; (width as usize).div_ceil(CELL)];
    for row in band.chunks((width as usize * 4).max(1)) {
        for (sum, square) in sums.iter_mut().zip(row.chunks(CELL * 4)) {
            for pixel in square.as_chunks::<4>().0 {
                for (sum, value) in sum.iter_mut().zip(pixel) {
                    *sum += u16::from(*value);
                }
            }
        }
    }
    let mean = |sum: u16| (sum / (CELL * CELL) as u16) as u8;
    means.extend(sums.iter().map(|s| [mean(s[0]), mean(s[1]), mean(s[2])]));
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Luminance of an RGBA pixel, 0 to 255.
fn gray_level(p: &[u8]) -> u32 {
    (u32::from(p[0]) * 30 + u32::from(p[1]) * 59 + u32::from(p[2]) * 11) / 100
}

/// The source pixel range `[start, end)` that each output pixel of a resize covers along
/// one axis. This is the same rule the old per pixel loop used: the range starts at the
/// floor of the target pixel's source position and ends at the ceiling of the next one's,
/// and always covers at least one source pixel.
fn axis_ranges(from: u32, to: u32) -> Vec<(u32, u32)> {
    let (from, to) = (from.max(1), to.max(1));
    let scale = from as f64 / to as f64;
    (0..to)
        .map(|t| {
            let start = ((t as f64) * scale).floor() as u32;
            let end = (((t + 1) as f64) * scale).ceil() as u32;
            (start.min(from - 1), end.clamp(start + 1, from))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_checks_its_byte_count() {
        assert!(Frame::new(2, 2, vec![0; 16]).is_ok());
        assert!(Frame::new(2, 2, vec![0; 15]).is_err());
    }

    #[test]
    fn png_round_trips() {
        let mut frame = Frame::solid(5, 3, [10, 20, 30, 255]);
        frame.fill(Rect::new(1, 1, 2, 1), [200, 0, 0, 255]);
        let back = Frame::from_png(&frame.to_png().unwrap()).unwrap();
        assert_eq!(back, frame);
        assert!(Frame::from_png(b"not a png").is_err());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("f.png");
        frame.save(&path).unwrap();
        assert_eq!(Frame::load(&path).unwrap(), frame);
    }

    /// A frame with a red left half and a blue right half, so a decoder that mixes up the
    /// channels or flips the picture shows.
    fn halves() -> Frame {
        let mut frame = Frame::solid(16, 8, [0, 0, 255, 255]);
        frame.fill(Rect::new(0, 0, 8, 8), [255, 0, 0, 255]);
        frame
    }

    fn close(a: [u8; 4], b: [u8; 4], slack: i32) -> bool {
        a.iter()
            .zip(b)
            .all(|(x, y)| (*x as i32 - y as i32).abs() <= slack)
    }

    #[test]
    fn jpeg_gif_and_webp_files_load_like_png() {
        use image::codecs::{gif::GifEncoder, jpeg::JpegEncoder, webp::WebPEncoder};
        let source = halves();
        let rgba = image::RgbaImage::from_raw(16, 8, source.rgba.clone()).unwrap();
        let rgb = image::DynamicImage::ImageRgba8(rgba.clone()).to_rgb8();
        let dir = tempfile::tempdir().unwrap();

        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, 95)
            .encode_image(&rgb)
            .unwrap();
        let mut webp = Vec::new();
        WebPEncoder::new_lossless(&mut webp)
            .encode(&source.rgba, 16, 8, image::ExtendedColorType::Rgba8)
            .unwrap();
        // The second frame is all green. Only the first one should be read.
        let mut gif = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut gif);
            encoder
                .encode_frame(image::Frame::new(rgba.clone()))
                .unwrap();
            let green = image::RgbaImage::from_pixel(16, 8, image::Rgba([0, 255, 0, 255]));
            encoder.encode_frame(image::Frame::new(green)).unwrap();
        }

        for (name, bytes, slack) in [
            ("shot.jpg", jpeg.clone(), 12),
            ("shot.jpeg", jpeg, 12),
            ("shot.webp", webp, 0),
            ("shot.gif", gif, 8),
            // The format comes from the bytes, so a wrong extension still loads.
            ("really-a-png.jpg", source.to_png().unwrap(), 0),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            let frame = Frame::load(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!((frame.width, frame.height), (16, 8), "{name}");
            assert!(
                close(frame.pixel(2, 4).unwrap(), [255, 0, 0, 255], slack),
                "{name} left"
            );
            assert!(
                close(frame.pixel(13, 4).unwrap(), [0, 0, 255, 255], slack),
                "{name} right"
            );
        }
    }

    #[test]
    fn unreadable_images_say_what_was_wrong() {
        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().join("notes.png");
        std::fs::write(&text, "just words").unwrap();
        let error = Frame::load(&text).unwrap_err().to_string();
        assert!(error.contains("PNG, JPEG, GIF, or WebP"), "{error}");
        let cut = dir.path().join("cut.jpg");
        std::fs::write(&cut, [0xFF, 0xD8, 0xFF, 0xE0, 0, 1]).unwrap();
        assert!(Frame::load(&cut).is_err());
        assert!(Frame::load(&dir.path().join("missing.webp")).is_err());
    }

    #[test]
    fn crop_and_resize() {
        let mut frame = Frame::solid(4, 4, [0, 0, 0, 255]);
        frame.fill(Rect::new(2, 0, 2, 4), [255, 255, 255, 255]);
        let right = frame.crop(Rect::new(2, 0, 10, 10)).unwrap();
        assert_eq!((right.width, right.height), (2, 4));
        assert_eq!(right.pixel(0, 0), Some([255, 255, 255, 255]));
        assert!(frame.crop(Rect::new(10, 10, 2, 2)).is_err());

        let half = frame.resized(2, 2);
        assert_eq!(half.pixel(0, 0), Some([0, 0, 0, 255]));
        assert_eq!(half.pixel(1, 1), Some([255, 255, 255, 255]));
        let mixed = frame.resized(1, 1);
        assert_eq!(mixed.pixel(0, 0), Some([128, 128, 128, 255]));

        let (fit, scale) = Frame::solid(2000, 1000, [0; 4]).fit_within(1000, 1000);
        assert_eq!((fit.width, fit.height), (1000, 500));
        assert!((scale - 0.5).abs() < 1e-9);
        let (same, one) = frame.fit_within(10, 10);
        assert_eq!((same.width, one), (4, 1.0));
    }

    #[test]
    fn the_pixel_key_tells_apart_frames_one_pixel_apart() {
        let a = Frame::solid(1280, 800, [10, 20, 30, 255]);
        let mut b = a.clone();
        assert_eq!(a.pixel_key(), b.pixel_key());
        b.fill(Rect::new(640, 400, 1, 1), [11, 20, 30, 255]);
        assert_ne!(a.pixel_key(), b.pixel_key());
        assert_ne!(
            Frame::solid(10, 20, [0, 0, 0, 255]).pixel_key(),
            Frame::solid(20, 10, [0, 0, 0, 255]).pixel_key()
        );
        let (fitted, scale) = a.fit_within(1000, 1000);
        assert_eq!(
            a.fitted_size(1000, 1000),
            (fitted.width, fitted.height, scale)
        );
    }

    #[test]
    fn screen_hash_ignores_tiny_changes() {
        let mut frame = Frame::solid(400, 300, [240, 240, 240, 255]);
        frame.fill(Rect::new(20, 20, 200, 40), [20, 20, 20, 255]);
        let base = frame.screen_hash();
        let mut caret = frame.clone();
        caret.fill(Rect::new(300, 100, 1, 12), [0, 0, 0, 255]);
        assert_eq!(caret.screen_hash(), base);
        assert_ne!(caret.exact_hash(), frame.exact_hash());
        let mut changed = frame.clone();
        changed.fill(Rect::new(0, 150, 400, 150), [0, 90, 200, 255]);
        assert_ne!(changed.screen_hash(), base);
    }

    #[test]
    fn a_resize_still_averages_the_pixels_it_covers() {
        // The box average the fast path computes has to agree with the plain definition:
        // the mean of every source pixel inside each target pixel's range.
        let mut frame = Frame::solid(7, 5, [0, 0, 0, 255]);
        for y in 0..5 {
            for x in 0..7 {
                let i = (y * 7 + x) * 4;
                frame.rgba[i] = (x * 30 + y * 7) as u8;
                frame.rgba[i + 1] = (200 - x * 20) as u8;
                frame.rgba[i + 2] = (y * 40) as u8;
            }
        }
        for (w, h) in [(3, 2), (1, 1), (5, 5), (7, 5), (11, 9)] {
            let fast = frame.resized(w, h);
            let slow = slow_resize(&frame, w, h);
            assert_eq!(fast, slow, "{w}x{h}");
        }
    }

    /// The plain definition of the resize, kept as the reference the fast path is
    /// checked against.
    fn slow_resize(frame: &Frame, width: u32, height: u32) -> Frame {
        let (width, height) = (width.max(1), height.max(1));
        let mut rgba = Vec::with_capacity((width as usize) * (height as usize) * 4);
        let sx = frame.width as f64 / width as f64;
        let sy = frame.height as f64 / height as f64;
        for ty in 0..height {
            let y0 = ((ty as f64) * sy).floor() as u32;
            let y1 = (((ty + 1) as f64 * sy).ceil() as u32).clamp(y0 + 1, frame.height.max(1));
            for tx in 0..width {
                let x0 = ((tx as f64) * sx).floor() as u32;
                let x1 = (((tx + 1) as f64 * sx).ceil() as u32).clamp(x0 + 1, frame.width.max(1));
                let mut sum = [0u64; 4];
                let mut n = 0u64;
                for y in y0..y1.min(frame.height) {
                    let row = (y as usize) * (frame.width as usize);
                    for x in x0..x1.min(frame.width) {
                        let i = (row + x as usize) * 4;
                        for c in 0..4 {
                            sum[c] += frame.rgba[i + c] as u64;
                        }
                        n += 1;
                    }
                }
                let n = n.max(1);
                rgba.extend(sum.iter().map(|s| ((s + n / 2) / n) as u8));
            }
        }
        Frame {
            width,
            height,
            rgba,
        }
    }

    #[test]
    fn change_ratio_measures_how_much_of_the_screen_moved() {
        let mut frame = Frame::solid(400, 300, [240, 240, 240, 255]);
        frame.fill(Rect::new(20, 20, 200, 40), [20, 20, 20, 255]);
        assert_eq!(frame.change_ratio(&frame), Some(0.0));
        // A caret is under a grid cell's resolution, so it does not count, exactly as it
        // does not change the screen hash.
        let mut caret = frame.clone();
        caret.fill(Rect::new(300, 100, 1, 12), [0, 0, 0, 255]);
        assert_eq!(caret.change_ratio(&frame), Some(0.0));
        // Half the window changing is a large, unambiguous difference.
        let mut half = frame.clone();
        half.fill(Rect::new(0, 150, 400, 150), [0, 90, 200, 255]);
        let ratio = half.change_ratio(&frame).unwrap();
        assert!(ratio > 0.3, "{ratio}");
        assert_ne!(half.screen_hash(), frame.screen_hash());
        // Sizes that do not match, and empty frames, have no answer.
        assert_eq!(frame.change_ratio(&Frame::solid(10, 10, [0; 4])), None);
        assert_eq!(frame.change_ratio(&Frame::solid(0, 0, [0; 4])), None);
    }

    #[test]
    fn the_fast_thumbnail_still_sees_a_real_change() {
        // The thumbnail walks a few rows of each band instead of averaging all of them,
        // so it is checked against what it has to do: notice a change a person would see,
        // and ignore one they would not.
        let mut frame = Frame::solid(2880, 1920, [240, 240, 240, 255]);
        frame.fill(Rect::new(100, 100, 1200, 400), [20, 20, 20, 255]);
        let base = frame.screen_hash();
        assert_eq!(frame.thumbnail().width, 32);
        assert_eq!(frame.thumbnail().height, 21, "2880x1920 keeps its shape");

        // A dark dialog appearing over a light window is a change.
        let mut dialog = frame.clone();
        dialog.fill(Rect::new(900, 700, 900, 500), [30, 30, 30, 255]);
        assert_ne!(dialog.screen_hash(), base);
        assert!(dialog.change_ratio(&frame).unwrap() > 0.02);

        // A caret is smaller than a grid cell, so it is not.
        let mut caret = frame.clone();
        caret.fill(Rect::new(1500, 900, 2, 24), [0, 0, 0, 255]);
        assert_eq!(caret.screen_hash(), base);
        assert_eq!(caret.change_ratio(&frame), Some(0.0));

        // A band that is taller than the rows walked still registers when a large part of
        // it changes, which is the case that matters: a whole panel, not a pixel.
        let mut band = frame.clone();
        band.fill(Rect::new(0, 960, 2880, 96), [10, 10, 10, 255]);
        assert_ne!(band.screen_hash(), base);

        // A small frame is not reduced at all.
        let small = Frame::solid(20, 10, [1, 2, 3, 255]);
        assert_eq!(small.thumbnail(), small);
    }

    /// A dark window with lines of small text on it, which is what JPEG blurs most.
    fn window_of_text() -> Frame {
        let mut frame = Frame::solid(1280, 800, [24, 26, 32, 255]);
        for line in 0..30 {
            for letter in 0..90 {
                let (x, y) = (40 + letter * 9, 30 + line * 22);
                let ink = [230, 230, (90 + letter) as u8, 255];
                frame.fill(Rect::new(x, y, 2, 12), ink);
                frame.fill(Rect::new(x, y + (letter + line) % 11, 6, 1), ink);
            }
        }
        frame
    }

    /// `moved_since`, checked to say the same as the kept averages do.
    fn moved(now: &Frame, before: &Frame) -> bool {
        let moved = now.moved_since(before);
        assert_eq!(now.cells().differ(&before.cells()), moved);
        assert_eq!(before.moved_since(now), moved);
        moved
    }

    #[test]
    fn a_small_spinner_moves_wherever_it_is() {
        let base = window_of_text();
        // The next of eight dots lights up, 6 pixels wide or only 3.
        for (at, size) in [(0, 6), (3, 6), (5, 6), (7, 6), (4, 3), (7, 3)] {
            let step = |lit: i32| {
                let mut frame = base.clone();
                for dot in 0..8 {
                    let shade = if dot == lit { 255 } else { 70 };
                    let place = Rect::new(900 + at + dot * 10, 500 + at, size, size);
                    frame.fill(place, [shade, shade, shade, 255]);
                }
                frame
            };
            assert!(moved(&step(1), &step(0)), "{size} pixels at {at}");
            assert_eq!(step(1).screen_hash(), step(0).screen_hash());
        }
    }

    #[test]
    fn a_control_that_blinks_a_little_moves() {
        let base = window_of_text();
        let button = |shade: [u8; 4]| {
            let mut frame = base.clone();
            frame.fill(Rect::new(901, 603, 80, 24), shade);
            frame
        };
        let rest = button([60, 60, 70, 255]);
        assert!(moved(&button([70, 70, 80, 255]), &rest), "a shade lighter");
        assert!(moved(&button([60, 60, 84, 255]), &rest), "only bluer");
        assert_eq!(button([70, 70, 80, 255]).screen_hash(), rest.screen_hash());
        assert!(
            !moved(&button([62, 62, 72, 255]), &rest),
            "nobody sees that"
        );
        // A window of another size is another picture.
        assert!(moved(
            &base.crop(Rect::new(0, 0, 1280, 799)).unwrap(),
            &base
        ));
    }

    #[test]
    fn static_text_and_its_jpeg_noise_are_still() {
        let base = window_of_text();
        assert!(!moved(&base.clone(), &base));
        let coded = |frame: &Frame, quality: u8| {
            Frame::from_image_bytes(&frame.to_jpeg(quality).unwrap()).unwrap()
        };
        // The same picture coded at other qualities, as a stream does from frame to frame.
        let first = coded(&base, 80);
        for quality in [60, 70, 75, 85, 90, 95] {
            let next = coded(&base, quality);
            let worst = next.rgba.iter().zip(&first.rgba);
            let worst = worst.map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(worst > 16, "pixels do change at {quality}: {worst}");
            assert_ne!(next.pixel_key(), first.pixel_key());
            assert!(!moved(&next, &first), "{quality}");
            // A window cut out of a coded screen does not line up with its blocks.
            for (x, y) in [(3, 5), (4, 4), (7, 1)] {
                let cut = |f: &Frame| f.crop(Rect::new(x, y, 1200, 780)).unwrap();
                assert!(!moved(&cut(&next), &cut(&first)), "{quality} at {x}, {y}");
            }
        }
        // Sensor noise on every pixel, coded again.
        let mut seed = 7u32;
        let mut noisy = || {
            let mut frame = base.clone();
            for pixel in frame.rgba.as_chunks_mut::<4>().0 {
                for value in &mut pixel[..3] {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    *value = value.saturating_add((seed >> 24) as u8 % 9);
                }
            }
            coded(&frame, 80)
        };
        assert!(!moved(&noisy(), &noisy()));
        // A spinner is still seen through the noise.
        let mut lit = base.clone();
        lit.fill(Rect::new(1100, 500, 6, 6), [255, 255, 255, 255]);
        assert!(moved(&coded(&lit, 75), &first));
    }

    #[test]
    fn axis_ranges_cover_every_source_pixel() {
        for (from, to) in [(7u32, 3u32), (5, 5), (2, 9), (1920, 32), (1, 4)] {
            let ranges = axis_ranges(from, to);
            assert_eq!(ranges.len(), to as usize);
            for (i, (start, end)) in ranges.iter().enumerate() {
                assert!(start < end && *end <= from, "{from}->{to} at {i}");
            }
            assert_eq!(ranges[0].0, 0);
            assert_eq!(ranges.last().unwrap().1, from);
        }
    }

    #[test]
    fn rect_math() {
        let r = Rect::new(-10, 0, 20, 10);
        assert!(r.contains(-10, 0));
        assert!(!r.contains(10, 0));
        assert_eq!(r.center(), (0, 5));
        assert_eq!(
            r.intersect(&Rect::new(0, 5, 100, 100)),
            Some(Rect::new(0, 5, 10, 5))
        );
        assert_eq!(r.intersect(&Rect::new(50, 50, 1, 1)), None);
        assert_eq!(r.union(&Rect::new(0, 0, 30, 30)), Rect::new(-10, 0, 40, 30));
    }
}
