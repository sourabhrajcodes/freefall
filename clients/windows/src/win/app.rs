//! The Win32 shell of `freefall-app` (decisions in `crate::app`): the window
//! with the ask field, the notification-area icon, the confirmation pill, the
//! companion, push to talk (WASAPI) and keys in Credential Manager. One worker
//! thread owns the brain session; the window thread only draws and asks.

use std::cell::{Cell, RefCell};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use freefall_client_core::protocol::{BrainEvent, Mode};
use freefall_client_core::safety::ConfirmPolicy;
use freefall_client_core::session::{Client, ClientConfig};
use freefall_client_core::transport::WsTransport;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BeginPaint, BitBlt,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateBitmap, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection,
    CreateFontW, CreatePen, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_GUI_FONT, DIB_RGB_COLORS, DRAW_TEXT_FORMAT,
    DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK,
    DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect, GetMonitorInfoW, GetStockObject,
    GetTextExtentPoint32W, HBRUSH, HDC, HFONT, InvalidateRect, LineTo, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, MoveToEx, NULL_BRUSH, OPAQUE, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, Rectangle, SRCCOPY,
    ScreenToClient, SelectObject, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT, ValidateRect,
};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
    MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, eCapture, eConsole,
};
use windows::Win32::Media::Speech::{ISpVoice, SPF_ASYNC, SPF_IS_NOT_XML, SPF_PURGEBEFORESPEAK, SpVoice};
use windows::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW, CredWriteW,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, EM_REPLACESEL, EM_SETSEL, ODS_SELECTED, ShowScrollBar};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, ReleaseCapture, SetCapture,
    VK_CONTROL, VK_RETURN, VK_SPACE,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::app::{self, Settings, TargetChoice, ToUi, ToWorker};
use crate::win;

/// UI-preview and test switches (FREEFALL_UI_*): debug builds only, so a
/// release/MSI build cannot be told to include Freefall's own windows in
/// captures, fake a disclosure, or start demo tasks.
fn dev_env(name: &str) -> Option<std::ffi::OsString> {
    if cfg!(debug_assertions) {
        std::env::var_os(name)
    } else {
        None
    }
}
use freefall_client_core::privacy::{self, CaptureScope, TargetBinding};

const WM_FLUSH_PAINT: u32 = WM_APP + 4;
const WM_REPAINT_MAIN: u32 = WM_APP + 3;
const WM_WAKE: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const ID_ASK: i32 = 101;
const ID_SEND: i32 = 1; // IDOK: Enter in the ask field sends (IsDialogMessage)
const ID_STOP: i32 = 102;
const ID_STATUS: i32 = 104;
const ID_HISTORY: i32 = 105;
const ID_MODEL: i32 = 106;
const ID_KEY: i32 = 107;
const ID_DRIVE: i32 = 108;
const ID_SAVE: i32 = 109;
const ID_PRIVATE: i32 = 110;
const ID_SPEAK: i32 = 111;
const ID_NOW: i32 = 201;
const ID_CANCEL: i32 = 202;
const ID_QUIT: usize = 301;
const ID_OPEN: usize = 302;
const ID_TRAY_SETTINGS: usize = 303;
const ID_TRAY_STARTUP: usize = 304;
const TIMER_TALK: usize = 1;
const TIMER_COUNTDOWN: usize = 2;
const HOTKEY_TALK: i32 = 1;
const KEY: COLORREF = COLORREF(0x00FF00FF); // magenta: transparent in the companion
const ID_MODE_BASE: i32 = 121; // mode chips: 121..124
const ID_SPEECH: i32 = 134;
const ID_SPEECH_KEY: i32 = 135;
const ID_CHATGPT: i32 = 133;
const ID_GEAR: i32 = 131; // settings sheet toggle (top right)
const ID_HINT: i32 = 132; // placeholder over the empty ask field
const ID_TEST_TASK: i32 = 136; // settings sheet: test the task provider
const ID_TEST_VOICE: i32 = 137; // settings sheet: test the speech provider

// ------------------------------------------------------------------ the look
// The README's light macOS popover: white surface, soft gray fields and cards,
// one orange accent (#FF6B3D). Values are physical pixels (the window is per
// monitor DPI aware; 440 px here is about the README's 368 pt popover).
const C_BG: COLORREF = COLORREF(0x00FFFFFF); // #FFFFFF
const C_CARD: COLORREF = COLORREF(0x00F5F3F2); // #F2F3F5 (sunken card and track)
const C_FIELD: COLORREF = COLORREF(0x00F5F3F2); // #F2F3F5
const C_HIST: COLORREF = COLORREF(0x00F5F3F2); // #F2F3F5
const C_TRACK: COLORREF = COLORREF(0x00F5F3F2); // #F2F3F5
const C_BORDER: COLORREF = COLORREF(0x00E4E1E0); // #E0E1E4 control outline (pill, keycap, Stop)
const C_FIELD_BORDER: COLORREF = COLORREF(0x00EAE8E7); // #E7E8EA ask field outline
const C_HAIR: COLORREF = COLORREF(0x00D2D1D1); // #D1D1D2 divider
const C_CONNECTOR: COLORREF = COLORREF(0x00D2D0CF); // #CFD0D2 step connector
const C_HOVER: COLORREF = COLORREF(0x00F5F3F2); // #F2F3F5
const C_PRESS: COLORREF = COLORREF(0x00E6E3E3); // #E3E3E6
const C_SEL: COLORREF = COLORREF(0x00FFFFFF); // white
const C_TEXT: COLORREF = COLORREF(0x001C1715); // #15171C
const C_SUB: COLORREF = COLORREF(0x006B605B); // #5B606B secondary body text
const C_CHIP: COLORREF = COLORREF(0x001C1715); // #15171C unselected mode labels
const C_MUTED: COLORREF = COLORREF(0x009B918D); // #8D919B captions, timings, todo
const C_HINT: COLORREF = COLORREF(0x007B7A7A); // #7A7A7B ask placeholder
const C_ACCENT: COLORREF = COLORREF(0x00436CED); // #ED6C43
const C_ACCENT_HI: COLORREF = COLORREF(0x005C85EF); // #EF855C leaf highlight
const C_ACCENT_HOVER: COLORREF = COLORREF(0x00385FD9); // #D95F38 pressed Send
const C_HIST_TEXT: COLORREF = COLORREF(0x001C1715); // #15171C
const C_WHITE: COLORREF = COLORREF(0x00FFFFFF);
const C_GREEN: COLORREF = COLORREF(0x0071A91F); // #1FA971
const C_AMBER: COLORREF = COLORREF(0x003AA9E7); // #E7A93A
const C_RED: COLORREF = COLORREF(0x005D46D1); // #D1465D
const C_PEACH: COLORREF = COLORREF(0x00E0E3F1); // #F1E3E0 done glyph fill
const C_RED_SOFT: COLORREF = COLORREF(0x00E0DBED); // #EDDBE0 failed glyph fill (14% red on card)
const C_TRACK_OFF: COLORREF = COLORREF(0x00D6D3D1); // #D1D3D6
const TIMER_STATE: usize = 3;
const TIMER_CARD: usize = 4;
const TIMER_FRONT: usize = 5;

const TXT_L: u32 = DT_LEFT.0 | DT_SINGLELINE.0 | DT_VCENTER.0 | DT_END_ELLIPSIS.0 | DT_NOPREFIX.0;
const TXT_C: u32 = TXT_L | DT_CENTER.0;
const TXT_R: u32 = TXT_L | DT_RIGHT.0;
const TXT_WRAP: u32 = DT_LEFT.0 | DT_NOPREFIX.0 | DT_WORDBREAK.0;

#[derive(Clone, Copy)]
struct Fonts {
    /// App name: Display 16 / 700.
    title: HFONT,
    /// Card title and the active/waiting step: Text 16 / 600.
    heading: HFONT,
    /// Ask field, step and note body: Text 16 / 400.
    body: HFONT,
    /// Secondary text: Text 15 / 400.
    small: HFONT,
    /// Button and selected-segment labels: Text 15 / 600.
    label: HFONT,
    /// Header status: Text 13 / 500.
    status: HFONT,
    /// Section header "Now": Text 13 / 600.
    caption: HFONT,
    /// Small captions: Text 13 / 400.
    tiny: HFONT,
    button: HFONT,
    /// Timings, keycap and elapsed time: Consolas 14 / 400.
    mono: HFONT,
    history: HFONT,
}

impl Fonts {
    fn new() -> Fonts {
        let mk = |size: i32, weight: i32, face: &str| -> HFONT {
            let name = wide(face);
            let height = (size as f32 * ui_scale()).round().max(1.0) as i32;
            // SAFETY: a GDI font made from a static face name; kept for the process.
            unsafe {
                CreateFontW(
                    -height,
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    0,
                    PCWSTR(name.as_ptr()),
                )
            }
        };
        let text = "Segoe UI Variable Text";
        Fonts {
            title: mk(16, 700, "Segoe UI Variable Display"),
            heading: mk(16, 600, text),
            body: mk(16, 400, text),
            small: mk(15, 400, text),
            label: mk(15, 600, text),
            status: mk(13, 500, text),
            caption: mk(13, 600, text),
            tiny: mk(13, 400, text),
            button: mk(15, 600, text),
            mono: mk(14, 400, "Consolas"),
            history: mk(15, 400, text),
        }
    }
}

/// COLORREF (0x00BBGGRR) to 0xAARRGGBB for the GDI+ alpha helpers.
fn argb(c: COLORREF, alpha: u8) -> u32 {
    ((alpha as u32) << 24) | rgb(c)
}

/// Design-pixel → physical-pixel factor from the startup DPI (1.0 at 125 %).
fn ui_scale() -> f32 {
    win::aa::ui_scale()
}

/// One design pixel value in physical pixels.
fn px(v: i32) -> i32 {
    (v as f32 * ui_scale()).round() as i32
}

/// A design-pixel rect in physical pixels.
fn scaled_rect(r: [i32; 4]) -> [i32; 4] {
    let s = ui_scale();
    [
        (r[0] as f32 * s).round() as i32,
        (r[1] as f32 * s).round() as i32,
        (r[2] as f32 * s).round() as i32,
        (r[3] as f32 * s).round() as i32,
    ]
}

/// Brushes that must outlive a WM_CTLCOLOR* message, made once.
struct Pal {
    bg: HBRUSH,
    field: HBRUSH,
    hist: HBRUSH,
}

thread_local! {
    static PAL: Pal = Pal {
        // SAFETY: solid brushes made once on the UI thread and kept for the process.
        bg: unsafe { CreateSolidBrush(C_BG) },
        field: unsafe { CreateSolidBrush(C_FIELD) },
        hist: unsafe { CreateSolidBrush(C_HIST) },
    };
}

/// COLORREF (0x00BBGGRR) to 0xRRGGBB for GDI+ and DWM.
fn rgb(c: COLORREF) -> u32 {
    ((c.0 & 0xFF) << 16) | (c.0 & 0xFF00) | ((c.0 >> 16) & 0xFF)
}

/// Filled rounded rectangle in `r = [x, y, w, h]`, antialiased through GDI+.
fn rr(dc: HDC, r: [i32; 4], radius: i32, fill: COLORREF, border: Option<COLORREF>) {
    // SAFETY: our own paint DC and the GDI+ guard started in run_inner.
    let _ = unsafe { win::aa::rr_aa(dc, r[0], r[1], r[2], r[3], radius, rgb(fill), border.map(rgb)) };
}

/// One line of text, vertically centred, in `r = [x, y, w, h]`.
fn text(dc: HDC, s: &str, r: [i32; 4], color: COLORREF, font: HFONT, flags: u32) {
    if s.is_empty() {
        return; // DrawTextW with a zero-length slice would pass a dangling pointer
    }
    let r = scaled_rect(r);
    // SAFETY: our own paint DC; the font is owned by Fonts and only selected here.
    unsafe {
        let mut rc = RECT {
            left: r[0],
            top: r[1],
            right: r[0] + r[2],
            bottom: r[1] + r[3],
        };
        let mut w: Vec<u16> = s.encode_utf16().collect();
        let prev = SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, color);
        let _ = DrawTextW(dc, &mut w, &mut rc, DRAW_TEXT_FORMAT(flags));
        SelectObject(dc, prev);
    }
}

fn hwnd_text(h: HWND) -> String {
    // SAFETY: the buffer holds len + 1 u16s; the control is our own child.
    unsafe {
        let len = GetWindowTextLengthW(h).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let n = GetWindowTextW(h, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}

/// The window thread's state (Win32 window procedures are free functions).
/// What the window knows about the selected task provider's readiness.
#[derive(Clone)]
struct Readiness {
    label: String,
    hint: String,
    color: COLORREF,
}

/// What an in-window consent prompt will do when allowed.
enum ConsentAction {
    SendTask(String),
    SendVoice(Vec<u8>, Option<[f64; 2]>),
    SaveDrive,
}

/// Informed consent drawn inside the popover instead of a modal MessageBox:
/// the window stays responsive and the prompt can never be lost behind it.
struct ConsentPrompt {
    title: String,
    text: String,
    action: ConsentAction,
}

struct Ui {
    main: HWND,
    overlay: HWND,
    /// Guide ink, a click-through window over the whole virtual screen.
    ink: HWND,
    inks: Vec<app::Ink>,
    confirm: HWND,
    worker: Sender<ToWorker>,
    from_worker: Receiver<ToUi>,
    settings: Settings,
    talking: Option<Arc<AtomicBool>>,
    mic_mouse: bool,
    recording_id: u64,
    released: Option<Option<[f64; 2]>>,
    /// The last window in front that was not Freefall's.
    front: Option<isize>,
    /// Text to speak, or None to stop speaking.
    voice: Sender<Option<String>>,
    post: Arc<dyn Fn(ToUi) + Send + Sync>,
    session_consent: Option<String>,
    checking_chatgpt: bool,
    /// Last ChatGPT probe result (`None` before the first check).
    chatgpt_state: Option<i32>,
    testing_task: bool,
    testing_voice: bool,
    /// An in-window consent prompt (provider disclosure or Drive mode).
    consent: Option<ConsentPrompt>,
    /// Readiness of the saved task model (shown in the Now row and empty card).
    ready: Readiness,
    /// "OpenCode Go · deepseek-v4.1-flash" style label for the saved model.
    model_summary: String,
    /// Read from `~/.config/freefall/config.toml` for openai-compatible labels.
    compat_label: String,
    /// Whether a Python brain interpreter could be found at startup.
    python_ok: bool,
    /// Whether the worker currently holds a brain session.
    brain_connected: bool,
    /// Set immediately by Stop, checked inside brain startup so Stop never waits
    /// for a slow model or a 30 s brain start.
    stop_requested: Arc<AtomicBool>,
    /// A transient header status (Stopped, Mic error) reverts after this.
    status_until: Option<Instant>,
    /// Save button shows "Saved ✓" until this instant.
    save_flash_until: Option<Instant>,
    stopping: bool,
    pending: Option<(Sender<bool>, Instant, String)>,
    point: Option<([f64; 2], String)>,
    fonts: Fonts,
    talk_keys: String,
    /// Owner-drawn switches keep their state here (BS_OWNERDRAW does not store BM_SETCHECK).
    drive_checked: bool,
    speak_checked: bool,
    /// True while the companion pill shows "Listening…" / "Transcribing…" for push to talk.
    talk_overlay: bool,
    /// While the released recording waits for its transcript, worker status
    /// chatter (Starting the brain, Connected, Listening) must not hide the
    /// "Transcribing" companion; expires so a lost reply cannot stick.
    talk_until: Option<Instant>,
    /// A released recording was handed to the worker and its transcript has not
    /// come back yet: block a new hold even though `released` was taken.
    awaiting_transcript: bool,
    /// The settings sheet behind the gear is open (window taller).
    settings_open: bool,
    /// Companion state bubble: (state, label, hide at). Drawn by the overlay window.
    companion: Option<(String, String, Option<Instant>)>,
    /// The "Now" task card: title, elapsed time, steps and notes.
    card: app::CardModel,
    /// Whether the task card's 200 ms timer is running.
    card_ticking: bool,
    /// Whether the Stop pill was last painted in its active (red) style.
    /// The pill itself is always visible.
    stop_shown: bool,
}

thread_local! {
    static REPAINT_PENDING: Cell<bool> = const { Cell::new(false) };
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    /// Fonts and the pending confirmation, readable from WM_PAINT even while Ui is borrowed.
    static FONTS: RefCell<Option<Fonts>> = const { RefCell::new(None) };
    static CONFIRM: RefCell<Option<(String, Instant)>> = const { RefCell::new(None) };
    /// Where the glass confirmation pill currently sits (screen pixels).
    static CONFIRM_POS: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
    /// The popover has been placed at its first-show spot; later opens keep its position.
    static MAIN_PLACED: Cell<bool> = const { Cell::new(false) };
    /// The window that was in front when the confirmation pill appeared; focus
    /// is restored to it after Now/Cancel so the next key command reaches the
    /// app the task is driving, not Freefall.
    static CONFIRM_PREV: Cell<isize> = const { Cell::new(0) };
    /// Where the pointer was when the pill appeared. Clicking Now/Cancel moves
    /// it onto the pill, and it is put back afterwards: Blender routes keys to
    /// the editor under the pointer, and without this each pill also walked
    /// the next one toward the screen corner whenever the agent confirmed.
    static CONFIRM_POINTER: Cell<Option<(i32, i32)>> = const { Cell::new(None) };
    /// Which pill button (if any) a mouse-down pressed on the confirmation
    /// window; answered on the matching mouse-up, never mid-click.
    static CONFIRM_PRESS: Cell<i32> = const { Cell::new(0) };
}

/// The window state, unless a handler up the stack has it: setting a
/// control's text or a message box re-enters the window procedure, and those
/// nested notifications are skipped (worker messages wait in the channel).
fn with_ui<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    UI.with(|u| {
        let mut state = u.try_borrow_mut().ok()?;
        let ui = state.as_mut()?;
        let result = f(ui);
        // Coalesce skipped draws until the outer handler returns, even if a
        // modal dialog runs its own message loop while the UI is borrowed.
        if REPAINT_PENDING.with(|pending| pending.replace(false)) {
            // SAFETY: queue a pointer-free message for our own window.
            unsafe {
                let _ = PostMessageW(Some(ui.main), WM_REPAINT_MAIN, WPARAM(0), LPARAM(0));
            }
        }
        Some(result)
    })
}

fn settings_path() -> Option<PathBuf> {
    Some(
        PathBuf::from(std::env::var_os("APPDATA")?)
            .join("Freefall")
            .join("app.txt"),
    )
}

fn load_settings() -> Settings {
    settings_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| Settings::parse(&t))
        .unwrap_or_default()
}

fn save_settings(s: &Settings) {
    if let Some(p) = settings_path() {
        let _ = p.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(p, s.format());
    }
}

/// Label for an `openai-compatible:` endpoint from the user's config.toml,
/// e.g. "OpenCode Go" when it points at OpenCode's Go endpoint. Falls back to
/// a generic label when the config cannot be read; never fails startup.
fn compat_config_label() -> String {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    let Some(home) = home else {
        return "OpenAI-compatible".into();
    };
    let path = PathBuf::from(home).join(".config").join("freefall").join("config.toml");
    let Ok(text) = std::fs::read_to_string(path) else {
        return "OpenAI-compatible".into();
    };
    let mut in_base_urls = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_base_urls = line == "[base_urls]";
            continue;
        }
        if in_base_urls
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "openai-compatible"
        {
            let url = value.trim().trim_matches('"').trim_matches('\'');
            return app::compat_server_label(url).into();
        }
    }
    "OpenAI-compatible".into()
}

/// Whether a Python brain interpreter can be found from this executable.
fn python_available() -> bool {
    std::env::current_exe()
        .is_ok_and(|exe| app::brain_python(&exe, &|k| std::env::var(k).ok(), &|p| p.exists()).is_some())
}

/// A build-ready probe command for a Python module of the brain: resolves the
/// right interpreter, and for a source checkout sets PYTHONPATH to *this*
/// checkout and runs from its root so a stale editable install or a direct
/// launch without Start-Freefall.cmd cannot break the probe.
fn probe_command(module: &str, extra: &[&str]) -> Result<Command, i32> {
    let exe = std::env::current_exe().map_err(|_| 7)?;
    let (python, isolated) = app::brain_python(&exe, &|k| std::env::var(k).ok(), &|p| p.exists()).ok_or(7)?;
    let mut cmd = Command::new(&python);
    if isolated {
        cmd.args(["-I", "-B"]);
    } else {
        cmd.args(["-P", "-B"]);
    }
    cmd.arg("-m").arg(module).args(extra);
    if !isolated {
        if let Some(root) = app::source_root(&exe, &|p| p.exists()) {
            cmd.current_dir(&root);
            cmd.env("PYTHONPATH", root.join("src"));
            cmd.env("PYTHONSAFEPATH", "1");
        } else if let Ok(paths) = std::env::var("PYTHONPATH") {
            cmd.env("PYTHONPATH", paths);
        }
    }
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
    Ok(cmd)
}

/// Exit code of a Python probe, with missing-module failures reported as 7
/// (environment problem) instead of the probe's generic 1.
fn classify_probe_exit(out: &std::process::Output) -> i32 {
    let code = out.status.code().unwrap_or(1);
    if code == 1 {
        let err = String::from_utf8_lossy(&out.stderr).to_lowercase();
        if err.contains("modulenotfounderror") || err.contains("no module named") {
            return 7;
        }
    }
    code
}

/// Run a probe command and return `(code, last non-empty stdout line)`.
fn run_probe(module: &str, extra: &[&str], envs: &[(String, String)]) -> (i32, String) {
    let mut cmd = match probe_command(module, extra) {
        Ok(c) => c,
        Err(code) => return (code, String::new()),
    };
    for (k, v) in envs {
        cmd.env(k, v);
    }
    match cmd.output() {
        Ok(out) => {
            let code = classify_probe_exit(&out);
            let message = String::from_utf8_lossy(&out.stdout)
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .trim()
                .chars()
                .take(200)
                .collect();
            (code, message)
        }
        Err(_) => (8, String::new()),
    }
}

/// What the selected task model needs, in one short label and hint.
fn readiness_for(model: &str, state: Option<i32>, checking: bool, python_ok: bool) -> Readiness {
    let model = model.trim();
    let vendor = model.split(':').next().unwrap_or_default();
    if matches!(vendor, "chatgpt" | "codex") {
        if checking {
            return Readiness {
                label: "Checking ChatGPT…".into(),
                hint: "Verifying Codex sign-in".into(),
                color: C_AMBER,
            };
        }
        let (label, hint, color) = match state {
            Some(0) => ("ChatGPT connected", "Codex sign-in ready", C_GREEN),
            Some(2) => (
                "Codex not installed",
                "Install OpenAI Codex from Microsoft Store",
                C_RED,
            ),
            Some(3) => (
                "ChatGPT sign-in needed",
                "Open Settings and click Sign in ChatGPT",
                C_AMBER,
            ),
            Some(4) => ("ChatGPT model not listed", "Account lacks the required model", C_AMBER),
            Some(5) | Some(6) => ("ChatGPT sign-in failed", "Open Settings and try Connect ChatGPT", C_RED),
            Some(7) | Some(8) => ("Python not found", "Launch with Start-Freefall.cmd", C_RED),
            Some(_) => ("ChatGPT check failed", "Click Retry ChatGPT in Settings", C_AMBER),
            None => ("ChatGPT not checked", "Open Settings to connect ChatGPT", C_MUTED),
        };
        return Readiness {
            label: label.into(),
            hint: hint.into(),
            color,
        };
    }
    if model.is_empty() || model == app::DEMO_MODEL {
        return Readiness {
            label: "Demo · offline".into(),
            hint: "Plans only; no key needed".into(),
            color: C_MUTED,
        };
    }
    if !python_ok {
        return Readiness {
            label: "Python not found".into(),
            hint: "Launch Start-Freefall.cmd or set FREEFALL_PYTHON".into(),
            color: C_RED,
        };
    }
    match app::key_env(model) {
        None => Readiness {
            label: "Ready · no key".into(),
            hint: "Runs on this computer".into(),
            color: C_GREEN,
        },
        Some(env) => {
            if key_present(env) {
                Readiness {
                    label: "API key saved".into(),
                    hint: env.to_string(),
                    color: C_GREEN,
                }
            } else {
                Readiness {
                    label: "No API key".into(),
                    hint: "Open Settings to add one".into(),
                    color: C_AMBER,
                }
            }
        }
    }
}

