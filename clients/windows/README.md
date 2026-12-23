# Freefall for Windows

The Windows client: the shared Rust core (`../core`) plus real Windows
backends. One binary, `freefall-windows`, talks to the brain over the loopback
WebSocket like the macOS app does.

```
freefall-windows [--brain ws://127.0.0.1:8765/v1/session] [--text "..."]
                 [--mode dry-run|background|guide] [--private APP] [--seconds N]
freefall-windows --fake ...      # fake backends, any OS: nothing captured or touched
```

Dry-run is the default. Full screen is the default capture scope; `--private
APP` (the executable name, e.g. `notepad`) binds the session to the topmost
running instance of that app (pid plus process creation time). Background
mode needs `--private APP`: it only acts on the bound app, and a full-screen
session binds none. The client prints what it shares before the first
frame, and Windows draws its yellow capture border around it while the run
lasts. `--private WindowsTerminal` is refused: its tabs can hold other
programs, so the agent could see or type into the wrong one. Start a shell in
a console window of its own (`conhost.exe powershell`) and name the shell.
Esc twice stops everything.

Command results and replies go to stdout. The exit status is 0 when the task
is done, when you stopped it with Esc twice, or when there was no `--text`
(a connection check); 1 when the brain stopped the task, `--seconds` ran out
first or the run failed (no brain, for one), with the reason on stderr; 2 for bad arguments, including a blank
`--text`. The Linux client (`freefall-linux`) shares this runner.

If every build script fails on Windows with `LNK1104: cannot open file
...build_script_build-*.exe`, the checkout path is too long: files under
`clients\target` add about 130 characters, and the linker cannot open paths
over 260. Clone to a shorter path, or point Cargo at a short folder for the
session:

```powershell
$env:CARGO_TARGET_DIR = "C:\ft"
```

## The app (`freefall-app`)

`freefall-app` is the same client with a window, like the macOS app's
menu-bar popover:

- **Icon in the notification area.** Click it to show or hide the window;
  right-click for **Open Freefall**, **Settings…**, **Launch at login** (Run
  key entry; a checkout uses `Start-Freefall.cmd` so the venv and brain path
  work) and **Quit**. Closing the window only hides it. The popover remembers
  where you dragged it (first open: bottom-right of the primary work area) and
  scales with the display DPI (the 440 px design is drawn at 125 % DPI;
  `FREEFALL_UI_SCALE` overrides the factor for UI previews).
- **Ask field and Now card.** Type a request and press Enter or click the
  orange **Send ↵** button that replaces the key cap while there is text. The
  **Now** row always shows the running state (`Running` / `Stopping…`) on the
  left and the saved task model with a readiness dot on the right (for example
  `OpenCode Go · deepseek-v4.1-flash`, green when the key/sign-in is ready);
  the empty card repeats the model and readiness line, and clicking that block
  opens Settings. The model shown is always the saved one that the brain
  actually runs. The **Stop** pill is permanently visible in the card's title
  row: muted while idle, red while a task runs or Stop is being processed.
  Stop is acknowledged at once in the window (`Stopping…`) and cancels
  recording, pending disclosures/confirmations, brain startup, the session
  (closing the socket and releasing held input) and queued actions without
  waiting for an API reply. A second ask waits for Stop. A reply or successful
  `done` summary adds **Copy / Insert / Dismiss** links at the bottom of the
  card (`Insert` types the answer through the brain's safety gate and needs the
  session used by the last task). Session messages are logged inside the card;
  there is no separate history window yet.
- **Mode.** Dry-run, Background, Drive and Guide as a four-cell segmented
  control; Drive is dimmed and inert until "Allow Drive mode" is checked,
  saved and confirmed once. Confirmations apply in every mode.
- **Confirmations.** In every mode, when the brain asks before a send,
  delete, payment or password, a glass pill floats near the pointer with a
  countdown (3 s, the macOS default; capped by the app), the summary, Cancel
  and Now. Now does it; Cancel, right-clicking the pill, closing it or the end
  of the countdown does not. Drag the pill by its body to move it. Esc twice
  or a takeover while it waits turns a Now into a no.
- **Companion.** A per-pixel-alpha leaf and label near the pointer shows the
  state: Listening (rings), Transcribing/Thinking, Working, Paused, Error or
  Done. Before a pointer command runs, its text is shown at the spot it will
  act on. Hidden when the task ends.
