//! Antialiased rounded rectangles and circles for the app's GDI paint DCs,
//! through direct GDI+ flat FFI (no extra crates; links gdiplus.lib).
//!
//! Call `startup()` once before creating windows and keep its guard alive until
//! after the message loop; its Drop calls GdiplusShutdown. Colours are 0xRRGGBB
//! (not Win32 COLORREF); radius is the real corner radius, in pixels.
use std::{
    ffi::c_void,
    ptr::null_mut,
    sync::atomic::{AtomicU32, Ordering},
};
use windows::Win32::Graphics::Gdi::HDC;

type P = *mut c_void;
type Status = Result<(), i32>;

/// Design-pixel → physical-pixel scale, set once at startup from the window
/// DPI: 1.0 at 125 % DPI (where the 440 px layout was designed), 0.8 at 100 %,
/// 1.2 at 150 %. The HDC helpers below take design coordinates and scale them.
static UI_SCALE_BITS: AtomicU32 = AtomicU32::new(0x3f80_0000);

pub fn ui_scale() -> f32 {
    f32::from_bits(UI_SCALE_BITS.load(Ordering::Relaxed))
}

pub fn set_ui_scale(scale: f32) {
    if scale.is_finite() && scale > 0.0 {
        UI_SCALE_BITS.store(scale.to_bits(), Ordering::Relaxed);
    }
}

fn sc(v: f32) -> f32 {
    v * ui_scale()
}

#[repr(C)]
struct Input {
    version: u32,
    callback: P,
    no_thread: i32,
    no_codecs: i32,
}

#[link(name = "gdiplus")]
unsafe extern "system" {
    fn GdiplusStartup(token: *mut usize, input: *const Input, output: P) -> i32;
    fn GdiplusShutdown(token: usize);
    fn GdipCreateFromHDC(dc: P, g: *mut P) -> i32;
    fn GdipDeleteGraphics(g: P) -> i32;
    fn GdipSetSmoothingMode(g: P, mode: i32) -> i32;
    fn GdipSetPixelOffsetMode(g: P, mode: i32) -> i32;
    fn GdipSetPageUnit(g: P, unit: i32) -> i32;
    fn GdipCreatePath(mode: i32, path: *mut P) -> i32;
    fn GdipAddPathArc(p: P, x: f32, y: f32, w: f32, h: f32, start: f32, sweep: f32) -> i32;
    fn GdipAddPathRectangle(p: P, x: f32, y: f32, w: f32, h: f32) -> i32;
    fn GdipAddPathEllipse(p: P, x: f32, y: f32, w: f32, h: f32) -> i32;
    fn GdipClosePathFigure(p: P) -> i32;
    fn GdipDeletePath(p: P) -> i32;
    fn GdipCreateSolidFill(argb: u32, brush: *mut P) -> i32;
    fn GdipDeleteBrush(brush: P) -> i32;
    fn GdipCreatePen1(argb: u32, width: f32, unit: i32, pen: *mut P) -> i32;
    fn GdipDeletePen(pen: P) -> i32;
    fn GdipFillPath(g: P, brush: P, path: P) -> i32;
    fn GdipDrawPath(g: P, pen: P, path: P) -> i32;
}

fn check(s: i32) -> Status {
    if s == 0 { Ok(()) } else { Err(s) }
}

/// A finite, strictly positive length (NaN and infinities are rejected).
fn positive(x: f32) -> bool {
    x.is_finite() && x > 0.0
}

/// Keeps GDI+ alive; Drop shuts it down.
#[must_use = "Keep this guard alive until all painting has stopped"]
pub struct GdiPlus(usize);

pub fn startup() -> Result<GdiPlus, i32> {
    let input = Input {
        version: 1,
        callback: null_mut(),
        no_thread: 0,
        no_codecs: 0,
    };
    let mut token = 0;
    check(unsafe { GdiplusStartup(&mut token, &input, null_mut()) })?;
    Ok(GdiPlus(token))
}

impl Drop for GdiPlus {
    fn drop(&mut self) {
        unsafe { GdiplusShutdown(self.0) }
    }
}

/// Owns a GDI+ object (path, brush or pen) and deletes it on drop.
struct Owned(P, unsafe extern "system" fn(P) -> i32);

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            (self.1)(self.0);
        }
    }
}

fn argb(rgb: u32) -> u32 {
    0xff00_0000 | rgb
}

const PIXEL: i32 = 2; // UnitPixel