fn refresh_readiness(ui: &mut Ui) {
    let ready = readiness_for(&ui.settings.model, ui.chatgpt_state, ui.checking_chatgpt, ui.python_ok);
    let summary = app::model_label(&ui.settings.model, &ui.compat_label);
    let changed = ready.label != ui.ready.label
        || ready.hint != ui.ready.hint
        || ready.color != ui.ready.color
        || summary != ui.model_summary;
    ui.ready = ready;
    ui.model_summary = summary;
    if changed {
        // SAFETY: our own window.
        unsafe {
            let _ = InvalidateRect(Some(ui.main), None, false);
        }
    }
}

fn dot_color(color: COLORREF) -> COLORREF {
    if color == C_GREEN {
        C_GREEN
    } else if color == C_AMBER {
        C_AMBER
    } else if color == C_RED {
        C_RED
    } else {
        C_MUTED
    }
}

// ------------------------------------------------------------ Credential Manager

fn credential_target(env: &str) -> HSTRING {
    HSTRING::from(format!("{}{env}", app::CREDENTIAL_PREFIX))
}

/// A saved key, read only to hand it to the brain this app starts.
pub fn read_key(env: &str) -> Option<String> {
    let target = credential_target(env);
    let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: valid target string; the credential is freed with CredFree on every path.
    unsafe {
        CredReadW(&target, CRED_TYPE_GENERIC, None, &mut cred).ok()?;
        if cred.is_null() {
            return None;
        }
        // Free the Win32 credential however this function leaves.
        struct CredGuard(*mut CREDENTIALW);
        impl Drop for CredGuard {
            fn drop(&mut self) {
                // SAFETY: the pointer came from a successful CredReadW and is freed once.
                unsafe { CredFree(self.0 as *const _) };
            }
        }
        let _guard = CredGuard(cred);
        // `as_ref` is the null-checked way to borrow the out pointer CredReadW filled.
        let c = cred.as_ref()?;
        if c.CredentialBlob.is_null() || c.CredentialBlobSize == 0 {
            return None;
        }
        let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
        String::from_utf8(bytes.to_vec()).ok()
    }
}

fn write_key(env: &str, key: &str) -> Result<(), String> {
    let target = credential_target(env);
    let mut blob = key.as_bytes().to_vec();
    let cred = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: windows::core::PWSTR(target.as_ptr() as *mut u16),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    // SAFETY: every pointer in `cred` outlives the call.
    unsafe { CredWriteW(&cred, 0) }.map_err(|e| format!("Credential Manager: {e}"))
}

/// A key saved in Credential Manager or already present in this process's
/// environment (the brain inherits it either way).
fn key_present(env: &str) -> bool {
    read_key(env).is_some() || std::env::var_os(env).is_some()
}

// ------------------------------------------------------------------- the brain

fn brain_up() -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], app::BRAIN_PORT));
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

/// A brain this app started, in a job that ends its whole process tree when
/// dropped or when the app exits for any reason (a venv's python.exe is a
/// launcher that starts the real interpreter as a child).
struct Brain {
    token: freefall_client_core::owner::OwnerToken,
    child: Child,
    job: HANDLE,
}

impl Brain {
    fn exited(&mut self) -> bool {
        self.child.try_wait().map(|s| s.is_some()).unwrap_or(true)
    }
}

