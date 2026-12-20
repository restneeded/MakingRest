//! Screen capture on Windows.
//!
//! * Monitor and region captures use DXGI desktop duplication, with GDI `BitBlt` as the
//!   fallback. A D3D11 device is kept for each graphics adapter, because building one
//!   costs far more than copying the pixels does. The duplication and its staging
//!   texture are made for one capture and released straight after, so nothing holds
//!   video memory or the output between captures, and only the pixels asked for are
//!   copied out of it.
//! * Window captures ask the window to draw itself with `PrintWindow`, so a window that
//!   other windows cover is still captured. A window that will not draw falls back to the
//!   screen pixels where it sits.
//!
//! Every frame is in physical desktop pixels, so frame pixel (0, 0) is the top left of
//! the area it covers and the two map one to one.

use super::{hwnd, list_monitors, make_dpi_aware, window_bounds};
use crate::{Capture, CaptureTarget, ControlError, Frame, Rect};
use std::ffi::c_void;
use std::time::Duration;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_MODE_ROTATION_IDENTITY;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap,
    CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, GetWindowDC,
    HBITMAP, HDC, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic, IsWindow};
use windows::core::Interface;

/// `PrintWindow` flag that asks DirectComposition apps (most modern ones) to draw too.
const PW_RENDERFULLCONTENT: u32 = 2;
/// Longest wait for a new frame before reusing the last one.
const FRAME_WAIT_MS: u32 = 250;
/// How many times a wait is repeated before settling for the last frame.
const FRAME_WAIT_TRIES: u32 = 3;
/// How many times a black frame is re-read before it is taken as a real black screen.
const BLACK_FRAME_TRIES: u32 = 4;
/// Refuse areas larger than this, which would only ever be a mistake. A 16K by 16K
/// desktop is far beyond anything real and would need a gigabyte of memory.
const MAX_PIXELS: u64 = 16_384 * 16_384;

/// Capture state that is worth keeping between calls.
///
/// The D3D11 device and context are kept, because creating them is the expensive part.
/// The duplication object itself is not kept between calls: Windows allows only one
/// desktop duplication per output, so holding it would stop the person from sharing
/// their screen or recording it while a run is going. It is created for a capture and
/// released straight after.
pub(crate) struct Capturer {
    /// A device for each graphics adapter, by the adapter's LUID. Desktop duplication
    /// needs a device made on the adapter the monitor is attached to, so on a machine
    /// whose monitors hang off two adapters one device cannot serve both.
    devices: Vec<(i64, ID3D11Device, ID3D11DeviceContext)>,
    /// The last frame, so a repeat capture of the same area can answer without touching
    /// the screen again when nothing has changed since.
    ///
    /// It lets go of itself once it is too old to reuse: a full screen frame is tens of
    /// megabytes, and between steps the model thinks for seconds at a time.
    last: KeptFrame,
}

/// How long a kept frame may be reused as "the screen has not changed" before the
/// duplication is asked again. Short enough that a person typing or a clock ticking is
/// seen promptly, long enough that the probes the runtime does around one action cost
/// one real capture instead of three.
const FRAME_REUSE: Duration = Duration::from_millis(120);

impl Capturer {
    pub(crate) fn new() -> Self {
        Self {
            devices: Vec::new(),
            last: KeptFrame::default(),
        }
    }

    pub(crate) fn capture(&mut self, target: &CaptureTarget) -> Result<Capture, ControlError> {
        make_dpi_aware();
        match target {
            CaptureTarget::Window(id) => self.capture_window(*id),
            CaptureTarget::Desktop => {
                let monitors = list_monitors()?;
                let area = monitors
                    .iter()
                    .skip(1)
                    .fold(monitors[0].bounds, |acc, m| acc.union(&m.bounds));
                self.capture_area(area)
            }
            CaptureTarget::Monitor(n) => {
                let monitors = list_monitors()?;
                let m = monitors.get(*n).ok_or_else(|| {
                    ControlError::NotFound(format!(
                        "monitor {n}. This machine has {} monitor(s), numbered from 0",
                        monitors.len()
                    ))
                })?;
                self.capture_area(m.bounds)
            }
            CaptureTarget::Region(r) => self.capture_area(*r),
        }
    }

