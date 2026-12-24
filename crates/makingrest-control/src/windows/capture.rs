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
//!   screen pixels where it sits, and is not asked again for a while (`PrintRefusals`).
//!
//! Every frame is in physical desktop pixels, so frame pixel (0, 0) is the top left of
//! the area it covers and the two map one to one.

use super::{hwnd, list_monitors, window_bounds};
use crate::monitors::{desktop_bounds, outputs_cover};
use crate::{Capture, CaptureTarget, ControlError, Frame, Monitor, Rect, clip_to_monitor};
use std::ffi::c_void;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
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
    HBITMAP, HDC, HGDIOBJ, MONITOR_DEFAULTTONEAREST, MonitorFromWindow, ReleaseDC, SRCCOPY,
    SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_PER_MONITOR_AWARE, GetAwarenessFromDpiAwarenessContext, GetDpiForMonitor,
    GetDpiForWindow, GetWindowDpiAwarenessContext, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow,
};
use windows::core::Interface;

/// `PrintWindow` flag that asks DirectComposition apps (most modern ones) to draw too.
const PW_RENDERFULLCONTENT: u32 = 2;
/// Longest wait for the duplication to hand out a frame. A new duplication has the
/// current screen ready at once, so running out of this means it has nothing to give, and
/// GDI is asked instead.
const FRAME_WAIT: Duration = Duration::from_millis(100);
/// How many times a black frame is re-read before it is taken as a real black screen.
const BLACK_FRAME_TRIES: u32 = 3;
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
    refusals: PrintRefusals,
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
            refusals: PrintRefusals::default(),
        }
    }

    /// Lets go of the kept frame, so the next capture looks at the screen. Called for
    /// every input, because what was captured before it is no longer what is there.
    pub(crate) fn forget_frame(&self) {
        self.last.forget();
    }

    #[cfg(test)]
    pub(crate) fn keep_frame(&self, area: Rect, frame: Frame) {
        self.last.keep(area, frame);
    }

    #[cfg(test)]
    pub(crate) fn kept_frame(&self, area: Rect) -> Option<Frame> {
        self.last.fresh(area)
    }

    pub(crate) fn capture(&mut self, target: &CaptureTarget) -> Result<Capture, ControlError> {
        match target {
            CaptureTarget::Window(id) => self.capture_window(*id),
            CaptureTarget::Desktop => {
                let monitors = list_monitors()?;
                self.capture_area(desktop_bounds(&monitors).unwrap_or_default())
            }
            CaptureTarget::Monitor(n) => {
                let monitors = list_monitors()?;
                // By its number, not its place in the list: a monitor that could not be
                // read is left out of the list, and the ones after it keep their numbers.
                let m = monitors.iter().find(|m| m.index == *n).ok_or_else(|| {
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
        let desktop = desktop_bounds(&monitors).unwrap_or_default();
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
        let (frame, method) = match self.dxgi_capture(area, &monitors) {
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
        let mut process = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut process)) };
        let window = (id, process);
        let drawn = if self.refusals.refuses(window) {
            None
        } else {
            match print_window(id, bounds) {
                Ok((frame, area)) if !looks_blank(&frame) => {
                    return Ok(Capture {
                        frame,
                        area,
                        method: "print_window".into(),
                    });
                }
                other => Some(other.is_ok()),
            }
        };
        // Some windows do not draw for PrintWindow. Take the screen pixels where the
        // window is instead. That only works when nothing covers it.
        let mut c = self.capture_area(bounds)?;
        c.method = format!("{} (window area)", c.method);
        if let Some(blank) = drawn
            && refused_to_draw(blank, &c.frame)
        {
            self.refusals.note(window);
        }
        Ok(c)
    }

    /// Captures `area` with DXGI desktop duplication, output by output.
    ///
    /// A frame captured a moment ago for the same area is reused while it is fresh. That
    /// is what makes the probes the runtime does around one action cheap: the guard and
    /// the supervisor both want "what does the screen look like now" more often than they
    /// need a new duplication, and asking for a second one within a few milliseconds
    /// costs far more than it tells.
    fn dxgi_capture(&mut self, area: Rect, monitors: &[Monitor]) -> Result<Frame, String> {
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
        let outputs: Vec<Rect> = wanted.iter().map(|(.., bounds)| *bounds).collect();
        outputs_cover(area, monitors, &outputs)?;
        // One monitor holding the whole area, the usual case, gives the frame as it is
        // read. Only an area across monitors is put together from pieces.
        let mut out: Option<Frame> = None;
        let single = wanted.len() == 1;
        for (adapter, output, bounds) in wanted {
            let Some((local, part)) = clip_to_monitor(bounds, area) else {
                continue;
            };
            let piece = self.frame_of(&adapter, &output, bounds, local)?;
            if single && piece.width == area.width && piece.height == area.height {
                out = Some(piece);
            } else {
                let whole = out
                    .get_or_insert_with(|| Frame::solid(area.width, area.height, [0, 0, 0, 255]));
                paste(whole, area, &piece, part);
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

/// Whether a window that gave no usable drawing will not draw for `PrintWindow`, going by
/// what the screen shows in its place. `blank` says it drew one flat color rather than
/// failing outright. An app that is still starting really is one flat color, on screen
/// too, and it is asked again next time.
fn refused_to_draw(blank: bool, on_screen: &Frame) -> bool {
    !blank || !looks_blank(on_screen)
}

/// How long a window that would not draw for `PrintWindow` is captured from the screen
/// without asking it again. It is asked again now and then, because what covered it may
/// have made a blank window look like one that refuses, and because only a window that
/// draws itself can be captured while it is covered.
const REFUSAL_KEPT: Duration = Duration::from_secs(30);

/// Windows, by handle and process, that would not draw for `PrintWindow`, and when. The
/// process is part of it because Windows gives a closed window's handle out again.
#[derive(Default)]
struct PrintRefusals(Vec<((u64, u32), Instant)>);

impl PrintRefusals {
    fn refuses(&self, window: (u64, u32)) -> bool {
        self.0
            .iter()
            .any(|(w, at)| *w == window && at.elapsed() < REFUSAL_KEPT)
    }

    fn note(&mut self, window: (u64, u32)) {
        self.0
            .retain(|(w, at)| *w != window && at.elapsed() < REFUSAL_KEPT);
        self.0.push((window, Instant::now()));
    }
}

/// The last frame and when it was taken, emptied by a short lived thread once it is too
/// old to reuse.
#[derive(Default)]
struct KeptFrame(std::sync::Arc<std::sync::Mutex<Option<(Rect, Instant, Frame)>>>);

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

    fn forget(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn keep(&self, area: Rect, frame: Frame) {
        let at = Instant::now();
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
#[derive(Debug)]
enum FrameError {
    /// The whole output was black, which the next frame may not be.
    Black,
    /// Anything else. Reading again from the same duplication gives the same answer, so
    /// the caller goes to GDI straight away.
    Failed(String),
}

impl From<String> for FrameError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

/// Reads a frame, reading again only after a black one.
fn read_past_black(mut read: impl FnMut() -> Result<Frame, FrameError>) -> Result<Frame, String> {
    for _ in 0..BLACK_FRAME_TRIES {
        match read() {
            Ok(frame) => return Ok(frame),
            Err(FrameError::Black) => {}
            Err(FrameError::Failed(message)) => return Err(message),
        }
    }
    Err("the duplicated frame was all black".into())
}

/// `part` counts in the monitor's pixels, so in a frame of another size, such as while a
/// game runs in its own display mode, it would be some other part of the screen.
fn check_frame_size(width: u32, height: u32, bounds: Rect) -> Result<(), FrameError> {
    if (width, height) == (bounds.width, bounds.height) {
        return Ok(());
    }
    Err(FrameError::Failed(format!(
        "the duplicated frame is {width}x{height}, but the monitor is {bounds}"
    )))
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
    /// taken as a real black screen. Nothing else is retried: GDI answers sooner.
    fn frame(&self, bounds: Rect, part: Rect) -> Result<Frame, String> {
        read_past_black(|| self.acquire_and_read(bounds, part))
    }

    fn acquire_and_read(&self, bounds: Rect, part: Rect) -> Result<Frame, FrameError> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        unsafe {
            self.duplication.AcquireNextFrame(
                FRAME_WAIT.as_millis() as u32,
                &mut info,
                &mut resource,
            )
        }
        .map_err(|e| {
            FrameError::Failed(match e.code() {
                DXGI_ERROR_WAIT_TIMEOUT => {
                    format!("no frame came within {} ms", FRAME_WAIT.as_millis())
                }
                DXGI_ERROR_ACCESS_LOST => {
                    format!("the capture was lost while reading the screen: {e}")
                }
                _ => format!("AcquireNextFrame: {e}"),
            })
        })?;
        let result = self.read(&resource, bounds, part);
        let _ = unsafe { self.duplication.ReleaseFrame() };
        let (frame, black) = result?;
        if black {
            return Err(FrameError::Black);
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
            let (w, h) = (desc.Width, desc.Height);
            check_frame_size(w, h, bounds)?;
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

/// The size a window draws itself at when Windows scales the result for it, or `None` when
/// it draws in the monitor's own pixels. A window that is not per monitor DPI aware draws
/// at its own DPI, so on a monitor with another scale its drawing is smaller or larger
/// than the rectangle it covers.
fn own_size(h: HWND, width: u32, height: u32) -> Option<(u32, u32)> {
    unsafe {
        let awareness = GetAwarenessFromDpiAwarenessContext(GetWindowDpiAwarenessContext(h));
        if awareness == DPI_AWARENESS_PER_MONITOR_AWARE {
            return None;
        }
        let own = GetDpiForWindow(h);
        let (mut shown, mut y) = (0u32, 0u32);
        let monitor = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut shown, &mut y).ok()?;
        scaled_size(width, height, own, shown)
    }
}

/// `width` by `height` on a monitor at `shown` DPI, as drawn at `own` DPI. `None` when the
/// two are the same.
fn scaled_size(width: u32, height: u32, own: u32, shown: u32) -> Option<(u32, u32)> {
    if own == 0 || shown == 0 || own == shown {
        return None;
    }
    let scale = |v: u32| ((v as f64 * own as f64 / shown as f64).round() as u32).max(1);
    Some((scale(width), scale(height)))
}

/// The window's drawing at the `full` size it has on screen. `drawn` holds the larger of
/// `full` and `own`, and which of the two the drawing really fills shows in the pixels:
/// what lies past the smaller one is untouched when that is the size it was drawn at.
fn at_screen_size(drawn: Frame, full: (u32, u32), own: (u32, u32)) -> Result<Frame, String> {
    let crop = |(w, h): (u32, u32)| drawn.crop(Rect::new(0, 0, w, h)).map_err(|e| e.to_string());
    let small = (full.0.min(own.0), full.1.min(own.1));
    let stride = drawn.width as usize * 4;
    let black = |bytes: &[u8]| bytes.as_chunks::<4>().0.iter().all(|p| p[..3] == [0, 0, 0]);
    let past_is_untouched = drawn.rgba.chunks_exact(stride).enumerate().all(|(y, row)| {
        let from = if y < small.1 as usize {
            small.0 as usize * 4
        } else {
            0
        };
        black(&row[from..])
    });
    let own_is_smaller = own.0 < full.0;
    let filled = if past_is_untouched == own_is_smaller {
        own
    } else {
        full
    };
    let frame = crop(filled)?;
    Ok(if filled == full {
        frame
    } else {
        frame.resized(full.0, full.1)
    })
}

/// Asks the window to draw itself into a bitmap, then crops to its visible frame. Returns
/// the frame and the desktop rectangle it shows.
fn print_window(id: u64, bounds: Rect) -> Result<(Frame, Rect), String> {
    let h = hwnd(id);
    unsafe {
        let mut full = RECT::default();
        GetWindowRect(h, &mut full).map_err(|e| e.to_string())?;
        let full = super::rect_of(full);
        if full.is_empty() {
            return Err("the window has no size".into());
        }
        let own = own_size(h, full.width, full.height);
        let (w, hgt) = own.map_or((full.width, full.height), |(w, hgt)| {
            (w.max(full.width), hgt.max(full.height))
        });
        let (local, area) = clip_to_monitor(full, bounds)
            .ok_or("the window's frame is outside its own rectangle")?;
        let window_dc = GetWindowDC(Some(h));
        if window_dc.is_invalid() {
            return Err("GetWindowDC failed".into());
        }
        let result = (|| {
            let bmp = GdiBitmap::new(window_dc, w as i32, hgt as i32)?;
            if !PrintWindow(h, bmp.dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool() {
                return Err("PrintWindow failed".to_string());
            }
            let mut frame = bmp.read()?;
            if let Some(own) = own {
                frame = at_screen_size(frame, (full.width, full.height), own)?;
            }
            let frame = frame.crop(local).map_err(|e| e.to_string())?;
            Ok((frame, area))
        })();
        ReleaseDC(Some(h), window_dc);
        result
    }
}

/// Puts `piece`, the pixels of the desktop rectangle `part`, where it belongs in `whole`,
/// a frame of the desktop rectangle `area`. `part` lies inside `area`.
fn paste(whole: &mut Frame, area: Rect, piece: &Frame, part: Rect) {
    blit(
        whole,
        piece,
        (part.x - area.x) as u32,
        (part.y - area.y) as u32,
    );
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame of the desktop rectangle `at`, where every pixel's color says where on the
    /// desktop it is.
    fn painted(at: Rect) -> Frame {
        let mut rgba = Vec::new();
        for y in at.y..at.bottom() {
            for x in at.x..at.right() {
                rgba.extend([(x & 0xFF) as u8, (y & 0xFF) as u8, 200, 255]);
            }
        }
        Frame::new(at.width, at.height, rgba).unwrap()
    }

    #[test]
    fn an_area_across_monitors_is_put_together_in_place() {
        // One monitor left of the primary and one above it, with a corner nothing covers.
        let monitors = [
            Rect::new(0, 0, 160, 100),
            Rect::new(-120, -30, 120, 90),
            Rect::new(20, -80, 100, 80),
        ];
        let area = Rect::new(-50, -40, 120, 90);
        let mut whole = Frame::solid(area.width, area.height, [0, 0, 0, 255]);
        for bounds in monitors {
            let (local, part) = clip_to_monitor(bounds, area).unwrap();
            let piece = painted(bounds).crop(local).unwrap();
            paste(&mut whole, area, &piece, part);
        }
        let expected = painted(area);
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let (fx, fy) = ((x - area.x) as u32, (y - area.y) as u32);
                let want = if monitors.iter().any(|m| m.contains(x, y)) {
                    expected.pixel(fx, fy)
                } else {
                    Some([0, 0, 0, 255])
                };
                assert_eq!(whole.pixel(fx, fy), want, "({x}, {y})");
            }
        }
    }

    #[test]
    fn only_a_black_frame_is_read_again() {
        let frame = Frame::solid(4, 4, [9, 9, 9, 255]);
        let bounds = Rect::new(0, 0, 1920, 1080);
        // Another display mode's frame size goes straight to the fallback.
        let mut reads = 0;
        let error = read_past_black(|| {
            reads += 1;
            check_frame_size(1280, 720, bounds)?;
            Ok(frame.clone())
        })
        .unwrap_err();
        assert_eq!(reads, 1, "{error}");
        assert!(error.contains("1280x720"), "{error}");
        assert!(check_frame_size(1920, 1080, bounds).is_ok());
        // The black frame a new duplication can start with is read past.
        let mut reads = 0;
        let read = read_past_black(|| {
            reads += 1;
            if reads == 1 {
                Err(FrameError::Black)
            } else {
                Ok(frame.clone())
            }
        });
        assert_eq!((read.unwrap(), reads), (frame, 2));
        // A screen that stays black is given up on.
        let mut reads = 0;
        let black = read_past_black(|| {
            reads += 1;
            Err(FrameError::Black)
        });
        assert!(black.is_err());
        assert_eq!(reads, BLACK_FRAME_TRIES);
    }

    #[test]
    fn a_window_that_will_not_draw_is_remembered_but_a_blank_one_is_not() {
        let flat = Frame::solid(8, 8, [0, 0, 0, 255]);
        let mut shown = flat.clone();
        shown.fill(Rect::new(0, 0, 4, 8), [200, 10, 10, 255]);
        assert!(refused_to_draw(false, &flat), "PrintWindow itself failed");
        assert!(refused_to_draw(true, &shown), "blank, but not on screen");
        assert!(!refused_to_draw(true, &flat), "blank on screen as well");

        let mut refusals = PrintRefusals::default();
        assert!(!refusals.refuses((7, 100)));
        refusals.note((7, 100));
        refusals.note((8, 100));
        refusals.note((7, 100));
        assert!(refusals.refuses((7, 100)) && refusals.refuses((8, 100)));
        assert_eq!(refusals.0.len(), 2);
        // The same handle, given to another program's window later, starts over.
        assert!(!refusals.refuses((7, 200)));
        // It is asked again after a while.
        for (_, at) in &mut refusals.0 {
            if let Some(earlier) = at.checked_sub(REFUSAL_KEPT) {
                *at = earlier;
                assert!(at.elapsed() >= REFUSAL_KEPT);
            }
        }
        refusals.note((9, 100));
        assert!(refusals.refuses((9, 100)));
    }

    #[test]
    fn a_window_drawn_at_its_own_scale_is_brought_to_its_size_on_screen() {
        assert_eq!(scaled_size(300, 150, 96, 144), Some((200, 100)));
        assert_eq!(scaled_size(200, 100, 144, 96), Some((300, 150)));
        assert_eq!(scaled_size(200, 100, 144, 144), None);

        let left = [200, 0, 0, 255];
        let right = [0, 0, 200, 255];
        // A `w` by `h` drawing, red on the left and blue on the right, in a larger bitmap.
        let drawing = |bitmap: (u32, u32), w: u32, h: u32| {
            let mut f = Frame::solid(bitmap.0, bitmap.1, [0, 0, 0, 255]);
            f.fill(Rect::new(0, 0, w / 2, h), left);
            f.fill(Rect::new((w / 2) as i32, 0, w / 2, h), right);
            f
        };
        // (size on screen, size at the window's own DPI)
        for (full, own) in [((300, 150), (200, 100)), ((200, 100), (300, 150))] {
            let bitmap = (300, 150);
            for (w, h) in [full, own] {
                let f = at_screen_size(drawing(bitmap, w, h), full, own).unwrap();
                assert_eq!((f.width, f.height), full);
                assert_eq!(f.pixel(0, 0), Some(left), "{full:?} drawn at {w}x{h}");
                assert_eq!(
                    f.pixel(full.0 - 1, full.1 - 1),
                    Some(right),
                    "{full:?} drawn at {w}x{h}"
                );
                assert_eq!(f.pixel(full.0 / 2 - 2, 0), Some(left));
                assert_eq!(f.pixel(full.0 / 2 + 1, 0), Some(right));
            }
        }
    }
}