impl Drop for Brain {
    fn drop(&mut self) {
        // SAFETY: our own job handle, closed once: KILL_ON_JOB_CLOSE ends the tree.
        unsafe {
            let _ = CloseHandle(self.job);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn kill_on_close_job() -> Result<HANDLE, String> {
    // SAFETY: a new unnamed job; the limit struct is sized for the call.
    unsafe {
        let job = CreateJobObjectW(None, None).map_err(|e| format!("brain job: {e}"))?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if let Err(e) = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &limits as *const _ as *const std::ffi::c_void,
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) {
            let _ = CloseHandle(job);
            return Err(format!("brain job: {e}"));
        }
        Ok(job)
    }
}

/// Start a brain unless one is already listening on the loopback port. A brain
/// the user (or another Freefall) started is used as is and not killed on exit.
/// Returns an empty error when Stop interrupted the start; callers must not
/// show that as a failure.
fn ensure_brain(settings: &Settings, ui: &dyn Fn(ToUi), stop: &AtomicBool) -> Result<Option<Brain>, String> {
    if stop.load(Ordering::Relaxed) {
        return Err(String::new());
    }
    if brain_up() {
        return Ok(None);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let (python, args) = app::brain_launch(&exe, &settings.model, &|k| std::env::var(k).ok(), &|p| p.exists()).ok_or(
        "No brain Python found. Launch Freefall with Start-Freefall.cmd, install the MSI, or set FREEFALL_PYTHON.",
    )?;
    ui(ToUi::Status("Starting the brain".into()));
    let mut cmd = Command::new(python);
    let token = freefall_client_core::owner::new_token()?;
    cmd.args(args).args(["--stt", settings.speech_model()]);
    cmd.env("FREEFALL_EXPLICIT_SPEECH", "1");
    cmd.env("FREEFALL_STT_EARLY", "off"); // audio arrives as one completed utterance
    // A source checkout must run *this* checkout's brain even when the app was
    // started directly (no Start-Freefall.cmd), not an older editable install.
    let installed = exe
        .parent()
        .and_then(std::path::Path::parent)
        .map(|p| p.join("brain").join("python").join("python.exe"));
    if !installed.is_some_and(|p| p.exists())
        && let Some(root) = app::source_root(&exe, &|p| p.exists())
    {
        cmd.current_dir(&root);
        cmd.env("PYTHONPATH", root.join("src"));
        cmd.env("PYTHONSAFEPATH", "1");
    }
    // Do not hand the brain API keys of providers the user did not select:
    // only the task and speech key env vars (plus other non-secret config)
    // are inherited; the selected keys come from Credential Manager below.
    let mut selected_envs: Vec<String> = Vec::new();
    if let Some(env) = app::speech_key(settings.speech_model()) {
        selected_envs.push(env);
    }
    if let Some(env) = app::key_env(&settings.model) {
        selected_envs.push(env.to_string());
    }
    for (k, _) in std::env::vars_os() {
        let name = k.to_string_lossy();
        // Windows env names are case-insensitive: a lowercase *_api_key must
        // be stripped too, and a selected key kept whatever its case.
        let upper = name.to_ascii_uppercase();
        let secret_like = ["_API_KEY", "_TOKEN", "_SECRET", "_PASSWORD"]
            .iter()
            .any(|suffix| upper.ends_with(suffix));
        if secret_like && !selected_envs.iter().any(|e| e.eq_ignore_ascii_case(&name)) {
            cmd.env_remove(&k);
        }
    }
    // Set the fresh owner token after the cleanup so an inherited
    // FREEFALL_OWNER_TOKEN can never remove it again.
    cmd.env("FREEFALL_OWNER_TOKEN", token.as_str());
    if let Some(env) = app::speech_key(settings.speech_model())
        && let Some(key) = read_key(&env)
    {
        cmd.env(env, key);
    }
    if let Some(env) = app::key_env(&settings.model)
        && let Some(key) = read_key(env)
    {
        cmd.env(env, key);
    }
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let job = kill_on_close_job()?;
    let child = match cmd.creation_flags(CREATE_NO_WINDOW).spawn() {
        Ok(c) => c,
        Err(e) => {
            // SAFETY: our own job, unused.
            unsafe {
                let _ = CloseHandle(job);
            }
            return Err(format!("brain: {e}"));
        }
    };
    let mut brain = Brain { child, job, token };
    use std::os::windows::io::AsRawHandle;
    // SAFETY: the child's process handle, alive while `brain.child` is. The
    // launcher's own children start after this and join the job too.
    unsafe { AssignProcessToJobObject(job, HANDLE(brain.child.as_raw_handle())) }
        .map_err(|e| format!("brain job: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if stop.load(Ordering::Relaxed) {
            // Dropping `brain` closes its job and ends the whole process tree.
            return Err(String::new());
        }
        if brain_up() {
            return Ok(Some(brain));
        }
        if let Ok(Some(status)) = brain.child.try_wait() {
            return Err(format!("The brain stopped at start ({status}). Run freefall doctor."));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err("The brain did not start within 30 s.".into())
}

// ------------------------------------------------------------------ the worker

/// The app a session works in (see `app::choose_target`), bound by pid and
/// start time like `--private`.
fn resolve_target(s: &Settings, front: Option<isize>) -> Result<Option<(TargetBinding, String)>, String> {
    match app::choose_target(s, front) {
        TargetChoice::None => Ok(None),
        TargetChoice::Named(name) => Ok(Some((win::find_target(&name)?, name))),
        TargetChoice::Front(h) => {
            let (pid, _) = win::probe::owner_of(win::probe::hwnd(h));
            let start_time = win::probe::start_time(pid).ok_or("The app you were using has closed.")?;
            let name = win::probe::image_path(pid)
                .map(|p| app::app_name(&p))
                .unwrap_or_default();
            Ok(Some((TargetBinding { pid, start_time }, name)))
        }
        TargetChoice::Missing => Err("Background works in the app you are using: click that app, then ask \
             again with Ctrl+Space, or set an app for Private mode."
            .into()),
    }
}

/// Reported to the brain as `frames_held` while Windows owns the input desktop.
const SECURE_DESKTOP_HELD: &str =
    "Windows is asking for permission (UAC) or showing the sign-in screen; answer it there and Freefall continues";
/// Shown once in the card while that prompt is up.
const SECURE_DESKTOP_NOTE: &str = "Windows is asking for permission (UAC) or showing the sign-in screen. Answer it there; Freefall will continue after.";

/// Owns the session: connects on the first ask, runs tasks, sends frames
/// while a task runs, and forwards what the window shows.
fn worker(
    rx: Receiver<ToWorker>,
    ui: impl Fn(ToUi) + Clone + 'static,
    mut settings: Settings,
    stop_requested: Arc<AtomicBool>,
) {
    if let Err(e) = win::init() {
        return ui(ToUi::Line(e));
    }
    let monitor = match win::monitor::Monitor::start() {
        Ok(m) => std::rc::Rc::new(m),
        Err(e) => {
            return ui(ToUi::Line(format!(
                "Esc twice is not available ({e}), so nothing runs."
            )));
        }
    };
    let mut brain: Option<Brain> = None;
    let mut client: Option<Client<WsTransport>> = None;
    let mut active = false;
    // The brain has actually begun the queued request (a non-terminal task
    // update or a Thinking/Working label). A fresh session emits `Listening`
    // before it reads the request, which must not end the pre-created card.
    let mut task_started = false;
    // The window in front when the person last asked, and the app the session works in.
    let mut front: Option<isize> = None;
    let mut bound: Option<TargetBinding> = None;
    let mut last_frame = Instant::now();
    // While Windows owns the input desktop (UAC / sign-in), frames are held:
    // the brain waits instead of acting on a stale screenshot.
    let mut frames_held = false;
    let mut last_capture_err: Option<String> = None;
    let connect = |settings: &Settings,
                   brain: &mut Option<Brain>,
                   target: Option<&(TargetBinding, String)>|
     -> Result<Client<WsTransport>, String> {
        if stop_requested.load(Ordering::Relaxed) {
            return Err(String::new());
        }
        if brain.as_mut().is_none_or(Brain::exited) {
            *brain = ensure_brain(settings, &ui, &stop_requested)?;
        }
        if stop_requested.load(Ordering::Relaxed) {
            return Err(String::new());
        }
        // Demo is a fixed script: it never acts (Dry-run or Guide), as on macOS.
        let mode = app::effective_mode(settings.mode, &settings.model, settings.drive_allowed);
        let mut cfg = ClientConfig::new(crate::CLIENT_NAME);
        cfg.mode = mode;
        cfg.drive_consent = settings.drive_allowed && mode == Mode::Drive;
        cfg.confirm = ConfirmPolicy::Ask;
        let t = WsTransport::connect(app::BRAIN_URL, Duration::from_secs(5))?;
        let backends = win::backends(target.map(|(b, _)| *b), mode == Mode::Background)?;
        if let Some((binding, name)) = target {
            let displays = backends.capture.displays();
            let display = match displays.as_slice() {
                [only] => only.id,
                _ => privacy::private_display(*binding, &displays, &backends.capture.windows()).unwrap_or(1),
            };
            cfg.scope = CaptureScope::Private {
                display,
                binding: *binding,
                name: name.clone(),
            };
        }
        let mut c = Client::new(cfg, t, backends);
        let m = monitor.clone();
        c.set_user_monitor(Box::new(move || m.drain()));
        let ask = ui.clone();
        c.set_confirm_asker(Box::new(move |r| {
            let (tx, answer) = mpsc::channel();
            let seconds = app::confirm_wait(r.countdown_s, app::COUNTDOWN_S);
            let until = Instant::now() + Duration::from_secs_f64(seconds);
            ask(ToUi::Confirm {
                summary: r.summary.clone(),
                until,
                reply: tx,
                cmd_id: r.cmd_id.clone(),
            });
            answer
                .recv_timeout(until.saturating_duration_since(Instant::now()))
                .unwrap_or(false)
        }));
        let show = ui.clone();
        c.set_command_observer(Box::new(move |cmd, at, mapping| {
            match mapping.and_then(|m| app::ink(&cmd.line, &m)) {
                Some(ink) => show(ToUi::Ink(ink)),
                None => show(ToUi::Point(at, cmd.line.clone())),
            }
        }));
        let show_step = ui.clone();
        c.set_step_observer(Box::new(move |ev| show_step(ToUi::Step(ev))));
        let created = c.start_with_owner(Duration::from_secs(10), brain.as_ref().map(|b| &b.token))?;
        if stop_requested.load(Ordering::Relaxed) {
            c.release_input();
            return Err(String::new());
        }
        ui(ToUi::Connected(true));
        ui(ToUi::Status(match target {
            Some((_, name)) => format!("Connected to {}; sharing and reading only {name}", created.brain),
            None => format!("Connected to {}; sharing the full screen", created.brain),
        }));
        Ok(c)
    };
    loop {
        if client.is_none() {
            frames_held = false;
            last_capture_err = None;
        }
        let msg = match client {
            Some(_) => rx.try_recv().ok(),
            None => match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => break,
            },
        };
        // (Re)connect when there is no session or it works in another app.
        // False when the connection failed or Stop interrupted startup; the
        // caller ends the card with Idle in that case.
        let mut start = |client: &mut Option<Client<WsTransport>>,
                         brain: &mut Option<Brain>,
                         bound: &mut Option<TargetBinding>|
         -> bool {
            if stop_requested.load(Ordering::Relaxed) {
                return false;
            }
            let target = match resolve_target(&settings, front) {
                Ok(t) => t,
                Err(e) => {
                    if let Some(mut old) = client.take() {
                        old.release_input();
                        ui(ToUi::Connected(false));
                    }
                    if !stop_requested.load(Ordering::Relaxed) {
                        ui(ToUi::Line(e));
                    }
                    return false;
                }
            };
            if client.is_some() && *bound != target.as_ref().map(|(b, _)| *b) {
                if let Some(mut old) = client.take() {
                    old.release_input();
                }
                frames_held = false;
                last_capture_err = None;
                ui(ToUi::Connected(false));
            }
            if client.is_none() {
                match connect(&settings, brain, target.as_ref()) {
                    Ok(c) => {
                        *client = Some(c);
                        *bound = target.map(|(b, _)| b);
                    }
                    Err(e) => {
                        if !e.is_empty() {
                            ui(ToUi::Line(e));
                        }
                        return false;
                    }
                }
            }
            true
        };
        match msg {
            Some(ToWorker::Quit) => break,
            Some(ToWorker::Target(h)) => front = h,
            Some(ToWorker::Task(text)) => {
                if active {
                    ui(ToUi::Line("A task is already running. Press Stop first.".into()));
                    continue;
                }
                if !start(&mut client, &mut brain, &mut bound) {
                    active = false;
                    task_started = false;
                    ui(ToUi::Idle);
                    continue;
                }
                if let Some(c) = client.as_mut() {
                    let mut send = || -> Result<(), String> {
                        if !c.capture_once()? {
                            return Err("Screen capture is not allowed right now, so the task was not sent.".into());
                        }
                        c.send_text(&text)
                    };
                    match send() {
                        Ok(()) => {
                            last_capture_err = None;
                            (active, task_started, last_frame) = (true, false, Instant::now());
                        }
                        Err(e) => {
                            ui(ToUi::Line(e));
                            if let Some(mut c) = client.take() {
                                c.release_input();
                            }
                            active = false;
                            task_started = false;
                            ui(ToUi::Connected(false));
                            ui(ToUi::Idle);
                        }
                    }
                }
            }
            Some(ToWorker::Voice(pcm, pointer)) => {
                if active {
                    ui(ToUi::Line("A task is already running. Press Stop first.".into()));
                    continue;
                }
                if !start(&mut client, &mut brain, &mut bound) {
                    active = false;
                    task_started = false;
                    ui(ToUi::Idle);
                    continue;
                }
                if let Some(c) = client.as_mut() {
                    // Do not wait for server events between individual WASAPI packets.
                    let mut send = || -> Result<(), String> {
                        for chunk in pcm.chunks(4800) {
                            c.send_audio(chunk)?;
                        }
                        if !c.capture_once()? {
                            return Err(
                                "Screen capture is not allowed right now, so the voice request was not sent.".into(),
                            );
                        }
                        c.end_audio(pointer)
                    };
                    match send() {
                        Ok(()) => {
                            last_capture_err = None;
                            (active, task_started, last_frame) = (true, false, Instant::now());
                        }
                        Err(e) => {
                            ui(ToUi::Line(format!("Error: {e}")));
                            if let Some(mut c) = client.take() {
                                c.release_input();
                            }
                            active = false;
                            task_started = false;
                            ui(ToUi::Connected(false));
                            ui(ToUi::Idle);
                        }
                    }
                }
            }
            Some(ToWorker::Stop) => {
                // A new session: what was queued never runs, held keys are let go.
                stop_requested.store(false, Ordering::Relaxed);
                if let Some(mut c) = client.take() {
                    c.release_input();
                }
                active = false;
                task_started = false;
                ui(ToUi::Connected(false));
                ui(ToUi::Idle);
                ui(ToUi::StopProcessed);
                ui(ToUi::Status("Stopped".into()));
            }
            Some(ToWorker::Mode(m)) => {
                settings.mode = m;
                if let Some(mut c) = client.take() {
                    c.release_input();
                }
                active = false;
                task_started = false;
                ui(ToUi::Connected(false));
                ui(ToUi::Idle);
            }
            Some(ToWorker::Reconfigure(s)) => {
                settings = s;
                if let Some(mut c) = client.take() {
                    c.release_input();
                }
                brain = None; // Reload both models and any updated credentials.
                active = false;
                task_started = false;
                ui(ToUi::Connected(false));
                ui(ToUi::Idle);
            }
            Some(ToWorker::InsertAnswer(text)) => {
                if active {
                    ui(ToUi::Line(
                        "A task is running. Wait for it to finish or press Stop.".into(),
                    ));
                    continue;
                }
                if client.is_none() {
                    ui(ToUi::Line("Run a task first, then insert its answer.".into()));
                    continue;
                }
                if let Some(c) = client.as_mut() {
                    let mut send = || -> Result<(), String> {
                        if !c.capture_once()? {
                            return Err(
                                "Screen capture is not allowed right now, so the answer was not inserted.".into(),
                            );
                        }
                        c.send_answer_insert(&text)
                    };
                    if let Err(e) = send() {
                        ui(ToUi::Line(e));
                        if let Some(mut c) = client.take() {
                            c.release_input();
                        }
                        ui(ToUi::Connected(false));
                    }
                }
            }
            None => {}
        }
        let Some(c) = client.as_mut() else { continue };
        let step = c.poll_user().and_then(|_| c.pump(Duration::from_millis(50)));
        if stop_requested.load(Ordering::Relaxed) {
            // Stop clicked while the socket was busy: drop the session now and
            // let the queued Stop message acknowledge it on the next iteration.
            if let Some(mut c) = client.take() {
                c.release_input();
            }
            active = false;
            task_started = false;
            ui(ToUi::Connected(false));
            continue;
        }
        if c.stopped() {
            ui(ToUi::Line("Stopped: Esc pressed twice".into()));
            ui(ToUi::Connected(false));
            ui(ToUi::Idle);
            client = None;
            active = false;
            task_started = false;
            continue;
        }
        match step {
            Ok(Some(event)) => {
                let ended = app::task_ended(&event);
                let began = app::task_began(&event);
                let idle = app::idle_label(&event);
                let working = app::working_label(&event);
                let error = matches!(event, BrainEvent::Error(_));
                if idle && !task_started {
                    // A fresh session emits Listening before it reads the queued
                    // request, and a finished task is followed by Listening again:
                    // neither may stop the pre-created card, halt frames or clear
                    // the Done/Error companion.
                    continue;
                }
                if began || working {
                    task_started = true;
                    active = true;
                    last_frame = Instant::now();
                }
                if ended || idle || error {
                    active = false;
                    task_started = false;
                    // A hold belongs to the running task: let it go at the end
                    // instead of probing the desktop forever on an idle session.
                    if frames_held {
                        frames_held = false;
                        last_capture_err = None;
                        if let Some(c) = client.as_mut() {
                            let _ = c.send_frames_held(None);
                        }
                    }
                    ui(ToUi::Idle);
                }
                if let Some(u) = app::describe(&event) {
                    ui(u);
                }
            }
            Ok(None) => {}
            Err(e) => {
                ui(ToUi::Line(e));
                ui(ToUi::Connected(false));
                ui(ToUi::Idle);
                client = None;
                active = false;
                task_started = false;
                continue;
            }
        }
        if last_frame.elapsed() >= Duration::from_secs(1) {
            last_frame = Instant::now();
            if let Some(c) = client.as_mut()
                && (active || frames_held)
            {
                if crate::win::probe::secure_desktop() {
                    // A UAC prompt, sign-in or lock screen: capture fails and
                    // synthetic input cannot reach it. Tell the brain to hold
                    // frames (it waits rather than acting on an old screen)
                    // and tell the user, once, what Windows is waiting for.
                    if !frames_held {
                        frames_held = true;
                        last_capture_err = None;
                        let _ = c.send_frames_held(Some(SECURE_DESKTOP_HELD));
                        ui(ToUi::Line(SECURE_DESKTOP_NOTE.into()));
                    }
                } else {
                    if frames_held {
                        frames_held = false;
                        let _ = c.send_frames_held(None);
                    }
                    if active {
                        match c.capture_once() {
                            Ok(_) => last_capture_err = None,
                            Err(e) => {
                                // One line per distinct error, not one a second.
                                if last_capture_err.as_deref() != Some(e.as_str()) {
                                    ui(ToUi::Line(e.clone()));
                                    last_capture_err = Some(e);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    drop(brain);
}

// ------------------------------------------------------------ spoken replies

/// Speak replies with the Windows voice (SAPI): on this computer, no network.
/// Each reply is queued after the last; `None` stops at once.
fn speaker(rx: Receiver<Option<String>>) {
    // SAFETY: a COM object used on this thread only.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(voice) = CoCreateInstance::<_, ISpVoice>(&SpVoice, None, CLSCTX_ALL) else {
            return;
        };
        for msg in rx {
            let _ = match msg {
                Some(text) => voice.Speak(&HSTRING::from(text), (SPF_ASYNC.0 | SPF_IS_NOT_XML.0) as u32, None),
                None => voice.Speak(PCWSTR::null(), (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0) as u32, None),
            };
        }
    }
}

// --------------------------------------------------------------- push to talk

/// Record the default microphone as PCM16 24 kHz mono (Windows converts)
/// into a bounded in-memory buffer, discarded on cancellation.
fn mic_err(what: &str, err: windows::core::Error) -> String {
    format!("microphone: {what}: {err}")
}

fn record(stop: Arc<AtomicBool>) -> Result<Vec<u8>, String> {
    let mut pcm = Vec::new();
    // SAFETY: COM calls on this thread's apartment; buffers are read only
    // between GetBuffer and ReleaseBuffer.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let devices: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|err| mic_err("devices", err))?;
        let device = devices
            .GetDefaultAudioEndpoint(eCapture, eConsole)
            .map_err(|err| mic_err("no microphone", err))?;
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|err| mic_err("activate", err))?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: 24_000,
            nAvgBytesPerSec: 48_000,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                1_000_000, // 100 ms, in 100 ns units
                0,
                &format,
                None,
            )
            .map_err(|err| mic_err("format", err))?;
        let capture: IAudioCaptureClient = client.GetService().map_err(|err| mic_err("capture", err))?;
        if stop.load(Ordering::Relaxed) {
            return Ok(pcm);
        }
        client.Start().map_err(|err| mic_err("start", err))?;
        // Stop capture on every exit from this scope, including error `?` returns.
        struct StopOnDrop<'a>(&'a IAudioClient);
        impl Drop for StopOnDrop<'_> {
            fn drop(&mut self) {
                // SAFETY: the client is alive for the guard's lifetime.
                unsafe {
                    let _ = self.0.Stop();
                }
            }
        }
        let _stop_guard = StopOnDrop(&client);
        let started = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            if started.elapsed() >= Duration::from_secs(120) {
                return Err("Recording exceeded two minutes and was discarded.".into());
            }
            std::thread::sleep(Duration::from_millis(20));
            while capture.GetNextPacketSize().map_err(|err| mic_err("read", err))? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .map_err(|err| mic_err("read", err))?;
                let bytes = frames as usize * 2;
                let chunk = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    vec![0u8; bytes]
                } else {
                    std::slice::from_raw_parts(data, bytes).to_vec()
                };
                capture.ReleaseBuffer(frames).map_err(|err| mic_err("read", err))?;
                if pcm.len() + chunk.len() > 120 * 48_000 {
                    return Err("Recording too long. Try a shorter request.".into());
                }
                pcm.extend_from_slice(&chunk);
            }
        }
    }
    Ok(pcm)
}

/// Whether `h` is one of Freefall's own top-level windows (or a child of one).
fn own_window(ui: &Ui, h: HWND) -> bool {
    if h.0.is_null() {
        return true;
    }
    let own = [ui.main, ui.confirm, ui.overlay, ui.ink];
    // SAFETY: plain window query.
    own.contains(&h) || own.contains(&unsafe { GetAncestor(h, GA_ROOTOWNER) })
}

/// Sample the foreground window: remember the app in front for Background /
/// Private mode targets whenever it is not one of Freefall's own windows.
/// Called from a light timer so typed asks know the app used before the
/// popover took focus.
fn sample_front(ui: &mut Ui) {
    // SAFETY: plain window query.
    let h = unsafe { GetForegroundWindow() };
    if !own_window(ui, h) {
        ui.front = Some(h.0 as isize);
    }
}

/// Whether the person still has to accept the provider disclosure this session.
fn disclosure_pending(ui: &Ui) -> bool {
    let provider = ui.settings.consent_id();
    ui.settings.needs_disclosure() && ui.session_consent.as_ref() != Some(&provider)
}

fn record_disclosure(ui: &mut Ui) {
    let provider = ui.settings.consent_id();
    ui.session_consent = Some(provider.clone());
    ui.settings.disclosed_to = Some(provider);
    save_settings(&ui.settings);
}

/// Show an in-window consent prompt (never a modal MessageBox, so the popover
/// stays responsive and the prompt cannot be hidden behind the main window).
fn request_consent(ui: &mut Ui, title: String, text: String, action: ConsentAction) {
    ui.consent = Some(ConsentPrompt { title, text, action });
    ui.point = None;
    ui.talk_overlay = false;
    ui.talk_until = None;
    ui.awaiting_transcript = false;
    clear_companion(ui);
    set_status(ui, "Consent needed");
    card_changed(ui);
}

/// Start a typed task after disclosure was accepted.
fn send_task(ui: &mut Ui, text: String) {
    if ui.card.is_active() {
        history(ui, "A task is still running. Press Stop first.");
        return;
    }
    if ui.stopping {
        history(ui, "Stopping. Try again in a moment.");
        return;
    }
    ui.stop_requested.store(false, Ordering::Relaxed);
    set_text(ui.main, ID_ASK, "");
    // Start the card at once; the brain's task update replaces the title.
    ui.card = app::CardModel {
        title: text.clone(),
        state: "active".into(),
        started: Some(Instant::now()),
        ..Default::default()
    };
    card_changed(ui);
    append_history(ui.main, &format!("> {text}"));
    draw_ink(ui, app::Ink::Clear);
    let _ = ui.worker.send(ToWorker::Target(ui.front));
    if ui.worker.send(ToWorker::Task(text)).is_err() {
        ui.card.stop(Instant::now());
        card_changed(ui);
        set_status_for(ui, "Stopped", 5.0);
        history(ui, "The Freefall worker stopped. Restart Freefall.");
    }
}

/// Send a completed push-to-talk recording after disclosure was accepted.
fn send_voice_request(ui: &mut Ui, pcm: Vec<u8>, pointer: Option<[f64; 2]>) {
    if ui.stopping {
        cancel_talk(ui);
        return;
    }
    ui.stop_requested.store(false, Ordering::Relaxed);
    ui.awaiting_transcript = true;
    let _ = ui.worker.send(ToWorker::Target(ui.front));
    if ui.worker.send(ToWorker::Voice(pcm, pointer)).is_err() {
        ui.awaiting_transcript = false;
        cancel_talk(ui);
        set_status_for(ui, "Mic error", 5.0);
        history(ui, "Voice input stopped. Restart Freefall.");
    }
}

/// The Allow / Cancel buttons in the consent panel.
fn answer_consent(ui: &mut Ui, allow: bool) {
    let Some(prompt) = ui.consent.take() else {
        return;
    };
    match (allow, prompt.action) {
        (true, ConsentAction::SendTask(text)) => {
            record_disclosure(ui);
            set_status(ui, "Waiting for you");
            send_task(ui, text);
        }
        (true, ConsentAction::SendVoice(pcm, pointer)) => {
            record_disclosure(ui);
            set_status(ui, "Transcribing");
            send_voice_request(ui, pcm, pointer);
        }
        (true, ConsentAction::SaveDrive) => {
            set_status(ui, "Waiting for you");
            do_save_from_window(ui, true);
        }
        (false, ConsentAction::SendTask(_)) => {
            set_status(ui, "Waiting for you");
            history(ui, "Not sent: disclosure declined.");
        }
        (false, ConsentAction::SendVoice(..)) => {
            set_status(ui, "Waiting for you");
            history(ui, "Voice not sent: disclosure declined.");
            let _ = ui.voice.send(None);
        }
        (false, ConsentAction::SaveDrive) => {
            set_status(ui, "Waiting for you");
            ui.drive_checked = false;
            // SAFETY: our own button.
            unsafe {
                let _ = InvalidateRect(Some(item(ui.main, ID_DRIVE)), None, false);
            }
            history(ui, "Drive mode was not allowed.");
        }
    }
    card_changed(ui);
    // SAFETY: our own window; repaint the consent panel area and controls.
    unsafe {
        let _ = InvalidateRect(Some(ui.main), None, false);
    }
}

fn mic_held(mouse: bool) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_LBUTTON;
    unsafe {
        if mouse {
            GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0
        } else {
            GetAsyncKeyState(VK_SPACE.0 as i32) < 0 && GetAsyncKeyState(VK_CONTROL.0 as i32) < 0
        }
    }
}

fn cancel_talk(ui: &mut Ui) {
    ui.recording_id = ui.recording_id.wrapping_add(1);
    if let Some(stop) = ui.talking.take() {
        stop.store(true, Ordering::Relaxed);
    }
    unsafe {
        let _ = KillTimer(Some(ui.main), TIMER_TALK);
    }
    ui.released = None;
    ui.talk_overlay = false;
    ui.talk_until = None;
    ui.awaiting_transcript = false;
    clear_companion(ui);
}

fn talk_start(ui: &mut Ui, mouse: bool) {
    if ui.talking.is_some() || ui.stopping || ui.card.is_active() || ui.consent.is_some() {
        return;
    }
    if ui.awaiting_transcript {
        // Only a genuinely pending transcription blocks a new hold; anything
        // else is stale state that must not wedge push to talk.
        if ui.talk_overlay && matches!(ui.talk_until, Some(u) if Instant::now() < u) {
            return;
        }
        ui.awaiting_transcript = false;
        ui.released = None;
        ui.talk_overlay = false;
        ui.talk_until = None;
        ui.recording_id = ui.recording_id.wrapping_add(1);
    }
    if !mic_held(mouse) {
        history(
            ui,
            &format!(
                "Ready. Hold {} or the mic icon while speaking. Release to send.",
                ui.talk_keys
            ),
        );
        set_companion(ui, "Paused", "Hold mic to talk".into(), Some(3.0));
        return;
    }
    let _ = ui.voice.send(None);
    ui.recording_id = ui.recording_id.wrapping_add(1);
    let id = ui.recording_id;
    ui.mic_mouse = mouse;
    let stop = Arc::new(AtomicBool::new(false));
    if unsafe { SetTimer(Some(ui.main), TIMER_TALK, 20, None) } == 0 {
        history(ui, "Could not monitor the talk keys. Try again.");
        return;
    }
    ui.talking = Some(stop.clone());
    let post = ui.post.clone();
    std::thread::spawn(move || post(ToUi::Recorded(id, record(stop))));
    set_status(ui, "Listening…");
    set_companion(ui, "Listening", "Listening".into(), None);
    ui.talk_overlay = true;
    ui.talk_until = None;
}

fn talk_poll(ui: &mut Ui) {
    if mic_held(ui.mic_mouse) {
        return;
    }
    unsafe {
        let _ = KillTimer(Some(ui.main), TIMER_TALK);
    }
    if let Some(stop) = ui.talking.take() {
        ui.released = Some(cursor_point());
        stop.store(true, Ordering::Relaxed);
        set_status(ui, "Transcribing");
        ui.talk_overlay = true;
        ui.talk_until = Some(Instant::now() + Duration::from_secs(75));
        ui.awaiting_transcript = true;
        set_companion(ui, "Thinking", "Transcribing".into(), None);
    }
}

fn recorded(ui: &mut Ui, id: u64, result: Result<Vec<u8>, String>) {
    if id != ui.recording_id {
        return;
    }
    let error = match result {
        Ok(pcm) if pcm.len() < 4800 => "Hold the mic or talk keys while speaking, then release.".into(),
        Ok(pcm)
            if pcm
                .chunks_exact(2)
                .all(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs() < 8) =>
        {
            "No microphone signal. Check mute and the Windows default input device.".into()
        }
        Ok(pcm) => {
            // Prefer the pointer saved at release; if a late worker line raced
            // ahead of the recording thread, the current pointer is just as good.
            let pointer = ui.released.take().flatten().or_else(cursor_point);
            if disclosure_pending(ui) {
                clear_companion(ui);
                let text = ui.settings.disclosure_text();
                request_consent(
                    ui,
                    "Allow sharing with this provider?".into(),
                    text,
                    ConsentAction::SendVoice(pcm, pointer),
                );
                return;
            }
            if ui.stopping {
                cancel_talk(ui);
                return;
            }
            send_voice_request(ui, pcm, pointer);
            return;
        }
        Err(e) => format!("{e}. Check the Windows microphone settings."),
    };
    cancel_talk(ui);
    set_status_for(ui, "Mic error", 6.0);
    history(ui, &error);
    set_companion(ui, "Error", "Check mic".into(), Some(4.0));
}

#[test]
#[ignore = "requires a Windows recording endpoint"]
fn microphone_format_opens_without_recording() {
    assert!(record(Arc::new(AtomicBool::new(true))).unwrap().is_empty());
}

// ------------------------------------------------------------------- windows

fn wide(s: &str) -> HSTRING {
    HSTRING::from(s)
}

#[allow(clippy::too_many_arguments)]
fn control(
    parent: HWND,
    class: PCWSTR,
    text: &str,
    style: u32,
    ex: WINDOW_EX_STYLE,
    r: [i32; 4],
    id: i32,
    font: HFONT,
) -> HWND {
    let r = scaled_rect(r);
    // SAFETY: a child window of our own top-level window.
    let h = unsafe {
        CreateWindowExW(
            ex,
            class,
            &wide(text),
            WINDOW_STYLE(style) | WS_CHILD | WS_VISIBLE,
            r[0],
            r[1],
            r[2],
            r[3],
            Some(parent),
            Some(HMENU(id as usize as *mut _)),
            None,
            None,
        )
    }
    .unwrap_or_default();
    // SAFETY: our own control; the font outlives it.
    unsafe {
        SendMessageW(h, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
    }
    h
}

fn stock_font() -> HFONT {
    // SAFETY: a stock object, never deleted.
    HFONT(unsafe { GetStockObject(DEFAULT_GUI_FONT) }.0)
}

fn item(parent: HWND, id: i32) -> HWND {
    // SAFETY: a child of our own window, or null.
    unsafe { GetDlgItem(Some(parent), id) }.unwrap_or_default()
}

fn set_text(parent: HWND, id: i32, text: &str) {
    // SAFETY: a child of our own window.
    unsafe {
        let _ = SetWindowTextW(item(parent, id), &wide(text));
    }
}

fn get_text(parent: HWND, id: i32) -> String {
    let h = item(parent, id);
    // SAFETY: the buffer holds len + 1 u16s.
    unsafe {
        let len = GetWindowTextLengthW(h).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let n = GetWindowTextW(h, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}

/// The status text is stored in a hidden STATIC and painted by the parent
/// together with its coloured dot; repaint the header when it changes.
fn set_status(ui: &mut Ui, text: &str) {
    ui.status_until = None;
    set_text(ui.main, ID_STATUS, text);
    // SAFETY: our own window.
    unsafe {
        let rc = RECT {
            left: 150,
            top: 10,
            right: 392,
            bottom: 40,
        };
        let _ = InvalidateRect(Some(ui.main), Some(&rc), false);
    }
}

/// A header status that reverts to "Waiting for you" after `secs` once idle.
fn set_status_for(ui: &mut Ui, text: &str, secs: f64) {
    set_status(ui, text);
    ui.status_until = Some(Instant::now() + Duration::from_secs_f64(secs));
}

/// Append to the hidden history edit control: a plain-text log of the session
/// (the visible "Now" card is painted from `Ui::card`).
fn append_history(main: HWND, line: &str) {
    let h = item(main, ID_HISTORY);
    // SAFETY: an edit control of ours; EM_SETSEL to the end then EM_REPLACESEL.
    unsafe {
        let len = GetWindowTextLengthW(h);
        SendMessageW(h, EM_SETSEL, Some(WPARAM(len as usize)), Some(LPARAM(len as isize)));
        let text = wide(&format!("{line}\r\n"));
        SendMessageW(h, EM_REPLACESEL, Some(WPARAM(0)), Some(LPARAM(text.as_ptr() as isize)));
    }
}

/// A note for the person: on the task card (painted) and in the hidden log.
fn history(ui: &mut Ui, line: &str) {
    ui.card.apply_note(line);
    append_history(ui.main, line);
    card_changed(ui);
}

/// Repaint the task card, and keep its 200 ms timer running only while a task
/// is active or a step is running or waiting.
fn card_changed(ui: &mut Ui) {
    let timed = ui.card.is_active()
        || ui
            .card
            .steps
            .iter()
            .any(|s| matches!(s.status, app::StepStatus::Active | app::StepStatus::Waiting));
    // SAFETY: our own window and timer.
    unsafe {
        if timed != ui.card_ticking {
            ui.card_ticking = timed;
            if timed {
                let _ = SetTimer(Some(ui.main), TIMER_CARD, 200, None);
            } else {
                let _ = KillTimer(Some(ui.main), TIMER_CARD);
            }
        }
        let stop = item(ui.main, ID_STOP);
        // Stop stays visible in every state; only its style changes (red and
        // active while a task runs or Stop is being processed, muted when idle).
        let active_style = ui.card.is_active() || ui.stopping;
        if !stop.0.is_null() && ui.stop_shown != active_style {
            ui.stop_shown = active_style;
            let _ = InvalidateRect(Some(stop), None, false);
        }
        let _ = InvalidateRect(Some(ui.main), None, false);
    }
}

fn card_tick(ui: &mut Ui) {
    ui.card.tick(Instant::now());
    card_changed(ui);
}

fn mode_label(m: Mode) -> &'static str {
    match m {
        Mode::Background => "Background",
        Mode::DryRun => "Dry-run",
        Mode::Guide => "Guide",
        Mode::Drive => "Drive",
    }
}

fn mode_help(m: Mode) -> &'static str {
    match m {
        Mode::Background => "Works inside the target app. Your pointer stays put.",
        Mode::DryRun => "Plans each click and key. Posts nothing.",
        Mode::Guide => "Explains and points. Never clicks or types.",
        Mode::Drive => "Uses your real mouse and keyboard.",
    }
}

const WIN_W: i32 = 440;
const H_COMPACT: i32 = 470;
const H_SETTINGS: i32 = 756;
// The glass confirmation window is 440x56 pill + transparent margins for its
// soft shadow (18 px left/right/top-ish, 20 px below).
const CONF_W: i32 = 476;
const CONF_H: i32 = 88;
const PILL_X: i32 = 18;
const PILL_Y: i32 = 12;
const PILL_H: i32 = 56;

/// The four mode cells, as on macOS (Dry-run, Background, Drive, Guide).
/// Drive is dimmed and inert until "Allow Drive mode" is on.
const MODE_ORDER: [Mode; 4] = [Mode::DryRun, Mode::Background, Mode::Drive, Mode::Guide];

fn mode_enabled(m: Mode, drive_allowed: bool) -> bool {
    m != Mode::Drive || drive_allowed
}

fn create_modes(h: HWND, drive_allowed: bool, fonts: &Fonts) {
    // One segmented control: four equal cells with 2 px gaps inside the track [18..422].
    let gap = 2;
    let w = (404 - gap * 3) / 4;
    for (i, m) in MODE_ORDER.iter().enumerate() {
        let x = 18 + i as i32 * (w + gap);
        let width = if i == 3 { 422 - x } else { w };
        // Enabled cells take focus; the disabled Drive cell is dimmed and ignores clicks.
        let style = BS_OWNERDRAW as u32
            | WS_TABSTOP.0
            | if mode_enabled(*m, drive_allowed) {
                0
            } else {
                WS_DISABLED.0
            };
        control(
            h,
            w!("BUTTON"),
            mode_label(*m),
            style,
            Default::default(),
            [x, 122, width, 30],
            ID_MODE_BASE + i as i32,
            fonts.label,
        );
    }
}

fn rebuild_modes(h: HWND, drive_allowed: bool, fonts: &Fonts) {
    for i in 0..4 {
        let b = item(h, ID_MODE_BASE + i);
        if !b.0.is_null() {
            // SAFETY: our own child button.
            let _ = unsafe { DestroyWindow(b) };
        }
    }
    create_modes(h, drive_allowed, fonts);
    // SAFETY: our own window.
    unsafe {
        let _ = InvalidateRect(Some(h), None, false);
    }
}

fn invalidate_modes(ui: &Ui) {
    // The mode description is painted by the parent.
    unsafe {
        let _ = InvalidateRect(Some(ui.main), None, false);
    }
    for i in 0..4 {
        let b = item(ui.main, ID_MODE_BASE + i);
        if !b.0.is_null() {
            // SAFETY: our own child button.
            unsafe {
                let _ = InvalidateRect(Some(b), None, false);
            }
        }
    }
}

fn build_main(h: HWND, s: &Settings, _talk_keys: &str, fonts: &Fonts) {
    let es = (ES_AUTOHSCROLL | ES_LEFT) as u32;
    // Header: status on the right, before the gear (right aligned, ends at x 382).
    control(
        h,
        w!("STATIC"),
        "Waiting for you",
        0x0002 | 0x0200 | 0x0080 | 0x4000, // SS_RIGHT | SS_CENTERIMAGE | SS_NOPREFIX | SS_ENDELLIPSIS
        Default::default(),
        [268, 15, 114, 28],
        ID_STATUS,
        fonts.status,
    );
    // The status text and its dot are painted by the parent (paint_main).
    // SAFETY: our own child static.
    unsafe {
        let _ = ShowWindow(item(h, ID_STATUS), SW_HIDE);
    }
    // Ask field: borderless EDIT inside the painted rounded field; a STATIC
    // placeholder shows while it is empty (it passes clicks through to the EDIT).
    let _ask = control(
        h,
        w!("EDIT"),
        "",
        es | WS_TABSTOP.0,
        Default::default(),
        [68, 65, 232, 30],
        ID_ASK,
        fonts.body,
    );
    control(
        h,
        w!("STATIC"),
        "Ask Freefall to do something",
        0x0200 | 0x0080, // SS_CENTERIMAGE | SS_NOPREFIX
        Default::default(),
        [68, 65, 228, 30],
        ID_HINT,
        fonts.body,
    );
    control(
        h,
        w!("BUTTON"),
        "Send  ↵",
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        Default::default(),
        [350, 66, 64, 28],
        ID_SEND,
        fonts.label,
    );
    unsafe {
        let _ = ShowWindow(item(h, ID_SEND), SW_HIDE);
    }
    // Stop pill in the task card's title row: always visible and clickable,
    // muted while idle, red while a task runs or Stop is being processed.
    control(
        h,
        w!("BUTTON"),
        "Stop",
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        Default::default(),
        [345, 252, 66, 28],
        ID_STOP,
        fonts.label,
    );
    // Mode cells come right after the main controls in tab order; the gear has
    // a real window text so screen readers name the button "Settings".
    create_modes(h, s.drive_allowed, fonts);
    control(
        h,
        w!("BUTTON"),
        "Settings",
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        Default::default(),
        [394, 14, 28, 30],
        ID_GEAR,
        fonts.button,
    );
    // Hidden history log inside the task card; the painted task card is visible.
    let hist = control(
        h,
        w!("EDIT"),
        "",
        (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32 | WS_VSCROLL.0 | WS_TABSTOP.0,
        Default::default(),
        [26, 282, 388, 188],
        ID_HISTORY,
        fonts.history,
    );
    // SAFETY: our own edit control; hidden until the first line, scrollbar only on overflow.
    unsafe {
        let _ = ShowWindow(hist, SW_HIDE);
        let _ = ShowScrollBar(hist, SB_VERT, false);
    }
    // Settings sheet (behind the gear): fields, switches, Save; hidden at start.
    control(
        h,
        w!("EDIT"),
        &s.model,
        es | WS_TABSTOP.0,
        Default::default(),
        [28, 520, 237, 22],
        ID_MODEL,
        fonts.small,
    );
    control(
        h,
        w!("EDIT"),
        "",
        es | ES_PASSWORD as u32 | WS_TABSTOP.0,
        Default::default(),
        [292, 520, 120, 22],
        ID_KEY,
        fonts.small,
    );
    let speech = control(
        h,
        w!("COMBOBOX"),
        "",
        CBS_DROPDOWN as u32 | CBS_AUTOHSCROLL as u32 | WS_TABSTOP.0 | WS_VSCROLL.0,
        Default::default(),
        [20, 575, 254, 220],
        ID_SPEECH,
        fonts.small,
    );
    unsafe {
        for option in app::SPEECH_OPTIONS {
            let label = wide(option);
            SendMessageW(speech, CB_ADDSTRING, None, Some(LPARAM(label.as_ptr() as isize)));
        }
    }
    set_text(h, ID_SPEECH, &s.speech);
    control(
        h,
        w!("EDIT"),
        "",
        es | ES_PASSWORD as u32 | WS_TABSTOP.0,
        Default::default(),
        [292, 578, 120, 22],
        ID_SPEECH_KEY,
        fonts.small,
    );
    control(
        h,
        w!("EDIT"),
        &s.private,
        es | WS_TABSTOP.0,
        Default::default(),
        [30, 636, 380, 22],
        ID_PRIVATE,
        fonts.small,
    );
    control(
        h,
        w!("BUTTON"),
        "Allow Drive mode",
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        Default::default(),
        [20, 670, 196, 24],
        ID_DRIVE,
        fonts.small,
    );
    control(
        h,
        w!("BUTTON"),
        "Speak replies",
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        Default::default(),
        [224, 670, 196, 24],
        ID_SPEAK,
        fonts.small,
    );
    control(
        h,
        w!("BUTTON"),
        "Save",
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        Default::default(),
        [344, 712, 76, 30],
        ID_SAVE,
        fonts.button,
    );
    control(
        h,
        w!("BUTTON"),
        "Connect ChatGPT",
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        Default::default(),
        [20, 712, 198, 30],
        ID_CHATGPT,
        fonts.button,
    );
    // Test buttons beside the Task API key and Voice API key labels.
    for (id, y) in [(ID_TEST_TASK, 496), (ID_TEST_VOICE, 554)] {
        control(
            h,
            w!("BUTTON"),
            "Test",
            BS_OWNERDRAW as u32 | WS_TABSTOP.0,
            Default::default(),
            [368, y, 52, 20],
            id,
            fonts.small,
        );
    }
    // SAFETY: our own child controls; the settings sheet starts folded.
    unsafe {
        for id in [
            ID_MODEL,
            ID_KEY,
            ID_PRIVATE,
            ID_DRIVE,
            ID_SPEAK,
            ID_SAVE,
            ID_CHATGPT,
            ID_TEST_TASK,
            ID_TEST_VOICE,
            ID_SPEECH,
            ID_SPEECH_KEY,
        ] {
            let _ = ShowWindow(item(h, id), SW_HIDE);
        }
    }
}

fn chatgpt_button_label(checking: bool, state: Option<i32>) -> &'static str {
    if checking {
        return "Checking…";
    }
    match state {
        Some(0) => "ChatGPT connected",
        Some(2) => "Install Codex",
        Some(3) => "Sign in ChatGPT",
        Some(4) => "Model not listed",
        Some(5) => "Sign-in failed",
        Some(6) => "Sign-in timed out",
        Some(7) => "Python missing",
        Some(_) => "Retry ChatGPT",
        None => "Connect ChatGPT",
    }
}

/// Reload the settings sheet's fields from the saved settings so a draft left
/// behind by closing the sheet (or a background probe) can never diverge from
/// what is actually running.
fn sync_settings_fields(ui: &mut Ui) {
    set_text(ui.main, ID_MODEL, &ui.settings.model);
    set_text(ui.main, ID_KEY, "");
    set_text(ui.main, ID_SPEECH, &ui.settings.speech);
    set_text(ui.main, ID_SPEECH_KEY, "");
    set_text(ui.main, ID_PRIVATE, &ui.settings.private);
    ui.drive_checked = ui.settings.drive_allowed;
    ui.speak_checked = ui.settings.speak;
    ui.save_flash_until = None;
    set_text(ui.main, ID_SAVE, "Save");
    if !ui.testing_task {
        set_text(ui.main, ID_TEST_TASK, "Test");
    }
    if !ui.testing_voice {
        set_text(ui.main, ID_TEST_VOICE, "Test");
    }
    if !ui.checking_chatgpt {
        set_text(ui.main, ID_CHATGPT, chatgpt_button_label(false, ui.chatgpt_state));
    }
    // SAFETY: our own child controls.
    unsafe {
        for id in [ID_SAVE, ID_CHATGPT, ID_TEST_TASK, ID_TEST_VOICE, ID_DRIVE, ID_SPEAK] {
            let _ = InvalidateRect(Some(item(ui.main, id)), None, false);
        }
    }
}

/// Show or fold the settings sheet, keeping the popover's bottom edge in place.
fn toggle_settings(ui: &mut Ui) {
    ui.settings_open = !ui.settings_open;
    let open = ui.settings_open;
    if open {
        sync_settings_fields(ui);
        refresh_readiness(ui);
    }
    let mut rc = RECT::default();
    let h = if open { px(H_SETTINGS) } else { px(H_COMPACT) };
    let w = px(WIN_W);
    // SAFETY: our own window and child controls.
    unsafe {
        let _ = GetWindowRect(ui.main, &mut rc);
        let area = work_area_of_window(ui.main);
        // Keep the bottom edge anchored, but never push the header off-screen.
        let x = rc.left.clamp(area.left, (area.right - w).max(area.left));
        let y = (rc.bottom - h).max(area.top + 8);
        let _ = SetWindowPos(ui.main, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        for id in [
            ID_MODEL,
            ID_KEY,
            ID_PRIVATE,
            ID_DRIVE,
            ID_SPEAK,
            ID_SAVE,
            ID_CHATGPT,
            ID_TEST_TASK,
            ID_TEST_VOICE,
            ID_SPEECH,
            ID_SPEECH_KEY,
        ] {
            let _ = ShowWindow(item(ui.main, id), if open { SW_SHOW } else { SW_HIDE });
        }
        let _ = InvalidateRect(Some(ui.main), None, true);
    }
    if open && ui.chatgpt_state.is_none() && !ui.checking_chatgpt {
        start_chatgpt_probe(ui, false);
    }
}

/// Probe ChatGPT readiness in the background. `explicit` is the Connect
/// ChatGPT button: it may run official `codex login` when signed out and may
/// fill the model field only when it is empty or still the demo model.
fn start_chatgpt_probe(ui: &mut Ui, explicit: bool) {
    if ui.checking_chatgpt {
        return;
    }
    let (draft_model, draft_speech) = if explicit {
        (
            get_text(ui.main, ID_MODEL).trim().to_string(),
            get_text(ui.main, ID_SPEECH).trim().to_string(),
        )
    } else {
        (ui.settings.model.clone(), ui.settings.speech.clone())
    };
    let mut model_for_speech = draft_model;
    if model_for_speech.is_empty() || model_for_speech == app::DEMO_MODEL {
        model_for_speech = app::CHATGPT_MODEL.into();
    }
    let need_speech = app::needs_chatgpt_speech(&model_for_speech, &draft_speech);
    let mut extra: Vec<String> = Vec::new();
    if explicit {
        extra.push("--login".into());
    }
    if !need_speech {
        extra.push("--no-speech".into());
    }
    ui.checking_chatgpt = true;
    set_text(ui.main, ID_CHATGPT, if explicit { "Connecting…" } else { "Checking…" });
    // SAFETY: our own button.
    unsafe {
        let _ = InvalidateRect(Some(item(ui.main, ID_CHATGPT)), None, false);
    }
    refresh_readiness(ui);
    let post = ui.post.clone();
    std::thread::spawn(move || {
        let refs: Vec<&str> = extra.iter().map(String::as_str).collect();
        let (code, _) = run_probe("freefall.windows_chatgpt", &refs, &[]);
        post(ToUi::ChatGptReady { code, explicit });
    });
}

/// One of the settings sheet's Test buttons: checks the draft task model or
/// speech model in a background Python probe (a tiny live task call for API
/// providers; a readiness check for ChatGPT; no audio is sent for speech).
fn start_test(ui: &mut Ui, kind: app::TestKind) {
    if ui.consent.is_some() {
        set_status(ui, "Answer the prompt first");
        return;
    }
    let busy = match kind {
        app::TestKind::Task => ui.testing_task,
        app::TestKind::Voice => ui.testing_voice,
    };
    if busy {
        return;
    }
    let (button, spec, envs, kind_arg) = match kind {
        app::TestKind::Task => {
            let raw = get_text(ui.main, ID_MODEL).trim().to_string();
            let model = if raw.is_empty() {
                app::DEMO_MODEL.to_string()
            } else {
                raw
            };
            if !app::valid_model(&model) {
                history(
                    ui,
                    "Enter a supported task model before testing, e.g. openai-compatible:deepseek-v4.1-flash.",
                );
                return;
            }
            let mut envs = Vec::new();
            if let Some(env) = app::key_env(&model) {
                let typed = get_text(ui.main, ID_KEY).trim().to_string();
                let value = if !typed.is_empty() { Some(typed) } else { read_key(env) };
                if let Some(v) = value {
                    envs.push((env.to_string(), v));
                }
            }
            (ID_TEST_TASK, model, envs, "task")
        }
        app::TestKind::Voice => {
            let raw_model = get_text(ui.main, ID_MODEL).trim().to_string();
            let raw_speech = get_text(ui.main, ID_SPEECH).trim().to_string();
            if !app::valid_speech(&raw_speech) {
                history(ui, "Choose a supported speech model before testing.");
                return;
            }
            let speech = app::effective_speech(&raw_model, &raw_speech);
            let mut envs = Vec::new();
            if let Some(env) = app::speech_key(&speech) {
                let typed = get_text(ui.main, ID_SPEECH_KEY).trim().to_string();
                let value = if !typed.is_empty() { Some(typed) } else { read_key(&env) };
                if let Some(v) = value {
                    envs.push((env, v));
                }
            }
            (ID_TEST_VOICE, speech, envs, "voice")
        }
    };
    match kind {
        app::TestKind::Task => ui.testing_task = true,
        app::TestKind::Voice => ui.testing_voice = true,
    }
    set_text(ui.main, button, "Testing…");
    // SAFETY: our own button.
    unsafe {
        let _ = InvalidateRect(Some(item(ui.main, button)), None, false);
    }
    let post = ui.post.clone();
    std::thread::spawn(move || {
        let (code, message) = run_probe("freefall.windows_test", &[kind_arg, &spec], &envs);
        post(ToUi::Tested {
            kind,
            spec,
            code,
            message,
        });
    });
}

fn save_from_window(ui: &mut Ui) {
    do_save_from_window(ui, false);
}

fn do_save_from_window(ui: &mut Ui, drive_approved: bool) {
    if ui.talking.is_some() || ui.released.is_some() || ui.talk_until.is_some() {
        history(ui, "Finish voice input or press Stop before changing models.");
        return;
    }
    if ui.stopping {
        history(ui, "Stopping. Try again in a moment.");
        return;
    }
    if ui.consent.is_some() {
        set_status(ui, "Answer the prompt first");
        return;
    }
    if ui.card.is_active() {
        history(
            ui,
            "Press Stop before changing models or speech while a task is running.",
        );
        return;
    }
    let prev_drive = ui.settings.drive_allowed;
    let raw_model = get_text(ui.main, ID_MODEL).trim().to_string();
    let model = if raw_model.is_empty() {
        app::DEMO_MODEL.to_string()
    } else {
        raw_model
    };
    if !app::valid_model(&model) {
        history(
            ui,
            "Task model must be vendor:model, e.g. openai-compatible:deepseek-v4.1-flash or chatgpt:gpt-6.1-terra.",
        );
        return;
    }
    let key = get_text(ui.main, ID_KEY);
    let speech = get_text(ui.main, ID_SPEECH).trim().to_string();
    let voice_key = get_text(ui.main, ID_SPEECH_KEY);
    if !app::valid_speech(&speech) {
        history(ui, "Choose a speech model or enter a supported provider:model.");
        return;
    }
    if !voice_key.is_empty() && app::speech_key(&speech).is_none() {
        history(ui, "Select a speech API before entering a voice key.");
        return;
    }
    let drive = ui.drive_checked;
    if drive && !ui.settings.drive_allowed && !drive_approved {
        // In-window consent, never a modal MessageBox that can disable the popover.
        request_consent(
            ui,
            "Allow Drive mode?".into(),
            "Drive mode uses your real mouse and keyboard, like a person. Touching the mouse or keyboard takes over, and Esc twice stops everything. Allow it?"
                .into(),
            ConsentAction::SaveDrive,
        );
        return;
    }
    if !key.is_empty() {
        let Some(env) = app::key_env(&model) else {
            history(ui, "This model needs no key; the key was not saved.");
            return;
        };
        if let Err(e) = write_key(env, &key) {
            history(ui, &e);
            return;
        }
        set_text(ui.main, ID_KEY, "");
        history(ui, &format!("Key saved as {env} in Credential Manager."));
    }
    if !voice_key.is_empty()
        && let Some(env) = app::speech_key(&speech)
    {
        if let Err(e) = write_key(&env, &voice_key) {
            history(ui, &e);
            return;
        }
        set_text(ui.main, ID_SPEECH_KEY, "");
    }
    let mut s = ui.settings.clone();
    s.speech = speech;
    s.model = model.clone();
    s.drive_allowed = drive;
    s.private = get_text(ui.main, ID_PRIVATE).trim().to_string();
    s.speak = ui.speak_checked;
    if !s.speak {
        let _ = ui.voice.send(None);
    }
    if !drive && s.mode == Mode::Drive {
        s.mode = Mode::Background;
    }
    save_settings(&s);
    let modes_changed = prev_drive != s.drive_allowed;
    ui.session_consent = None;
    ui.settings = s.clone();
    // Show exactly what was saved in the field (normalized) and confirm on Save.
    set_text(ui.main, ID_MODEL, &model);
    set_text(ui.main, ID_SPEECH, &s.speech);
    set_text(ui.main, ID_SAVE, "Saved ✓");
    ui.save_flash_until = Some(Instant::now() + Duration::from_millis(1600));
    // SAFETY: our own controls.
    unsafe {
        for id in [ID_SAVE, ID_MODEL, ID_SPEECH, ID_SPEECH_KEY, ID_KEY] {
            let _ = InvalidateRect(Some(item(ui.main, id)), None, false);
        }
    }
    let _ = ui.worker.send(ToWorker::Reconfigure(s));
    if modes_changed {
        rebuild_modes(ui.main, ui.settings.drive_allowed, &ui.fonts);
    }
    invalidate_modes(ui);
    refresh_readiness(ui);
    history(
        ui,
        &format!(
            "Saved. Tasks use {}. Speech uses {}.",
            ui.settings.model,
            ui.settings.speech_model()
        ),
    );
}

fn on_command(ui: &mut Ui, id: i32, code: u32) {
    match id {
        ID_SEND if code == 0 => {
            if ui.talking.is_some() || ui.released.is_some() || ui.stopping || ui.consent.is_some() {
                return;
            }
            let text = get_text(ui.main, ID_ASK).trim().to_string();
            if text.is_empty() {
                return;
            }
            if ui.card.is_active() {
                history(ui, "A task is still running. Press Stop first.");
                return;
            }
            if disclosure_pending(ui) {
                let disclosure = ui.settings.disclosure_text();
                request_consent(
                    ui,
                    "Allow sharing with this provider?".into(),
                    disclosure,
                    ConsentAction::SendTask(text),
                );
                return;
            }
            send_task(ui, text);
        }
        ID_STOP if code == 0 => {
            // Acknowledge at once in the UI: Stop must never look dead while a
            // model request, recording or brain start is in flight.
            cancel_talk(ui);
            if let Some(prompt) = ui.consent.take() {
                if matches!(prompt.action, ConsentAction::SaveDrive) {
                    ui.drive_checked = false;
                    // SAFETY: our own button.
                    unsafe {
                        let _ = InvalidateRect(Some(item(ui.main, ID_DRIVE)), None, false);
                    }
                }
            }
            ui.point = None;
            clear_companion(ui);
            draw_ink(ui, app::Ink::Clear);
            let _ = ui.voice.send(None);
            answer_confirm(ui, false, false);
            if !ui.stopping {
                ui.stop_requested.store(true, Ordering::Relaxed);
                ui.stopping = true;
                set_status(ui, "Stopping…");
                card_changed(ui);
                if ui.worker.send(ToWorker::Stop).is_err() {
                    ui.stopping = false;
                    ui.stop_requested.store(false, Ordering::Relaxed);
                    set_status_for(ui, "Stopped", 4.0);
                    card_changed(ui);
                }
            }
            // SAFETY: our own window; repaint the consent panel / card / Stop.
            unsafe {
                let _ = InvalidateRect(Some(ui.main), None, false);
            }
        }
        id if (ID_MODE_BASE..ID_MODE_BASE + 4).contains(&id) && code == 0 => {
            if ui.talking.is_some() || ui.released.is_some() || ui.talk_until.is_some() {
                history(ui, "Finish voice input or press Stop before changing modes.");
                return;
            }
            if ui.stopping {
                history(ui, "Stopping. Try again in a moment.");
                return;
            }
            if ui.consent.is_some() {
                history(ui, "Answer the prompt on the card first.");
                return;
            }
            if ui.card.is_active() {
                history(ui, "Press Stop before changing modes while a task is running.");
                return;
            }
            let idx = (id - ID_MODE_BASE) as usize;
            if let Some(m) = MODE_ORDER.get(idx).copied() {
                if !mode_enabled(m, ui.settings.drive_allowed) {
                    return;
                }
                if ui.settings.mode != m {
                    ui.settings.mode = m;
                    save_settings(&ui.settings);
                    let _ = ui.worker.send(ToWorker::Mode(m));
                    invalidate_modes(ui);
                }
            }
        }
        ID_DRIVE if code == 0 => {
            ui.drive_checked = !ui.drive_checked;
            // SAFETY: our own button.
            unsafe {
                let _ = InvalidateRect(Some(item(ui.main, ID_DRIVE)), None, false);
            }
        }
        ID_SPEAK if code == 0 => {
            ui.speak_checked = !ui.speak_checked;
            // SAFETY: our own button.
            unsafe {
                let _ = InvalidateRect(Some(item(ui.main, ID_SPEAK)), None, false);
            }
        }
        ID_GEAR if code == 0 => toggle_settings(ui),
        ID_CHATGPT if code == 0 => start_chatgpt_probe(ui, true),
        ID_TEST_TASK if code == 0 => start_test(ui, app::TestKind::Task),
        ID_TEST_VOICE if code == 0 => start_test(ui, app::TestKind::Voice),
        ID_SAVE if code == 0 => save_from_window(ui),
        _ => {}
    }
}

fn confirmation_active(stopping: bool, until: Instant) -> bool {
    !stopping && Instant::now() < until
}

#[test]
fn stop_and_expiry_invalidate_confirmation() {
    let now = Instant::now();
    let future = now + Duration::from_secs(3);
    assert!(confirmation_active(false, future));
    assert!(!confirmation_active(true, future));
    assert!(!confirmation_active(false, now));
}

fn answer_confirm(ui: &mut Ui, approved: bool, from_click: bool) {
    let pending = ui.pending.take();
    let had_prompt = pending.is_some();
    let mut reply = None;
    let mut ok = false;
    if let Some((tx, until, _)) = pending {
        ok = approved && confirmation_active(ui.stopping, until);
        reply = Some((tx, ok));
    }
    ui.card.apply_confirm_result(ok);
    card_changed(ui);
    CONFIRM.with(|c| *c.borrow_mut() = None);
    // SAFETY: our own windows.
    unsafe {
        let _ = KillTimer(Some(ui.main), TIMER_COUNTDOWN);
        let _ = ShowWindow(ui.confirm, SW_HIDE);
    }
    if from_click && had_prompt {
        // Give the foreground back to the app that had it when the pill
        // appeared (a click on the layered pill must not leave focus on
        // Freefall), if that window still exists.
        let prev = CONFIRM_PREV.with(|c| c.replace(0));
        if prev != 0 && prev != ui.main.0 as isize && prev != ui.confirm.0 as isize {
            // SAFETY: handle checked with IsWindow; our process just received
            // the click, so the foreground lock allows SetForegroundWindow.
            unsafe {
                let hwnd = HWND(prev as *mut _);
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = SetForegroundWindow(hwnd);
                }
            }
        }
        // Put the pointer back where it was before the pill appeared: the
        // click moved it onto Now/Cancel, away from the working area (a
        // hover-routed app like Blender sends the next keys to the wrong
        // editor otherwise, and the next pill would walk toward the corner).
        if let Some((px, py)) = CONFIRM_POINTER.with(|c| c.take()) {
            // SAFETY: plain cursor placement at a point that was on this desktop.
            unsafe {
                let _ = SetCursorPos(px, py);
            }
        }
    } else {
        // Timeout, Stop, Quit, close or rewrite: the user did not click the
        // pill, so their pointer and foreground window stay where they are.
        CONFIRM_PREV.with(|c| c.set(0));
        CONFIRM_POINTER.with(|c| c.set(None));
    }
    clear_companion(ui);
    // Answer last: the worker wakes only once the pill is hidden, focus is
    // restored and the pointer is back, so the next command cannot run into a
    // still-visible pill or a stolen foreground.
    if let Some((tx, ok)) = reply {
        let _ = tx.send(ok);
    }
}

fn countdown_tick(ui: &mut Ui) {
    // A paint can happen while Ui is borrowed, so the pending confirmation also
    // lives in CONFIRM; expiry is read from there.
    let expired = CONFIRM.with(|c| match &*c.borrow() {
        Some((_, until)) => until.saturating_duration_since(Instant::now()).as_secs_f64() <= 0.0,
        None => false,
    });
    if expired {
        return answer_confirm(ui, false, false); // as on macOS: no choice, not done
    }
    ui.card.tick(Instant::now());
    card_changed(ui);
    let stored = CONFIRM_POS.with(|c| c.get());
    let mut rc = RECT::default();
    // SAFETY: plain query of our own confirmation window.
    let (x, y) = if unsafe { GetWindowRect(ui.confirm, &mut rc) }.is_ok() {
        // The pill can be dragged while the countdown ticks: follow the live
        // position instead of snapping back to the cached spot.
        CONFIRM_POS.with(|c| c.set((rc.left, rc.top)));
        (rc.left, rc.top)
    } else {
        stored
    };
    update_confirm_window(ui.confirm, x, y);
}

/// Work area of the monitor nearest `pt`, falling back to the primary one.
fn work_area_at(pt: POINT) -> RECT {
    // SAFETY: plain metrics queries; `info` is sized for the call.
    unsafe {
        let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !monitor.is_invalid() && GetMonitorInfoW(monitor, &mut info).as_bool() {
            return info.rcWork;
        }
        let mut area = RECT::default();
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut area as *mut _ as *mut _),
            Default::default(),
        );
        area
    }
}

