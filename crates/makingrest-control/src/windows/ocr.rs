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

/// Reads every line of text in `frame`, with bounds in frame pixels.
pub fn read(frame: &Frame) -> Result<Vec<TextLine>, ControlError> {
    if frame.width == 0 || frame.height == 0 {
        return Ok(Vec::new());
    }
    let limit = OcrEngine::MaxImageDimension()
        .map_err(failed("start"))?
        .max(1);
    // Large frames are read in tiles the engine accepts.
    let mut lines = Vec::new();
    let mut y = 0;
    while y < frame.height {
        let h = (frame.height - y).min(limit);
        let mut x = 0;
        while x < frame.width {
            let w = (frame.width - x).min(limit);
            for mut line in read_tile(frame, x, y, w, h)? {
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

fn read_tile(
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
    let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|e| {
        ControlError::Unsupported(format!(
            "Windows has no text recognition language installed ({e}). Add one under Settings, Time & language, Language, with Optical character recognition"
        ))
    })?;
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
        let lines = match read(&frame) {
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
    }
}
