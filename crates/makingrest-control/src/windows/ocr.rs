//! Text recognition with the OCR engine built into Windows (Windows.Media.Ocr). Games and
//! other apps that draw their own interface expose no accessibility tree, so this is how
//! the UI reader finds their buttons and labels.

use crate::{ControlError, Frame, Rect, TextLine};
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;

fn failed(what: &str) -> impl Fn(windows::core::Error) -> ControlError + '_ {
    move |e| ControlError::Failed(format!("text recognition could not {what}: {e}"))
}

/// How many frames' text is kept. A run mostly looks at one window, sometimes going back
/// and forth between a few looks, such as a menu that opens and closes.
const KEPT: usize = 4;

/// What reads text out of a part of a frame: the Windows engine, or a scripted one in
/// tests.
pub(crate) trait Recognizer: Sized {
    /// Starts the engine, which is kept from then on.
    fn start() -> Result<Self, ControlError>;
    /// The largest width and height it takes.
    fn limit(&self) -> u32;
    /// Every line of text in a tile of the frame, with bounds in tile pixels.
    fn read_tile(
        &self,
        frame: &Frame,
        x0: u32,
        y0: u32,
        w: u32,
        h: u32,
    ) -> Result<Vec<TextLine>, ControlError>;
}

/// Reads text with one engine for as long as it lives, and remembers what the last few
/// frames said, so a screen that has not changed is not read again.
pub(crate) struct Reader<R> {
    engine: Option<R>,
    /// Text by `Frame::pixel_key` and size, the most recently used last.
    kept: Vec<((u64, u32, u32), Vec<TextLine>)>,
}

impl<R: Recognizer> Reader<R> {
    pub(crate) fn new() -> Self {
        Self {
            engine: None,
            kept: Vec::new(),
        }
    }

    /// Reads every line of text in `frame`, with bounds in frame pixels.
    pub(crate) fn read(&mut self, frame: &Frame) -> Result<Vec<TextLine>, ControlError> {
        if frame.is_empty() {
            return Ok(Vec::new());
        }
        let key = (frame.pixel_key(), frame.width, frame.height);
        if let Some(at) = self.kept.iter().position(|(k, _)| *k == key) {
            let hit = self.kept.remove(at);
            let lines = hit.1.clone();
            self.kept.push(hit);
            return Ok(lines);
        }
        // An engine that failed is let go, so the next read starts a new one.
        let engine = match self.engine.take() {
            Some(engine) => engine,
            None => R::start()?,
        };
        let lines = read_tiles(&engine, frame)?;
        self.engine = Some(engine);
        if self.kept.len() == KEPT {
            self.kept.remove(0);
        }
        self.kept.push((key, lines.clone()));
        Ok(lines)
    }
}

/// Reads a frame, in tiles the engine accepts when it is large.
fn read_tiles<R: Recognizer>(engine: &R, frame: &Frame) -> Result<Vec<TextLine>, ControlError> {
    let limit = engine.limit().max(1);
    let mut lines = Vec::new();
    let mut y = 0;
    while y < frame.height {
        let h = (frame.height - y).min(limit);
        let mut x = 0;
        while x < frame.width {
            let w = (frame.width - x).min(limit);
            for mut line in engine.read_tile(frame, x, y, w, h)? {
                line.bounds.x += x as i32;
                line.bounds.y += y as i32;
                lines.push(line);
            }
            x += w;
        }
        y += h;
    }
    Ok(lines)
}

/// The engine built into Windows, for the languages of the person's profile.
pub(crate) struct WindowsOcr {
    engine: OcrEngine,
    limit: u32,
}

impl Recognizer for WindowsOcr {
    fn start() -> Result<Self, ControlError> {
        let limit = OcrEngine::MaxImageDimension().map_err(failed("start"))?;
        let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|e| {
            ControlError::Unsupported(format!(
                "Windows has no text recognition language installed ({e}). Add one under Settings, Time & language, Language, with Optical character recognition"
            ))
        })?;
        Ok(Self { engine, limit })
    }

    fn limit(&self) -> u32 {
        self.limit
    }

    fn read_tile(
        &self,
        frame: &Frame,
        x0: u32,
        y0: u32,
        w: u32,
        h: u32,
    ) -> Result<Vec<TextLine>, ControlError> {
        recognize(&self.engine, frame, x0, y0, w, h)
    }
}