/// Work area of the monitor the window is on (falls back to the primary one).
fn work_area_of_window(h: HWND) -> RECT {
    // SAFETY: plain monitor query; `info` is sized for the call.
    unsafe {
        let monitor = windows::Win32::Graphics::Gdi::MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !monitor.is_invalid() && GetMonitorInfoW(monitor, &mut info).as_bool() {
            return info.rcWork;
        }
    }
    work_area_at(POINT { x: 0, y: 0 })
}

fn show_confirm(ui: &mut Ui, summary: String, until: Instant, reply: Sender<bool>) {
    // Worker messages are FIFO. Reject queued prompts until Stop is acknowledged.
    if !confirmation_active(ui.stopping, until) {
        let _ = reply.send(false);
        ui.card.apply_confirm_result(false);
        card_changed(ui);
        return;
    }
    let replacing = ui.pending.is_some();
    if let Some((old, _, _)) = ui.pending.take() {
        let _ = old.send(false);
    }
    CONFIRM.with(|c| *c.borrow_mut() = Some((summary.clone(), until)));
    ui.pending = Some((reply, until, summary));
    // SAFETY: our own windows and timer.
    unsafe {
        // Remember who had the foreground before the pill appears, to return
        // focus after Now/Cancel (key commands must still reach the target app).
        // A prompt replacing an unanswered one keeps the original restore point.
        if !replacing {
            let before = GetForegroundWindow();
            if before.0 as isize != ui.confirm.0 as isize {
                CONFIRM_PREV.with(|c| c.set(before.0 as isize));
            }
        }
        let _ = ShowWindow(ui.confirm, SW_SHOWNOACTIVATE);
        // Float the pill just below the pointer (above it near the screen bottom).
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        if !replacing {
            CONFIRM_POINTER.with(|c| c.set(Some((p.x, p.y))));
        }
        let area = work_area_at(p);
        let x = (p.x - CONF_W / 2).clamp(area.left + 8, (area.right - CONF_W - 8).max(area.left + 8));
        // The pill body starts PILL_Y below the window top: 40 px below the pointer,
        // or 12 px above it (pill bottom) when the pointer is near the screen bottom.
        let mut y = p.y + 40 - PILL_Y;
        if y + PILL_Y + PILL_H > area.bottom - 12 {
            y = p.y - PILL_H - 12 - PILL_Y;
        }
        let y = y.clamp(area.top + 8, (area.bottom - CONF_H - 8).max(area.top + 8));
        let _ = SetWindowPos(
            ui.confirm,
            Some(HWND_TOPMOST),
            x,
            y,
            CONF_W,
            CONF_H,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        CONFIRM_POS.with(|c| c.set((x, y)));
        update_confirm_window(ui.confirm, x, y);
        SetTimer(Some(ui.main), TIMER_COUNTDOWN, 200, None);
    }
    // The companion shows "Paused" (amber, with the pause badge) while a confirmation waits.
    set_companion(ui, "Paused", "Paused".into(), None);
    countdown_tick(ui);
}

fn cursor_point() -> Option<[f64; 2]> {
    let mut p = POINT::default();
    // SAFETY: plain cursor read.
    unsafe { GetCursorPos(&mut p) }.ok().map(|_| [p.x as f64, p.y as f64])
}

/// Place the 220x120 companion window so the leaf sits just above `at`.
fn place_overlay(ui: &Ui, at: [f64; 2]) {
    let area = work_area_at(POINT {
        x: at[0] as i32,
        y: at[1] as i32,
    });
    // SAFETY: our own layered window.
    unsafe {
        let x = (at[0] as i32 - 110).clamp(area.left + 4, (area.right - 224).max(area.left + 4));
        let y = (at[1] as i32 - 108).clamp(area.top + 4, (area.bottom - 124).max(area.top + 4));
        let _ = SetWindowPos(
            ui.overlay,
            Some(HWND_TOPMOST),
            x,
            y,
            220,
            120,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let _ = InvalidateRect(Some(ui.overlay), None, true);
    }
}

/// Show the companion in one of the README states; `secs` hides it again after a while.
fn set_companion(ui: &mut Ui, state: &str, label: String, secs: Option<f64>) {
    ui.point = None;
    ui.companion = Some((
        state.to_string(),
        label,
        secs.map(|s| Instant::now() + Duration::from_secs_f64(s)),
    ));
    if let Some(at) = cursor_point() {
        place_overlay(ui, at);
    }
}

fn clear_companion(ui: &mut Ui) {
    ui.companion = None;
    match ui.point {
        // A pointer line that arrived during a companion state takes over now.
        Some((at, _)) => place_overlay(ui, at),
        None => {
            // SAFETY: our own layered window.
            unsafe {
                let _ = ShowWindow(ui.overlay, SW_HIDE);
            }
        }
    }
}

fn companion_tick(ui: &mut Ui) {
    let expired = matches!(&ui.companion, Some((_, _, Some(at))) if Instant::now() >= *at);
    if expired {
        clear_companion(ui);
    }
    // A released recording whose reply never came: stop waiting on "Transcribing".
    if matches!(ui.talk_until, Some(until) if Instant::now() >= until) {
        ui.talk_until = None;
        ui.talk_overlay = false;
        ui.awaiting_transcript = false;
        ui.released = None;
        if let Some(stop) = ui.talking.take() {
            stop.store(true, Ordering::Relaxed);
        }
        let status = get_text(ui.main, ID_STATUS);
        let transcribing = matches!(&ui.companion, Some((_, lb, _)) if lb == "Transcribing");
        if status == "Transcribing" || status == "Listening…" || transcribing {
            clear_companion(ui);
            set_status(ui, "Waiting for you");
        }
    }
    // Transient header statuses (Stopped, Mic error) revert once idle, so the
    // window does not keep a stale "Mic stopped" forever.
    if let Some(until) = ui.status_until
        && Instant::now() >= until
    {
        ui.status_until = None;
        let busy =
            ui.card.is_active() || ui.talking.is_some() || ui.released.is_some() || ui.stopping || ui.consent.is_some();
        if !busy {
            set_status(ui, "Waiting for you");
        }
    }
    // "Saved ✓" on the Save button flashes back to "Save".
    if let Some(until) = ui.save_flash_until
        && Instant::now() >= until
    {
        ui.save_flash_until = None;
        if get_text(ui.main, ID_SAVE) == "Saved ✓" {
            set_text(ui.main, ID_SAVE, "Save");
            // SAFETY: our own button.
            unsafe {
                let _ = InvalidateRect(Some(item(ui.main, ID_SAVE)), None, false);
            }
        }
    }
    // Pick up keys added or removed in Credential Manager, and ChatGPT state.
    refresh_readiness(ui);
}

fn show_point(ui: &mut Ui, at: Option<[f64; 2]>, line: String) {
    ui.point = at.map(|p| (p, line));
    if ui.companion.is_some() {
        return;
    }
    // SAFETY: our own layered window.
    unsafe {
        match &ui.point {
            Some((p, _)) => place_overlay(ui, *p),
            None => {
                let _ = ShowWindow(ui.overlay, SW_HIDE);
            }
        }
    }
}

fn drain_worker(ui: &mut Ui) {
    while let Ok(m) = ui.from_worker.try_recv() {
        // Development diagnostics only: compiled out of release/MSI builds
        // (debug builds may log session text, so never ship a debug binary).
        #[cfg(debug_assertions)]
        if let Ok(path) = std::env::var("FREEFALL_DEBUG_LOG") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "{:?}", m);
            }
        }
        match m {
            ToUi::Status(s) => {
                // The README's idle word for the popover: "Waiting for you".
                let shown = if s == "Listening" || s.starts_with("Idle") {
                    "Waiting for you".to_string()
                } else {
                    s
                };
                let task_state = matches!(shown.as_str(), "Thinking" | "Working" | "Paused");
                // While the keys are held, or while a released recording waits for
                // its transcript, worker chatter (Starting the brain, Connected,
                // Listening) must not replace the talk status or hide the companion.
                let holding = ui.talking.is_some() && !task_state;
                let transcribing =
                    ui.talk_overlay && matches!(ui.talk_until, Some(until) if Instant::now() < until) && !task_state;
                if !holding && !transcribing && !ui.stopping {
                    if shown == "Stopped" {
                        set_status_for(ui, "Stopped", 4.0);
                    } else {
                        set_status(ui, &shown);
                    }
                    ui.talk_overlay = false;
                    ui.talk_until = None;
                    if ui.released.is_none() {
                        // The brain moved on to a task state (or reset): the
                        // recording is no longer waiting for its transcript.
                        ui.awaiting_transcript = false;
                    }
                    // Companion states from the brain's labels (the README strip).
                    match shown.as_str() {
                        "Thinking" => set_companion(ui, "Thinking", "Thinking".into(), None),
                        "Working" => set_companion(ui, "Working", "Working".into(), None),
                        "Paused" => set_companion(ui, "Paused", "Paused".into(), None),
                        "Waiting for you" | "Stopped" => clear_companion(ui),
                        _ => {}
                    }
                }
            }
            ToUi::Line(l) if !l.is_empty() => end_line(ui, &l, true),
            ToUi::Say(text) => {
                if ui.stopping || ui.consent.is_some() {
                    continue;
                }
                if ui.released.is_none() {
                    ui.awaiting_transcript = false;
                }
                history(ui, &text);
                if ui.settings.speak {
                    let _ = ui.voice.send(Some(text));
                }
            }
            ToUi::Line(_) => {}
            ToUi::Point(at, line) => show_point(ui, at, line),
            ToUi::Confirm {
                summary,
                until,
                reply,
                cmd_id,
            } => {
                // A new confirmation supersedes any waiting one: fail the old
                // row before adding the new waiting step.
                if ui.card.steps.iter().any(|s| s.status == app::StepStatus::Waiting) {
                    ui.card.apply_confirm_result(false);
                }
                ui.card
                    .apply_waiting(cmd_id.as_deref(), &summary, until, Instant::now());
                card_changed(ui);
                show_confirm(ui, summary, until, reply);
            }
            ToUi::Task(t) => {
                let done = t.state == "done";
                let stopped = t.state == "stopped";
                let title = t.title.clone();
                if ui.released.is_none() {
                    ui.awaiting_transcript = false;
                }
                ui.card.apply_task(&t, Instant::now());
                card_changed(ui);
                if done {
                    end_line(ui, &format!("Done: {title}"), false);
                } else if stopped {
                    end_line(ui, &format!("Stopped: {title}"), false);
                }
            }
            ToUi::Step(ev) => {
                match ev.phase {
                    freefall_client_core::session::StepPhase::Started => ui.card.apply_step_start(&ev),
                    freefall_client_core::session::StepPhase::Finished => ui.card.apply_step_done(&ev),
                }
                card_changed(ui);
            }
            ToUi::Clock(c) => {
                ui.card.apply_clock(&c);
                card_changed(ui);
            }
            ToUi::Recorded(id, result) => recorded(ui, id, result),
            ToUi::Connected(on) => {
                ui.brain_connected = on;
                refresh_readiness(ui);
            }
            ToUi::ChatGptReady { code, explicit } => {
                ui.checking_chatgpt = false;
                ui.chatgpt_state = Some(code);
                set_text(ui.main, ID_CHATGPT, chatgpt_button_label(false, Some(code)));
                // SAFETY: our own button.
                unsafe {
                    let _ = InvalidateRect(Some(item(ui.main, ID_CHATGPT)), None, false);
                }
                if code == 0 && explicit {
                    // Never silently switch providers: fill ChatGPT only when the
                    // field is empty or still the offline demo. A key the person
                    // typed for another provider is never cleared.
                    let draft = get_text(ui.main, ID_MODEL).trim().to_string();
                    if draft.is_empty() || draft == app::DEMO_MODEL {
                        set_text(ui.main, ID_MODEL, app::CHATGPT_MODEL);
                        // SAFETY: our own edit.
                        unsafe {
                            let _ = InvalidateRect(Some(item(ui.main, ID_MODEL)), None, false);
                        }
                    }
                }
                refresh_readiness(ui);
                if explicit {
                    let draft = get_text(ui.main, ID_MODEL).trim().to_string();
                    let message = match code {
                        0 if draft.starts_with("chatgpt:") || draft.starts_with("codex:") => {
                            "ChatGPT is connected. Click Save to use it for the next task."
                        }
                        0 => "ChatGPT is connected. Task model unchanged; enter chatgpt:gpt-6.1-terra to use ChatGPT.",
                        2 => {
                            "OpenAI Codex was not found. Install OpenAI Codex from the Microsoft Store, then click Connect ChatGPT again."
                        }
                        3 => {
                            "Codex is installed but not signed in. Click Sign in ChatGPT to sign in with your ChatGPT account."
                        }
                        4 => {
                            "This ChatGPT account does not list the required model (gpt-6.1-terra, or the ChatGPT speech model when selected). Task model unchanged."
                        }
                        5 => {
                            "ChatGPT sign-in did not finish. Complete sign-in in the Codex window or run codex login in a terminal, then retry."
                        }
                        6 => "ChatGPT sign-in timed out. Click Connect ChatGPT to try again.",
                        7 => {
                            "Freefall's Python was not found, so the ChatGPT check could not run. Launch with Start-Freefall.cmd or set FREEFALL_PYTHON."
                        }
                        8 => "Could not start the ChatGPT check. Run freefall doctor.",
                        _ => {
                            "ChatGPT check failed: Codex app-server did not answer. Click Retry ChatGPT or run freefall doctor."
                        }
                    };
                    history(ui, message);
                }
            }
            ToUi::Tested {
                kind,
                spec,
                code,
                message,
            } => {
                let button = match kind {
                    app::TestKind::Task => {
                        ui.testing_task = false;
                        ID_TEST_TASK
                    }
                    app::TestKind::Voice => {
                        ui.testing_voice = false;
                        ID_TEST_VOICE
                    }
                };
                set_text(ui.main, button, "Test");
                // SAFETY: our own button.
                unsafe {
                    let _ = InvalidateRect(Some(item(ui.main, button)), None, false);
                }
                let chatgpt = spec.starts_with("chatgpt:") || spec.starts_with("codex:");
                let line = match (kind, code) {
                    (app::TestKind::Task, 0) if chatgpt => {
                        format!("Task test passed: ChatGPT is ready ({spec}).")
                    }
                    (app::TestKind::Task, 0) => format!("Task test passed: {spec} replied."),
                    (app::TestKind::Task, 2) if chatgpt => {
                        "Task test failed: OpenAI Codex was not found. Install it from the Microsoft Store.".into()
                    }
                    (app::TestKind::Task, 2) => format!(
                        "Task test failed: no API key accepted for {spec}. Paste the key in Task API key and Save, then test again."
                    ),
                    (app::TestKind::Task, 3) if chatgpt => {
                        "Task test failed: ChatGPT is not signed in. Click Sign in ChatGPT.".into()
                    }
                    (app::TestKind::Task, 3) => format!("Task test failed: unsupported task model {spec}."),
                    (app::TestKind::Task, 1) if chatgpt => {
                        "Task test failed: ChatGPT check did not answer. Run freefall doctor.".into()
                    }
                    (app::TestKind::Task, 4) if chatgpt => {
                        "Task test failed: this ChatGPT account does not list gpt-6.1-terra.".into()
                    }
                    (app::TestKind::Task, 4) if !message.is_empty() => format!("Task test failed: {message}"),
                    (app::TestKind::Task, 4) => "Task test failed: the provider rejected the request.".into(),
                    (app::TestKind::Task, 5) => "Task test timed out waiting for the provider.".into(),
                    (app::TestKind::Task, 7) => {
                        "Task test failed: Freefall's Python was not found. Launch with Start-Freefall.cmd or set FREEFALL_PYTHON.".into()
                    }
                    (app::TestKind::Task, 8) => "Task test failed: could not start the Python probe.".into(),
                    (app::TestKind::Task, _) if !message.is_empty() => {
                        format!("Task test failed: {message}")
                    }
                    (app::TestKind::Task, c) => format!("Task test failed (code {c})."),
                    (app::TestKind::Voice, 0) if !message.is_empty() => {
                        format!("Voice test passed: {message}.")
                    }
                    (app::TestKind::Voice, 0) => format!("Voice test passed: {spec} is ready."),
                    (app::TestKind::Voice, 2) => {
                        let extra = if message.is_empty() {
                            String::new()
                        } else {
                            format!(" ({message})")
                        };
                        format!(
                            "Voice test failed: missing API key or ChatGPT sign-in{extra}. Save the key and test again."
                        )
                    }
                    (app::TestKind::Voice, 7) => {
                        "Voice test failed: Freefall's Python was not found. Launch with Start-Freefall.cmd or set FREEFALL_PYTHON.".into()
                    }
                    (app::TestKind::Voice, 8) => "Voice test failed: could not start the Python probe.".into(),
                    (app::TestKind::Voice, _) if !message.is_empty() => {
                        format!("Voice test failed: {message}")
                    }
                    (app::TestKind::Voice, c) => format!("Voice test failed (code {c})."),
                };
                history(ui, &line);
            }
            ToUi::StopProcessed => {
                ui.stopping = false;
                ui.awaiting_transcript = false;
                card_changed(ui);
                // SAFETY: our own button.
                unsafe {
                    let _ = InvalidateRect(Some(item(ui.main, ID_STOP)), None, false);
                }
            }
            ToUi::Idle => {
                // The task is over (done, stopped, Paused/Listening, error or
                // Stop): end the card so its timer stops and Stop turns muted,
                // and clear every transient overlay. Keep an Error companion
                // visible for its timeout (the brain follows a failed call with
                // task.updated stopped, which must not wipe the explanation).
                ui.point = None;
                let keep_error = matches!(&ui.companion, Some((state, _, _)) if state == "Error");
                if !keep_error {
                    clear_companion(ui);
                }
                ui.awaiting_transcript = false;
                ui.card.stop(Instant::now());
                card_changed(ui);
            }
            ToUi::Ink(ink) => draw_ink(ui, ink),
        }
    }
}