    /// A desktop rectangle: DXGI first, GDI if that fails. The area is clipped to what
    /// the monitors actually cover, and the frame is returned with the rectangle it
    /// really shows, so points in the frame always map back to the desktop.
    fn capture_area(&mut self, area: Rect) -> Result<Capture, ControlError> {
        if area.is_empty() {
            return Err(ControlError::Failed("the area to capture is empty".into()));
        }
        let monitors = list_monitors()?;
        let desktop = monitors
            .iter()
            .skip(1)
            .fold(monitors[0].bounds, |acc, m| acc.union(&m.bounds));
        let Some(area) = area.intersect(&desktop) else {
            return Err(ControlError::Failed(format!(
                "{area} is off the desktop, which is {desktop}"
            )));
        };
        let pixels = area.width as u64 * area.height as u64;
        if pixels > MAX_PIXELS {
            return Err(ControlError::Failed(format!(
                "{area} is {pixels} pixels, more than this build will capture. Capture a window or a monitor instead"
            )));
        }
        let (frame, method) = match self.dxgi_capture(area) {
            Ok(frame) => (frame, "dxgi"),
            Err(dxgi_error) => match gdi_screen(area) {
                Ok(frame) => (frame, "gdi"),
                Err(gdi_error) => {
                    return Err(ControlError::Failed(format!(
                        "screen capture failed both ways. DXGI: {dxgi_error}. GDI: {gdi_error}"
                    )));
                }
            },
        };
        Ok(Capture {
            frame,
            area,
            method: method.into(),
        })
    }

    fn capture_window(&mut self, id: u64) -> Result<Capture, ControlError> {
        let h = hwnd(id);
        unsafe {
            if !IsWindow(Some(h)).as_bool() {
                return Err(ControlError::NotFound(format!("window {id} is gone")));
            }
            if IsIconic(h).as_bool() {
                return Err(ControlError::Failed(
                    "the window is minimized, so there is nothing to capture. Focus it first"
                        .into(),
                ));
            }
        }
        let bounds = window_bounds(h)
            .ok_or_else(|| ControlError::Failed("could not read the window's position".into()))?;
        match print_window(id, bounds) {
            Ok(frame) if !looks_blank(&frame) => Ok(Capture {
                frame,
                area: bounds,
                method: "print_window".into(),
            }),
            _ => {
                // Some windows do not draw for PrintWindow. Take the screen pixels where
                // the window is instead. That only works when nothing covers it.
                let mut c = self.capture_area(bounds)?;
                c.method = format!("{} (window area)", c.method);
                Ok(c)
            }
        }
    }