- **Push to talk.** Hold Ctrl+Space to talk (fallbacks when another program
  owns it: Ctrl+Shift+Space, then Ctrl+Alt+Space; the key cap shows the one
  registered). The default microphone (or holding the mic icon) is recorded
  locally as PCM16 at 24 kHz while held and sent on release; the status shows
  `Listening…` → `Transcribing` → `Thinking`/`Working`, and the brain
  transcribes it (local `parakeet:v3`/`whisper:small`, or the selected Speech
  model). `FREEFALL_VOICE_<VENDOR>_API_KEY` overrides a vendor key for speech
  only. A failed capture shows `Mic error` for a few seconds plus an
  actionable note and resets instead of leaving a stale status; Stop during
  recording discards it and late audio is ignored. If disclosure is still
  pending, the release keeps the recording and shows the in-window consent
  panel; **Allow** sends it, **Cancel** discards it.
- **Model, speech and key.** The gear opens settings: Task model, Task API
  key, Speech to text, Voice API key, Private mode, Allow Drive mode, Speak
  replies, **Test** (one beside each key row), **Connect ChatGPT** and Save.
  Opening the sheet reloads every field from the saved settings, so an
  abandoned draft never diverges from what the brain runs; Save writes the
  normalized model back, shows `Saved ✓`, and refuses while a task is running
  or a prompt is open. **Test** beside Task API key makes a tiny live request
  with the draft model/key (`Task test passed…`); **Test** beside Voice API
  key checks the local speech runtime/weights or the speech key and provider
  configuration without sending audio. **Connect ChatGPT** first checks
  readiness; when Codex is signed out it runs the official interactive
  `codex login` in its own console (the background startup check is always
  noninteractive and never opens a login). Button labels reflect the state
  (`Connect ChatGPT`, `Checking…`, `Connecting…`, `ChatGPT connected`,
  `Sign in ChatGPT`, `Install Codex`, `Model not listed`, `Sign-in failed`,
  `Sign-in timed out`, `Python missing`, `Retry ChatGPT`), and the message
  names the next step. Connecting never silently switches provider: it fills
  `chatgpt:gpt-6.1-terra` only when the Task model field is empty or still
  `fake:demo`, and leaves another model and its typed key untouched. It
  never requires GPT-6.3 Astra when local or another-API speech is selected.
  `Speech = Auto` uses `chatgpt:gpt-6.3-astra` for `chatgpt:` models and
  `parakeet:v3` otherwise. Settings live in `%APPDATA%\Freefall\app.txt`; task
  and voice keys go to Windows Credential Manager as `Freefall:<ENV NAME>`
  (for example `Freefall:OPENAI_COMPATIBLE_API_KEY` and
  `Freefall:FREEFALL_VOICE_OPENAI_API_KEY`) and are handed only to the brain
  this app starts, as its environment (never written to a file or sent
  anywhere).
- **OpenCode Go with DeepSeek V4.1 Flash.** Set the user config
  `~/.config/freefall/config.toml` to
  `[base_urls]` → `openai-compatible = "https://opencode.ai/inference/go/openai/v1"`,
  set Task model to `openai-compatible:deepseek-v4.1-flash` (the API model id;
  `1214` is only the name OpenCode shows in its model picker and is not part
  of the id), paste the OpenCode Go key in Task API key and Save, and choose
  local speech (`parakeet:v3`) or `Auto` with `deepseek-v4.1-flash` in
  Speech. The Now row then reads `OpenCode Go · deepseek-v4.1-flash`. A plain
  `deepseek:…` model talks to api.deepseek.com, which rejects an OpenCode
  key; the app adds a key hint on 401/authentication errors. DeepSeek models
  are prompted on the 0–1000 coordinate grid (they miss vertically with pixel
  coordinates), and if hidden reasoning uses up `max_tokens` before any
  command is written, the adapter retries with a larger budget (up to two
  retries). Setting `reasoning_effort = "none"` in the user config turns the
  hidden reasoning off: turns answer in about a second instead of reasoning
  for 20–70 s, with the same click accuracy on the grid; `"low"` also works
  and `max_tokens = 1200` leaves room for it. For real done checks on the same
  key, keep the fast offline risk check and set
  `decider = "local"` together with
  `verify_decider = "structured:openai-compatible:deepseek-v4.1-flash"` in
  the user config: the verifier looks at the screenshot and rejects a `done`
  claim the screen does not show (the offline `local` fallback has no eyes,
  so a live task that says `done` without a real verifier ends as “Task ended
  without verification” instead of Done). Using `decider = "structured:..."`
  for every line also works, but doubles the API calls and can hit OpenCode
  Go's rate limit (HTTP 429) in a long task.