fn recognize(
    engine: &OcrEngine,
    frame: &Frame,
    x0: u32,
    y0: u32,
    w: u32,
    h: u32,
) -> Result<Vec<TextLine>, ControlError> {
    // The engine takes BGRA pixels.
    let mut bgra = Vec::with_capacity((w * h * 4) as usize);
    for row in y0..y0 + h {
        let start = ((row * frame.width + x0) * 4) as usize;
        for px in frame.rgba[start..start + (w * 4) as usize]
            .as_chunks::<4>()
            .0
        {
            bgra.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
    }
    let writer = DataWriter::new().map_err(failed("start"))?;
    writer.WriteBytes(&bgra).map_err(failed("copy the image"))?;
    let buffer = writer.DetachBuffer().map_err(failed("copy the image"))?;
    let bitmap =
        SoftwareBitmap::CreateCopyFromBuffer(&buffer, BitmapPixelFormat::Bgra8, w as i32, h as i32)
            .map_err(failed("copy the image"))?;
    let result = engine
        .RecognizeAsync(&bitmap)
        .and_then(|op| op.join())
        .map_err(failed("read the image"))?;
    let mut lines = Vec::new();
    for line in result.Lines().map_err(failed("read the result"))? {
        let text = line
            .Text()
            .map_err(failed("read the result"))?
            .to_string_lossy();
        let text = text.trim().to_string();
        if text.is_empty() {
            continue;
        }
        let (mut left, mut top, mut right, mut bottom) = (f32::MAX, f32::MAX, 0f32, 0f32);
        for word in line.Words().map_err(failed("read the result"))? {
            let r = word.BoundingRect().map_err(failed("read the result"))?;
            left = left.min(r.X);
            top = top.min(r.Y);
            right = right.max(r.X + r.Width);
            bottom = bottom.max(r.Y + r.Height);
        }
        if right <= left || bottom <= top {
            continue;
        }
        lines.push(TextLine {
            text,
            bounds: Rect::new(
                left.floor() as i32,
                top.floor() as i32,
                (right - left).ceil() as u32,
                (bottom - top).ceil() as u32,
            ),
        });
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use windows::Win32::Graphics::Gdi::*;
    use windows::core::w;

    /// Draws black text on white into an off screen bitmap, the way a game's menu draws
    /// its own text, and reads it back.
    fn rendered(text: &str, width: i32, height: i32) -> Frame {
        unsafe {
            let dc = CreateCompatibleDC(None);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                .expect("bitmap");
            let old = SelectObject(dc, bitmap.into());
            let pixels =
                std::slice::from_raw_parts_mut(bits as *mut u8, (width * height * 4) as usize);
            pixels.fill(255);
            let font = CreateFontW(
                48,
                0,
                0,
                0,
                700,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                w!("Arial"),
            );
            let old_font = SelectObject(dc, font.into());
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, windows::Win32::Foundation::COLORREF(0));
            let wide: Vec<u16> = text.encode_utf16().collect();
            let _ = TextOutW(dc, 40, 60, &wide);
            let mut rgba = Vec::with_capacity(pixels.len());
            for px in pixels.as_chunks::<4>().0 {
                rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
            SelectObject(dc, old_font);
            SelectObject(dc, old);
            let _ = DeleteObject(font.into());
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            Frame::new(width as u32, height as u32, rgba).unwrap()
        }
    }

    #[test]
    fn reads_text_a_window_drew_itself() {
        let frame = rendered("JOIN SERVER", 640, 200);
        let mut reader = Reader::<WindowsOcr>::new();
        let lines = match reader.read(&frame) {
            Ok(lines) => lines,
            // A machine without an OCR language cannot run this.
            Err(ControlError::Unsupported(why)) => {
                eprintln!("skipped: {why}");
                return;
            }
            Err(e) => panic!("{e:?}"),
        };
        let line = lines
            .iter()
            .find(|l| l.text.to_uppercase().contains("JOIN"))
            .unwrap_or_else(|| panic!("{lines:?}"));
        eprintln!("read {line:?}");
        // Drawn at (40, 60), 48 pixels tall.
        assert!((30..60).contains(&line.bounds.x), "{line:?}");
        assert!((50..100).contains(&line.bounds.y), "{line:?}");
        // Neither what is kept nor an engine that has been used changes the answer.
        assert_eq!(reader.read(&frame).unwrap(), lines);
        reader.kept.clear();
        assert_eq!(reader.read(&frame).unwrap(), lines);
    }

    thread_local! {
        /// Engines started, and tiles read, on this test's thread.
        static STARTED: Cell<u32> = const { Cell::new(0) };
        static TILES: Cell<u32> = const { Cell::new(0) };
    }

    /// Reads one line per tile: its first pixel's red. A tile that starts with red 13
    /// cannot be read.
    struct Scripted;

    impl Recognizer for Scripted {
        fn start() -> Result<Self, ControlError> {
            STARTED.set(STARTED.get() + 1);
            Ok(Self)
        }

        fn limit(&self) -> u32 {
            100
        }

        fn read_tile(
            &self,
            frame: &Frame,
            x0: u32,
            y0: u32,
            w: u32,
            h: u32,
        ) -> Result<Vec<TextLine>, ControlError> {
            TILES.set(TILES.get() + 1);
            let red = frame.pixel(x0, y0).unwrap()[0];
            if red == 13 {
                return Err(ControlError::Failed("scripted".into()));
            }
            Ok(vec![TextLine {
                text: red.to_string(),
                bounds: Rect::new(1, 2, w - 1, h - 2),
            }])
        }
    }

    fn shade(red: u8) -> Frame {
        Frame::solid(50, 40, [red, 0, 0, 255])
    }

    #[test]
    fn one_engine_reads_every_tile_of_every_frame() {
        let mut reader = Reader::<Scripted>::new();
        let mut large = Frame::solid(150, 120, [1, 0, 0, 255]);
        large.fill(Rect::new(100, 100, 50, 20), [2, 0, 0, 255]);
        let lines = reader.read(&large).unwrap();
        let got: Vec<_> = lines.iter().map(|l| (l.text.as_str(), l.bounds)).collect();
        assert_eq!(
            got,
            vec![
                ("1", Rect::new(1, 2, 99, 98)),
                ("1", Rect::new(101, 2, 49, 98)),
                ("1", Rect::new(1, 102, 99, 18)),
                ("2", Rect::new(101, 102, 49, 18)),
            ]
        );
        reader.read(&shade(7)).unwrap();
        assert_eq!((STARTED.get(), TILES.get()), (1, 5));
    }

    #[test]
    fn a_frame_with_the_same_pixels_is_not_read_again() {
        let mut reader = Reader::<Scripted>::new();
        let first = reader.read(&shade(1)).unwrap();
        assert_eq!(reader.read(&shade(1)).unwrap(), first);
        assert_eq!(TILES.get(), 1);
        // One pixel is enough to read it again.
        let mut changed = shade(1);
        changed.fill(Rect::new(49, 39, 1, 1), [2, 0, 0, 255]);
        reader.read(&changed).unwrap();
        assert_eq!(TILES.get(), 2);
        // The frame used longest ago makes room; the first was just used again.
        reader.read(&shade(1)).unwrap();
        for red in 3..=5 {
            reader.read(&shade(red)).unwrap();
        }
        assert_eq!((reader.kept.len(), TILES.get()), (KEPT, 5));
        reader.read(&shade(1)).unwrap();
        assert_eq!(TILES.get(), 5);
        reader.read(&changed).unwrap();
        assert_eq!((STARTED.get(), TILES.get()), (1, 6));
    }

    #[test]
    fn a_failed_read_is_not_kept_and_starts_a_new_engine() {
        let mut reader = Reader::<Scripted>::new();
        assert!(reader.read(&shade(13)).is_err());
        assert!(reader.read(&shade(13)).is_err());
        assert_eq!((STARTED.get(), TILES.get()), (2, 2));
        assert_eq!(reader.read(&Frame::default()).unwrap(), Vec::new());
        assert_eq!(STARTED.get(), 2, "an empty frame needs no engine");
    }

    /// `cargo test --release -p makingrest-control -- --ignored --nocapture live_ocr`
    #[test]
    #[ignore = "a benchmark"]
    fn live_ocr_times() {
        let frame = rendered("JOIN SERVER", 1920, 1080);
        let part = frame.crop(Rect::new(0, 0, 640, 200)).unwrap();
        let mut reader = Reader::<WindowsOcr>::new();
        for (what, frame) in [
            ("new engine", &frame),
            ("same engine", &frame),
            ("same engine, a 640x200 part", &part),
        ] {
            reader.kept.clear();
            let start = std::time::Instant::now();
            reader.read(frame).unwrap();
            eprintln!("{what}: {:?}", start.elapsed());
        }
        reader.read(&frame).unwrap();
        let start = std::time::Instant::now();
        reader.read(&frame).unwrap();
        eprintln!("same pixels: {:?}", start.elapsed());
        eprintln!("tile limit {}", reader.engine.unwrap().limit);
    }
}