    /// Captures `area` with DXGI desktop duplication, output by output.
    ///
    /// A frame captured a moment ago for the same area is reused while it is fresh. That
    /// is what makes the probes the runtime does around one action cheap: the guard and
    /// the supervisor both want "what does the screen look like now" more often than they
    /// need a new duplication, and asking for a second one within a few milliseconds
    /// costs far more than it tells.
    fn dxgi_capture(&mut self, area: Rect) -> Result<Frame, String> {
        if let Some(frame) = self.last.fresh(area) {
            return Ok(frame);
        }
        let mut covered = 0u64;
        let mut wanted: Vec<(IDXGIAdapter1, IDXGIOutput1, Rect)> = Vec::new();
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| e.to_string())?;
            let mut a = 0;
            while let Ok(adapter) = factory.EnumAdapters1(a) {
                a += 1;
                let mut o = 0;
                while let Ok(output) = adapter.EnumOutputs(o) {
                    o += 1;
                    let desc = output.GetDesc().map_err(|e| e.to_string())?;
                    if !desc.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let bounds = super::rect_of(desc.DesktopCoordinates);
                    if bounds.intersect(&area).is_none() {
                        continue;
                    }
                    if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY && desc.Rotation.0 != 0 {
                        // Duplication hands back the panel's own orientation. GDI captures
                        // the desktop as it is shown, so the caller falls back to it.
                        return Err(format!(
                            "the monitor at {bounds} is rotated, which desktop duplication does not give back in desktop orientation"
                        ));
                    }
                    let output1: IDXGIOutput1 = output.cast().map_err(|e| e.to_string())?;
                    wanted.push((adapter.clone(), output1, bounds));
                }
            }
        }
        if wanted.is_empty() {
            return Err("no monitor output covers that area".into());
        }
        // One monitor holding the whole area, the usual case, gives the frame as it is
        // read. Only an area across monitors is put together from pieces.
        let mut out: Option<Frame> = None;
        let single = wanted.len() == 1;
        for (adapter, output, bounds) in wanted {
            let Some(part) = bounds.intersect(&area) else {
                continue;
            };
            let local = Rect::new(
                part.x - bounds.x,
                part.y - bounds.y,
                part.width,
                part.height,
            );
            let piece = self.frame_of(&adapter, &output, bounds, local)?;
            if single && piece.width == area.width && piece.height == area.height {
                out = Some(piece);
            } else {
                let whole = out
                    .get_or_insert_with(|| Frame::solid(area.width, area.height, [0, 0, 0, 255]));
                blit(
                    whole,
                    &piece,
                    (part.x - area.x) as u32,
                    (part.y - area.y) as u32,
                );
            }
            covered += part.width as u64 * part.height as u64;
        }
        let Some(out) = out.filter(|_| covered > 0) else {
            return Err("no monitor output covers that area".into());
        };
        self.last.keep(area, out.clone());
        Ok(out)
    }

    /// The pixels of `part`, in the output's own coordinates, from one output's current
    /// frame.
    fn frame_of(
        &mut self,
        adapter: &IDXGIAdapter1,
        output: &IDXGIOutput1,
        bounds: Rect,
        part: Rect,
    ) -> Result<Frame, String> {
        let luid = unsafe { adapter.GetDesc1() }
            .map(|d| ((d.AdapterLuid.HighPart as i64) << 32) | d.AdapterLuid.LowPart as i64)
            .map_err(|e| format!("GetDesc1: {e}"))?;
        let (device, context) = match self.devices.iter().find(|(l, ..)| *l == luid) {
            Some((_, device, context)) => (device.clone(), context.clone()),
            None => {
                let (device, context) = create_device(adapter)?;
                self.devices.push((luid, device.clone(), context.clone()));
                (device, context)
            }
        };
        OutputDuplication::new(device, context, output)?.frame(bounds, part)
    }
}

/// The last frame and when it was taken, emptied by a short lived thread once it is too
/// old to reuse.
#[derive(Default)]
struct KeptFrame(std::sync::Arc<std::sync::Mutex<Option<(Rect, std::time::Instant, Frame)>>>);

impl KeptFrame {
    fn fresh(&self, area: Rect) -> Option<Frame> {
        let kept = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match kept.as_ref() {
            Some((at_area, at, frame)) if *at_area == area && at.elapsed() < FRAME_REUSE => {
                Some(frame.clone())
            }
            _ => None,
        }
    }

    fn keep(&self, area: Rect, frame: Frame) {
        let at = std::time::Instant::now();
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some((area, at, frame));
        let slot = std::sync::Arc::downgrade(&self.0);
        let _ = std::thread::Builder::new()
            .name("capture-forget".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                std::thread::sleep(FRAME_REUSE);
                if let Some(slot) = slot.upgrade() {
                    let mut kept = slot.lock().unwrap_or_else(|e| e.into_inner());
                    // A newer frame taken since keeps its own time.
                    if kept.as_ref().is_some_and(|(_, t, _)| *t == at) {
                        *kept = None;
                    }
                }
            });
    }
}

fn create_device(adapter: &IDXGIAdapter1) -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    unsafe {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
        Ok((
            device.ok_or("no D3D11 device")?,
            context.ok_or("no D3D11 context")?,
        ))
    }
}

/// Why a frame could not be read.
struct FrameError {
    message: String,
}

impl From<String> for FrameError {
    fn from(message: String) -> Self {
        Self { message }
    }
}

/// A desktop duplication of one monitor output, for one capture.
struct OutputDuplication {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
}

