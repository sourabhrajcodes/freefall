//! Windows `open`: `ShellExecuteW` first, then a cached Start-menu shortcut
//! lookup (`.lnk`/`.url`, for desktop apps like Brave), then a `Get-StartApps`
//! lookup feeding `IApplicationActivationManager` for Store apps.

use serde_json::{Value, json};
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RPC_E_CHANGED_MODE};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Shell::{
    AO_NONE, ApplicationActivationManager, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music,
    FOLDERID_Pictures, FOLDERID_Videos, IApplicationActivationManager, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath,
    ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetForegroundWindow, GetWindowTextLengthW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow, ShowWindow,
};
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR, w};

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
/// or has no association (2, 3, 31), tries a Start-menu shortcut with that
/// display name (desktop apps like `Brave` are only there, not on PATH), then
/// activates a uniquely matched Store app. Returns `{ via: "shell", opened }`,
/// `{ via: "start-menu", opened }` or `{ via: "apps-folder", opened, pid }`.
pub(super) fn open(name: &str) -> Result<Value, String> {
    if name.trim().is_empty() || name.contains('\0') {
        return Err("open_failed: invalid name".into());
    }
    // Launching a desktop app that is already open would spawn another window
    // (and a second `open "Brave"` can steal the foreground mid-typing). Switch
    // to its existing topmost window instead, as `open -a` does on macOS.
    // Paths, URLs and file names (which may contain an app word: "Chrome
    // bookmarks.html") are not app names and skip this lookup.
    if !looks_like_path_or_url(name)
        && let Some(hwnd) = running_app_window(name)
    {
        focus_window(hwnd);
        return Ok(json!({ "via": "focus", "opened": name }));
    }
    let file = HSTRING::from(name);
    // SAFETY: the UTF-16 strings remain live throughout the call.
    let code =
        unsafe { ShellExecuteW(None, w!("open"), &file, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) }.0 as isize;
    if code > 32 {
        return Ok(json!({ "via": "shell", "opened": name }));
    }
    // Only try Start-menu entries when the shell couldn't find the target.
    if matches!(code, 2 | 3 | 31) {
        // ShellExecuteW does not resolve bare shell-folder names (it returns
        // ERROR_FILE_NOT_FOUND for "Downloads"); open the folder's real path.
        if let Some(id) = known_folder(name)
            && let Some(folder) = known_folder_path(id)
        {
            let target = HSTRING::from(folder.as_os_str());
            // SAFETY: the UTF-16 path stays live through the call.
            let code =
                unsafe { ShellExecuteW(None, w!("open"), &target, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) }.0
                    as isize;
            if code > 32 {
                return Ok(json!({ "via": "shell", "opened": name }));
            }
        }
        if let Some(shortcut) = start_shortcut(name) {
            let target = HSTRING::from(shortcut.as_os_str());
            // SAFETY: the UTF-16 path stays live through the call; launching a
            // .lnk/.url runs the shortcut target with its own arguments.
            let code =
                unsafe { ShellExecuteW(None, w!("open"), &target, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) }.0
                    as isize;
            if code > 32 {
                return Ok(json!({ "via": "start-menu", "opened": name }));
            }
        }
        if let Some(id) = start_app_id(name) {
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
    }
    Err(format!("open_failed: Windows could not open {name} ({code})"))
}

/// The known folder for a bare folder name the planner may write with
/// `open "Name"` ("Downloads", "Documents", ...), case-insensitively.
fn known_folder(name: &str) -> Option<&'static windows::core::GUID> {
    match name.trim().to_lowercase().as_str() {
        "downloads" => Some(&FOLDERID_Downloads),
        "documents" | "my documents" => Some(&FOLDERID_Documents),
        "desktop" => Some(&FOLDERID_Desktop),
        "pictures" | "my pictures" => Some(&FOLDERID_Pictures),
        "music" | "my music" => Some(&FOLDERID_Music),
        "videos" | "my videos" => Some(&FOLDERID_Videos),
        _ => None,
    }
}

/// A known folder's current path (respecting OneDrive/known-folder
/// redirection), or None when Windows cannot resolve it.
fn known_folder_path(id: &windows::core::GUID) -> Option<PathBuf> {
    // SAFETY: id is a live FOLDERID constant and the returned string is
    // allocated by the shell; it is copied into a PathBuf and freed once.
    unsafe {
        let raw = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None).ok()?;
        if raw.is_null() {
            return None;
        }
        let path = raw.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(raw.0.cast()));
        path
    }
}