/// Add a short, actionable hint for authentication failures (usually a key
/// pasted for the wrong provider, e.g. an OpenCode key under DeepSeek).
fn with_error_hint(l: &str) -> String {
    if l.starts_with("Error:") {
        let lower = l.to_lowercase();
        if lower.contains("401") || lower.contains("authentication_error") || lower.contains("invalid credential") {
            return format!("{l} — check the Task API key for this model in Settings.");
        }
    }
    l.to_string()
}

/// A status line (an error, a task result): optionally a card note, the hidden
/// log, then the status text and companion it implies.
fn end_line(ui: &mut Ui, l: &str, note: bool) {
    let shown_line = with_error_hint(l);
    let l = shown_line.as_str();
    if note {
        ui.card.apply_note(l);
    }
    append_history(ui.main, l);
    card_changed(ui);
    if ui.talking.is_some() || ui.released.is_some() {
        // Keys still held or the recording is on its way to being sent: a late
        // worker line must not cut off push to talk.
        return;
    }
    // An error or an end-of-task line also ends any "Transcribing" wait.
    set_status(ui, "Waiting for you");
    ui.awaiting_transcript = false;
    let was_talking = ui.talk_overlay;
    ui.talk_overlay = false;
    ui.talk_until = None;
    if l.starts_with("Done:") {
        set_companion(ui, "Done", "Done".into(), Some(4.0));
    } else if l.starts_with("Error:") {
        set_companion(ui, "Error", "Error".into(), Some(6.0));
    } else if l.starts_with("Stopped") || was_talking {
        // Esc twice / Stop: silence any spoken reply too.
        if l.starts_with("Stopped") {
            let _ = ui.voice.send(None);
        }
        // A "Stopped: <title>" that follows a model error is the brain closing
        // the failed task: leave the Error companion (and its timeout) showing.
        let keep_error = l.starts_with("Stopped:")
            && !l.contains("Esc pressed twice")
            && matches!(&ui.companion, Some((state, _, _)) if state == "Error");
        if !keep_error {
            clear_companion(ui);
        }
    }
}

// Redraw after the popover reaches its final position. WS_CLIPCHILDREN
// means invalidating the parent alone cannot repaint the buttons.
fn repaint_main(main: HWND) {
    use windows::Win32::Graphics::Gdi::{RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow};
    // SAFETY: called on the owning thread with no Ui borrow held.
    unsafe {
        let _ = RedrawWindow(
            Some(main),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
        );
    }
}

// Flush only already-invalid regions. Do not invalidate every control on
// each keystroke or force a synchronous draw while the UI is borrowed.
fn flush_paint(main: HWND) {
    use windows::Win32::Graphics::Gdi::{RDW_ALLCHILDREN, RDW_UPDATENOW, RedrawWindow};
    unsafe {
        let _ = RedrawWindow(Some(main), None, None, RDW_ALLCHILDREN | RDW_UPDATENOW);
    }
}

fn toggle_main(main: HWND) {
    // SAFETY: our own window; shown above the notification area.
    unsafe {
        if IsWindowVisible(main).as_bool() && !IsIconic(main).as_bool() {
            let _ = ShowWindow(main, SW_HIDE);
            return;
        }
        let mut r = RECT::default();
        let _ = GetWindowRect(main, &mut r);
        // Show FIRST, then raise to topmost. On Windows 11 ARM64 (26100)
        // SetWindowPos(HWND_TOPMOST) on a hidden window returns TRUE but leaves
        // WS_EX_TOPMOST unset, so the popover used to open behind maximized apps.
        let _ = ShowWindow(main, SW_SHOWNORMAL);
        if IsIconic(main).as_bool() {
            let _ = ShowWindow(main, SW_RESTORE);
        }
        if !MAIN_PLACED.with(|c| c.get()) {
            // First show: bottom-right of the primary work area. Later opens
            // keep wherever the person dragged the popover.
            let area = work_area_at(POINT { x: 0, y: 0 });
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            let x = (area.right - w - 12).max(area.left + 8);
            let y = (area.bottom - h - 12).max(area.top + 8);
            let _ = SetWindowPos(main, Some(HWND_TOPMOST), x, y, 0, 0, SWP_NOSIZE);
            MAIN_PLACED.with(|c| c.set(true));
        } else {
            let _ = SetWindowPos(main, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        }
        let _ = SetForegroundWindow(main);
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(item(main, ID_ASK)));
        repaint_main(main);
    }
}

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "Freefall";

/// How Startup launches Freefall: the checkout's Start-Freefall.cmd when there
/// is one (it wires the Python brain and venv), else the exe itself.
fn startup_command() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let mut dir = exe.parent()?.to_path_buf();
    for _ in 0..5 {
        let launcher = dir.join("Start-Freefall.cmd");
        if launcher.is_file() {
            return Some(format!("cmd.exe /c \"{}\"", launcher.display()));
        }
        dir = dir.parent()?.to_path_buf();
    }
    Some(format!("\"{}\"", exe.display()))
}