impl OutputDuplication {
    fn new(
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        output: &IDXGIOutput1,
    ) -> Result<Self, String> {
        let duplication = unsafe { output.DuplicateOutput(&device) }
            .map_err(|e| format!("DuplicateOutput: {e}"))?;
        Ok(Self {
            device,
            context,
            duplication,
        })
    }

    /// Reads the current frame. A frame is always released before returning, so the
    /// duplication object can be dropped and the output handed back to Windows.
    ///
    /// The first frame a fresh duplication hands out is sometimes black, before the
    /// desktop has been composited into it, so a black frame is retried before it is
    /// taken as a real black screen.
    fn frame(&self, bounds: Rect, part: Rect) -> Result<Frame, String> {
        let mut last = "no frame was read".to_string();
        for _ in 0..BLACK_FRAME_TRIES {
            match self.acquire_and_read(bounds, part) {
                Ok(frame) => return Ok(frame),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn acquire_and_read(&self, bounds: Rect, part: Rect) -> Result<Frame, String> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        let mut tries = 0;
        loop {
            match unsafe {
                self.duplication
                    .AcquireNextFrame(FRAME_WAIT_MS, &mut info, &mut resource)
            } {
                Ok(()) => break,
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT && tries < FRAME_WAIT_TRIES => {
                    tries += 1
                }
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                    return Err(format!(
                        "the capture was lost while reading the screen: {e}"
                    ));
                }
                Err(e) => return Err(format!("AcquireNextFrame: {e}")),
            }
        }
        let result = self.read(&resource, bounds, part);
        let _ = unsafe { self.duplication.ReleaseFrame() };
        let (frame, black) = result.map_err(|e| e.message)?;
        if black {
            return Err("the duplicated frame was all black".into());
        }
        Ok(frame)
    }

    /// The pixels of `part`, and whether the whole output's frame is black. The whole
    /// frame is looked at in mapped memory, where it already is, but only `part` is
    /// copied out, so a window's capture does not cost a full screen of memory.
    fn read(
        &self,
        resource: &Option<IDXGIResource>,
        bounds: Rect,
        part: Rect,
    ) -> Result<(Frame, bool), FrameError> {
        unsafe {
            let texture: ID3D11Texture2D = resource
                .as_ref()
                .ok_or_else(|| FrameError::from("no frame resource".to_string()))?
                .cast()
                .map_err(|e| FrameError::from(e.to_string()))?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
                MipLevels: 1,
                ArraySize: 1,
                ..desc
            };
            let mut staging: Option<ID3D11Texture2D> = None;
            self.device
                .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                .map_err(|e| FrameError::from(format!("CreateTexture2D: {e}")))?;
            let staging =
                staging.ok_or_else(|| FrameError::from("no staging texture".to_string()))?;
            self.context.CopyResource(&staging, &texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| FrameError::from(format!("Map: {e}")))?;
            let (w, h) = (desc.Width.min(bounds.width), desc.Height.min(bounds.height));
            let base = mapped.pData as *const u8;
            let pitch = mapped.RowPitch as usize;
            let line = |row: usize, from: usize, pixels: usize| {
                std::slice::from_raw_parts(base.add(row * pitch + from * 4), pixels * 4)
            };
            let black = (0..h as usize).all(|row| {
                line(row, 0, w as usize)
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| p[..3] == [0, 0, 0])
            });
            let copied = part.intersect(&Rect::new(0, 0, w, h)).map(|r| {
                let mut bgra = Vec::with_capacity(r.width as usize * r.height as usize * 4);
                for row in r.y as usize..r.y as usize + r.height as usize {
                    bgra.extend_from_slice(line(row, r.x as usize, r.width as usize));
                }
                (r, bgra)
            });
            self.context.Unmap(&staging, 0);
            let (r, bgra) = copied.ok_or_else(|| {
                FrameError::from(format!(
                    "{part} is outside the {w}x{h} frame of the monitor"
                ))
            })?;
            let frame = Frame::new(r.width, r.height, bgra_to_rgba(bgra))
                .map_err(|e| FrameError::from(e.to_string()))?;
            Ok((frame, black))
        }
    }
}