/// SAFETY: `dc` must be a valid HDC that will not be used concurrently.
unsafe fn paint(dc: HDC, fill: u32, border: Option<u32>, build: impl FnOnce(P) -> Status) -> Status {
    unsafe {
        let mut ptr = null_mut();
        check(GdipCreateFromHDC(dc.0, &mut ptr))?;
        let g = Owned(ptr, GdipDeleteGraphics);
        check(GdipSetPageUnit(g.0, PIXEL))?;
        check(GdipSetSmoothingMode(g.0, 4))?; // AntiAlias
        check(GdipSetPixelOffsetMode(g.0, 4))?; // Half: pixel centres at n + 0.5
        check(GdipCreatePath(0, &mut ptr))?;
        let path = Owned(ptr, GdipDeletePath);
        build(path.0)?;
        check(GdipCreateSolidFill(argb(fill), &mut ptr))?;
        let brush = Owned(ptr, GdipDeleteBrush);
        check(GdipFillPath(g.0, brush.0, path.0))?;
        if let Some(rgb) = border {
            check(GdipCreatePen1(argb(rgb), ui_scale().max(1.0), PIXEL, &mut ptr))?;
            let pen = Owned(ptr, GdipDeletePen);
            check(GdipDrawPath(g.0, pen.0, path.0))?;
        }
        Ok(())
    }
}

/// A filled, optionally 1px-bordered rounded rectangle in physical pixels (0xRRGGBB).
///
/// # Safety
/// A live startup guard must exist and `dc` must be a valid, exclusive HDC.
#[allow(clippy::too_many_arguments)]
pub unsafe fn rr_aa(
    dc: HDC,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: i32,
    fill_rgb: u32,
    border_rgb: Option<u32>,
) -> Status {
    if w <= 0 || h <= 0 {
        return Ok(());
    }
    let tiny = w == 1 || h == 1;
    let fill = if tiny { border_rgb.unwrap_or(fill_rgb) } else { fill_rgb };
    let border = if tiny { None } else { border_rgb };
    let s = ui_scale();
    let inset = if border.is_some() { 0.5 } else { 0.0 };
    let (x, y) = ((x as f32 + inset) * s, (y as f32 + inset) * s);
    let (w, h) = ((w as f32 - 2.0 * inset) * s, (h as f32 - 2.0 * inset) * s);
    let d = (2.0 * (radius as f32 - inset) * s).clamp(0.0, w.min(h));
    unsafe {
        paint(dc, fill, border, |p| {
            if d == 0.0 {
                return check(GdipAddPathRectangle(p, x, y, w, h));
            }
            let (right, bottom) = (x + w - d, y + h - d);
            for (a, b, angle) in [
                (x, y, 180.0),
                (right, y, 270.0),
                (right, bottom, 0.0),
                (x, bottom, 90.0),
            ] {
                check(GdipAddPathArc(p, a, b, d, d, angle, 90.0))?;
            }
            check(GdipClosePathFigure(p))
        })
    }
}

/// A filled circle in physical pixels (0xRRGGBB).
///
/// # Safety
/// A live startup guard must exist and `dc` must be a valid, exclusive HDC.
pub unsafe fn circle_aa(dc: HDC, cx: i32, cy: i32, r: i32, fill_rgb: u32) -> Status {
    if r <= 0 {
        return Ok(());
    }
    let s = ui_scale();
    let (cx, cy, r) = (cx as f32 * s, cy as f32 * s, r as f32 * s);
    unsafe {
        paint(dc, fill_rgb, None, |p| {
            check(GdipAddPathEllipse(p, cx - r, cy - r, 2.0 * r, 2.0 * r))
        })
    }
}

// ------------------------------------------------- antialiased HDC primitives
// Same GDI+ flat FFI as above, for ordinary paint DCs (popover icons, pills).

/// Opens an antialiased GDI+ Graphics on `dc` in pixel units; `None` for a null HDC.
unsafe fn graphics_aa(dc: HDC) -> Result<Option<Owned>, i32> {
    unsafe {
        if dc.0.is_null() {
            return Ok(None);
        }
        let mut ptr = null_mut();
        check(GdipCreateFromHDC(dc.0, &mut ptr))?;
        let g = Owned(ptr, GdipDeleteGraphics);
        check(GdipSetPageUnit(g.0, PIXEL))?;
        check(GdipSetSmoothingMode(g.0, 4))?; // AntiAlias
        check(GdipSetPixelOffsetMode(g.0, 4))?; // Half: pixel centres at n + 0.5
        Ok(Some(g))
    }
}

fn path_new() -> Result<Owned, i32> {
    let mut ptr = null_mut();
    unsafe { check(GdipCreatePath(0, &mut ptr))? };
    Ok(Owned(ptr, GdipDeletePath))
}

fn brush_new(argb: u32) -> Result<Owned, i32> {
    let mut ptr = null_mut();
    unsafe { check(GdipCreateSolidFill(argb, &mut ptr))? };
    Ok(Owned(ptr, GdipDeleteBrush))
}