fn launch_at_login_enabled() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("reg")
        .args(["query", RUN_KEY, "/v", RUN_VALUE])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn set_launch_at_login(enable: bool) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if !enable && !launch_at_login_enabled() {
        return Ok(());
    }
    let out = if enable {
        let value = startup_command().ok_or("cannot find the Freefall executable")?;
        std::process::Command::new("reg")
            .args(["add", RUN_KEY, "/v", RUN_VALUE, "/t", "REG_SZ", "/d", &value, "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
    } else {
        std::process::Command::new("reg")
            .args(["delete", RUN_KEY, "/v", RUN_VALUE, "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
    }
    .map_err(|e| format!("Startup registry: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() {
            "Startup registry update failed".into()
        } else {
            err
        })
    }
}

fn tray_menu(main: HWND) {
    // SAFETY: a popup menu of ours, destroyed after use.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, ID_OPEN, w!("Open Freefall"));
        let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_SETTINGS, w!("Settings…"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let checked = if launch_at_login_enabled() {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
        let _ = AppendMenuW(menu, MF_STRING | checked, ID_TRAY_STARTUP, w!("Launch at login"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_QUIT, w!("Quit"));
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let _ = SetForegroundWindow(main);
        let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, p.x, p.y, Some(0), main, None).0 as usize;
        let _ = DestroyMenu(menu);
        match chosen {
            ID_OPEN => toggle_main(main),
            ID_TRAY_SETTINGS => {
                if !IsWindowVisible(main).as_bool() {
                    toggle_main(main);
                }
                with_ui(|ui| {
                    if !ui.settings_open {
                        toggle_settings(ui);
                    }
                });
            }
            ID_TRAY_STARTUP => {
                let enable = !launch_at_login_enabled();
                if let Err(e) = set_launch_at_login(enable) {
                    // A card note, never a modal dialog that could block the popover.
                    let line = format!("Could not change Launch at login: {e}");
                    with_ui(|ui| {
                        history(ui, &line);
                        repaint_main(ui.main);
                    });
                }
            }
            ID_QUIT => {
                let _ = DestroyWindow(main);
            }
            _ => {}
        }
    }
}

fn paint_window(h: HWND) {
    // SAFETY: our own window between BeginPaint and EndPaint; GDI objects are released here.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(h, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(h, &mut rc);
        let (w, hgt) = (rc.right.max(1), rc.bottom.max(1));
        let mem = CreateCompatibleDC(Some(dc));
        let bmp = CreateCompatibleBitmap(dc, w, hgt);
        let old = SelectObject(mem, bmp.into());
        paint_main(mem, h, w, hgt);
        let _ = BitBlt(dc, 0, 0, w, hgt, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        let _ = EndPaint(h, &ps);
    }
}

/// A plain filled rectangle in our paint DC (design pixels).
fn solid(dc: HDC, r: [i32; 4], color: COLORREF) {
    let r = scaled_rect(r);
    // SAFETY: a rectangle into our own paint DC; the brush is deleted here.
    unsafe {
        let b = CreateSolidBrush(color);
        let rc = RECT {
            left: r[0],
            top: r[1],
            right: r[0] + r[2],
            bottom: r[1] + r[3],
        };
        FillRect(dc, &rc, b);
        let _ = DeleteObject(b.into());
    }
}

/// Width of one line of text in `font`, measured on the paint DC.
fn text_width(dc: HDC, s: &str, font: HFONT) -> i32 {
    if s.is_empty() {
        return 0;
    }
    // SAFETY: our own paint DC; the font is owned by Fonts and only selected here.
    unsafe {
        let prev = SelectObject(dc, font.into());
        let w: Vec<u16> = s.encode_utf16().collect();
        let mut sz = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &w, &mut sz);
        SelectObject(dc, prev);
        (sz.cx as f32 / ui_scale()).round() as i32
    }
}

/// Wrapped, top-aligned text (notes on the task card).
fn text_wrap(dc: HDC, s: &str, r: [i32; 4], color: COLORREF, font: HFONT) {
    if s.is_empty() {
        return;
    }
    let r = scaled_rect(r);
    // SAFETY: our own paint DC; the font is owned by Fonts and only selected here.
    unsafe {
        let mut rc = RECT {
            left: r[0],
            top: r[1],
            right: r[0] + r[2],
            bottom: r[1] + r[3],
        };
        let mut w: Vec<u16> = s.encode_utf16().collect();
        let prev = SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, color);
        let _ = DrawTextW(dc, &mut w, &mut rc, DRAW_TEXT_FORMAT(TXT_WRAP));
        SelectObject(dc, prev);
    }
}

/// Height in physical pixels of `s` wrapped to `width_px` (used to keep the
/// newest card notes visible instead of clipping them off the bottom).
fn text_wrap_height(dc: HDC, s: &str, width_px: i32, font: HFONT) -> i32 {
    if s.is_empty() {
        return 0;
    }
    // SAFETY: our own paint DC; the font is owned by Fonts and only selected here.
    unsafe {
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: width_px.max(1),
            bottom: 0,
        };
        let mut w: Vec<u16> = s.encode_utf16().collect();
        let prev = SelectObject(dc, font.into());
        let _ = DrawTextW(dc, &mut w, &mut rc, DRAW_TEXT_FORMAT(TXT_WRAP | DT_CALCRECT.0));
        SelectObject(dc, prev);
        rc.bottom - rc.top
    }
}

fn stock_fonts() -> Fonts {
    let f = stock_font();
    Fonts {
        title: f,
        heading: f,
        body: f,
        small: f,
        label: f,
        status: f,
        caption: f,
        tiny: f,
        button: f,
        mono: f,
        history: f,
    }
}

const CARD_R: [i32; 4] = [16, 240, 408, 208];
/// Answer action hit rects inside the card (Copy, Insert, Dismiss), in design pixels.
const ACT_COPY: [i32; 4] = [29, 410, 40, 24];
const ACT_INSERT: [i32; 4] = [73, 410, 44, 24];
const ACT_DISMISS: [i32; 4] = [121, 410, 52, 24];
/// Consent panel buttons (design pixels, inside the card).
const CONSENT_CANCEL: [i32; 4] = [219, 404, 92, 28];
const CONSENT_ALLOW: [i32; 4] = [319, 404, 92, 28];
/// Clicking the empty card's model/readiness block opens Settings.
const READY_RECT: [i32; 4] = [60, 356, 320, 60];

fn in_rect(x: i32, y: i32, r: [i32; 4]) -> bool {
    x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3]
}

/// Extra state the card needs for its empty state and header.
struct CardInfo<'a> {
    talk_keys: &'a str,
    demo_model: bool,
    summary: &'a str,
    ready: &'a Readiness,
    brain_connected: bool,
}

fn paint_card(dc: HDC, fonts: &Fonts, card: &app::CardModel, info: &CardInfo<'_>) {
    let CardInfo {
        talk_keys,
        demo_model,
        summary,
        ready,
        brain_connected,
    } = *info;
    if card.is_empty() {
        let top = if demo_model { 296 } else { 304 };
        text(
            dc,
            &format!("Ask Freefall above, or hold {talk_keys} to talk."),
            [29, top, 382, 24],
            C_SUB,
            fonts.label,
            TXT_C,
        );
        text(
            dc,
            "Or hold the mic icon and release to send.",
            [29, top + 26, 382, 20],
            C_MUTED,
            fonts.tiny,
            TXT_C,
        );
        if demo_model {
            // First-run hint: the default demo model plans only and clicks nothing.
            text(
                dc,
                "Demo model selected: it plans but clicks nothing.",
                [29, top + 62, 382, 20],
                C_ACCENT,
                fonts.caption,
                TXT_C,
            );
            text(
                dc,
                "Open the gear to pick a model or Connect ChatGPT.",
                [29, top + 84, 382, 20],
                C_MUTED,
                fonts.tiny,
                TXT_C,
            );
        } else {
            // Always-visible model and readiness block; clicking it opens Settings.
            text(dc, summary, [29, 366, 382, 20], C_TEXT, fonts.caption, TXT_C);
            let line = if brain_connected && ready.color == C_GREEN {
                format!("{} · session connected", ready.label)
            } else {
                format!("{} · {}", ready.label, ready.hint)
            };
            text(dc, &line, [29, 390, 382, 20], ready.color, fonts.tiny, TXT_C);
        }
        return;
    }
    let now = Instant::now();
    let title = card.title.trim();
    if !title.is_empty() {
        text(dc, title, [29, 254, 226, 24], C_TEXT, fonts.heading, TXT_L);
        let elapsed = card.elapsed_text(now);
        text(dc, &elapsed, [256, 255, 78, 22], C_SUB, fonts.mono, TXT_R);
    }

    // The card holds five rows at 29.3 px, or four rows at 28 px when notes
    // (replies, errors) or the answer actions need a strip under them. When a
    // task has more steps, the newest rows stay visible (the running one is last).
    let has_notes = !card.notes.is_empty();
    let has_answer = card.answer.is_some();
    let max_rows = if has_notes || has_answer { 4 } else { 5 };
    let row_step = if has_notes || has_answer { 28.0 } else { 29.3 };
    let shown = &card.steps[card.steps.len().saturating_sub(max_rows)..];
    let row_y = |i: usize| 304.0 + i as f32 * row_step;
    if shown.len() > 1 {
        // SAFETY: antialiased connector in our own memory DC.
        unsafe {
            let _ = win::aa::line_aa(
                dc,
                39.0,
                row_y(0),
                39.0,
                row_y(shown.len() - 1),
                1.0,
                argb(C_CONNECTOR, 0xFF),
                false,
            );
        }
    }
    for (i, s) in shown.iter().enumerate() {
        let cy = row_y(i);
        let cyi = cy.round() as i32;
        // SAFETY: antialiased glyphs in our own memory DC; GDI+ started in run_inner.
        unsafe {
            match s.status {
                app::StepStatus::Done => {
                    let _ = win::aa::circle_aa(dc, 39, cyi, 10, rgb(C_PEACH));
                    let _ = win::aa::polyline_aa(
                        dc,
                        &[(35.3, cy + 0.1), (37.9, cy + 2.8), (42.7, cy - 2.7)],
                        2.0,
                        argb(C_ACCENT, 0xFF),
                        true,
                    );
                }
                app::StepStatus::Active => {
                    let _ = win::aa::circle_aa(dc, 39, cyi, 8, rgb(C_WHITE));
                    let _ = win::aa::stroke_circle_aa(dc, 39.0, cy, 7.25, 2.5, argb(C_ACCENT, 0xFF));
                }
                app::StepStatus::Waiting => {
                    let _ = win::aa::circle_aa(dc, 39, cyi, 8, rgb(C_WHITE));
                    let _ = win::aa::stroke_circle_aa(dc, 39.0, cy, 7.25, 2.5, argb(C_AMBER, 0xFF));
                }
                app::StepStatus::Todo => {
                    let _ = win::aa::circle_aa(dc, 39, cyi, 8, rgb(C_WHITE));
                    let _ = win::aa::stroke_circle_aa(dc, 39.0, cy, 7.1, 1.8, argb(C_MUTED, 0xFF));
                }
                app::StepStatus::Failed => {
                    let _ = win::aa::circle_aa(dc, 39, cyi, 7, rgb(C_RED_SOFT));
                    let _ = win::aa::line_aa(dc, 36.0, cy - 3.0, 42.0, cy + 3.0, 2.0, argb(C_RED, 0xFF), true);
                    let _ = win::aa::line_aa(dc, 42.0, cy - 3.0, 36.0, cy + 3.0, 2.0, argb(C_RED, 0xFF), true);
                }
            }
        }
        let (font, color) = match s.status {
            app::StepStatus::Todo => (fonts.body, C_MUTED),
            app::StepStatus::Active | app::StepStatus::Waiting => (fonts.heading, C_TEXT),
            app::StepStatus::Done | app::StepStatus::Failed => (fonts.body, C_TEXT),
        };
        text(dc, &s.text, [60, cyi - 13, 262, 26], color, font, TXT_L);
        if s.status == app::StepStatus::Waiting {
            let left = s.wait_seconds.unwrap_or(0);
            text(
                dc,
                &format!("in {left} s"),
                [330, cyi - 10, 79, 20],
                C_AMBER,
                fonts.mono,
                TXT_R,
            );
        } else if let Some(secs) = s.seconds {
            text(
                dc,
                &format!("{secs:.1} s"),
                [330, cyi - 10, 79, 20],
                C_MUTED,
                fonts.mono,
                TXT_R,
            );
        }
    }

    // Notes (replies, errors) fill the space under the steps; a chat task with
    // no steps (or a note-only card) gets the whole card body.
    if has_notes {
        let top = if shown.is_empty() {
            286
        } else {
            row_y(shown.len()).round() as i32 - 12
        };
        let bottom = if has_answer {
            ACT_COPY[1] - 4
        } else {
            CARD_R[1] + CARD_R[3] - 10
        };
        if top < bottom - 12 {
            // Notes are oldest-first; when they overflow the available height,
            // drop the oldest ones with a leading ellipsis so the latest reply
            // or error stays visible.
            let w_px = (382.0 * ui_scale()).round().max(1.0) as i32;
            let avail_px = ((bottom - top) as f32 * ui_scale()).round().max(1.0) as i32;
            let build = |start: usize| -> String {
                let mut t = card.notes[start..].join("\n");
                if start > 0 {
                    t = format!("… {t}");
                }
                t
            };
            let mut start = card.notes.len();
            while start > 0 {
                if text_wrap_height(dc, &build(start - 1), w_px, fonts.small) <= avail_px {
                    start -= 1;
                } else {
                    break;
                }
            }
            if start == card.notes.len() {
                start = card.notes.len() - 1;
            }
            let notes = build(start);
            text_wrap(dc, &notes, [29, top, 382, bottom - top], C_SUB, fonts.small);
        }
    }

    // Answer actions: Copy / Insert / Dismiss (Insert needs a finished task).
    if has_answer {
        text(dc, "Copy", ACT_COPY, C_SUB, fonts.caption, TXT_C);
        let insert_color = if card.is_active() { C_MUTED } else { C_SUB };
        text(dc, "Insert", ACT_INSERT, insert_color, fonts.caption, TXT_C);
        text(dc, "Dismiss", ACT_DISMISS, C_SUB, fonts.caption, TXT_C);
    }
}

/// Consent panel drawn inside the card: title, disclosure/warning and the two
/// custom hit-tested buttons (Allow / Cancel).
fn paint_consent(dc: HDC, fonts: &Fonts, title: &str, body: &str) {
    text(dc, title, [29, 250, 300, 24], C_TEXT, fonts.heading, TXT_L);
    // Single line breaks between paragraphs so the whole disclosure fits.
    let compact = body.replace("\n\n", "\n");
    text_wrap(dc, &compact, [29, 278, 382, 122], C_SUB, fonts.small);
    rr(dc, CONSENT_CANCEL, 8, C_WHITE, Some(C_BORDER));
    text(dc, "Cancel", CONSENT_CANCEL, C_TEXT, fonts.label, TXT_C);
    rr(dc, CONSENT_ALLOW, 8, C_ACCENT, None);
    text(dc, "Allow", CONSENT_ALLOW, C_WHITE, fonts.label, TXT_C);
}

/// Put `text` on the Windows clipboard as Unicode text.
fn clipboard_set(text: &str) -> bool {
    use windows::Win32::Foundation::GlobalFree;
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    // SAFETY: plain Win32 clipboard and global-memory calls; the system copies
    // the buffer in SetClipboardData and owns the handle on success.
    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let Ok(h) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) else {
            let _ = CloseClipboard();
            return false;
        };
        let ptr = GlobalLock(h);
        if ptr.is_null() {
            let _ = GlobalFree(Some(h));
            let _ = CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr as *mut u16, wide.len());
        let _ = GlobalUnlock(h);
        let ok = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(h.0))).is_ok();
        if !ok {
            let _ = GlobalFree(Some(h));
        }
        let _ = CloseClipboard();
        ok
    }
}

/// Answer actions under the task card (Copy / Insert / Dismiss).
fn click_answer(ui: &mut Ui, x: i32, y: i32) {
    let Some(answer) = ui.card.answer.clone() else {
        return;
    };
    if in_rect(x, y, ACT_COPY) {
        if clipboard_set(&answer) {
            history(ui, "Answer copied to the clipboard.");
        } else {
            history(ui, "Could not copy the answer to the clipboard.");
        }
    } else if in_rect(x, y, ACT_INSERT) {
        if ui.card.is_active() {
            history(ui, "Wait for the task to finish before inserting its answer.");
        } else {
            let _ = ui.worker.send(ToWorker::InsertAnswer(answer));
        }
    } else if in_rect(x, y, ACT_DISMISS) {
        ui.card.dismiss_answer();
        card_changed(ui);
    }
}

fn paint_main(dc: HDC, hwnd: HWND, _w: i32, _h: i32) {
    // Design-space size; clipped to the window's physical rect.
    solid(dc, [0, 0, WIN_W, H_SETTINGS], C_BG);
    let (
        fonts,
        open,
        mode,
        talk_keys,
        card,
        demo_model,
        summary,
        ready,
        brain_connected,
        consent,
        stopping,
        chatgpt_state,
        checking_chatgpt,
        python_ok,
    ) = with_ui(|ui| {
        (
            ui.fonts,
            ui.settings_open,
            ui.settings.mode,
            ui.talk_keys.clone(),
            ui.card.clone(),
            ui.settings.model == app::DEMO_MODEL,
            ui.model_summary.clone(),
            ui.ready.clone(),
            ui.brain_connected,
            ui.consent.as_ref().map(|p| (p.title.clone(), p.text.clone())),
            ui.stopping,
            ui.chatgpt_state,
            ui.checking_chatgpt,
            ui.python_ok,
        )
    })
    .unwrap_or_else(|| {
        (
            stock_fonts(),
            false,
            Mode::Background,
            "Ctrl+Space".to_string(),
            app::CardModel::default(),
            false,
            String::new(),
            Readiness {
                label: String::new(),
                hint: String::new(),
                color: C_MUTED,
            },
            false,
            None,
            false,
            None,
            false,
            true,
        )
    });

    // Header: leaf mark, name, status dot (the text is the STATIC) and outline gear.
    // SAFETY: antialiased shapes in our own memory DC; GDI+ is started in run_inner.
    unsafe {
        let _ = win::aa::leaf_aa(dc, 33, 30, 23, rgb(C_ACCENT), rgb(C_ACCENT_HI));
    }
    text(dc, "Freefall", [48, 14, 110, 30], C_TEXT, fonts.title, TXT_L);

    // Status dot: colour follows the status text and sits just left of it.
    let status = get_text(hwnd, ID_STATUS);
    let lower = status.to_lowercase();
    let dot = if lower.contains("waiting") || lower.contains("idle") {
        C_AMBER
    } else if lower.contains("listen")
        || lower.contains("transcrib")
        || lower.contains("think")
        || lower.contains("work")
        || lower.contains("starting")
        || lower.contains("connected")
    {
        C_ACCENT
    } else if lower.contains("done") {
        C_GREEN
    } else if lower.contains("error") || lower.contains("fail") || lower.contains("cannot") {
        C_RED
    } else {
        C_MUTED
    };
    let tw = text_width(dc, &status, fonts.status).min(220);
    let dot_x = (382 - tw - 11).max(168) as f32;
    // SAFETY: an antialiased 7 px dot in our own memory DC.
    unsafe {
        let _ = win::aa::rr_alpha_aa(dc, dot_x - 3.5, 29.0 - 3.5, 7.0, 7.0, 3.5, argb(dot, 0xFF));
    }
    text(dc, &status, [160, 15, 222, 28], C_SUB, fonts.status, TXT_R);

    // Ask bar: soft gray field, orange ring mic, placeholder EDIT, key cap / Send.
    rr(dc, [16, 56, 408, 49], 13, C_FIELD, Some(C_FIELD_BORDER));
    // SAFETY: the mic badge in our own memory DC.
    unsafe {
        let _ = win::aa::stroke_circle_aa(dc, 41.0, 80.0, 16.9, 2.2, argb(C_ACCENT, 0xFF));
        let _ = win::aa::mic_aa(dc, 41.0, 80.0, 15.0, rgb(C_ACCENT));
    }
    let ask_empty = get_text(hwnd, ID_ASK).trim().is_empty();
    if ask_empty {
        let tw = text_width(dc, &talk_keys, fonts.mono);
        let cap_w = (tw + 20).max(66);
        let x = 414 - cap_w;
        rr(dc, [x, 68, cap_w, 25], 7, C_WHITE, Some(C_BORDER));
        text(dc, &talk_keys, [x, 68, cap_w, 25], C_SUB, fonts.mono, TXT_C);
    }

    // Segmented mode control, its description, and the divider above the card.
    rr(dc, [16, 120, 408, 34], 10, C_TRACK, None);
    text(dc, mode_help(mode), [18, 162, 404, 22], C_SUB, fonts.small, TXT_L);
    solid(dc, [0, 196, WIN_W, 1], C_HAIR);

    // "Now": running state on the left; the active model and its readiness
    // dot stay visible on the right even while the settings sheet is folded.
    text(dc, "Now", [18, 213, 44, 20], C_MUTED, fonts.caption, TXT_L);
    if stopping {
        text(dc, "Stopping…", [60, 213, 100, 20], C_MUTED, fonts.caption, TXT_L);
    } else if card.is_active() {
        text(dc, "Running", [60, 213, 100, 20], C_ACCENT, fonts.caption, TXT_L);
    }
    if !summary.is_empty() {
        let mw = text_width(dc, &summary, fonts.tiny).min(238);
        let mdot_x = (422 - mw - 9).max(175) as f32;
        // SAFETY: an antialiased 6 px readiness dot in our own memory DC.
        unsafe {
            let _ = win::aa::rr_alpha_aa(
                dc,
                mdot_x - 3.0,
                223.0 - 3.0,
                6.0,
                6.0,
                3.0,
                argb(dot_color(ready.color), 0xFF),
            );
        }
        text(dc, &summary, [180, 211, 242, 24], C_SUB, fonts.tiny, TXT_R);
    }

    // Task card (title row with the always-visible Stop pill, steps, notes) or
    // an in-window consent prompt in its place.
    rr(dc, CARD_R, 12, C_CARD, None);
    if let Some((title, body)) = &consent {
        paint_consent(dc, &fonts, title, body);
    } else {
        let info = CardInfo {
            talk_keys: &talk_keys,
            demo_model,
            summary: &summary,
            ready: &ready,
            brain_connected,
        };
        paint_card(dc, &fonts, &card, &info);
    }

    // Settings sheet (gear): fields, switches, Save.
    if open {
        solid(dc, [0, 488, WIN_W, 1], C_HAIR);
        text(dc, "Task model", [20, 498, 250, 16], C_MUTED, fonts.tiny, TXT_L);
        rr(dc, [20, 516, 254, 30], 8, C_FIELD, Some(C_FIELD_BORDER));
        text(
            dc,
            "Speech to text  ·  Auto or choose",
            [20, 556, 254, 16],
            C_MUTED,
            fonts.tiny,
            TXT_L,
        );
        for (y, title) in [(498, "Task API key"), (556, "Voice API key")] {
            text(dc, title, [284, y, 80, 16], C_MUTED, fonts.tiny, TXT_L);
            rr(dc, [284, y + 18, 136, 30], 8, C_FIELD, Some(C_FIELD_BORDER));
        }
        text(
            dc,
            "Private mode  ·  optional app name",
            [20, 614, 400, 16],
            C_MUTED,
            fonts.tiny,
            TXT_L,
        );
        rr(dc, [20, 632, 400, 30], 8, C_FIELD, Some(C_FIELD_BORDER));
        solid(dc, [20, 700, 400, 1], C_HAIR);
        // Status of the model currently in the Task model field (draft), e.g.
        // "API key saved / OPENAI_COMPATIBLE_API_KEY" or "ChatGPT connected".
        let draft_model = get_text(hwnd, ID_MODEL).trim().to_string();
        let draft = readiness_for(&draft_model, chatgpt_state, checking_chatgpt, python_ok);
        text(dc, &draft.label, [222, 706, 118, 16], draft.color, fonts.tiny, TXT_C);
        let detail = if draft_model.starts_with("chatgpt:") || draft_model.starts_with("codex:") {
            match chatgpt_state {
                Some(0) => "Codex sign-in ready".to_string(),
                Some(2) => "Install Codex".to_string(),
                Some(3) => "Click Sign in ChatGPT".to_string(),
                _ => "Click Connect ChatGPT".to_string(),
            }
        } else if app::key_env(&draft_model).is_some() {
            if draft.color == C_GREEN {
                "Credential Manager".to_string()
            } else {
                "Add key & Save".to_string()
            }
        } else if draft_model.is_empty() || draft_model == app::DEMO_MODEL {
            "No key needed".to_string()
        } else {
            draft.hint.clone()
        };
        text(dc, &detail, [222, 722, 118, 16], C_MUTED, fonts.tiny, TXT_C);
    }
}
/// Owner-drawn controls: the gear, Stop pill, mode segments, switches and Save.
fn draw_item(ui: &Ui, dis: &DRAWITEMSTRUCT) {
    let id = dis.CtlID as i32;
    let pressed = (dis.itemState.0 & ODS_SELECTED.0) != 0;
    let r = dis.rcItem;
    // Owner-drawn buttons get physical pixels; draw in design pixels (helpers scale).
    let s = ui_scale();
    let (x, y, w, h) = (
        (r.left as f32 / s).round() as i32,
        (r.top as f32 / s).round() as i32,
        ((r.right - r.left) as f32 / s).round() as i32,
        ((r.bottom - r.top) as f32 / s).round() as i32,
    );
    let dc = dis.hDC;
    let behind = if (ID_MODE_BASE..ID_MODE_BASE + 4).contains(&id) {
        C_TRACK
    } else if id == ID_STOP {
        C_CARD
    } else {
        C_BG
    };
    // SAFETY: our own button DC; paint the parent's surface behind the rounded shape.
    unsafe {
        let b = CreateSolidBrush(behind);
        FillRect(dc, &r, b);
        let _ = DeleteObject(b.into());
    }
    match id {
        ID_GEAR => {
            // Thin outline gear (rings, hub and eight teeth), with a soft hover wash.
            if pressed {
                rr(dc, [x, y, w, h], 6, C_HOVER, None);
            }
            // SAFETY: antialiased gear in our own button DC.
            unsafe {
                let _ = win::aa::gear_aa(dc, x + w / 2, y + h / 2, 9, rgb(C_SUB));
            }
        }
        ID_STOP => {
            let active = ui.card.is_active() || ui.stopping;
            let fill = if pressed { C_PRESS } else { C_WHITE };
            rr(dc, [x, y, w, h], h / 2, fill, Some(C_BORDER));
            // Red rounded square while active/stopping; muted square while idle.
            let glyph = if active { C_RED } else { C_TRACK_OFF };
            rr(dc, [x + 9, y + (h - 9) / 2, 9, 9], 2, glyph, None);
            text(
                dc,
                &hwnd_text(dis.hwndItem),
                [x + 23, y, w - 25, h],
                if active { C_TEXT } else { C_MUTED },
                ui.fonts.label,
                TXT_L,
            );
        }
        ID_SEND => {
            rr(
                dc,
                [x, y, w, h],
                h / 2,
                if pressed { C_ACCENT_HOVER } else { C_ACCENT },
                None,
            );
            text(
                dc,
                &hwnd_text(dis.hwndItem),
                [x, y, w, h],
                C_WHITE,
                ui.fonts.label,
                TXT_C,
            );
        }
        ID_SAVE | ID_CHATGPT => {
            let fill = if pressed { C_PRESS } else { C_WHITE };
            rr(dc, [x, y, w, h], 8, fill, Some(C_BORDER));
            let label = hwnd_text(dis.hwndItem);
            let color = if id == ID_SAVE && label.starts_with("Saved") {
                C_GREEN
            } else {
                C_TEXT
            };
            text(dc, &label, [x, y, w, h], color, ui.fonts.button, TXT_C);
        }
        ID_TEST_TASK | ID_TEST_VOICE => {
            let fill = if pressed { C_PRESS } else { C_WHITE };
            rr(dc, [x, y, w, h], 6, fill, Some(C_BORDER));
            text(dc, &hwnd_text(dis.hwndItem), [x, y, w, h], C_TEXT, ui.fonts.tiny, TXT_C);
        }
        id if (ID_MODE_BASE..ID_MODE_BASE + 4).contains(&id) => {
            let idx = (id - ID_MODE_BASE) as usize;
            let m = MODE_ORDER.get(idx).copied().unwrap_or(Mode::Background);
            let enabled = mode_enabled(m, ui.settings.drive_allowed);
            let selected = enabled && ui.settings.mode == m;
            if selected {
                // White pill with a soft drop shadow on the sunken track.
                // SAFETY: alpha shadow and pill in our own button DC.
                unsafe {
                    let _ = win::aa::rr_alpha_aa(
                        dc,
                        x as f32 - 1.0,
                        y as f32 + 1.0,
                        w as f32 + 2.0,
                        h as f32 + 1.0,
                        9.0,
                        0x0A00_0000,
                    );
                    let _ = win::aa::rr_alpha_aa(dc, x as f32, y as f32 + 1.0, w as f32, h as f32, 8.0, 0x1400_0000);
                }
                rr(dc, [x, y, w, h], 8, if pressed { C_HOVER } else { C_SEL }, None);
                text(
                    dc,
                    &hwnd_text(dis.hwndItem),
                    [x, y, w, h],
                    C_TEXT,
                    ui.fonts.label,
                    TXT_C,
                );
            } else {
                let fg = if !enabled {
                    C_MUTED
                } else if pressed {
                    C_TEXT
                } else {
                    C_CHIP
                };
                text(dc, &hwnd_text(dis.hwndItem), [x, y, w, h], fg, ui.fonts.small, TXT_C);
            }
        }
        ID_DRIVE | ID_SPEAK => {
            let checked = if id == ID_DRIVE {
                ui.drive_checked
            } else {
                ui.speak_checked
            };
            let cy = y + (h - 20) / 2;
            let track = if checked { C_ACCENT } else { C_TRACK_OFF };
            rr(dc, [x + 2, cy, 36, 20], 10, track, None);
            let kx = if checked { x + 2 + 36 - 18 } else { x + 4 };
            // SAFETY: an antialiased 16px knob in our own button DC.
            unsafe {
                let _ = win::aa::circle_aa(dc, kx + 8, cy + 10, 8, rgb(C_WHITE));
            }
            text(
                dc,
                &hwnd_text(dis.hwndItem),
                [x + 46, y, w - 46, h],
                C_TEXT,
                ui.fonts.small,
                TXT_L,
            );
        }
        _ => {}
    }
}