/// Whether `name` names a file, path or URL rather than an app: a path
/// separator or colon, a network prefix, or an extension other than `.exe`.
fn looks_like_path_or_url(name: &str) -> bool {
    let n = name.trim();
    if n.contains(['\\', '/', ':']) || n.starts_with("\\\\") {
        return true;
    }
    match n.rsplit_once('.') {
        // "Blender 5.3" has a dot, but a numeric tail is a version, not a file
        // extension; .html/.txt/.msi etc. are files, .exe is an app.
        Some((_, ext)) if !ext.is_empty() && !ext.chars().all(|c| c.is_ascii_digit()) => {
            !ext.eq_ignore_ascii_case("exe")
        }
        _ => false,
    }
}

/// `name` matches `stem` (an executable name without `.exe`): the whole name or
/// one of its words, case-insensitively ("Brave" and "Brave browser" match
/// `brave`).
fn name_matches_stem(name: &str, stem: &str) -> bool {
    let want = name.trim().to_lowercase();
    let want = want.strip_suffix(".exe").unwrap_or(&want);
    let stem = stem.trim().to_lowercase();
    if want.is_empty() || stem.is_empty() {
        return false;
    }
    want == stem || want.split_whitespace().any(|word| word == stem)
}

struct RunningSearch {
    name: String,
    found: Option<HWND>,
}

fn process_stem(pid: u32) -> Option<String> {
    // SAFETY: plain process query; the handle is closed on every path and the
    // buffer is sized by `len` before it is read.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        if !ok || len == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let file = path.rsplit(['\\', '/']).next()?;
        let lower = file.to_lowercase();
        Some(lower.strip_suffix(".exe").unwrap_or(&lower).to_string())
    }
}

