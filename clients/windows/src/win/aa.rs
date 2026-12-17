//! Antialiased rounded rectangles and circles for the app's GDI paint DCs,
//! through direct GDI+ flat FFI (no extra crates; links gdiplus.lib).
//!
//! Call `startup()` once before creating windows and keep its guard alive until
//! after the message loop; its Drop calls GdiplusShutdown. Colours are 0xRRGGBB
//! (not Win32 COLORREF); radius is the real corner radius, in pixels.
use std::{ffi::c_void, ptr::null_mut};
use windows::Win32::Graphics::Gdi::HDC;

type P = *mut c_void;
type Status = Result<(), i32>;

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
            check(GdipCreatePen1(argb(rgb), 1.0, PIXEL, &mut ptr))?;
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
    let inset = if border.is_some() { 0.5 } else { 0.0 };
    let (x, y) = (x as f32 + inset, y as f32 + inset);
    let (w, h) = (w as f32 - 2.0 * inset, h as f32 - 2.0 * inset);
    let d = (2.0 * (radius as f32 - inset)).clamp(0.0, w.min(h));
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
    let r = r as f32;
    unsafe {
        paint(dc, fill_rgb, None, |p| {
            check(GdipAddPathEllipse(p, cx as f32 - r, cy as f32 - r, 2.0 * r, 2.0 * r))
        })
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