extern "system" fn main_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    guarded(h, msg, wp, lp, main_proc_inner)
}

/// A panic in a window procedure would unwind through user32 and kill the
/// process (0xc000041d); catch it and let the default handler answer instead.
fn guarded(
    h: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    f: extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) -> LRESULT {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(h, msg, wp, lp))) {
        Ok(r) => r,
        Err(_) => {
            // SAFETY: default handling of the same message.
            unsafe { DefWindowProcW(h, msg, wp, lp) }
        }
    }
}

extern "system" fn main_proc_inner(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_FLUSH_PAINT => {
            flush_paint(h);
            LRESULT(0)
        }
        WM_REPAINT_MAIN => {
            repaint_main(h);
            LRESULT(0)
        }
        WM_WAKE => {
            with_ui(drain_worker);
            flush_paint(h);
            LRESULT(0)
        }
        WM_NCCALCSIZE => {
            // Frameless popover: keep the whole window rect as client area.
            if wp.0 != 0 {
                LRESULT(0)
            } else {
                // SAFETY: default handling.
                unsafe { DefWindowProcW(h, msg, wp, lp) }
            }
        }
        WM_GETMINMAXINFO => {
            // WS_THICKFRAME keeps the DWM shadow, so pin the size: no resize or Snap.
            if lp.0 != 0 {
                // SAFETY: Windows passes a valid MINMAXINFO for this message.
                let mmi = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                mmi.ptMinTrackSize = POINT {
                    x: px(WIN_W),
                    y: px(400),
                };
                mmi.ptMaxTrackSize = POINT {
                    x: px(WIN_W),
                    y: px(800),
                };
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            // Drag by the header; everything else is client (no resize edges).
            let mut p = POINT::default();
            // SAFETY: plain cursor read and a point conversion on our own window.
            unsafe {
                let _ = GetCursorPos(&mut p);
                let _ = ScreenToClient(h, &mut p);
            }
            if p.y < px(50) {
                LRESULT(HTCAPTION as isize)
            } else {
                LRESULT(HTCLIENT as isize)
            }
        }
        WM_NCLBUTTONDBLCLK => LRESULT(0),
        // Never let the default non-client frame paint over our rounded popover.
        WM_NCACTIVATE => LRESULT(1),
        WM_NCPAINT => LRESULT(0),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint_window(h);
            LRESULT(0)
        }
        WM_PRINT | WM_PRINTCLIENT => {
            // PrintWindow / thumbnails: paint the popover into the caller's DC.
            // WM_PRINT then lets DefWindowProc print every child control too.
            let dc = HDC(wp.0 as *mut _);
            let mut rc = RECT::default();
            // SAFETY: our own window and the caller-provided DC.
            unsafe {
                let _ = GetClientRect(h, &mut rc);
                paint_main(dc, h, rc.right.max(1), rc.bottom.max(1));
                if msg == WM_PRINT {
                    DefWindowProcW(h, msg, wp, lp)
                } else {
                    LRESULT(0)
                }
            }
        }
        WM_CTLCOLOREDIT => {
            let dc = HDC(wp.0 as *mut _);
            // SAFETY: a device context from our own child edit.
            unsafe {
                SetTextColor(dc, C_TEXT);
                SetBkColor(dc, C_FIELD);
            }
            LRESULT(PAL.with(|p| p.field.0 as isize))
        }
        WM_CTLCOLORSTATIC => {
            let dc = HDC(wp.0 as *mut _);
            // SAFETY: the child control that sent this message.
            let id = unsafe { GetDlgCtrlID(HWND(lp.0 as *mut _)) };
            if id == ID_HISTORY {
                unsafe {
                    SetTextColor(dc, C_HIST_TEXT);
                    SetBkColor(dc, C_HIST);
                }
                LRESULT(PAL.with(|p| p.hist.0 as isize))
            } else if id == ID_HINT {
                // Placeholder over the ask field: the field's own brush, so no box shows.
                unsafe {
                    SetTextColor(dc, C_HINT);
                    SetBkColor(dc, C_FIELD);
                }
                LRESULT(PAL.with(|p| p.field.0 as isize))
            } else {
                // The status line sits on the solid header; an opaque brush in the
                // header colour clears old glyphs when the text changes.
                unsafe {
                    SetBkMode(dc, OPAQUE);
                    SetBkColor(dc, C_BG);
                    SetTextColor(dc, C_SUB);
                }
                LRESULT(PAL.with(|p| p.bg.0 as isize))
            }
        }
        WM_CTLCOLORBTN => LRESULT(PAL.with(|p| p.bg.0 as isize)),
        WM_DRAWITEM => {
            // SAFETY: Windows passes a valid DRAWITEMSTRUCT for our owner-drawn buttons.
            let dis = unsafe { &*(lp.0 as *const DRAWITEMSTRUCT) };
            if with_ui(|ui| draw_item(ui, dis)).is_none() {
                // A synchronous notification can interrupt another UI update.
                // Retry after it returns. Never retain the DRAWITEMSTRUCT pointer.
                REPAINT_PENDING.with(|pending| pending.set(true));
            }
            LRESULT(1)
        }
        WM_TRAY => {
            match lp.0 as u32 {
                WM_LBUTTONUP => toggle_main(h),
                WM_RBUTTONUP => tray_menu(h),
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let (id, code) = ((wp.0 & 0xFFFF) as i32, (wp.0 >> 16) as u32);
            if id == ID_ASK && code == 0x0300 {
                // EN_CHANGE: the placeholder shows only while the ask field is empty;
                // the right slot swaps between the hot-key cap and the Send button.
                let empty = get_text(h, ID_ASK).trim().is_empty();
                // SAFETY: our own child static and window.
                unsafe {
                    let _ = ShowWindow(item(h, ID_HINT), if empty { SW_SHOW } else { SW_HIDE });
                    let _ = ShowWindow(item(h, ID_SEND), if empty { SW_HIDE } else { SW_SHOWNA });
                    let slot = scaled_rect([300, 60, 118, 40]);
                    let slot = RECT {
                        left: slot[0],
                        top: slot[1],
                        right: slot[0] + slot[2],
                        bottom: slot[1] + slot[3],
                    };
                    let _ = InvalidateRect(Some(h), Some(&slot), false);
                    // A protected window can remain occluded to the compositor.
                    // Flush the dirty edit/button regions after EN_CHANGE returns.
                    let _ = PostMessageW(Some(h), WM_FLUSH_PAINT, WPARAM(0), LPARAM(0));
                }
            }
            let handled = with_ui(|ui| {
                on_command(ui, id, code);
                drain_worker(ui); // what arrived while a message box was up
            });
            if handled.is_some() {
                flush_paint(h);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let s = ui_scale();
            let x = (((lp.0 & 0xffff) as i32) as f32 / s).round() as i32;
            let y = ((((lp.0 >> 16) & 0xffff) as i32) as f32 / s).round() as i32;
            with_ui(|ui| {
                if ui.consent.is_some() {
                    // The prompt owns the card: only Allow / Cancel respond.
                    if in_rect(x, y, CONSENT_ALLOW) {
                        answer_consent(ui, true);
                    } else if in_rect(x, y, CONSENT_CANCEL) {
                        answer_consent(ui, false);
                    }
                    return;
                }
                if (21..62).contains(&x) && (62..99).contains(&y) {
                    talk_start(ui, true);
                } else if ui.card.is_empty() && !ui.settings_open && in_rect(x, y, READY_RECT) {
                    toggle_settings(ui);
                } else {
                    click_answer(ui, x, y);
                }
            });
            LRESULT(0)
        }
        WM_HOTKEY if wp.0 as i32 == HOTKEY_TALK => {
            with_ui(|ui| talk_start(ui, false));
            LRESULT(0)
        }
        WM_TIMER => {
            match wp.0 {
                TIMER_TALK => with_ui(talk_poll),
                TIMER_COUNTDOWN => with_ui(countdown_tick),
                TIMER_CARD => with_ui(card_tick),
                TIMER_FRONT => with_ui(sample_front),
                TIMER_STATE => {
                    let result = with_ui(companion_tick);
                    if result.is_some() && unsafe { IsWindowVisible(h).as_bool() } {
                        flush_paint(h);
                    }
                    result
                }
                _ => None,
            };
            LRESULT(0)
        }
        WM_CLOSE => {
            // Closing the window hides it; Quit is in the icon's menu.
            // SAFETY: our own window.
            unsafe {
                let _ = ShowWindow(h, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            with_ui(|ui| {
                cancel_talk(ui);
                // Let ensure_brain/connect give up at their next check: Quit
                // must not hang up to 30 s while the brain is starting.
                ui.stop_requested.store(true, Ordering::Relaxed);
                let _ = ui.worker.send(ToWorker::Quit);
                answer_confirm(ui, false, false);
            });
            // SAFETY: removes our icon, ends the loop.
            unsafe {
                let nid = NOTIFYICONDATAW {
                    cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: h,
                    uID: 1,
                    ..Default::default()
                };
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}

/// Draw the frosted-glass confirmation pill into a 32-bit premultiplied ARGB
/// buffer and present it with UpdateLayeredWindow at screen position (x, y).
fn update_confirm_window(h: HWND, x: i32, y: i32) {
    let (summary, seconds) = CONFIRM.with(|c| match &*c.borrow() {
        Some((s, until)) => {
            let left = until.saturating_duration_since(Instant::now()).as_secs_f64();
            (s.clone(), (left.ceil() as i64).max(0))
        }
        None => (String::new(), 0),
    });
    let w = CONF_W as usize;
    let hgt = CONF_H as usize;
    let mut buf: Vec<u32> = vec![0; w * hgt];
    // SAFETY: buf outlives the Surface (dropped at the end of this block); GDI+ guard is alive.
    if let Some(s) = unsafe { win::aa::Surface::new(buf.as_mut_ptr() as *mut u8, CONF_W, CONF_H) } {
        let ox = PILL_X as f32;
        let oy = PILL_Y as f32;
        // Soft layered drop shadow in the transparent margin around the pill.
        s.fill_round(ox - 8.0, oy + 6.0, 456.0, 62.0, 31.0, 0x0D000000);
        s.fill_round(ox - 5.0, oy + 5.0, 450.0, 60.0, 30.0, 0x14000000);
        s.fill_round(ox - 3.0, oy + 4.0, 446.0, 58.0, 29.0, 0x1A000000);
        s.fill_round(ox - 1.0, oy + 2.0, 442.0, 56.0, 28.0, 0x1C000000);
        // Frosted white glass: 95% opaque body (crisp text on any desktop), a top
        // sheen and a thin rim so the edge stays defined on light backgrounds too.
        s.fill_round(ox, oy, 440.0, 56.0, 28.0, 0xF4FFFFFF);
        s.fill_round(ox + 1.5, oy + 1.5, 437.0, 25.0, 12.5, 0x50FFFFFF);
        s.stroke_round(ox + 0.75, oy + 0.75, 438.5, 54.5, 27.25, 1.0, 0x24000000);
        // Countdown: thick amber ring with a bold dark number.
        s.stroke_circle(ox + 30.0, oy + 28.0, 16.5, 3.4, 0xFFE5A83A);
        s.text(
            &format!("{seconds}"),
            ox + 12.0,
            oy,
            36.0,
            56.0,
            16.0,
            true,
            1,
            0xFF15171C,
        );
        // "Press Search" bold, with "in N s" right after it (dynamic, so short
        // and long summaries both read naturally), clipped before the divider.
        s.text(&summary, ox + 58.0, oy, 150.0, 56.0, 18.0, true, 0, 0xFF15171C);
        let sw = s.measure(&summary, 18.0, true).min(150.0);
        let cx = (58.0 + sw + 14.0).min(216.0);
        s.text(
            &format!("in {seconds} s"),
            ox + cx,
            oy,
            74.0,
            56.0,
            17.0,
            false,
            0,
            0xFF4A4F59,
        );
        // Divider, gray Cancel pill with bold label, orange Now.
        s.fill_round(ox + 296.0, oy + 16.0, 1.0, 24.0, 0.0, 0x30000000);
        s.fill_round(ox + 302.0, oy + 11.0, 72.0, 34.0, 17.0, 0x1F000000);
        s.text("Cancel", ox + 302.0, oy + 11.0, 72.0, 34.0, 16.0, true, 1, 0xFF15171C);
        s.text("Now", ox + 378.0, oy + 11.0, 60.0, 34.0, 17.0, true, 1, 0xFFEC5A2E);
    }
    // SAFETY: our own layered window; buf and the DIB outlive the call.
    unsafe {
        let mem = CreateCompatibleDC(None);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: CONF_W,
                biHeight: -CONF_H,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        if let Ok(hbm) = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            std::ptr::copy_nonoverlapping(buf.as_ptr(), bits as *mut u32, buf.len());
            let old = SelectObject(mem, hbm.into());
            let size = SIZE { cx: CONF_W, cy: CONF_H };
            let dst = POINT { x, y };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                h,
                None,
                Some(&dst),
                Some(&size),
                Some(mem),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(mem, old);
            let _ = DeleteObject(hbm.into());
        }
        let _ = DeleteDC(mem);
    }
}

extern "system" fn confirm_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    guarded(h, msg, wp, lp, confirm_proc_inner)
}

extern "system" fn confirm_proc_inner(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCCALCSIZE => {
            if wp.0 != 0 {
                LRESULT(0)
            } else {
                // SAFETY: default handling.
                unsafe { DefWindowProcW(h, msg, wp, lp) }
            }
        }
        // Client hits, not HTCAPTION: returning a caption hit would swallow
        // WM_LBUTTONDOWN into the system move loop and Cancel/Now would never fire.
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        // Clicking Now/Cancel must not take focus from the app the task is
        // driving: a key command after a confirmed press (Return, typing)
        // would otherwise go to Freefall instead of the target window.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCLBUTTONDBLCLK => LRESULT(0),
        WM_NCACTIVATE => LRESULT(1),
        WM_NCPAINT => LRESULT(0),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            // SAFETY: layered window painted by update_confirm_window.
            unsafe {
                let _ = ValidateRect(Some(h), None);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let wx = (lp.0 & 0xFFFF) as i16 as i32;
            let wy = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            // Pill-local coordinates (the window also holds the shadow margin).
            let x = wx - PILL_X;
            let y = wy - PILL_Y;
            let id = if (376..=442).contains(&x) && (6..=50).contains(&y) {
                ID_NOW
            } else if (294..=376).contains(&x) && (6..=50).contains(&y) {
                ID_CANCEL
            } else {
                0
            };
            if id != 0 {
                // Answer on the matching mouse-up: hiding the pill mid-click
                // used to leak a button-up and a cursor jump into the target.
                CONFIRM_PRESS.with(|c| c.set(id));
                // SAFETY: our own window; capture keeps the button-up.
                unsafe {
                    SetCapture(h);
                }
            } else {
                // Drag by the glass body (system move loop), then keep drawing
                // the next countdown frames at the new spot.
                // SAFETY: our own window; cursor point is only read.
                unsafe {
                    let _ = ReleaseCapture();
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let pos = LPARAM(((pt.y as isize) << 16) | (pt.x as usize as isize & 0xFFFF));
                    SendMessageW(h, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(pos));
                    let mut rc = RECT::default();
                    if GetWindowRect(h, &mut rc).is_ok() {
                        CONFIRM_POS.with(|c| c.set((rc.left, rc.top)));
                        update_confirm_window(h, rc.left, rc.top);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let id = CONFIRM_PRESS.with(|c| c.replace(0));
            if id != 0 {
                // SAFETY: our own window; release the capture taken on press.
                unsafe {
                    let _ = ReleaseCapture();
                }
                let wx = (lp.0 & 0xFFFF) as i16 as i32;
                let wy = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
                let x = wx - PILL_X;
                let y = wy - PILL_Y;
                let inside = if id == ID_NOW {
                    (376..=442).contains(&x) && (6..=50).contains(&y)
                } else {
                    (294..=376).contains(&x) && (6..=50).contains(&y)
                };
                if inside {
                    with_ui(|ui| answer_confirm(ui, id == ID_NOW, true));
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            CONFIRM_PRESS.with(|c| c.set(0));
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            with_ui(|ui| answer_confirm(ui, false, false));
            LRESULT(0)
        }
        // No WM_COMMAND approval path: a local process could post ID_NOW.
        WM_COMMAND => LRESULT(0),
        WM_CLOSE => {
            with_ui(|ui| answer_confirm(ui, false, false));
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}

const OVERLAY_W: i32 = 220;
const OVERLAY_H: i32 = 120;

/// Smooth radial glow composited over a premultiplied ARGB buffer:
/// alpha = strength * (1 - d^2)^2, dithered before quantising (stable per
/// pixel) so the 8-bit halo shows no visible bands. Premultiplied "over".
#[allow(clippy::too_many_arguments)]
fn paint_glow(buf: &mut [u32], w: usize, h: usize, cx: f32, cy: f32, radius: f32, rgb: u32, strength: f32) {
    let (cr, cg, cb) = (
        ((rgb >> 16) & 0xFF) as f32,
        ((rgb >> 8) & 0xFF) as f32,
        (rgb & 0xFF) as f32,
    );
    let x0 = (cx - radius).floor().max(0.0) as usize;
    let x1 = ((cx + radius).ceil() as usize).min(w - 1);
    let y0 = (cy - radius).floor().max(0.0) as usize;
    let y1 = ((cy + radius).ceil() as usize).min(h - 1);
    let inv = 1.0 / (radius * radius);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let d2 = (dx * dx + dy * dy) * inv;
            if d2 >= 1.0 {
                continue;
            }
            let f = 1.0 - d2;
            let a = (strength * f * f).clamp(0.0, 1.0) * 255.0;
            // Stable uniform noise in [0, 1) for dithering (no shimmer between frames).
            let mut hsh = (x as u32).wrapping_mul(374_761_393) ^ (y as u32).wrapping_mul(668_265_263);
            hsh = (hsh ^ (hsh >> 13)).wrapping_mul(1_274_126_177);
            let noise = ((hsh >> 8) & 0xFFFF) as f32 / 65_535.0;
            let a8 = (a + noise).floor().clamp(0.0, 255.0);
            let sr = (cr * a8 + 127.0) / 255.0;
            let sg = (cg * a8 + 127.0) / 255.0;
            let sb = (cb * a8 + 127.0) / 255.0;
            let px = &mut buf[y * w + x];
            let da = ((*px >> 24) & 0xFF) as f32;
            let k = 1.0 - a8 / 255.0;
            let oa = (a8 + da * k).min(255.0) as u32;
            let or = (sr + ((*px >> 16) & 0xFF) as f32 * k).min(255.0) as u32;
            let og = (sg + ((*px >> 8) & 0xFF) as f32 * k).min(255.0) as u32;
            let ob = (sb + (*px & 0xFF) as f32 * k).min(255.0) as u32;
            *px = (oa << 24) | (or << 16) | (og << 8) | ob;
        }
    }
}

/// Draw the companion (or pointer line) into a per-pixel alpha buffer and present
/// it with UpdateLayeredWindow, matching the README art: a smooth glow, an
/// antialiased teardrop leaf with a white rim and tilted highlight, rings for
/// Listening, glyphs drawn on the leaf (pause, !, check) and a dark pill label.
/// Position is owned by place_overlay.
fn update_overlay_window(h: HWND) {
    let (state, label) = with_ui(|ui| {
        if let Some((st, lb, _)) = &ui.companion {
            (st.clone(), lb.clone())
        } else if let Some((_, lb)) = &ui.point {
            ("Working".to_string(), lb.clone())
        } else {
            (String::new(), String::new())
        }
    })
    .unwrap_or_default();
    if state.is_empty() {
        // SAFETY: our own window.
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
        return;
    }
    let w = OVERLAY_W as usize;
    let hgt = OVERLAY_H as usize;
    let mut buf: Vec<u32> = vec![0; w * hgt];
    // Per-state palette: leaf fill, glow tint, label dot, glow strength.
    // The highlight is white at 40% over the fill (as measured on the README art).
    let (fill, halo, dotc, glow) = match state.as_str() {
        "Thinking" => (0xFFEE9475, 0xFFF79B7D, 0xFFF08763, 0.42_f32),
        "Paused" => (0xFFE9AB3B, 0xFFFFB01F, 0xFFE9AB3B, 0.50),
        "Error" => (0xFFE85A72, 0xFFEC6178, 0xFFEC6278, 0.50),
        "Done" => (0xFFE9724A, 0xFFFF6B3D, 0xFF67C58F, 0.46),
        _ => (0xFFE9724A, 0xFFFF6B3D, 0xFFFF6B3D, 0.50),
    };
    // Keep the companion on top of the main popover (both are topmost windows;
    // the most recently raised one wins, so re-assert on every state update).
    // SAFETY: our own layered window.
    unsafe {
        let _ = SetWindowPos(
            h,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
    let (cx, cy) = (110.0_f32, 36.0_f32);
    // Grounding contact shadow + smooth dithered colour glow, painted straight
    // into the buffer before GDI+ draws the crisp vector art on top of it.
    paint_glow(&mut buf, w, hgt, cx + 1.5, cy + 2.5, 32.0, 0x0B0C10, 0.30);
    paint_glow(&mut buf, w, hgt, cx, cy, 40.0, halo & 0x00FF_FFFF, glow);
    // SAFETY: buf outlives the Surface; GDI+ is started on this thread and
    // composites its drawing over the glow already in the buffer.
    if let Some(s) = unsafe { win::aa::Surface::new(buf.as_mut_ptr() as *mut u8, OVERLAY_W, OVERLAY_H) } {
        // Listening: two concentric terracotta rings around the leaf.
        if state == "Listening" {
            s.stroke_circle(cx, cy, 33.0, 2.6, 0x8CA2583C);
            s.stroke_circle(cx, cy, 24.5, 3.8, 0xF7A2583C);
        }
        // Leaf (42 px wide): fill, tilted white highlight, dark hairline + white rim.
        s.leaf(cx, cy, 42.0, fill, 0x66FFFFFF, 0xFFFFFFFF, 2.6);
        // State glyph directly on the leaf, as in the README strip: a soft dark
        // shadow pass first so the white stays crisp over fill and highlight.
        let passes = [(0.8_f32, 1.0_f32, 0x40000000u32), (0.0, 0.0, 0xFFFFFFFFu32)];
        match state.as_str() {
            "Paused" => {
                for (dx, dy, col) in passes {
                    s.fill_round(cx - 2.5 + dx, cy - 2.5 + dy, 4.6, 11.6, 2.3, col);
                    s.fill_round(cx + 4.5 + dx, cy - 2.5 + dy, 4.6, 11.6, 2.3, col);
                }
            }
            "Error" => {
                for (dx, dy, col) in passes {
                    s.fill_round(cx + 2.2 + dx, cy - 2.4 + dy, 2.9, 7.6, 1.45, col);
                    s.fill_circle(cx + 3.65 + dx, cy + 8.6 + dy, 1.9, col);
                }
            }
            "Done" => {
                for (dx, dy, col) in passes {
                    s.line(cx - 1.9 + dx, cy + 3.5 + dy, cx + 2.6 + dx, cy + 8.2 + dy, 2.8, col);
                    s.line(cx + 2.6 + dx, cy + 8.2 + dy, cx + 9.0 + dx, cy - 1.4 + dy, 2.8, col);
                }
            }
            _ => {}
        }
        // Label bubble: opaque dark pill (crisp text on any wallpaper), white
        // hairline, coloured dot, bold label, round knob with white rounded square.
        let tw = s.measure(&label, 15.0, true);
        let mut pwi = (59.0 + tw).ceil() as i32;
        if pwi % 2 != 0 {
            pwi += 1;
        }
        let pw = pwi.clamp(92, 210) as f32;
        let x0 = 110.0 - pw / 2.0;
        let (y0, bh) = (76.0_f32, 28.0_f32);
        s.fill_round(x0 + 1.0, y0 + 3.0, pw - 2.0, bh, 14.0, 0x3A000000);
        s.fill_round(x0, y0 + 1.0, pw, bh, 14.0, 0x26000000);
        s.fill_round(x0, y0, pw, bh, 14.0, 0xFF1E2027);
        s.stroke_round(x0 + 0.5, y0 + 0.5, pw - 1.0, bh - 1.0, 13.5, 1.0, 0x24FFFFFF);
        s.fill_circle(x0 + 16.0, y0 + 14.0, 4.0, dotc);
        s.text(&label, x0 + 28.0, y0, pw - 53.0, bh, 15.0, true, 0, 0xFFF3F4F7);
        let kx = x0 + pw - 15.0;
        s.fill_circle(kx, y0 + 14.0, 10.0, 0xFF3A3D47);
        s.stroke_circle(kx, y0 + 14.0, 9.5, 1.0, 0x1FFFFFFF);
        s.fill_round(kx - 4.0, y0 + 10.0, 8.0, 8.0, 2.0, 0xFFF3F4F7);
    }
    // SAFETY: our own layered window; buf and the DIB outlive the call. Position is
    // left unchanged (pptDst = None): place_overlay moves the window.
    unsafe {
        let mem = CreateCompatibleDC(None);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: OVERLAY_W,
                biHeight: -OVERLAY_H,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        if let Ok(hbm) = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            std::ptr::copy_nonoverlapping(buf.as_ptr(), bits as *mut u32, buf.len());
            let old = SelectObject(mem, hbm.into());
            let size = SIZE {
                cx: OVERLAY_W,
                cy: OVERLAY_H,
            };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                h,
                None,
                None,
                Some(&size),
                Some(mem),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(mem, old);
            let _ = DeleteObject(hbm.into());
        }
        let _ = DeleteDC(mem);
    }
}

extern "system" fn overlay_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    guarded(h, msg, wp, lp, overlay_proc_inner)
}

extern "system" fn overlay_proc_inner(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            // SAFETY: layered window presented by update_overlay_window.
            unsafe {
                let _ = ValidateRect(Some(h), None);
            }
            update_overlay_window(h);
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}

/// `app::icon_pixels` as an icon (32-bit with alpha).
fn freefall_icon(size: i32) -> HICON {
    let px = app::icon_pixels(size as u32);
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size, // top row first
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: a DIB of size*size 32-bit pixels filled from `px`; both bitmaps
    // are copied into the icon and deleted here.
    unsafe {
        let mut bits = std::ptr::null_mut();
        let Ok(color) = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        };
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u32, px.len());
        let mask = CreateBitmap(size, size, 1, 1, None);
        let icon = CreateIconIndirect(&ICONINFO {
            fIcon: true.into(),
            hbmMask: mask,
            hbmColor: color,
            ..Default::default()
        });
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon.unwrap_or_else(|_| LoadIconW(None, IDI_APPLICATION).unwrap_or_default())
    }
}

/// `[x, y, w, h]` of all monitors together, physical pixels.
fn virtual_screen() -> [i32; 4] {
    // SAFETY: plain metrics.
    unsafe {
        [
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        ]
    }
}

/// Add Guide ink (shown until `clear`, the next ask or Stop).
fn draw_ink(ui: &mut Ui, ink: app::Ink) {
    match ink {
        app::Ink::Clear => ui.inks.clear(),
        other => ui.inks.push(other),
    }
    let [x, y, w, h] = virtual_screen();
    // SAFETY: our own layered window.
    unsafe {
        if ui.inks.is_empty() {
            let _ = ShowWindow(ui.ink, SW_HIDE);
        } else {
            let _ = SetWindowPos(ui.ink, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = InvalidateRect(Some(ui.ink), None, true);
        }
    }
}

extern "system" fn ink_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    guarded(h, msg, wp, lp, ink_proc_inner)
}

extern "system" fn ink_proc_inner(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg != WM_PAINT {
        // SAFETY: default handling.
        return unsafe { DefWindowProcW(h, msg, wp, lp) };
    }
    let inks = with_ui(|ui| ui.inks.clone()).unwrap_or_default();
    let [ox, oy, _, _] = virtual_screen();
    let p = |q: [f64; 2]| (q[0] as i32 - ox, q[1] as i32 - oy);
    // SAFETY: painting our own window between BeginPaint and EndPaint; the
    // pen is created and deleted here, the null brush is a stock object.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(h, &mut ps);
        let key = CreateSolidBrush(KEY);
        FillRect(dc, &ps.rcPaint, key);
        let pen = CreatePen(PS_SOLID, 4, C_ACCENT);
        let old_pen = SelectObject(dc, pen.into());
        let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
        for ink in &inks {
            match *ink {
                app::Ink::Circle { center, radius } => {
                    let ((x, y), r) = (p(center), radius as i32);
                    let _ = Ellipse(dc, x - r, y - r, x + r, y + r);
                }
                app::Ink::Arrow { from, to } => {
                    let ((x1, y1), (x2, y2)) = (p(from), p(to));
                    let _ = MoveToEx(dc, x1, y1, None);
                    let _ = LineTo(dc, x2, y2);
                    // The head: two 14 px strokes at 30 degrees from the shaft.
                    let back = ((y1 - y2) as f64).atan2((x1 - x2) as f64);
                    for turn in [-0.52, 0.52] {
                        let a = back + turn;
                        let _ = MoveToEx(dc, x2, y2, None);
                        let _ = LineTo(dc, x2 + (14.0 * a.cos()) as i32, y2 + (14.0 * a.sin()) as i32);
                    }
                }
                app::Ink::Highlight { rect } => {
                    let (x, y) = p([rect[0], rect[1]]);
                    let _ = Rectangle(dc, x, y, x + rect[2] as i32, y + rect[3] as i32);
                }
                app::Ink::Clear => {}
            }
        }
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        let _ = DeleteObject(pen.into());
        let _ = DeleteObject(key.into());
        let _ = EndPaint(h, &ps);
    }
    LRESULT(0)
}

fn register(name: PCWSTR, proc_: WNDPROC, background: HBRUSH) -> Result<(), String> {
    // SAFETY: a class for this module's windows.
    unsafe {
        let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = WNDCLASSW {
            lpfnWndProc: proc_,
            hInstance: instance.into(),
            lpszClassName: name,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: background,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err("window class".into());
        }
    }
    Ok(())
}

fn window(
    ex: WINDOW_EX_STYLE,
    class: PCWSTR,
    title: &str,
    style: WINDOW_STYLE,
    r: [i32; 4],
    owner: Option<HWND>,
) -> Result<HWND, String> {
    // SAFETY: a top-level window of a class registered above.
    let h = unsafe {
        CreateWindowExW(
            ex,
            class,
            &wide(title),
            style,
            r[0],
            r[1],
            r[2],
            r[3],
            owner,
            None,
            None,
            None,
        )
    }
    .map_err(|e| e.to_string())?;
    // Freefall's own windows never reach the model's frames. FREEFALL_UI_CAPTURE=1
    // bypasses this for UI screenshots only; never set it in normal use.
    if dev_env("FREEFALL_UI_CAPTURE").is_none() {
        // SAFETY: our own window.
        unsafe {
            let _ = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE);
        }
    }
    Ok(h)
}

/// The app: returns the process exit code.
pub fn run() -> i32 {
    match run_inner() {
        Ok(()) => 0,
        Err(e) => {
            // SAFETY: an owner-less message box.
            unsafe { MessageBoxW(None, &wide(&e), w!("Freefall"), MB_ICONERROR) };
            1
        }
    }
}

fn run_inner() -> Result<(), String> {
    // One instance only: a second launch from the shortcut brings the running
    // popover forward instead of stacking a duplicate window (and a duplicate,
    // failing Ctrl+Space registration).
    // SAFETY: plain kernel/user calls; the mutex lives as long as the process.
    unsafe {
        let _mutex =
            windows::Win32::System::Threading::CreateMutexW(None, false, w!("Local\\FreefallAppSingleInstance")).ok();
        if windows::Win32::Foundation::GetLastError() == windows::Win32::Foundation::ERROR_ALREADY_EXISTS {
            if let Ok(h) = FindWindowW(w!("FreefallMain"), PCWSTR::null()) {
                if !h.0.is_null() {
                    let _ = ShowWindow(h, SW_SHOWNORMAL);
                    let _ = SetWindowPos(
                        h,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                    let _ = SetForegroundWindow(h);
                    let _ = PostMessageW(Some(h), WM_REPAINT_MAIN, WPARAM(0), LPARAM(0));
                }
            }
            return Ok(());
        }
    }
    win::init()?;
    // Scale the 440 px design (drawn for 125 % DPI) to this display's DPI;
    // FREEFALL_UI_SCALE overrides it for UI previews.
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() };
    let mut scale = dpi as f32 / 120.0;
    if let Some(v) = dev_env("FREEFALL_UI_SCALE").and_then(|v| v.into_string().ok()) {
        if let Ok(x) = v.trim().parse::<f32>() {
            if (0.5..=3.0).contains(&x) {
                scale = x;
            }
        }
    }
    win::aa::set_ui_scale(scale);
    // Keep the GDI+ guard alive until after the message loop; its Drop shuts GDI+ down.
    let _gdiplus = win::aa::startup().map_err(|e| format!("GDI+ startup failed ({e})"))?;
    let settings = load_settings();
    // SAFETY: a solid white brush shared by the popover and the confirmation pill.
    let bg = unsafe { CreateSolidBrush(C_BG) };
    register(w!("FreefallMain"), Some(main_proc), bg)?;
    register(w!("FreefallConfirm"), Some(confirm_proc), bg)?;
    register(w!("FreefallCompanion"), Some(overlay_proc), HBRUSH::default())?;
    register(w!("FreefallInk"), Some(ink_proc), HBRUSH::default())?;
    let main = window(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
        w!("FreefallMain"),
        "Freefall",
        WS_POPUP | WS_THICKFRAME | WS_CLIPCHILDREN,
        [CW_USEDEFAULT, 0, px(WIN_W), px(H_COMPACT)],
        None,
    )?;
    // Rounded corners, a native hairline border and the dark frame; the shadow
    // comes from WS_THICKFRAME with WM_NCCALCSIZE returning 0.
    // SAFETY: our own window; the attributes are plain values.
    unsafe {
        let dark: u32 = 0;
        let _ = DwmSetWindowAttribute(
            main,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const std::ffi::c_void,
            4,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            main,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const std::ffi::c_void,
            4,
        );
        let border = C_BORDER;
        let _ = DwmSetWindowAttribute(
            main,
            DWMWA_BORDER_COLOR,
            &border as *const _ as *const std::ffi::c_void,
            4,
        );
    }
    let fonts = Fonts::new();
    FONTS.with(|f| *f.borrow_mut() = Some(fonts));
    // The confirmation pill is a per-pixel alpha layered window (glass): painted
    // by update_confirm_window, with Cancel / Now hit-tested on mouse down.
    let confirm = window(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_NOACTIVATE,
        w!("FreefallConfirm"),
        "Freefall asks first",
        WS_POPUP | WS_THICKFRAME | WS_CLIPCHILDREN,
        [40, 40, CONF_W, CONF_H],
        Some(main),
    )?;
    let overlay = window(
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        w!("FreefallCompanion"),
        "",
        WS_POPUP,
        [0, 0, 220, 120],
        None,
    )?;
    // The companion is presented per-pixel via UpdateLayeredWindow (update_overlay_window),
    // so it must not use SetLayeredWindowAttributes colour-keying.
    let ink = window(
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
        w!("FreefallInk"),
        "",
        WS_POPUP,
        virtual_screen(),
        None,
    )?;
    // SAFETY: as the companion.
    unsafe { SetLayeredWindowAttributes(ink, KEY, 0, LWA_COLORKEY) }.map_err(|e| e.to_string())?;

    // Ctrl+Space, or Ctrl+Shift+Space when another program has it (as on a
    // Mac with more than one keyboard layout).
    // SAFETY: a hot key for our own window.
    let talk_keys = unsafe {
        if RegisterHotKey(Some(main), HOTKEY_TALK, MOD_CONTROL | MOD_NOREPEAT, VK_SPACE.0 as u32).is_ok() {
            "Ctrl+Space"
        } else if RegisterHotKey(
            Some(main),
            HOTKEY_TALK,
            MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
            VK_SPACE.0 as u32,
        )
        .is_ok()
        {
            "Ctrl+Shift+Space"
        } else if RegisterHotKey(
            Some(main),
            HOTKEY_TALK,
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            VK_SPACE.0 as u32,
        )
        .is_ok()
        {
            "Ctrl+Alt+Space"
        } else {
            "the talk keys (unavailable: another program has them)"
        }
    };
    let talk_keys_owned = talk_keys.to_string();
    build_main(main, &settings, talk_keys, &fonts);
    // SAFETY: our own window; the icons live as long as the process.
    unsafe {
        SendMessageW(
            main,
            WM_SETICON,
            Some(WPARAM(ICON_BIG as usize)),
            Some(LPARAM(freefall_icon(32).0 as isize)),
        );
        SendMessageW(
            main,
            WM_SETICON,
            Some(WPARAM(ICON_SMALL as usize)),
            Some(LPARAM(freefall_icon(16).0 as isize)),
        );
    }

    let (to_worker, worker_rx) = mpsc::channel();
    let (to_ui, ui_rx) = mpsc::channel::<ToUi>();
    let main_raw = main.0 as isize;
    let post = move |m: ToUi| {
        if to_ui.send(m).is_ok() {
            // SAFETY: posting to our own window (any thread may post).
            unsafe {
                let _ = PostMessageW(Some(HWND(main_raw as *mut _)), WM_WAKE, WPARAM(0), LPARAM(0));
            }
        }
    };
    let drive_checked = settings.drive_allowed;
    let speak_checked = settings.speak;
    let compat_label = compat_config_label();
    let python_ok = python_available();
    let ready = readiness_for(&settings.model, None, false, python_ok);
    let model_summary = app::model_label(&settings.model, &compat_label);
    let stop_requested = Arc::new(AtomicBool::new(false));
    let worker_stop = stop_requested.clone();
    let worker_settings = settings.clone();
    let poster: Arc<dyn Fn(ToUi) + Send + Sync> = Arc::new(post.clone());
    let (voice_tx, voice_rx) = mpsc::channel();
    std::thread::spawn(move || speaker(voice_rx));
    let worker_thread = std::thread::spawn(move || worker(worker_rx, post, worker_settings, worker_stop));
    UI.with(|u| {
        *u.borrow_mut() = Some(Ui {
            main,
            overlay,
            ink,
            inks: Vec::new(),
            confirm,
            worker: to_worker,
            from_worker: ui_rx,
            settings,
            talking: None,
            mic_mouse: false,
            recording_id: 0,
            released: None,
            talk_until: None,
            awaiting_transcript: false,
            front: None,
            voice: voice_tx,
            post: poster,
            session_consent: None,
            checking_chatgpt: false,
            chatgpt_state: None,
            testing_task: false,
            testing_voice: false,
            consent: None,
            ready,
            model_summary,
            compat_label,
            python_ok,
            brain_connected: false,
            stop_requested,
            status_until: None,
            save_flash_until: None,
            stopping: false,
            pending: None,
            point: None,
            fonts,
            talk_keys: talk_keys_owned,
            drive_checked,
            speak_checked,
            talk_overlay: false,
            settings_open: false,
            companion: None,
            card: app::CardModel::default(),
            card_ticking: false,
            stop_shown: false,
        })
    });
    // One noninteractive ChatGPT readiness check on startup (no login prompt):
    // fills the Connect button label and the Now-row readiness dot.
    with_ui(|ui| start_chatgpt_probe(ui, false));
    if dev_env("FREEFALL_UI_DEMO_CONSENT").is_some() {
        // UI preview only: shows the in-window consent panel with sample text.
        with_ui(|ui| {
            request_consent(
                ui,
                "Share with the configured OpenAI-compatible server?".into(),
                ui.settings.disclosure_text(),
                ConsentAction::SendTask("demo".into()),
            );
        });
    }
    if talk_keys.starts_with("the talk keys") {
        with_ui(|ui| {
            history(
                ui,
                "Voice hotkey unavailable: another app has Ctrl+Space, Ctrl+Shift+Space and Ctrl+Alt+Space. Hold the mic icon to talk.",
            )
        });
    }
    // SAFETY: timers on our own window; one hides transient companion states
    // (Done, Error), the other remembers which app the user was in.
    unsafe {
        SetTimer(Some(main), TIMER_STATE, 500, None);
        SetTimer(Some(main), TIMER_FRONT, 150, None);
    }
    if dev_env("FREEFALL_UI_DEMO_TASK").is_some() {
        // UI preview only: the README's task card ("Search for Jev") without a session.
        with_ui(|ui| {
            ui.card = app::CardModel::demo(Instant::now());
            card_changed(ui);
        });
    }
    if dev_env("FREEFALL_UI_DEMO_CONFIRM").is_some() {
        // UI preview only: shows the confirmation pill with sample text.
        // SAFETY: plain cursor move to a visible spot for a screenshot.
        unsafe {
            let _ = SetCursorPos(1200, 640);
        }
        with_ui(|ui| {
            let (tx, _rx) = mpsc::channel();
            show_confirm(ui, "Press Search".into(), Instant::now() + Duration::from_secs(30), tx);
        });
    }
    if let Some(state) = dev_env("FREEFALL_UI_DEMO_COMPANION").and_then(|v| v.into_string().ok()) {
        if !state.is_empty() {
            // UI preview only: shows one companion state at a fixed spot.
            // SAFETY: plain cursor move to a visible spot for a screenshot.
            unsafe {
                let _ = SetCursorPos(1650, 480);
            }
            with_ui(|ui| {
                let label = match state.as_str() {
                    "Error" => "Can't find Search".to_string(),
                    "Done" => "Done".to_string(),
                    "Paused" => "Paused".to_string(),
                    "Listening" => "Listening".to_string(),
                    "Thinking" => "Thinking".to_string(),
                    other => other.to_string(),
                };
                set_companion(ui, &state, label, None);
            });
        }
    }
    // SAFETY: our icon on our window; the message loop owns the thread.
    unsafe {
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: main,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: freefall_icon(GetSystemMetrics(SM_CXSMICON)),
            ..Default::default()
        };
        let tip: Vec<u16> = "Freefall".encode_utf16().collect();
        nid.szTip[..tip.len()].copy_from_slice(&tip);
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        toggle_main(main);
        let mut msg = MSG::default();
        // -1 from GetMessageW is an error, not a message (as_bool would spin).
        while crate::hooks::pumped(GetMessageW(&mut msg, None, 0, 0).0) == crate::hooks::Pumped::Message {
            // Enter in the ask field sends.
            if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_RETURN.0 as usize && msg.hwnd == item(main, ID_ASK) {
                with_ui(|ui| {
                    on_command(ui, ID_SEND, 0);
                    drain_worker(ui);
                });
                continue;
            }
            if IsDialogMessageW(main, &msg).as_bool() || IsDialogMessageW(confirm, &msg).as_bool() {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    // Quit was sent on WM_DESTROY: wait for the worker to stop the brain it started.
    let _ = worker_thread.join();
    Ok(())
}