- **Keyboard input (scan codes).** Drive keystrokes and typed text go out as
  hardware scan codes through the active keyboard layout (Shift is held for
  characters that need it; Unicode is used only for characters the layout
  cannot type, such as emoji or another script). Apps that read hardware keys
  work like they do with a real keyboard: Blender's `shift+f4` opens its
  Python Console, `ctrl+s` saves, and `type` fills the Console. Virtual-key
  input arrived there as plain `F4`, and Unicode-only typing was ignored.
  After a confirmation pill is answered the pointer returns to where it was
  before the pill appeared, so hover-routed apps still receive the next keys
  in the same editor.
- **Permission prompts (UAC) and folders.** While Windows owns the input
  desktop (a UAC prompt, sign-in or lock screen), screen capture and
  synthetic input cannot reach it by design. The app reports held frames, the
  card says Windows is asking for permission, and the task waits (up to
  120 s) instead of clicking a stale screenshot; answer the prompt and it
  continues on a fresh screen. `open "Downloads"` (and Documents, Desktop,
  Pictures, Music, Videos) resolves the real shell folder, including OneDrive
  redirection, and a running app named in `open "Name"` is brought forward
  instead of launched a second time.
- **The brain.** When nothing answers on `127.0.0.1:8765`, the app starts the
  installed brain (`brain\python\python.exe -I -B -m freefall.cli serve`, next
  to `bin\`), or, from a source checkout, `FREEFALL_PYTHON` if set, else the
  checkout's `.venv\Scripts\python.exe` or a sibling `freefall` checkout's
  `.venv`. For a source checkout it runs the Python module with `PYTHONPATH`
  pointing at that checkout's `src` (and that folder as working directory), so
  launching `freefall-app.exe` directly without `Start-Freefall.cmd` or with an
  older editable install still uses this checkout's brain and probes. A brain
  already listening on `127.0.0.1:8765` is reused; Quit stops only a brain the
  app started. If no Python is found the readiness line says so and the task
  note names `Start-Freefall.cmd`, the MSI or `FREEFALL_PYTHON`.
- **Disclosure (in-window consent).** Before the first frame or recording goes
  to a provider, the card shows the full disclosure and **Allow / Cancel**
  buttons in a non-modal in-window panel; it never uses a modal message box,
  so the window, tray and Stop stay responsive and the prompt cannot be hidden
  while still blocking input. It is asked once per provider and speech model
  (saved as `disclosed_to`). For push to talk the panel appears after you
  release the keys, so it never interrupts holding them. Allow Drive mode asks
  in the same panel. Configurable OpenAI-compatible servers ask once per
  session. Stop cancels a pending prompt.
- **MSI builds (x64 and ARM64).** `clients\windows\packaging\build-msi.ps1` builds
  `Freefall-<version>-<arch>.msi` on a matching Windows host (`-Arch auto`
  defaults to the host architecture; x64 and arm64 are supported). Each
  architecture uses its own python.org embeddable Python (pinned version and
  SHA-256), its own hash lock (`scripts\brain-lock-windows.txt` or
  `scripts\brain-lock-windows-arm64.txt`) and its own signer check (including
  the Microsoft-signed VC++ runtime DLLs). CI runs a native `windows-11-arm`
  job that builds, installs, checks and removes the ARM64 MSI and uploads it as
  the `Freefall-windows-arm64-msi` artifact; `release.yml` builds both MSIs on
  `v*` tags. Neither MSI is signed or published by this fork yet.
- **Launcher.** `Start-Freefall.cmd` at the repository root resolves
  `freefall-app.exe` in this order: `%FREEFALL_APP%` if set, then
  `clients\target\release\freefall-app.exe`, then
  `clients\target\aarch64-pc-windows-msvc\release\freefall-app.exe`; if none
  exists it prints how to build or set `FREEFALL_APP` and exits with 1. It
  runs the app with `FREEFALL_PYTHON` (from `.venv` next to the checkout, or
  `..\freefall\.venv`), `PYTHONPATH` set to this checkout's `src` and
  `PYTHONSAFEPATH=1`. Only one copy runs; launching again brings the window
  forward. The window opens topmost; the tray icon toggles it and its menu
  has **Open Freefall**, **Settings…**, **Launch at login** and **Quit**.

- **Which app.** "Private mode" names one app (as `--private`): only its
  windows are captured and read. Without one, Background works in the app
  that was in front before Freefall took focus (the foreground window is
  sampled several times a second while the app runs, so a typed ask knows the
  app you were just using), sharing and reading only that app; Dry-run and
  Guide share the full screen.
- **Spoken replies.** Off by default; when on, replies are spoken with the
  Windows voice on this computer (no network). The talk keys or Stop
  silence it.
- **Guide ink.** `circle`, `arrow`, `highlight` and `clear` are drawn on a
  click-through layer over all monitors, until `clear`, the next ask or Stop.
- **Install.** The MSI puts `freefall-app.exe` next to `freefall-windows.exe`
  in `bin\` and adds it to the Start menu as "Freefall App", next to
  "Freefall" (the launcher).

Freefall's own windows (the window, the confirmation, the companion and the
ink) are excluded from screen capture (`WDA_EXCLUDEFROMCAPTURE`), so the
model never sees them. Frames are sent only while a task runs.

### From source on Windows 11 ARM64

```powershell
rustup target add aarch64-pc-windows-msvc
py -3.12 -m venv .venv
.\.venv\Scripts\python.exe -m pip install -e .
# optional, local offline speech-to-text on ARM64:
.\.venv\Scripts\python.exe -m pip install onnx-asr==0.13.0 onnxruntime==1.32.0
cargo build --locked --release --manifest-path clients\Cargo.toml -p freefall-windows --bin freefall-app --bin freefall-windows
.\Start-Freefall.cmd
```

Requires Rust with the `aarch64-pc-windows-msvc` target, the MSVC ARM64 build
tools and a Windows 11 SDK (Visual Studio Build Tools, "Desktop development
with C++"), Python 3.12 for ARM64 from python.org (the ARM64 installer;
`py -3.12 -c "import platform; print(platform.machine())"` prints `ARM64`),
and git. On an ARM64 PC the build above uses the host default and writes
`clients\target\release`; add `--target aarch64-pc-windows-msvc` to build
explicitly into `clients\target\aarch64-pc-windows-msvc\release`.
`Start-Freefall.cmd` checks `FREEFALL_APP`, then both of those folders.
New Windows source files: `clients/windows/src/win/aa.rs` (GDI+ flat FFI,
antialiased primitives and per-pixel-alpha `Surface` for the glass pill and
companion), `clients/core/src/windows_launch.rs` (`open` via `ShellExecuteW`;
a running app is focused instead of relaunched, paths/URLs/files skip that
lookup; shell folders like `Downloads` resolve through the Known Folder API;
otherwise a cached Start-menu `.lnk`/`.url` scan (exact name, then whole-word:
`Blender` → `Blender 5.3`) and then a `Get-StartApps` lookup feeding
`IApplicationActivationManager` for Store apps) and
`src/freefall/windows_chatgpt.py` (the Connect ChatGPT readiness probe; `--login`
for explicit sign-in, `--no-speech` when local speech is selected),
`src/freefall/windows_test.py` (the Test buttons' probe) and the pure helpers in
`clients/windows/src/app.rs` that find this checkout's Python/`src`.
The upstream `local-stt` extra pins `onnxruntime==1.23.2`, which has no
Windows ARM64 wheel; install `onnx-asr==0.13.0` and `onnxruntime==1.32.0`
exactly as above for `parakeet:v3` / `whisper:small`. Both MSIs are unsigned
previews built by CI (this fork has no releases yet): `msi` builds x64 on
`windows-latest` and `msi-arm64` builds ARM64 natively on `windows-11-arm`.

## What each part does

| Part | Windows API | Decisions (tested on any OS) |
|---|---|---|
| Process identity, window list | `OpenProcess` + `GetProcessTimes` (exited processes refused), `EnumWindows`, `IsWindowVisible`, `IsIconic`, `DWMWA_CLOAKED`, `DWMWA_EXTENDED_FRAME_BOUNDS` | `winlist.rs` |
| Capture, full screen | Windows.Graphics.Capture monitor item, D3D11 staging readback, WIC JPEG | `frame.rs` (crop, downscale to 1920 wide) |
| Capture, Private mode | one capture item per top-level window of the target, composited on black; no window or a failed window capture means no frame; `Frame.owner` is the target | `frame.rs` (composite), `winlist.rs` (paint order) |
| Accessibility | `IUIAutomation`, `ElementFromHandleBuildCache` on the target's windows, one cache request (control view, subtree) | `uia.rs` (`to_ax`, rect mapping, re-locating an element) |
| Secure fields | `IsPassword` cached; the value is never in the cache request and is read afterwards for plain fields only, never for a password field or under one; a password field is never acted on by element | `uia.rs` (`reads_value`, `plan_act`) |
| Act, background | `InvokePattern`, `TogglePattern`, `SelectionItemPattern`, `ExpandCollapsePattern`, `ValuePattern.SetValue`, `SetFocus`; raw lines as messages posted to the target's own windows (`WindowFromPoint` checked against the target; keys go to the target thread's focus window, or, when Windows reports none because the app is in the background, its caret window, active window, then topmost window). The pointer never moves. Shortcuts with modifiers need drive mode. | `uia.rs` (`plan_act`), `background.rs`, `winlist.rs` (`first_window`) |
| Act, drive | `SendInput`, every record tagged `EVENT_TAG` in `dwExtraInfo`; typed text goes one character per call with a 15 ms pause at every length (one burst lost and repeated characters in Windows 11 Notepad, and squeezing long lines down to 6 ms still corrupted 2,000-character runs, public #939); the brain refuses a Drive `type` line over 1,000 characters (about 15 s) and tells the model to split it; before each character after the first, a user key or button press, a scroll, lost hooks, a held modifier or another window in front stops the line and lets go of held keys; refused while the user holds left or right Shift, Ctrl, Alt or Win (keys the agent holds itself are left out); in Private mode every point and press must be on the target's window and keys go out only while it is in front; keys and layout-typable text go as hardware scan codes (Shift held for shifted characters, VK→scan resolved in the foreground window's layout; Caps Lock, dead keys and Ctrl/Alt/AltGr characters fall back to Unicode typing) | `keys.rs` (`drive`, `pace_typing`, `send_key_fields`, `modifier_guard`, `require_on_target`), `win/input.rs` (`layout_fn`) |
| Held keys and buttons | what the agent holds (`hold control`, `hold mouse`) is tracked and let go of on Esc twice, takeover, `release all`, a `SendInput` that Windows cuts short (including a character left half typed) and exit; `computer.input.nack` lists what was released | core `plan::Held`, `Input::release_all`; `keys.rs` |
| Esc twice, takeover | `WH_KEYBOARD_LL` and `WH_MOUSE_LL` on their own thread, never swallowing input; the session polls them between brain messages and before every command; if the hook loop fails (`GetMessageW` returns -1) the session stops as if Esc was pressed twice | `hooks.rs`, core `safety.rs`, `session.rs` (`poll_user`) |

Esc twice stops the session in every mode. Takeover (user input interrupting
the agent) applies while commands run or the agent holds a key or button,
and not in background or guide mode, as in the macOS app: the rest of the
batch never runs and held keys are let go.

Esc twice may not reach Freefall while a window running as administrator
has focus: Windows does not pass input meant for an elevated window to a
non-elevated process's hooks. The app uses the same hooks, so this applies
to `freefall-app` as well as the CLI. Click a normal window first, or close
the terminal running `freefall-windows`. The client says so before the first
frame.

Drive mode needs a consent UI the headless binary does not have, so
`freefall-windows` refuses `--mode drive` today (TODO in
`clients/core/src/runner.rs`). The drive fixes above are tested with fakes on
any OS and, on the Windows runner, by `tests/e2e_windows.rs`; none has run on
a real desktop yet.

The session sends `platform: "windows"` in `session.create`, so the brain plans
ctrl shortcuts (`cmd` is the Windows key there), the safety gate confirms
Shift+Delete and checks other combos for risk, and typed text goes through
the Windows shell deny rules.

Coordinates: the client is per-monitor DPI aware (v2), so global points are
physical pixels and every display reports scale 1. Full-screen capture uses
the primary monitor (display 1). At startup, `--private APP` picks the monitor
showing the largest part of the app's topmost visible window. It stays on
that monitor for the session. If you move the app to another monitor, start
a new session there.

## Tests

```
make test-windows      # every decision above, on any OS
make check-windows     # the real backends type-check for x86_64-pc-windows-msvc, warnings denied
make test-clients      # plus the real brain: tests/brain_platform.rs checks ctrl is planned for this client
```

`tests/e2e_windows.rs` runs on a real Windows desktop only (the
`windows-latest` CI job sets `FREEFALL_WINDOWS_E2E=1`): it starts the brain
with a scripted fake model and the fixture app (`src/bin/fixture.rs`: a Name
field, a Password field holding a known secret, a button), binds to the
fixture in Private mode, types into the field and presses the button through
UI Automation, and checks that the fixture saw the press, the secret never
appeared in any tree, every read and frame was the fixture's, a full-screen
frame is a JPEG of the primary display, and the hooks turn the user's Esc
twice into a stop while ignoring the agent's own tagged Esc.

## Windows CI coverage

The [CI workflow](../../.github/workflows/ci.yml) runs Clippy and the Rust
client tests on a Windows runner, then the desktop end-to-end tests against
the fixture app: capture, UI Automation and the hooks. The separate `msi` job
builds the installer, then installs, checks and removes it.

Try the release on your own setup and report differences, especially for
particular apps, Windows versions and display configurations.

## Packaging

`packaging/build-msi.ps1` builds `Freefall-<version>-x64.msi` (WiX 5, pinned):
the release client in `bin\` (added to PATH), the python.org Windows
embeddable Python in `brain\python\` (version and SHA-256 pinned in the
script), the brain and its dependencies next to it, `freefall-brain.cmd`
to start it on loopback, and `freefall.cmd`, the Start menu entry. Only
`bin\` goes on PATH, so `bin\freefall-brain.cmd` runs the brain launcher one
folder up: `freefall-brain.cmd` (arguments pass through, e.g. `--port 8799`)
and `freefall-windows` both work by name in a new terminal (public #1105).

- **Started by hand.** `freefall-windows` run from a terminal, without
  `--fake`, starts the bundled brain itself when nothing listens at `--brain`
  (public #1213: it used to stop at "connection refused"). It finds the brain
  one folder above its own `bin\` (`brain\python\python.exe`), runs it the
  way `freefall-brain.cmd` does on the `--brain` port, waits up to a minute
  for it to listen, prints its notes (a missing model key, for one), and
  stops it when the run ends; the brain also exits when the client's pipe to
  it closes. If the brain exits before it listens, never listens, or dies
  during the run, the error ends with the brain's own output, one `brain:`
  line each. A brain that already listens is used as is. `--fake` never
  starts one (it is the Start menu entry's check), and a client outside an
  install adds how to start a brain to "cannot reach the brain".

- **What a user sees.** The installer shows the license, its progress and a
  last page that says where Freefall was installed and that it is in the
  Start menu (WiX's UI extension, pinned to the WiX version). The Start menu
  entry "Freefall" (all users) runs `freefall.cmd`. It first says that the
  Windows preview plans each task and shows what it would do, and does not
  click or type yet. It starts the brain in its own minimized window through
  `freefall-brain.cmd`, unless a brain already answers. It waits up to a
  minute for the connection check to pass (`freefall-windows --fake` with no
  task: fake backends, so the check installs no input hooks and captures no
  screen), then asks for tasks and runs each one with `freefall-windows` in
  dry-run. `cmd.exe` runs both launchers, so no new program ships for them;
  the build writes them with CRLF line ends. Apps and features lists Freefall
  with links to the project and its issues, and removes it.
- **Install check.** The `msi` CI job runs `packaging/check-msi.ps1` on the
  runner after the build. It installs the
  MSI silently and checks the Apps and features entry (name, version,
  publisher, uninstall command), the Start menu entry and its target, the
  installed files, that the installed brain imports, and, with the PATH a
  new terminal gets, that `freefall-brain.cmd` and `freefall-windows` are
  found by name and the brain starts by name. Then it uninstalls
  and checks that the entry, the Start menu entry and the folder are gone.

- **Signed Python.** Windows Smart App Control, which runs only signed or
  reputable code, blocked the unsigned `_asyncio.pyd` and `_overlapped.pyd` of
  the earlier standalone CPython, so the brain could not start (public #810).
  python.org's embeddable Python is signed, and the build fails unless every
  `.exe`, `.dll` and `.pyd` in it has a valid signature from an exact,
  expected signer, matched by certificate thumbprint and common name: the
  Python Software Foundation for everything except `vcruntime140.dll` and
  `vcruntime140_1.dll`, which are Microsoft's: their own signature ("Microsoft
  Windows Software Compatibility Publisher"), or the Windows system catalog's
  ("Microsoft Windows"), which Windows can report instead because it ships the
  same DLLs. The SHA-256 pin on the archive fixes the files themselves. A
  failed check lists every file that did not match.
- **Hash-locked dependencies,** as the macOS DMG does: every dependency is an
  exact pin in `pyproject.toml` (with `pywin32`, mcp's Windows-only
  dependency, under a `sys_platform == 'win32'` marker), installed from
  `scripts/brain-lock-windows.txt` (`python3 scripts/dmg_brain.py lock`
  regenerates it with `uv pip compile --python-platform x86_64-pc-windows-msvc
  --generate-hashes`) with `--require-hashes --no-deps`, wheels only, from
  PyPI only, with `PIP_CONFIG_FILE` set to the null device and no `PIP_*`
  variable from the build machine. The build fails if the lock and the pins
  differ or if pip installed anything that is not an exact pin. The embeddable
  Python has no pip, so a host Python of the same minor version installs into
  its `Lib\site-packages` through a throwaway build venv, and the brain itself
  is built offline (`--no-build-isolation --no-index`) with the locked
  setuptools.
- **Only what the brain runs,** as the macOS DMG does (`PRUNE_SITE` in
  `scripts/dmg_brain.py`). setuptools is left out after the build: its
  unsigned launchers would ship, and its `distutils-precedence.pth` would run
  at every brain start. Of pywin32 only what mcp imports stays: `pywintypes`,
  `win32api`, `win32con` and `win32job` (with `_win32sysloader` and the
  pywintypes DLL). Pythonwin, COM, ISAPI, the service host, the demos, tests,
  headers and the other extension modules are left out. The build, and the
  install check on the installed copy, import these modules and fail if they
  do not load.
- **Still unsigned:** the client and the compiled parts of some dependency
  wheels (cffi, cryptography, msgpack, pillow, pydantic-core, pywin32,
  rpds-py, websockets). The build prints them; Smart App Control judges those
  by reputation.
- **Isolated brain:** `freefall-brain.cmd` runs `python.exe -I -B`, so user
  site-packages, `PYTHONPATH` and `PYTHONUSERBASE` cannot load code into it.
- **No build-machine paths:** the client is built with `--remap-path-prefix`
  for the checkout and the cargo home, pip installs with `--no-compile`,
  `direct_url.json` and the console-script launchers are removed, byte-code is
  compiled once with
  `python -B -m compileall -f -s <stage> -p brain\python --invalidation-mode unchecked-hash`,
  and the build fails if any staged file still names the checkout, the stage
  folder or the cargo home.

It builds a file; it does not sign, upload or publish. The `msi` CI job builds
the x64 MSI on `windows-latest` and the `msi-arm64` CI job builds the ARM64 MSI
on `windows-11-arm`, both on every pull request, with Python 3.13 as the host.
`-Arch auto` picks the host architecture; `-Arch x64` or `-Arch arm64` forces
one, and on a non-Windows host the script fails its Windows-only guard early.

Local MSI build needs PowerShell 7 (`pwsh`), the .NET SDK (for
`dotnet tool install ... wix`), a host Python 3.13 of the same minor version as
the bundled one, and administrator rights to install the per-machine MSI for a
test (`msiexec /i`):

```
pwsh clients/windows/packaging/build-msi.ps1 -HostPython python
```