fn pen_new(argb: u32, width: f32) -> Result<Owned, i32> {
    let mut ptr = null_mut();
    unsafe { check(GdipCreatePen1(argb, width, PIXEL, &mut ptr))? };
    Ok(Owned(ptr, GdipDeletePen))
}

/// A closed rounded-rectangle path; radius is clamped to half the smaller side.
fn round_path_owned(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Result<Owned, i32> {
    let path = path_new()?;
    let r = radius.max(0.0).min(w * 0.5).min(h * 0.5);
    let d = 2.0 * r;
    if d <= 0.0 {
        unsafe { check(GdipAddPathRectangle(path.0, x, y, w, h))? };
    } else {
        let (right, bottom) = (x + w - d, y + h - d);
        for (a, b, angle) in [
            (x, y, 180.0),
            (right, y, 270.0),
            (right, bottom, 0.0),
            (x, bottom, 90.0),
        ] {
            unsafe { check(GdipAddPathArc(path.0, a, b, d, d, angle, 90.0))? };
        }
        unsafe { check(GdipClosePathFigure(path.0))? };
    }
    Ok(path)
}

/// 48-point ellipse rotated by `angle_deg` (clockwise on screen), as a filled path.
fn petal_path(cx: f32, cy: f32, rx: f32, ry: f32, angle_deg: f32) -> Result<Owned, i32> {
    let a = angle_deg.to_radians();
    let (sin, cos) = (a.sin(), a.cos());
    const N: usize = 48;
    let mut pts = [PointF { x: 0.0, y: 0.0 }; N];
    for (i, pt) in pts.iter_mut().enumerate() {
        let t = i as f32 * std::f32::consts::TAU / N as f32;
        let (x, y) = (rx * t.cos(), ry * t.sin());
        *pt = PointF {
            x: cx + x * cos - y * sin,
            y: cy + x * sin + y * cos,
        };
    }
    let path = path_new()?;
    unsafe { check(GdipAddPathPolygon(path.0, pts.as_ptr(), N as i32))? };
    Ok(path)
}

unsafe fn stroke_circle_g(g: P, cx: f32, cy: f32, r: f32, width: f32, argb: u32) -> Status {
    unsafe {
        let pen = pen_new(argb, width)?;
        check(GdipDrawEllipse(g, pen.0, cx - r, cy - r, 2.0 * r, 2.0 * r))
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn line_g(g: P, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, argb: u32, round: bool) -> Status {
    unsafe {
        let pen = pen_new(argb, width)?;
        let cap = if round { 2 } else { 0 }; // LineCapRound / LineCapFlat
        check(GdipSetPenStartCap(pen.0, cap))?;
        check(GdipSetPenEndCap(pen.0, cap))?;
        check(GdipDrawLine(g, pen.0, x1, y1, x2, y2))
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn arc_g(
    g: P,
    cx: f32,
    cy: f32,
    r: f32,
    start_deg: f32,
    sweep_deg: f32,
    width: f32,
    argb: u32,
    round: bool,
) -> Status {
    unsafe {
        let path = path_new()?;
        let d = 2.0 * r;
        check(GdipAddPathArc(path.0, cx - r, cy - r, d, d, start_deg, sweep_deg))?;
        let pen = pen_new(argb, width)?;
        if round {
            check(GdipSetPenStartCap(pen.0, 2))?;
            check(GdipSetPenEndCap(pen.0, 2))?;
        }
        check(GdipDrawPath(g, pen.0, path.0))
    }
}

/// A rounded rectangle filled with an ARGB colour (alpha blends over the DC).
///
/// # Safety
/// A live startup guard must exist and `dc` must be a valid, exclusive HDC.
pub unsafe fn rr_alpha_aa(dc: HDC, x: f32, y: f32, w: f32, h: f32, radius: f32, argb: u32) -> Status {
    if !positive(w) || !positive(h) {
        return Ok(());
    }
    unsafe {
        let Some(g) = graphics_aa(dc)? else {
            return Ok(());
        };
        let path = round_path_owned(sc(x), sc(y), sc(w), sc(h), sc(radius))?;
        let brush = brush_new(argb)?;
        check(GdipFillPath(g.0, brush.0, path.0))
    }
}

/// An antialiased circle outline in ARGB.
///
/// # Safety
/// A live startup guard must exist and `dc` must be a valid, exclusive HDC.
pub unsafe fn stroke_circle_aa(dc: HDC, cx: f32, cy: f32, r: f32, width: f32, argb: u32) -> Status {
    if !positive(r) || !positive(width) {
        return Ok(());
    }
    unsafe {
        let Some(g) = graphics_aa(dc)? else {
            return Ok(());
        };
        stroke_circle_g(g.0, sc(cx), sc(cy), sc(r), sc(width), argb)
    }
}

/// A thick antialiased line in ARGB; round caps when `round`, flat otherwise.
///
/// # Safety
/// A live startup guard must exist and `dc` must be a valid, exclusive HDC.
#[allow(clippy::too_many_arguments)]
pub unsafe fn line_aa(dc: HDC, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, argb: u32, round: bool) -> Status {
    if !positive(width) {
        return Ok(());
    }
    unsafe {
        let Some(g) = graphics_aa(dc)? else {
            return Ok(());
        };
        line_g(g.0, sc(x1), sc(y1), sc(x2), sc(y2), sc(width), argb, round)
    }
}

/// An open antialiased polyline in ARGB (check marks, etc.).
///
/// # Safety
/// A live startup guard must exist and `dc` must be a valid, exclusive HDC.
pub unsafe fn polyline_aa(dc: HDC, pts: &[(f32, f32)], width: f32, argb: u32, round: bool) -> Status {
    if pts.len() < 2 || !positive(width) {
        return Ok(());
    }
    unsafe {
        let Some(g) = graphics_aa(dc)? else {
            return Ok(());
        };
        let path = path_new()?;
        for seg in pts.windows(2) {
            check(GdipAddPathLine(
                path.0,
                sc(seg[0].0),
                sc(seg[0].1),
                sc(seg[1].0),
                sc(seg[1].1),
            ))?;
        }
        let pen = pen_new(argb, sc(width))?;
        if round {
            check(GdipSetPenStartCap(pen.0, 2))?;
            check(GdipSetPenEndCap(pen.0, 2))?;
            check(GdipSetPenLineJoin(pen.0, 2))?; // LineJoinRound
        }
        check(GdipDrawPath(g.0, pen.0, path.0))
    }
}

/// An antialiased circular arc stroke in ARGB; degrees, clockwise on screen.
///
/// # Safety
/// A live startup guard must exist and `dc` must be a valid, exclusive HDC.
#[allow(clippy::too_many_arguments)]
pub unsafe fn arc_aa(
    dc: HDC,
    cx: f32,
    cy: f32,
    r: f32,
    start_deg: f32,
    sweep_deg: f32,
    width: f32,
    argb: u32,
    round: bool,
) -> Status {
    if !positive(r) || !positive(width) || sweep_deg == 0.0 {
        return Ok(());
    }
    unsafe {
        let Some(g) = graphics_aa(dc)? else {
            return Ok(());
        };
        arc_g(g.0, sc(cx), sc(cy), sc(r), start_deg, sweep_deg, sc(width), argb, round)
    }
}

/// A thin outline settings gear in `rgb` (opaque): outer ring, hub ring, 8 teeth.
///
/// # Safety
/// A live startup guard must exist and `dc` must be a valid, exclusive HDC.
pub unsafe fn gear_aa(dc: HDC, cx: i32, cy: i32, radius: i32, rgb: u32) -> Status {
    if radius <= 0 {
        return Ok(());
    }
    let s = ui_scale();
    let rad = radius as f32 * s;
    let (fx, fy) = (cx as f32 * s, cy as f32 * s);
    let color = argb(rgb);
    let outer_w = (rad * 0.20).clamp(1.6, 2.1);
    let inner_w = (rad * 0.13).clamp(1.1, 1.5);
    let tooth_w = (rad * 0.20).clamp(1.7, 2.2);
    unsafe {
        let Some(g) = graphics_aa(dc)? else {
            return Ok(());
        };
        stroke_circle_g(g.0, fx, fy, rad * 0.58, outer_w, color)?;
        stroke_circle_g(g.0, fx, fy, rad * 0.22, inner_w, color)?;
        let (inner, outer) = (rad * 0.56, rad * 1.03);
        for i in 0..8 {
            let (sin, cos) = (i as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
            line_g(
                g.0,
                fx + inner * cos,
                fy + inner * sin,
                fx + outer * cos,
                fy + outer * sin,
                tooth_w,
                color,
                true,
            )?;
        }
        Ok(())
    }
}

/// A filled microphone glyph `h` px tall in `rgb` (opaque): capsule, U holder,
/// stem and base.
///
/// # Safety
/// A live startup guard must exist and `dc` must be a valid, exclusive HDC.
pub unsafe fn mic_aa(dc: HDC, cx: f32, cy: f32, h: f32, rgb: u32) -> Status {
    if !positive(h) {
        return Ok(());
    }
    let color = argb(rgb);
    let s = ui_scale();
    let (cx, cy, h) = (cx * s, cy * s, h * s);
    let sw = (h * 0.11).max(1.0);
    let cw = h * 0.42;
    let (arc_y, arc_r) = (cy - h * 0.02, h * 0.33);
    unsafe {
        let Some(g) = graphics_aa(dc)? else {
            return Ok(());
        };
        let body = round_path_owned(cx - cw * 0.5, cy - h * 0.5, cw, h * 0.58, cw * 0.5)?;
        let brush = brush_new(color)?;
        check(GdipFillPath(g.0, brush.0, body.0))?;
        arc_g(g.0, cx, arc_y, arc_r, 0.0, 180.0, sw, color, true)?;
        line_g(g.0, cx, arc_y + arc_r, cx, cy + h * 0.48, sw, color, true)?;
        line_g(
            g.0,
            cx - h * 0.25,
            cy + h * 0.5,
            cx + h * 0.25,
            cy + h * 0.5,
            sw,
            color,
            true,
        )?;
        Ok(())
    }
}

/// The Freefall leaf on an HDC: opaque teardrop in `fill_rgb`, no outline, plus
/// an optional tilted highlight in `shine_rgb` at alpha 0x66 (`0` = none).
///
/// # Safety
/// A live startup guard must exist and `dc` must be a valid, exclusive HDC.
pub unsafe fn leaf_aa(dc: HDC, cx: i32, cy: i32, size: i32, fill_rgb: u32, shine_rgb: u32) -> Status {
    if size <= 0 {
        return Ok(());
    }
    let scale = ui_scale();
    let s = size as f32 * scale;
    let (cx, cy) = (cx as f32 * scale, cy as f32 * scale);
    let (ox, oy) = (cx - s * 0.5, cy - s * 0.5);
    let px = |u: f32| ox + u * s;
    let py = |v: f32| oy + v * s;
    let (lcx, lcy, lr) = (px(0.5844), py(0.5584), 0.3855 * s);
    let t0 = (-25.0_f32).to_radians();
    let a_end = 168.0_f32.to_radians();
    let (tx, ty) = (px(0.012), py(0.012));
    let (ex, ey) = (lcx + lr * t0.cos(), lcy + lr * t0.sin());
    let handle = 0.27 * s;
    unsafe {
        let Some(g) = graphics_aa(dc)? else {
            return Ok(());
        };
        let path = path_new()?;
        check(GdipAddPathBezier(
            path.0,
            tx,
            ty,
            px(0.315),
            py(0.095),
            ex + handle * t0.sin(),
            ey - handle * t0.cos(),
            ex,
            ey,
        ))?;
        check(GdipAddPathArc(
            path.0,
            lcx - lr,
            lcy - lr,
            2.0 * lr,
            2.0 * lr,
            -25.0,
            193.0,
        ))?;
        check(GdipAddPathLine(
            path.0,
            lcx + lr * a_end.cos(),
            lcy + lr * a_end.sin(),
            tx,
            ty,
        ))?;
        check(GdipClosePathFigure(path.0))?;
        let brush = brush_new(argb(fill_rgb))?;
        check(GdipFillPath(g.0, brush.0, path.0))?;
        if shine_rgb != 0 {
            let petal = petal_path(cx - 0.069 * s, cy - 0.065 * s, 0.162 * s, 0.114 * s, -40.0)?;
            let shine = brush_new(0x6600_0000 | (shine_rgb & 0x00ff_ffff))?;
            check(GdipFillPath(g.0, shine.0, petal.0))?;
        }
        Ok(())
    }
}

// ------------------------------------------------------------ glass surfaces
// Per-pixel alpha drawing for layered windows (UpdateLayeredWindow): GDI+ paints
// into a 32-bit premultiplied ARGB buffer (top-down) that the window presents.

#[repr(C)]
struct RectF {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PointF {
    x: f32,
    y: f32,
}

#[link(name = "gdiplus")]
unsafe extern "system" {
    fn GdipCreateBitmapFromScan0(
        width: i32,
        height: i32,
        stride: i32,
        format: i32,
        scan0: *mut u8,
        bitmap: *mut P,
    ) -> i32;
    fn GdipGetImageGraphicsContext(bitmap: P, graphics: *mut P) -> i32;
    fn GdipDisposeImage(bitmap: P) -> i32;
    fn GdipGraphicsClear(graphics: P, color: u32) -> i32;
    fn GdipSetTextRenderingHint(graphics: P, hint: i32) -> i32;
    fn GdipFillEllipse(g: P, brush: P, x: f32, y: f32, w: f32, h: f32) -> i32;
    fn GdipDrawEllipse(g: P, pen: P, x: f32, y: f32, w: f32, h: f32) -> i32;
    fn GdipCreateFontFamilyFromName(name: *const u16, collection: P, family: *mut P) -> i32;
    fn GdipDeleteFontFamily(family: P) -> i32;
    fn GdipCreateFont(family: P, em_size: f32, style: i32, unit: i32, font: *mut P) -> i32;
    fn GdipDeleteFont(font: P) -> i32;
    fn GdipCreateStringFormat(attrs: i32, language: u16, format: *mut P) -> i32;
    fn GdipSetStringFormatAlign(format: P, align: i32) -> i32;
    fn GdipSetStringFormatLineAlign(format: P, align: i32) -> i32;
    fn GdipSetStringFormatFlags(format: P, flags: i32) -> i32;
    fn GdipSetStringFormatTrimming(format: P, trimming: i32) -> i32;
    fn GdipAddPathBezier(p: P, x1: f32, y1: f32, x2: f32, y2: f32, x3: f32, y3: f32, x4: f32, y4: f32) -> i32;
    fn GdipAddPathLine(p: P, x1: f32, y1: f32, x2: f32, y2: f32) -> i32;
    fn GdipAddPathPolygon(p: P, points: *const PointF, count: i32) -> i32;
    fn GdipSetCompositingMode(g: P, mode: i32) -> i32;
    fn GdipSetPenStartCap(pen: P, cap: i32) -> i32;
    fn GdipSetPenEndCap(pen: P, cap: i32) -> i32;
    fn GdipSetPenLineJoin(pen: P, join: i32) -> i32;
    fn GdipDrawLine(g: P, pen: P, x1: f32, y1: f32, x2: f32, y2: f32) -> i32;
    fn GdipMeasureString(
        g: P,
        string: *const u16,
        length: i32,
        font: P,
        layout: *const RectF,
        format: P,
        bounding: *mut RectF,
        codepoints: *mut i32,
        lines: *mut i32,
    ) -> i32;
    fn GdipDrawString(g: P, string: *const u16, length: i32, font: P, layout: *const RectF, format: P, brush: P)
    -> i32;
    fn GdipDeleteStringFormat(format: P) -> i32;
}

/// A GDI+ drawing surface over a premultiplied 32-bit ARGB buffer (top-down).
pub struct Surface {
    bitmap: P,
    g: P,
}

impl Surface {
    /// # Safety
    /// `scan0` must point to `w * h * 4` writable bytes that outlive the Surface,
    /// and GDI+ must have been started (startup guard alive).
    pub unsafe fn new(scan0: *mut u8, w: i32, h: i32) -> Option<Surface> {
        let mut bitmap = null_mut();
        if check(unsafe { GdipCreateBitmapFromScan0(w, h, w * 4, 0x000E200B, scan0, &mut bitmap) }).is_err() {
            return None;
        }
        let mut g = null_mut();
        if check(unsafe { GdipGetImageGraphicsContext(bitmap, &mut g) }).is_err() {
            unsafe { GdipDisposeImage(bitmap) };
            return None;
        }
        unsafe {
            GdipSetSmoothingMode(g, 4);
            GdipSetPixelOffsetMode(g, 4);
            GdipSetPageUnit(g, 2);
            GdipSetCompositingMode(g, 0); // SourceOver: blend over existing pixels (glow, fills)
            GdipSetTextRenderingHint(g, 3); // AntiAliasGridFit: grayscale, no colour fringes
        }
        Some(Surface { bitmap, g })
    }

    pub fn clear(&self, argb: u32) {
        unsafe {
            GdipGraphicsClear(self.g, argb);
        }
    }

    fn fill_path(&self, path: P, argb: u32) {
        unsafe {
            let mut brush = null_mut();
            if check(GdipCreateSolidFill(argb, &mut brush)).is_err() {
                return;
            }
            let _ = GdipFillPath(self.g, brush, path);
            GdipDeleteBrush(brush);
        }
    }

    unsafe fn round_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<P> {
        unsafe {
            let mut path = null_mut();
            if check(GdipCreatePath(0, &mut path)).is_err() {
                return None;
            }
            let r = radius.min(w / 2.0).min(h / 2.0);
            let d = 2.0 * r;
            let (right, bottom) = (x + w - d, y + h - d);
            let mut ok = true;
            if d <= 0.0 {
                ok = check(GdipAddPathRectangle(path, x, y, w, h)).is_ok();
            } else {
                for (a, b, ang) in [
                    (x, y, 180.0),
                    (right, y, 270.0),
                    (right, bottom, 0.0),
                    (x, bottom, 90.0),
                ] {
                    if check(GdipAddPathArc(path, a, b, d, d, ang, 90.0)).is_err() {
                        ok = false;
                    }
                }
                if ok {
                    let _ = GdipClosePathFigure(path);
                }
            }
            if ok {
                Some(path)
            } else {
                GdipDeletePath(path);
                None
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fill_round(&self, x: f32, y: f32, w: f32, h: f32, radius: f32, argb: u32) {
        unsafe {
            if let Some(path) = Self::round_path(x, y, w, h, radius) {
                self.fill_path(path, argb);
                GdipDeletePath(path);
            }
        }
    }

    /// A rounded-rectangle outline, antialiased, in premultiplied ARGB.
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_round(&self, x: f32, y: f32, w: f32, h: f32, radius: f32, width: f32, argb: u32) {
        unsafe {
            let Some(path) = Self::round_path(x, y, w, h, radius) else {
                return;
            };
            let mut pen = null_mut();
            if check(GdipCreatePen1(argb, width, 2, &mut pen)).is_ok() {
                let _ = GdipDrawPath(self.g, pen, path);
                GdipDeletePen(pen);
            }
            GdipDeletePath(path);
        }
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, r: f32, argb: u32) {
        unsafe {
            let mut brush = null_mut();
            if check(GdipCreateSolidFill(argb, &mut brush)).is_err() {
                return;
            }
            let _ = GdipFillEllipse(self.g, brush, cx - r, cy - r, 2.0 * r, 2.0 * r);
            GdipDeleteBrush(brush);
        }
    }

    pub fn stroke_circle(&self, cx: f32, cy: f32, r: f32, width: f32, argb: u32) {
        unsafe {
            let mut pen = null_mut();
            if check(GdipCreatePen1(argb, width, 2, &mut pen)).is_err() {
                return;
            }
            let _ = GdipDrawEllipse(self.g, pen, cx - r, cy - r, 2.0 * r, 2.0 * r);
            GdipDeletePen(pen);
        }
    }

    /// Runs `f` with a font + single-line ellipsizing format; frees both afterwards.
    fn with_font<R>(&self, em: f32, bold: bool, align: i32, f: impl FnOnce(P, P) -> R) -> Option<R> {
        unsafe {
            let mut family = null_mut();
            let name: Vec<u16> = "Segoe UI Variable Text\0".encode_utf16().collect();
            if check(GdipCreateFontFamilyFromName(name.as_ptr(), null_mut(), &mut family)).is_err() {
                let fallback: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
                if check(GdipCreateFontFamilyFromName(fallback.as_ptr(), null_mut(), &mut family)).is_err() {
                    return None;
                }
            }
            let mut font = null_mut();
            if check(GdipCreateFont(family, em, if bold { 1 } else { 0 }, 2, &mut font)).is_err() {
                GdipDeleteFontFamily(family);
                return None;
            }
            let mut format = null_mut();
            if check(GdipCreateStringFormat(0, 0, &mut format)).is_err() {
                GdipDeleteFont(font);
                GdipDeleteFontFamily(family);
                return None;
            }
            GdipSetStringFormatAlign(format, align);
            GdipSetStringFormatLineAlign(format, 1);
            GdipSetStringFormatFlags(format, 0x1000); // NoWrap: one line, clipped to the rect
            GdipSetStringFormatTrimming(format, 3); // EllipsisCharacter
            let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(font, format)));
            GdipDeleteStringFormat(format);
            GdipDeleteFont(font);
            GdipDeleteFontFamily(family);
            match out {
                Ok(v) => Some(v),
                Err(p) => std::panic::resume_unwind(p),
            }
        }
    }

    /// `align`: 0 left, 1 centre, 2 right; vertically centred in the layout rect.
    /// Text is one line and gets an ellipsis when wider than `w`.
    #[allow(clippy::too_many_arguments)]
    pub fn text(&self, s: &str, x: f32, y: f32, w: f32, h: f32, em: f32, bold: bool, align: i32, argb: u32) {
        if s.is_empty() {
            return;
        }
        let ws: Vec<u16> = s.encode_utf16().collect();
        self.with_font(em, bold, align, |font, format| unsafe {
            let mut brush = null_mut();
            if check(GdipCreateSolidFill(argb, &mut brush)).is_ok() {
                let rect = RectF { x, y, w, h };
                let _ = GdipDrawString(self.g, ws.as_ptr(), ws.len() as i32, font, &rect, format, brush);
                GdipDeleteBrush(brush);
            }
        });
    }

    /// A round-capped straight stroke, antialiased (for the check mark, etc.).
    pub fn line(&self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, argb: u32) {
        unsafe {
            let mut pen = null_mut();
            if check(GdipCreatePen1(argb, width, 2, &mut pen)).is_ok() {
                GdipSetPenStartCap(pen, 2); // LineCapRound
                GdipSetPenEndCap(pen, 2);
                let _ = GdipDrawLine(self.g, pen, x1, y1, x2, y2);
                GdipDeletePen(pen);
            }
        }
    }

    /// A rotated, antialiased ellipse (the leaf's soft highlight petal).
    /// `angle_deg` is clockwise on screen; negative tilts the right end up.
    /// Built as a fine polygon so it is a single closed figure, independent of
    /// how the path API decides to join curves.
    pub fn petal(&self, cx: f32, cy: f32, rx: f32, ry: f32, angle_deg: f32, argb: u32) {
        let a = angle_deg.to_radians();
        let (sin, cos) = (a.sin(), a.cos());
        const N: usize = 48;
        let mut pts = Vec::with_capacity(N);
        for i in 0..N {
            let t = i as f32 * std::f32::consts::TAU / N as f32;
            let (x, y) = (rx * t.cos(), ry * t.sin());
            pts.push(PointF {
                x: cx + x * cos - y * sin,
                y: cy + x * sin + y * cos,
            });
        }
        unsafe {
            let mut path = null_mut();
            if check(GdipCreatePath(0, &mut path)).is_err() {
                return;
            }
            let _ = GdipAddPathPolygon(path, pts.as_ptr(), N as i32);
            self.fill_path(path, argb);
            GdipDeletePath(path);
        }
    }

    /// The Freefall leaf from the README art: sharp tip up-left, a round lobe at
    /// bottom-right, thick white rim and a tilted highlight. `(cx, cy)` is the
    /// leaf's visual centre; `size` its outer width in pixels (measured on the
    /// 77 px reference leaf, here in a unit box scaled to `size`).
    #[allow(clippy::too_many_arguments)]
    pub fn leaf(&self, cx: f32, cy: f32, size: f32, fill: u32, highlight: u32, outline: u32, outline_w: f32) {
        let s = size;
        let (ox, oy) = (cx - s * 0.5, cy - s * 0.5);
        let px = |u: f32| ox + u * s;
        let py = |v: f32| oy + v * s;
        // Lobe circle (centre + mid-path radius) and the two join angles on it.
        let (lcx, lcy, lr) = (px(0.5844), py(0.5584), 0.3855 * s);
        let t0 = (-25.0_f32).to_radians();
        let a_end = 168.0_f32.to_radians();
        unsafe {
            let mut path = null_mut();
            if check(GdipCreatePath(0, &mut path)).is_err() {
                return;
            }
            // Tip -> top edge (cubic, ending tangent to the arc) -> lobe arc ->
            // left edge -> tip.
            let (tx, ty) = (px(0.012), py(0.012));
            let (ex, ey) = (lcx + lr * t0.cos(), lcy + lr * t0.sin());
            let handle = 0.27 * s;
            // Second control point sits back along the arc's tangent at -25 deg
            // (clockwise tangent = (-sin t0, cos t0)), so the join is smooth.
            let _ = GdipAddPathBezier(
                path,
                tx,
                ty,
                px(0.315),
                py(0.095),
                ex + handle * t0.sin(),
                ey - handle * t0.cos(),
                ex,
                ey,
            );
            let _ = GdipAddPathArc(path, lcx - lr, lcy - lr, 2.0 * lr, 2.0 * lr, -25.0, 193.0);
            let _ = GdipAddPathLine(path, lcx + lr * a_end.cos(), lcy + lr * a_end.sin(), tx, ty);
            let _ = GdipClosePathFigure(path);
            self.fill_path(path, fill);
            if highlight != 0 {
                self.petal(cx - 0.069 * s, cy - 0.065 * s, 0.162 * s, 0.114 * s, -40.0, highlight);
            }
            if outline_w > 0.0 {
                // Dark hairline just outside the white rim grounds the leaf on
                // light wallpapers; then the white rim itself.
                let mut pen = null_mut();
                if check(GdipCreatePen1(0x33000000, outline_w + 1.6, 2, &mut pen)).is_ok() {
                    GdipSetPenLineJoin(pen, 2);
                    let _ = GdipDrawPath(self.g, pen, path);
                    GdipDeletePen(pen);
                }
                let mut pen = null_mut();
                if check(GdipCreatePen1(outline, outline_w, 2, &mut pen)).is_ok() {
                    GdipSetPenLineJoin(pen, 2); // LineJoinRound
                    let _ = GdipDrawPath(self.g, pen, path);
                    GdipDeletePen(pen);
                }
            }
            GdipDeletePath(path);
        }
    }

    /// Advance width in pixels of `s` at `em`, in the same font as `text`.
    pub fn measure(&self, s: &str, em: f32, bold: bool) -> f32 {
        if s.is_empty() {
            return 0.0;
        }
        self.with_font(em, bold, 0, |font, format| unsafe {
            let ws: Vec<u16> = s.encode_utf16().collect();
            let layout = RectF {
                x: 0.0,
                y: 0.0,
                w: 2000.0,
                h: 200.0,
            };
            let mut bound = RectF {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            };
            let _ = GdipMeasureString(
                self.g,
                ws.as_ptr(),
                ws.len() as i32,
                font,
                &layout,
                format,
                &mut bound,
                null_mut(),
                null_mut(),
            );
            bound.w
        })
        .unwrap_or(0.0)
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            GdipDeleteGraphics(self.g);
            GdipDisposeImage(self.bitmap);
        }
    }
}