/// Entirely one color, which is what a window that refuses to draw for PrintWindow
/// gives back.
fn looks_blank(frame: &Frame) -> bool {
    let first = &frame.rgba[..4.min(frame.rgba.len())];
    frame
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .all(|p| p[..3] == first[..3])
}

struct GdiBitmap {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    width: i32,
    height: i32,
}

impl GdiBitmap {
    fn new(reference: HDC, width: i32, height: i32) -> Result<Self, String> {
        unsafe {
            let dc = CreateCompatibleDC(Some(reference));
            if dc.is_invalid() {
                return Err("CreateCompatibleDC failed".into());
            }
            let bitmap = CreateCompatibleBitmap(reference, width, height);
            if bitmap.is_invalid() {
                let _ = DeleteDC(dc);
                return Err("CreateCompatibleBitmap failed".into());
            }
            let old = SelectObject(dc, HGDIOBJ(bitmap.0));
            Ok(Self {
                dc,
                bitmap,
                old,
                width,
                height,
            })
        }
    }

    fn read(&self) -> Result<Frame, String> {
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: self.width,
                // Negative height asks for rows from the top down.
                biHeight: -self.height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (self.width as usize) * (self.height as usize) * 4];
        let lines = unsafe {
            GetDIBits(
                self.dc,
                self.bitmap,
                0,
                self.height as u32,
                Some(bgra.as_mut_ptr() as *mut c_void),
                &mut info,
                DIB_RGB_COLORS,
            )
        };
        if lines != self.height {
            return Err(format!(
                "GetDIBits returned {lines} of {} lines",
                self.height
            ));
        }
        Frame::new(self.width as u32, self.height as u32, bgra_to_rgba(bgra))
            .map_err(|e| e.to_string())
    }
}

impl Drop for GdiBitmap {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

fn bgra_to_rgba(mut bytes: Vec<u8>) -> Vec<u8> {
    for p in bytes.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
        p[3] = 255;
    }
    bytes
}

fn gdi_screen(area: Rect) -> Result<Frame, String> {
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err("GetDC for the screen failed".into());
        }
        let result = (|| {
            let bmp = GdiBitmap::new(screen, area.width as i32, area.height as i32)?;
            BitBlt(
                bmp.dc,
                0,
                0,
                area.width as i32,
                area.height as i32,
                Some(screen),
                area.x,
                area.y,
                SRCCOPY | CAPTUREBLT,
            )
            .map_err(|e| format!("BitBlt failed: {e}"))?;
            bmp.read()
        })();
        ReleaseDC(None, screen);
        result
    }
}

/// Asks the window to draw itself into a bitmap, then crops to its visible frame.
fn print_window(id: u64, bounds: Rect) -> Result<Frame, String> {
    let h = hwnd(id);
    unsafe {
        let mut full = RECT::default();
        GetWindowRect(h, &mut full).map_err(|e| e.to_string())?;
        let (w, hgt) = (full.right - full.left, full.bottom - full.top);
        if w <= 0 || hgt <= 0 {
            return Err("the window has no size".into());
        }
        let window_dc = GetWindowDC(Some(h));
        if window_dc.is_invalid() {
            return Err("GetWindowDC failed".into());
        }
        let result = (|| {
            let bmp = GdiBitmap::new(window_dc, w, hgt)?;
            if !PrintWindow(h, bmp.dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool() {
                return Err("PrintWindow failed".to_string());
            }
            let frame = bmp.read()?;
            frame
                .crop(Rect::new(
                    bounds.x - full.left,
                    bounds.y - full.top,
                    bounds.width,
                    bounds.height,
                ))
                .map_err(|e| e.to_string())
        })();
        ReleaseDC(Some(h), window_dc);
        result
    }
}

fn blit(dst: &mut Frame, src: &Frame, x: u32, y: u32) {
    for row in 0..src.height {
        let dy = y + row;
        if dy >= dst.height {
            break;
        }
        let w = src.width.min(dst.width.saturating_sub(x)) as usize;
        let s = (row as usize) * (src.width as usize) * 4;
        let d = ((dy as usize) * (dst.width as usize) + x as usize) * 4;
        dst.rgba[d..d + w * 4].copy_from_slice(&src.rgba[s..s + w * 4]);
    }
}