unsafe extern "system" fn find_running_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` is the &mut RunningSearch passed to EnumWindows below.
    let search = unsafe { &mut *(lparam.0 as *mut RunningSearch) };
    // SAFETY: plain queries on a window handed to us by EnumWindows.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || GetWindowTextLengthW(hwnd) == 0 {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return BOOL(1);
        }
        if process_stem(pid).is_some_and(|stem| name_matches_stem(&search.name, &stem)) {
            search.found = Some(hwnd);
            return BOOL(0);
        }
    }
    BOOL(1)
}

/// The topmost visible window of an already-running app named by `name`.
fn running_app_window(name: &str) -> Option<HWND> {
    if name.trim().is_empty() {
        return None;
    }
    let mut search = RunningSearch {
        name: name.to_owned(),
        found: None,
    };
    // SAFETY: the search lives for the duration of the synchronous enumeration.
    unsafe {
        let _ = EnumWindows(Some(find_running_window), LPARAM(&mut search as *mut _ as isize));
    }
    search.found
}

/// Bring `hwnd` to the foreground (restoring it if minimized). Attaching to the
/// foreground thread's input queue lifts Windows' foreground lock for a
/// process that was started in the background.
fn focus_window(hwnd: HWND) {
    // SAFETY: all calls act on our own or enumerated windows and process ids.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let foreground = GetForegroundWindow();
        let fg_tid = GetWindowThreadProcessId(foreground, None);
        let current = GetCurrentThreadId();
        let attached = fg_tid != 0 && fg_tid != current && AttachThreadInput(current, fg_tid, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(current, fg_tid, false);
        }
    }
}

/// Start-menu shortcuts (`*.lnk`, `*.url`), scanned once for the process.
static SHORTCUTS: OnceLock<Vec<(String, PathBuf)>> = OnceLock::new();

/// A shortcut's display name (its file stem, lowercased) when it is a `.lnk`
/// or `.url` file.
fn shortcut_stem(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?;
    if !ext.eq_ignore_ascii_case("lnk") && !ext.eq_ignore_ascii_case("url") {
        return None;
    }
    let stem = path.file_stem()?.to_str()?.trim();
    (!stem.is_empty()).then(|| stem.to_lowercase())
}

/// The shortcut that best matches `want` (case-insensitive): an exact display
/// name first, else one whose display name has `want` as a whole word
/// ("Blender" finds "Blender 5.3", "Chrome" finds "Google Chrome"). Among
/// word matches the shortest display name wins, then alphabetical order, so
/// "Google Chrome" beats "Google Chrome Beta".
fn pick_shortcut(want: &str, found: &[(String, PathBuf)]) -> Option<PathBuf> {
    let want = want.trim().to_lowercase();
    if want.is_empty() {
        return None;
    }
    if let Some((_, path)) = found.iter().find(|(stem, _)| *stem == want) {
        return Some(path.clone());
    }
    let mut matches: Vec<&(String, PathBuf)> = found
        .iter()
        .filter(|(stem, _)| stem.split_whitespace().any(|word| word == want))
        .collect();
    matches.sort_by(|(a, _), (b, _)| a.chars().count().cmp(&b.chars().count()).then_with(|| a.cmp(b)));
    matches.first().map(|(_, path)| path.clone())
}

fn collect_shortcuts(dir: &Path, depth: u8, out: &mut Vec<(String, PathBuf)>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_shortcuts(&path, depth - 1, out);
        } else if let Some(stem) = shortcut_stem(&path) {
            out.push((stem, path));
        }
    }
}

fn start_menu_shortcut_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    // The user's own Start menu first, so a personal shortcut wins a name clash.
    if let Some(appdata) = std::env::var_os("APPDATA") {
        dirs.push(
            PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Some(program_data) = std::env::var_os("ProgramData") {
        dirs.push(
            PathBuf::from(program_data)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    dirs
}

fn start_shortcut(name: &str) -> Option<PathBuf> {
    let all = SHORTCUTS.get_or_init(|| {
        let mut found = Vec::new();
        for dir in start_menu_shortcut_dirs() {
            collect_shortcuts(&dir, 5, &mut found);
        }
        found
    });
    pick_shortcut(name, all)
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

#[test]
fn start_menu_shortcuts_match_display_names() {
    assert_eq!(
        shortcut_stem(Path::new(
            r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Brave.lnk"
        )),
        Some("brave".to_owned())
    );
    assert_eq!(shortcut_stem(Path::new(r"C:\x\Docs.url")), Some("docs".to_owned()));
    assert_eq!(shortcut_stem(Path::new(r"C:\x\Brave.exe")), None);
    assert_eq!(shortcut_stem(Path::new(r"C:\x\Brave")), None);
    let brave = PathBuf::from(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Brave.lnk");
    let found = vec![
        ("notepad".to_owned(), PathBuf::from(r"C:\x\Notepad.lnk")),
        ("brave".to_owned(), brave.clone()),
        ("blender 5.3".to_owned(), PathBuf::from(r"C:\x\Blender 5.3.lnk")),
        ("google chrome".to_owned(), PathBuf::from(r"C:\x\Google Chrome.lnk")),
        (
            "google chrome beta".to_owned(),
            PathBuf::from(r"C:\x\Google Chrome Beta.lnk"),
        ),
    ];
    assert_eq!(pick_shortcut(" Bravo ", &found), None);
    assert_eq!(pick_shortcut(" brave ", &found), Some(brave.clone()));
    assert_eq!(pick_shortcut("Brave", &[]), None);
    // Installed apps often carry a version in their shortcut's name, or a
    // vendor word in front: "Blender" must find "Blender 5.3".
    assert_eq!(
        pick_shortcut("Blender", &found),
        Some(PathBuf::from(r"C:\x\Blender 5.3.lnk"))
    );
    assert_eq!(
        pick_shortcut("chrome", &found),
        Some(PathBuf::from(r"C:\x\Google Chrome.lnk"))
    );
    assert_eq!(pick_shortcut("Chrome Beta", &found), None, "no word matches that pair");
    assert_eq!(pick_shortcut("  ", &found), None);
}

#[test]
fn shell_folder_names_resolve_to_known_folders() {
    for name in [
        "Downloads",
        " downloads ",
        "Documents",
        "Desktop",
        "Pictures",
        "Music",
        "Videos",
    ] {
        assert!(known_folder(name).is_some(), "{name}");
    }
    // No `C:\Users\<name>` placeholder here: the CI leak scan flags machine paths.
    for name in [
        "Brave",
        "https://www.blender.org/download/",
        "C:\\Temp\\Downloads",
        "Notepad",
        "",
    ] {
        assert!(known_folder(name).is_none(), "{name}");
    }
    // Resolving the shell folder works on this Windows host (the path itself
    // may be redirected or not created yet, so only its shape is checked).
    let downloads = known_folder_path(&FOLDERID_Downloads).expect("Downloads known folder");
    assert!(downloads.is_absolute() && downloads.components().count() >= 2);
}

#[test]
fn file_and_url_targets_are_not_mistaken_for_running_apps() {
    for name in [
        "Chrome bookmarks.html",
        "https://example.com",
        "C:\\Temp\\Notes.txt",
        "todo.txt",
    ] {
        assert!(looks_like_path_or_url(name), "{name}");
    }
    for name in ["Brave", "brave.exe", "Blender 5.3", "Downloads"] {
        assert!(!looks_like_path_or_url(name), "{name}");
    }
}

#[test]
fn running_apps_match_by_executable_name_or_word() {
    assert!(name_matches_stem("Brave", "brave"));
    assert!(name_matches_stem(" brave ", "BRAVE"));
    assert!(name_matches_stem("Brave browser", "brave"));
    assert!(name_matches_stem("brave.exe", "brave"));
    assert!(name_matches_stem("Google Chrome", "chrome"));
    assert!(!name_matches_stem("Brave", "chrome"));
    assert!(!name_matches_stem("Notepad", "notepad++"));
    assert!(!name_matches_stem("https://www.blender.org/download/", "brave"));
    assert!(!name_matches_stem("", "brave"));
}
