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
    /// Every line of text in a tile of the frame, with bounds over the text's own pixels,
    /// counted from the tile's corner.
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
    // No angle at all means the engine could not tell, and turned nothing.
    let angle = result.TextAngle().and_then(|a| a.Value()).unwrap_or(0.0);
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
        let mut bounds: Option<Rect> = None;
        for word in line.Words().map_err(failed("read the result"))? {
            let r = word.BoundingRect().map_err(failed("read the result"))?;
            let Some(at) = place_in_image(r, angle, w, h) else {
                continue;
            };
            bounds = Some(bounds.map_or(at, |b| b.union(&at)));
        }
        if let Some(bounds) = bounds {
            lines.push(TextLine { text, bounds });
        }
    }
    Ok(lines)
}

/// Where a word is in the image that was read, `w` by `h` pixels.
///
/// The engine turns an image to make its text level before it reads it, and gives each
/// word's place in the turned image. `angle` is how far the text was tilted, in degrees
/// clockwise, so turning the place back by it around the middle of the image puts it over
/// the word's own pixels. This matters for level text too: on an image that is mostly
/// blank the engine often takes it to be tilted by a few degrees, which moves a word near
/// the edge of a window by more than its own height.
fn place_in_image(word: windows::Foundation::Rect, angle: f64, w: u32, h: u32) -> Option<Rect> {
    let (x, y) = (f64::from(word.X), f64::from(word.Y));
    let (width, height) = (f64::from(word.Width), f64::from(word.Height));
    let (sin, cos) = angle.to_radians().sin_cos();
    let (mid_x, mid_y) = (f64::from(w) / 2.0, f64::from(h) / 2.0);
    // The word's middle, and how far the turned word reaches from it each way.
    let (dx, dy) = (x + width / 2.0 - mid_x, y + height / 2.0 - mid_y);
    let (at_x, at_y) = (mid_x + dx * cos - dy * sin, mid_y + dx * sin + dy * cos);
    let reach_x = (width * cos.abs() + height * sin.abs()) / 2.0;
    let reach_y = (width * sin.abs() + height * cos.abs()) / 2.0;
    let (left, top) = ((at_x - reach_x).floor(), (at_y - reach_y).floor());
    let (right, bottom) = ((at_x + reach_x).ceil(), (at_y + reach_y).ceil());
    Rect::new(
        left as i32,
        top as i32,
        (right - left) as u32,
        (bottom - top) as u32,
    )
    .intersect(&Rect::new(0, 0, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Action, Approval, Capture, CaptureTarget, Desktop, FakeDesktop, FakeWindow, Guard, Monitor,
        MonitorChoice, MouseButton, Scope, StopSignal, TreeLimits, UiNode, WindowInfo,
    };
    use std::cell::Cell;
    use windows::Win32::Graphics::Gdi::*;
    use windows::core::w;

    /// Text to draw: what, the top left it starts at, its height in pixels, and how many
    /// degrees it is turned clockwise around that corner.
    type Drawn<'a> = (&'a str, i32, i32, i32, f32);

    /// Black text on white, the way a game's menu draws its own.
    fn rendered(text: &str, width: i32, height: i32) -> Frame {
        drawn(&[(text, 40, 60, 48, 0.0)], width, height)
    }

    /// Draws black text on white into an off screen bitmap.
    fn drawn(texts: &[Drawn], width: i32, height: i32) -> Frame {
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
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, windows::Win32::Foundation::COLORREF(0));
            SetGraphicsMode(dc, GM_ADVANCED);
            for &(text, x, y, size, degrees) in texts {
                // Fonts are turned counterclockwise, in tenths of a degree.
                let turned = (-degrees * 10.0).round() as i32;
                let font = CreateFontW(
                    size,
                    0,
                    turned,
                    turned,
                    700,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_TT_ONLY_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    ANTIALIASED_QUALITY,
                    (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                    w!("Arial"),
                );
                let old_font = SelectObject(dc, font.into());
                let wide: Vec<u16> = text.encode_utf16().collect();
                let _ = TextOutW(dc, x, y, &wide);
                SelectObject(dc, old_font);
                let _ = DeleteObject(font.into());
            }
            let _ = GdiFlush();
            let mut rgba = Vec::with_capacity(pixels.len());
            for px in pixels.as_chunks::<4>().0 {
                rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
            }
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            Frame::new(width as u32, height as u32, rgba).unwrap()
        }
    }

    /// The smallest rectangle around everything dark in a frame.
    fn ink(frame: &Frame) -> Rect {
        let (mut left, mut top, mut right, mut bottom) = (i32::MAX, i32::MAX, 0, 0);
        for (i, px) in frame.rgba.as_chunks::<4>().0.iter().enumerate() {
            if px[0] < 128 {
                let (x, y) = (i as i32 % frame.width as i32, i as i32 / frame.width as i32);
                (left, top) = (left.min(x), top.min(y));
                (right, bottom) = (right.max(x + 1), bottom.max(y + 1));
            }
        }
        Rect::new(left, top, (right - left) as u32, (bottom - top) as u32)
    }

    /// What a new reader finds, or None on a machine without an OCR language.
    fn read(frame: &Frame) -> Option<Vec<TextLine>> {
        match Reader::<WindowsOcr>::new().read(frame) {
            Ok(lines) => Some(lines),
            Err(ControlError::Unsupported(why)) => {
                eprintln!("skipped: {why}");
                None
            }
            Err(e) => panic!("{e:?}"),
        }
    }

    fn find<'a>(lines: &'a [TextLine], text: &str) -> &'a TextLine {
        lines
            .iter()
            .find(|l| l.text == text)
            .unwrap_or_else(|| panic!("no {text:?} in {lines:?}"))
    }

    /// Whether anything dark is within `reach` pixels of a point.
    fn hits_ink(frame: &Frame, (x, y): (i32, i32), reach: i32) -> bool {
        (y - reach..=y + reach).any(|y| {
            (x - reach..=x + reach).any(|x| {
                x >= 0 && y >= 0 && frame.pixel(x as u32, y as u32).is_some_and(|p| p[0] < 128)
            })
        })
    }

    #[test]
    fn a_words_place_is_turned_back_around_the_middle_of_the_image() {
        let word = |x: f32, y: f32| windows::Foundation::Rect {
            X: x,
            Y: y,
            Width: 40.0,
            Height: 20.0,
        };
        // Level text stays exactly where it is, and nothing reaches out of the image.
        assert_eq!(
            place_in_image(word(10.0, 30.0), 0.0, 400, 200),
            Some(Rect::new(10, 30, 40, 20))
        );
        assert_eq!(
            place_in_image(word(380.0, -5.0), 0.0, 400, 200),
            Some(Rect::new(380, 0, 20, 15))
        );
        assert_eq!(place_in_image(word(500.0, 0.0), 0.0, 400, 200), None);
        // Right of the middle, turned a quarter clockwise, is below it, and on its side.
        let turned = place_in_image(word(250.0, 90.0), 90.0, 400, 200).unwrap();
        assert_eq!(turned.center(), (200, 170));
        assert!(turned.width <= 22 && turned.height >= 40, "{turned}");
        // Measured: "Quit" drawn at (1701, 904), 38 by 16, which the engine took to be
        // tilted by 4 degrees.
        let quit = windows::Foundation::Rect {
            X: 1725.0,
            Y: 849.0,
            Width: 39.0,
            Height: 18.0,
        };
        let (x, y) = place_in_image(quit, 4.0, 1920, 1080).unwrap().center();
        assert!((x - 1720).abs() <= 1 && (y - 912).abs() <= 1, "({x}, {y})");
    }

    #[test]
    fn level_text_on_a_mostly_blank_image_is_found_where_it_is() {
        let menus: [(i32, i32, &[Drawn]); 4] = [
            (1920, 1080, &[("Quit", 1700, 900, 24, 0.0)]),
            (1280, 720, &[("Quit", 600, 500, 32, 0.0)]),
            (
                1280,
                720,
                &[("Play", 100, 100, 32, 0.0), ("Quit", 100, 600, 32, 0.0)],
            ),
            (
                1280,
                720,
                &[("Play", 100, 100, 32, 0.0), ("Quit", 1100, 160, 32, 0.0)],
            ),
        ];
        for (width, height, texts) in menus {
            let Some(lines) = read(&drawn(texts, width, height)) else {
                return;
            };
            for text in texts {
                let real = ink(&drawn(&[*text], width, height));
                let got = find(&lines, text.0).bounds;
                let off = [
                    got.x - real.x,
                    got.y - real.y,
                    got.right() - real.right(),
                    got.bottom() - real.bottom(),
                ];
                assert!(off.iter().all(|o| o.abs() <= 6), "{got}, not {real}");
            }
        }
    }

    #[test]
    fn tilted_text_is_found_where_it_is() {
        for (x, y, degrees) in [(300, 300, 5.0), (700, 500, -8.0), (300, 200, 20.0)] {
            let frame = drawn(&[("JOIN SERVER NOW", x, y, 40, degrees)], 1280, 720);
            let Some(lines) = read(&frame) else { return };
            let (real, got) = (ink(&frame), find(&lines, "JOIN SERVER NOW").bounds);
            let ((rx, ry), (gx, gy)) = (real.center(), got.center());
            assert!(
                (rx - gx).abs() <= 6 && (ry - gy).abs() <= 6,
                "{degrees} degrees: {got}, not {real}"
            );
            assert!(
                got.width.abs_diff(real.width) <= 16 && got.height.abs_diff(real.height) <= 16,
                "{degrees} degrees: {got}, not {real}"
            );
        }
    }

    /// A desktop whose one window shows `frame`, read by the real engine.
    struct Showing {
        fake: FakeDesktop,
        frame: Frame,
        reader: Reader<WindowsOcr>,
    }

    impl Desktop for Showing {
        fn backend(&self) -> &str {
            "showing"
        }
        fn monitors(&mut self) -> Result<Vec<Monitor>, ControlError> {
            self.fake.monitors()
        }
        fn windows(&mut self) -> Result<Vec<WindowInfo>, ControlError> {
            self.fake.windows()
        }
        fn window_at(&mut self, x: i32, y: i32) -> Result<Option<u64>, ControlError> {
            self.fake.window_at(x, y)
        }
        fn foreground(&mut self) -> Result<Option<u64>, ControlError> {
            self.fake.foreground()
        }
        fn focus(&mut self, window: u64) -> Result<(), ControlError> {
            self.fake.focus(window)
        }
        fn capture(&mut self, _: &CaptureTarget) -> Result<Capture, ControlError> {
            Ok(Capture {
                frame: self.frame.clone(),
                area: self.fake.windows()?[0].bounds,
                method: "print_window".into(),
            })
        }
        fn perform(&mut self, action: &Action) -> Result<(), ControlError> {
            self.fake.perform(action)
        }
        fn ui_tree(&mut self, window: u64, limits: TreeLimits) -> Result<UiNode, ControlError> {
            self.fake.ui_tree(window, limits)
        }
        fn read_text(&mut self, frame: &Frame) -> Result<Vec<TextLine>, ControlError> {
            self.reader.read(frame)
        }
        fn close_window(&mut self, window: u64) -> Result<(), ControlError> {
            self.fake.close_window(window)
        }
    }

    #[test]
    fn a_click_on_text_that_was_read_lands_on_the_word() {
        let level = [("Play", 700, 100, 32, 0.0), ("Quit", 1100, 560, 32, 0.0)];
        let tilted = [("Quit", 1000, 500, 40, 12.0)];
        let monitor = |index: usize, x: i32| Monitor {
            index,
            name: format!("FAKE{index}"),
            friendly_name: String::new(),
            id: format!("fake-{index}"),
            bounds: Rect::new(x, 0, 1920, 1080),
            work_area: Rect::new(x, 0, 1920, 1080),
            scale: 1.0,
            primary: x == 0,
        };
        for texts in [&level[..], &tilted[..]] {
            let frame = drawn(texts, 1280, 720);
            // On the primary monitor, on one to its left, and across both, seen whole and
            // cut to the primary one.
            for (corner, choice) in [
                ((200, 150), MonitorChoice::Primary),
                ((-1800, 40), MonitorChoice::All),
                ((-600, 90), MonitorChoice::All),
                ((-600, 90), MonitorChoice::Primary),
            ] {
                let window = Rect::new(corner.0, corner.1, 1280, 720);
                let fake = FakeDesktop::new(vec![FakeWindow::new(1, "Game", window)]);
                fake.set_monitors(vec![monitor(0, 0), monitor(1, -1920)]);
                let scope = Scope {
                    approvals: vec![Approval::Title("game".into())],
                    allow_control: true,
                    monitor: choice.clone(),
                };
                let showing = Showing {
                    fake: fake.clone(),
                    frame: frame.clone(),
                    reader: Reader::new(),
                };
                let mut guard = Guard::new(Box::new(showing), scope, StopSignal::new());
                // The whole window, and a part of it with the word off to one side.
                let part = Rect::new(corner.0 + 640, corner.1 + 300, 640, 420);
                for region in [None, Some(part)] {
                    let read = match region {
                        None => guard.read_text(1),
                        Some(region) => guard.read_text_in(1, region),
                    };
                    let lines = match read {
                        Ok(lines) => lines,
                        Err(ControlError::Unsupported(_)) => return,
                        Err(e) => panic!("{e:?}"),
                    };
                    let (x, y) = find(&lines, "Quit").bounds.center();
                    let click = Action::Click {
                        x,
                        y,
                        button: MouseButton::Left,
                        count: 1,
                    };
                    guard.perform(&click, None).unwrap();
                    assert_eq!(fake.actions().last(), Some(&click));
                    let at = (x - corner.0, y - corner.1);
                    let quit = drawn(&texts[texts.len() - 1..], 1280, 720);
                    assert!(
                        ink(&quit).contains(at.0, at.1) && hits_ink(&quit, at, 8),
                        "{corner:?} {choice:?} {region:?}: clicked {at:?}, not {}",
                        ink(&quit)
                    );
                }
            }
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
