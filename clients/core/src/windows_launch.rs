//! Windows `open`: `ShellExecuteW` first, then a cached Start-menu
//! (`Get-StartApps`) lookup feeding `IApplicationActivationManager` for Store apps.

use serde_json::{Value, json};
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Shell::{AO_NONE, ApplicationActivationManager, IApplicationActivationManager, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

/// Balances a successful `CoInitializeEx` with `CoUninitialize` on scope exit.
/// A thread that already has COM in another mode (`RPC_E_CHANGED_MODE`) is left untouched.
struct ComGuard {
    uninitialize: bool,
}

impl ComGuard {
    fn init(name: &str) -> Result<Self, String> {
        // SAFETY: called on the thread that uses COM and balanced in `Drop`.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Ok(Self { uninitialize: true })
        } else if hr == RPC_E_CHANGED_MODE {
            // COM is already initialized on this thread with another model (e.g. MTA).
            Ok(Self { uninitialize: false })
        } else {
            Err(format!("open_failed: {name}: COM initialization failed ({hr:?})"))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninitialize {
            // SAFETY: pairs with the successful CoInitializeEx on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Opens `name` with the shell; if the shell reports the target was not found
/// or has no association (2, 3, 31), falls back to activating a uniquely matched
/// Store app. Returns `{ via: "shell", opened }` or
/// `{ via: "apps-folder", opened, pid }`.
pub(super) fn open(name: &str) -> Result<Value, String> {
    if name.trim().is_empty() || name.contains('\0') {
        return Err("open_failed: invalid name".into());
    }
    let file = HSTRING::from(name);
    // SAFETY: the UTF-16 strings remain live throughout the call.
    let code =
        unsafe { ShellExecuteW(None, w!("open"), &file, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) }.0 as isize;
    if code > 32 {
        return Ok(json!({ "via": "shell", "opened": name }));
    }
    // Only try a Store app when the shell couldn't find the requested target.
    if matches!(code, 2 | 3 | 31)
        && let Some(id) = start_app_id(name)
    {
        let id = HSTRING::from(id);
        // Initializes COM for this thread if needed; dropped after activation.
        let _com = ComGuard::init(name)?;
        // SAFETY: `_com` ensures COM is initialized on this thread; the ID lives through activation.
        let pid = unsafe {
            CoCreateInstance::<_, IApplicationActivationManager>(
                &ApplicationActivationManager,
                None,
                CLSCTX_LOCAL_SERVER,
            )
            .and_then(|manager| manager.ActivateApplication(&id, PCWSTR::null(), AO_NONE))
        }
        .map_err(|e| format!("open_failed: {name}: {e}"))?;
        if pid == 0 {
            return Err(format!("open_failed: no process for {name}"));
        }
        return Ok(json!({ "via": "apps-folder", "opened": name, "pid": pid }));
    }
    Err(format!("open_failed: Windows could not open {name} ({code})"))
}

/// Successful `Get-StartApps` listing, cached for the process lifetime.
/// Failed or empty lookups are not cached; they are retried at most every 30 s
/// so a newly installed app can be found without stalling every open call.
static APPS: OnceLock<Vec<(String, String)>> = OnceLock::new();
static RETRY_AFTER: Mutex<Option<Instant>> = Mutex::new(None);
const RETRY_DELAY: Duration = Duration::from_secs(30);

/// Returns the AppID when `name` uniquely matches a cached Start-menu entry.
fn start_app_id(name: &str) -> Option<String> {
    let apps = match APPS.get() {
        Some(apps) => apps,
        None => {
            if let Ok(guard) = RETRY_AFTER.lock() {
                if matches!(*guard, Some(at) if Instant::now() < at) {
                    return None;
                }
            }
            let loaded = match load_start_apps() {
                Some(apps) if !apps.is_empty() => apps,
                _ => {
                    if let Ok(mut guard) = RETRY_AFTER.lock() {
                        *guard = Some(Instant::now() + RETRY_DELAY);
                    }
                    return None;
                }
            };
            APPS.get_or_init(|| loaded)
        }
    };
    let listing = apps
        .iter()
        .map(|(display, id)| format!("{display}\t{id}"))
        .collect::<Vec<_>>()
        .join("\n");
    unique_id(name, &listing).map(str::to_owned)
}

/// Runs `Get-StartApps` via the full `%SystemRoot%` PowerShell path with an
/// 8-second timeout; returns `None` on any failure. Stdout is drained on a
/// helper thread so a large listing cannot fill the pipe and block the child.
fn load_start_apps() -> Option<Vec<(String, String)>> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const TIMEOUT: Duration = Duration::from_secs(8);
    const POLL: Duration = Duration::from_millis(50);
    let script = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; Get-StartApps -ErrorAction Stop | ForEach-Object { \"$($_.Name)`t$($_.AppID)\" }";
    let win_dir = windows_dir();
    let exe = win_dir
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let mut child = std::process::Command::new(exe)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .current_dir(&win_dir)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let ok = stdout.read_to_end(&mut bytes).is_ok();
        let _ = tx.send((ok, bytes));
    });
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL),
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        let _ = rx.recv_timeout(Duration::from_millis(500));
        return None;
    }
    let (ok, bytes) = rx.recv_timeout(Duration::from_secs(1)).ok()?;
    if !ok {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    Some(parse_apps(&text))
}

/// `%SystemRoot%`, falling back to `C:\Windows`.
fn windows_dir() -> PathBuf {
    std::env::var_os("SystemRoot")
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

/// Parses one `Name\tAppID` entry per line, dropping a UTF-8 BOM, blank lines,
/// lines without a tab, and entries with an empty name or AppID.
fn parse_apps(text: &str) -> Vec<(String, String)> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|line| {
            let (display, id) = line.split_once('\t')?;
            let (display, id) = (display.trim(), id.trim());
            (!display.is_empty() && !id.is_empty()).then(|| (display.to_owned(), id.to_owned()))
        })
        .collect()
}

fn unique_id<'a>(name: &str, list: &'a str) -> Option<&'a str> {
    let want = name.trim().to_lowercase();
    let mut ids = list.lines().filter_map(|line| {
        let (display, id) = line.split_once('\t')?;
        (display.trim().to_lowercase() == want && !id.trim().is_empty()).then_some(id.trim())
    });
    let first = ids.next()?;
    ids.all(|id| id == first).then_some(first)
}

#[test]
fn only_unambiguous_full_names_match() {
    let apps = "Camera Pro\tpro\nCamera\tcamera";
    assert_eq!(unique_id(" camera ", apps), Some("camera"));
    assert_eq!(unique_id("Cam", apps), None);
    assert_eq!(unique_id("Pro", apps), None);
    assert_eq!(unique_id("Camera", "Camera\ta\nCAMERA\tb"), None);
}

#[test]
fn parses_start_apps_output() {
    let text = "\u{feff}Camera\tcamera.app\r\n\r\nNo tab here\nEmpty\t \n Calculator \t calc.app \n";
    assert_eq!(
        parse_apps(text),
        vec![
            ("Camera".to_owned(), "camera.app".to_owned()),
            ("Calculator".to_owned(), "calc.app".to_owned()),
        ]
    );
}
