//! The Windows app (`freefall-app`): a notification-area icon, a window to ask
//! in, confirmations, the companion and push to talk, around one brain
//! session. This module is the pure part (what the window shows, how the
//! brain is started, which key the brain needs), tested on any OS; the Win32
//! shell is `win/app.rs`.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use freefall_client_core::lines::{self, Line};
use freefall_client_core::plan::Mapping;
use freefall_client_core::protocol::{BrainEvent, ClockReport, Mode};
use freefall_client_core::session::StepEvent;

pub const BRAIN_URL: &str = "ws://127.0.0.1:8765/v1/session";
pub const BRAIN_PORT: u16 = 8765;
/// The model when none is saved: the scripted demo, no key and no network.
pub const DEMO_MODEL: &str = "fake:demo";
/// Model selected by Connect ChatGPT. The model field remains editable.
pub const CHATGPT_MODEL: &str = "chatgpt:gpt-6.1-terra";
/// Confirmation countdown, seconds: as the macOS app (Settings > Safety, 1-10, default 3).
pub const COUNTDOWN_S: f64 = 3.0;
/// Where saved keys live in Windows Credential Manager: `Freefall:<ENV NAME>`.
pub const CREDENTIAL_PREFIX: &str = "Freefall:";

/// A task update for the task card: its id, state and title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskUpdate {
    pub task_id: String,
    pub state: String,
    pub title: String,
}

/// Which provider the settings sheet's Test button is checking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestKind {
    Task,
    Voice,
}

/// Worker thread -> window.
#[derive(Debug)]
pub enum ToUi {
    /// The one-line state under the ask field.
    Status(String),
    /// A line for the history (a result, an error).
    Line(String),
    /// A reply from the brain: listed, and spoken when Speak replies is on.
    Say(String),
    /// Where the next command acts (global physical pixels), and what it is.
    Point(Option<[f64; 2]>, String),
    /// Ask the person; send the answer on `reply` (false when the countdown ends).
    Confirm {
        summary: String,
        /// Monotonic deadline of the countdown.
        until: std::time::Instant,
        reply: Sender<bool>,
        /// The command this confirmation is for, when known.
        cmd_id: Option<String>,
    },
    /// A task was created, changed state or finished.
    Task(TaskUpdate),
    /// One command of the running task started or finished.
    Step(freefall_client_core::session::StepEvent),
    /// Latency of one command, in milliseconds per stage.
    Clock(freefall_client_core::protocol::ClockReport),
    /// The task ended: hide the companion.
    Idle,
    /// The Stop request was processed.
    StopProcessed,
    /// A brain session is connected (true) or was closed (false).
    Connected(bool),
    /// ChatGPT readiness: 0 ready, 2 no Codex, 3 not signed in, 4 model
    /// missing, 5 sign-in failed, 6 sign-in timed out, 7 Python missing,
    /// 8 probe did not start, any other value a check failure. `explicit`
    /// is true for the Connect ChatGPT button (allowed to run `codex login`).
    ChatGptReady { code: i32, explicit: bool },
    /// A Test button finished: which provider, its spec, exit code and one
    /// short sanitized message.
    Tested {
        kind: TestKind,
        spec: String,
        code: i32,
        message: String,
    },
    /// A recording finished: its id and the PCM16 24 kHz mono audio, or an error.
    Recorded(u64, Result<Vec<u8>, String>),
    /// Guide mode ink to draw (global physical pixels), or `Ink::Clear`.
    Ink(Ink),
}

/// Window -> worker thread.
#[derive(Debug)]
pub enum ToWorker {
    Task(String),
    Stop,
    Mode(Mode),
    /// A complete push-to-talk recording (PCM16, 24 kHz, mono) and the pointer position at release.
    Voice(Vec<u8>, Option<[f64; 2]>),
    /// Saved settings changed: a new session (and brain) on the next ask.
    Reconfigure(Settings),
    /// Type the latest answer into the focused window (Answer card → Insert).
    InsertAnswer(String),
    /// The window that was in front when the person asked (not Freefall's):
    /// the app Background mode works in when no Private app is set.
    Target(Option<isize>),
    Quit,
}

/// What the app remembers between runs (never a key: keys are in Credential
/// Manager). One `name=value` per line in `%APPDATA%\Freefall\app.txt`.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub model: String,
    pub speech: String,
    pub mode: Mode,
    pub drive_allowed: bool,
    /// Speak replies with the Windows voice, on this computer (off by default, as on macOS).
    pub speak: bool,
    /// Private mode: share and read only this app (an executable name, as
    /// `--private`); empty shares the full screen.
    pub private: String,
    /// The person accepted what is sent and to whom (asked once, before any frame).
    pub disclosed_to: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            model: DEMO_MODEL.into(),
            speech: AUTO_SPEECH.into(),
            mode: Mode::Background,
            drive_allowed: false,
            speak: false,
            private: String::new(),
            disclosed_to: None,
        }
    }
}

impl Settings {
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
            let v = v.trim();
            match k.trim() {
                "model" if !v.is_empty() => s.model = v.into(),
                "speech" if valid_speech(v) => s.speech = v.into(),
                "mode" => s.mode = Mode::parse(v).unwrap_or(s.mode),
                "drive_allowed" => s.drive_allowed = v == "true",
                "private" => s.private = v.into(),
                "speak" => s.speak = v == "true",
                "disclosed_to" if !v.is_empty() => s.disclosed_to = Some(v.into()),
                _ => {}
            }
        }
        if s.mode == Mode::Drive && !s.drive_allowed {
            s.mode = Mode::Background;
        }
        s
    }

    pub fn format(&self) -> String {
        format!(
            "model={}\nspeech={}\nmode={}\ndrive_allowed={}\nspeak={}\nprivate={}\ndisclosed_to={}\n",
            self.model,
            self.speech,
            self.mode.as_str(),
            self.drive_allowed,
            self.speak,
            self.private,
            self.disclosed_to.as_deref().unwrap_or_default()
        )
    }

    pub fn speech_model(&self) -> &str {
        if self.speech != AUTO_SPEECH {
            return &self.speech;
        }
        if self.model.starts_with("chatgpt:") || self.model.starts_with("codex:") {
            CHATGPT_SPEECH
        } else {
            "parakeet:v3"
        }
    }

    pub fn consent_id(&self) -> String {
        format!("{} | {}", self.provider(), self.speech_model())
    }

    pub fn disclosure_text(&self) -> String {
        let voice = self.speech_model();
        let audio = if local_speech(voice) {
            format!("Audio is transcribed locally by {voice}.")
        } else {
            format!(
                "Your recording goes to {} ({voice}) for transcription.",
                provider_name(voice)
            )
        };
        format!(
            "{} receives screen content, app text and your request, including any voice transcript.\n\n{audio}\n\nHold the microphone button or your talk keys while speaking. Release to send. Press Esc twice to stop a task.",
            self.provider()
        )
    }

    /// Who gets the screen, voice and app text for this model.
    pub fn provider(&self) -> String {
        provider_name(&self.model)
    }

    /// The one-time disclosure must be accepted (again when the provider changes).
    pub fn needs_disclosure(&self) -> bool {
        // The brain may change endpoints without changing the model name.
        self.model.starts_with("openai-compatible:")
            || self.speech_model().starts_with("openai-compatible:")
            || self.disclosed_to.as_deref() != Some(self.consent_id().as_str())
    }
}

/// The app a session works in: the Private app when one is set; otherwise,
/// in Background mode, the app that was in front when the person asked (as
/// the macOS app acts in the app you are using); otherwise none.
#[derive(Debug, Clone, PartialEq)]
pub enum TargetChoice {
    None,
    Named(String),
    Front(isize),
    /// Background with nothing to work in.
    Missing,
}

pub fn choose_target(s: &Settings, front: Option<isize>) -> TargetChoice {
    let private = s.private.trim();
    if !private.is_empty() {
        return TargetChoice::Named(private.into());
    }
    match (s.mode, front) {
        (Mode::Background, Some(h)) => TargetChoice::Front(h),
        (Mode::Background, None) => TargetChoice::Missing,
        _ => TargetChoice::None,
    }
}

/// An app's name from its image path: `C:\x\Notepad.exe` is `Notepad`.
pub fn app_name(image_path: &str) -> String {
    let file = image_path.rsplit(['\\', '/']).next().unwrap_or(image_path);
    file.strip_suffix(".exe")
        .or_else(|| file.strip_suffix(".EXE"))
        .unwrap_or(file)
        .to_string()
}

/// The app icon, drawn in code (no resource compiler): a Freefall-blue disc
/// with a white dot, edges smoothed. `size`x`size` BGRA pixels, top row first.
pub fn icon_pixels(size: u32) -> Vec<u32> {
    let c = size as f64 / 2.0;
    let cover = |d: f64, r: f64| (r - d + 0.5).clamp(0.0, 1.0);
    let mut px = Vec::with_capacity((size * size) as usize);
    for y in 0..size {
        for x in 0..size {
            let d = ((x as f64 + 0.5 - c).powi(2) + (y as f64 + 0.5 - c).powi(2)).sqrt();
            let disc = cover(d, c - 1.0);
            let dot = cover(d, c * 0.32);
            let (r, g, b) = (
                0x3B as f64 + (255.0 - 0x3B as f64) * dot,
                0x8A as f64 + (255.0 - 0x8A as f64) * dot,
                0xF5 as f64 + (255.0 - 0xF5 as f64) * dot,
            );
            let a = (disc * 255.0).round() as u32;
            px.push(a << 24 | (r.round() as u32) << 16 | (g.round() as u32) << 8 | b.round() as u32);
        }
    }
    px
}

/// One v1 ink line on screen, in global physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ink {
    Circle { center: [f64; 2], radius: f64 },
    Arrow { from: [f64; 2], to: [f64; 2] },
    Highlight { rect: [f64; 4] },
    Clear,
}

/// A Guide line (`circle X Y R`, `arrow X1 Y1 X2 Y2`, `highlight X Y W H`,
/// `clear`, in frame pixels) placed on screen with its frame's mapping. Only
/// lines the core accepts as ink (lines::parse) are drawn.
pub fn ink(line: &str, m: &Mapping) -> Option<Ink> {
    if !matches!(lines::parse(line), Ok(Line::Ink { .. })) {
        return None;
    }
    let mut words = line.split_whitespace();
    let verb = words.next()?;
    let n: Vec<i64> = words.map(|w| w.parse().ok()).collect::<Option<_>>()?;
    let at = |x: i64, y: i64| m.to_global(x, y).ok().map(|(x, y)| [x, y]);
    let scale = m.region[2] / m.frame[0].max(1) as f64;
    match (verb, n.as_slice()) {
        ("circle", [x, y, r]) => Some(Ink::Circle {
            center: at(*x, *y)?,
            radius: *r as f64 * scale,
        }),
        ("arrow", [x, y, u, v]) => Some(Ink::Arrow {
            from: at(*x, *y)?,
            to: at(*u, *v)?,
        }),
        ("highlight", [x, y, w, h]) => {
            let [l, t] = at(*x, *y)?;
            Some(Ink::Highlight {
                rect: [
                    l,
                    t,
                    *w as f64 * scale,
                    *h as f64 * m.region[3] / m.frame[1].max(1) as f64,
                ],
            })
        }
        ("clear", []) => Some(Ink::Clear),
        _ => None,
    }
}

pub fn provider_name(model: &str) -> String {
    match model.split(':').next().unwrap_or_default() {
        "chatgpt" | "codex" => "ChatGPT via Codex".into(),
        "openai" | "openai-realtime" => "OpenAI".into(),
        "anthropic" => "Anthropic".into(),
        "gemini" | "gemini-live" | "gemini-computer-use" => "Google".into(),
        "openrouter" => "OpenRouter".into(),
        "deepseek" => "DeepSeek".into(),
        "openai-compatible" => "the configured OpenAI-compatible server".into(),
        "fake" => "no one (the offline demo)".into(),
        "ollama" | "lmstudio" | "vllm" => "a model on this computer".into(),
        other => other.into(),
    }
}

pub const AUTO_SPEECH: &str = "Auto";
pub const CHATGPT_SPEECH: &str = "chatgpt:gpt-6.3-astra";
pub const SPEECH_OPTIONS: &[&str] = &[
    AUTO_SPEECH,
    CHATGPT_SPEECH,
    "parakeet:v3",
    "whisper:small",
    "openai:gpt-4o-mini-transcribe",
    "gemini:gemini-2.5-flash",
    "openai-compatible:whisper-1",
    "whisper-local:whisper-1",
];

pub fn local_speech(spec: &str) -> bool {
    matches!(
        spec,
        "parakeet:v3" | "whisper:small" | "whisper:turbo" | "canary:180m-flash"
    ) || spec
        .strip_prefix("whisper-local:")
        .is_some_and(|m| !m.is_empty() && !m.contains(char::is_whitespace))
}

pub fn valid_speech(spec: &str) -> bool {
    spec == AUTO_SPEECH
        || spec == CHATGPT_SPEECH
        || local_speech(spec)
        || spec.split_once(':').is_some_and(|(vendor, model)| {
            matches!(vendor, "openai" | "gemini" | "openai-compatible" | "deepseek")
                && !model.is_empty()
                && !model.contains(char::is_whitespace)
        })
}

pub fn speech_key(spec: &str) -> Option<String> {
    key_env(spec).map(|env| format!("FREEFALL_VOICE_{env}"))
}

/// The speech model that will actually run for `speech` with task `model`
/// (mirrors [`Settings::speech_model`] for draft fields in the window).
pub fn effective_speech(model: &str, speech: &str) -> String {
    if speech != AUTO_SPEECH {
        return speech.to_string();
    }
    let vendor = model.split(':').next().unwrap_or_default();
    if matches!(vendor, "chatgpt" | "codex") {
        CHATGPT_SPEECH.to_string()
    } else {
        "parakeet:v3".to_string()
    }
}

/// Whether ChatGPT speech (gpt-6.3-astra) is needed for this task model and
/// speech choice. Local or other-API speech must not require Astra.
pub fn needs_chatgpt_speech(model: &str, speech: &str) -> bool {
    effective_speech(model, speech) == CHATGPT_SPEECH
}

/// The task vendors the Python brain knows (`providers.VENDORS`).
const MODEL_VENDORS: &[&str] = &[
    "openai",
    "openai-responses",
    "openai-realtime",
    "realtime",
    "anthropic",
    "claude",
    "gemini",
    "google",
    "gemini-live",
    "gemini-computer-use",
    "openrouter",
    "deepseek",
    "vercel",
    "openai-compatible",
    "ollama",
    "lmstudio",
    "vllm",
    "chatgpt",
    "codex",
    "fake",
];

/// A task model spec in `vendor:model` form the brain can load. An empty
/// model is allowed only for the scripted demo, chatgpt and codex (its default).
pub fn valid_model(spec: &str) -> bool {
    let spec = spec.trim();
    let Some((vendor, model)) = spec.split_once(':') else {
        return false;
    };
    if !MODEL_VENDORS.contains(&vendor) || model.chars().any(char::is_whitespace) {
        return false;
    }
    if model.is_empty() {
        matches!(vendor, "fake" | "chatgpt" | "codex")
    } else {
        true
    }
}

/// How the window names the OpenCode/self-hosted endpoint at `base_url`.
pub fn compat_server_label(base_url: &str) -> &'static str {
    let lower = base_url.trim().to_ascii_lowercase();
    if lower.contains("opencode.ai") {
        if lower.contains("/go/") {
            "OpenCode Go"
        } else {
            "OpenCode"
        }
    } else if lower.contains("localhost") || lower.contains("127.0.0.1") || lower.contains("[::1]") {
        "Local server"
    } else {
        "Custom API"
    }
}

/// A compact "Provider · model" label for the Now row and the empty card.
pub fn model_label(model: &str, compat_label: &str) -> String {
    let (vendor, rest) = model.split_once(':').unwrap_or((model, ""));
    let rest = rest.trim();
    let (name, shown) = match vendor {
        "chatgpt" | "codex" => ("ChatGPT", if rest.is_empty() { "default" } else { rest }),
        "openai" | "openai-realtime" | "openai-responses" => ("OpenAI", rest),
        "anthropic" | "claude" => ("Anthropic", rest),
        "gemini" | "google" | "gemini-live" | "gemini-computer-use" => ("Google", rest),
        "openrouter" => ("OpenRouter", rest),
        "deepseek" => ("DeepSeek", rest),
        "vercel" => ("Vercel", rest),
        "openai-compatible" => (compat_label, rest),
        "ollama" | "lmstudio" | "vllm" => ("On this computer", rest),
        "fake" => return "Demo · offline".into(),
        other => (other, rest),
    };
    if shown.is_empty() {
        name.to_string()
    } else {
        format!("{name} · {shown}")
    }
}

/// What the window shows for a brain event, if anything.
pub fn describe(event: &BrainEvent) -> Option<ToUi> {
    match event {
        BrainEvent::Label(l) => Some(ToUi::Status(l.label.clone())),
        BrainEvent::Say(s) => Some(ToUi::Say(s.text.clone())),
        BrainEvent::Error(e) => Some(ToUi::Line(format!("Error: {}", e.message))),
        BrainEvent::TaskUpdated(t) => Some(ToUi::Task(TaskUpdate {
            task_id: task_id_string(&t.task_id),
            state: t.state.clone(),
            title: t.title.clone(),
        })),
        BrainEvent::Clock(c) => Some(ToUi::Clock(c.clone())),
        BrainEvent::Commands(_) => None,
        _ => None,
    }
}

/// A task id as text: the brain sends a number or a string. Values print as
/// JSON (`"x"` for a string, `12` for a number), so string quotes are stripped;
/// this needs no direct serde_json dependency in this crate.
pub fn task_id_string(id: &impl std::fmt::Display) -> String {
    let s = id.to_string();
    if let Some(inner) = s.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')) {
        inner.to_string()
    } else if s == "null" {
        String::new()
    } else {
        s
    }
}

/// The task is over: done or stopped, or the brain went back to listening
/// (as the core treats "Paused" and "Listening"). Frames stop here.
pub fn task_ended(event: &BrainEvent) -> bool {
    match event {
        BrainEvent::TaskUpdated(t) => matches!(t.state.as_str(), "done" | "stopped"),
        BrainEvent::Label(l) => matches!(l.label.as_str(), "Paused" | "Listening"),
        _ => false,
    }
}

/// The brain began working on the queued request: a non-terminal task update.
pub fn task_began(event: &BrainEvent) -> bool {
    matches!(event, BrainEvent::TaskUpdated(t) if !matches!(t.state.as_str(), "done" | "stopped"))
}

/// A "Paused" / "Listening" label: the brain went idle. A fresh session emits
/// `Listening` before it reads the queued request, so callers must only treat
/// this as a task end after [`task_began`] or [`working_label`] said the task
/// actually started.
pub fn idle_label(event: &BrainEvent) -> bool {
    matches!(event, BrainEvent::Label(l) if matches!(l.label.as_str(), "Paused" | "Listening"))
}

/// A "Thinking" / "Working" label: the brain is (or resumed) working.
pub fn working_label(event: &BrainEvent) -> bool {
    matches!(event, BrainEvent::Label(l) if matches!(l.label.as_str(), "Thinking" | "Working"))
}

/// At most how many characters of typed or said text a step shows.
const STEP_TEXT_CHARS: usize = 40;
/// At most how many notes a card keeps (the newest).
const MAX_NOTES: usize = 8;

fn shorten(text: &str) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(STEP_TEXT_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// The argument after a line's verb, with one pair of matching quotes removed.
fn line_tail(line: &str) -> &str {
    let line = line.trim();
    let end = line
        .find(|c: char| !(c.is_ascii_alphabetic() || c == '_'))
        .unwrap_or(line.len());
    let tail = line[end..].trim();
    let tail = tail.strip_prefix(':').unwrap_or(tail).trim();
    if tail.chars().count() >= 2 {
        let quote = tail.chars().next().unwrap_or('"');
        if matches!(quote, '"' | '\'')
            && let Some(inner) = tail.strip_prefix(quote).and_then(|s| s.strip_suffix(quote))
        {
            return inner;
        }
    }
    tail
}

/// Plain words for a command line ("click 712 116" -> "Clicked"), as the
/// macOS app's `Step.words`. An unparsable line is shown trimmed as written.
fn typed_words(text: &str) -> String {
    let n = text.chars().count();
    format!("Typed {n} character{}", if n == 1 { "" } else { "s" })
}

/// A step line safe to keep in the card/history: typed text may be a
/// password or code, so only the command and its length are kept.
pub fn shown_step_line(line: &str) -> String {
    match lines::parse(line) {
        Ok(Line::Type { text }) => format!("type \"{} characters\"", text.chars().count()),
        Ok(Line::TypeElement { n, text }) => format!("type #{n} \"{} characters\"", text.chars().count()),
        _ => line.to_string(),
    }
}

pub fn step_words(line: &str) -> String {
    let raw = line.trim();
    match lines::parse(line) {
        Ok(Line::Type { text }) => typed_words(&text),
        Ok(Line::TypeElement { text, .. }) => typed_words(&text),
        Ok(Line::Click { .. }) => "Clicked".into(),
        Ok(Line::Double { .. }) => "Double-clicked".into(),
        Ok(Line::Drag { .. }) => "Dragged".into(),
        Ok(Line::Scroll { .. }) => "Scrolled".into(),
        Ok(Line::Move { .. }) => "Moved".into(),
        Ok(Line::Press { keys }) => format!("Pressed {}", keys.join("+")),
        Ok(Line::Hold { key }) => format!("Held {key}"),
        Ok(Line::Release { key }) if key == "all" => "Released all".into(),
        Ok(Line::Release { key }) => format!("Released {key}"),
        Ok(Line::Wait { ms }) => format!("Waited {ms} ms"),
        Ok(Line::PressElement { .. }) => "Pressed".into(),
        Ok(Line::FocusElement { .. }) => "Focused".into(),
        Ok(Line::Open { target }) => format!("Opened {target}"),
        Ok(Line::Ink { hint }) if hint.trim().is_empty() => "Drew".into(),
        Ok(Line::Ink { hint }) => hint,
        Ok(Line::NoInput { verb }) => match verb.as_str() {
            "say" => {
                let text = line_tail(line);
                if text.is_empty() {
                    "Said".into()
                } else {
                    format!("Said \"{}\"", shorten(text))
                }
            }
            "inspect" => "Looked closer".into(),
            "done" => {
                let text = line_tail(line);
                if text.is_empty() {
                    "Done".into()
                } else {
                    text.to_string()
                }
            }
            _ => raw.to_string(),
        },
        Err(_) => raw.to_string(),
    }
}

/// The answer text of a finished `done "…"` line, if the line is one.
fn done_answer(line: &str) -> Option<String> {
    match lines::parse(line) {
        Ok(Line::NoInput { verb }) if verb == "done" => {
            let text = step_words(line);
            (!text.is_empty()).then_some(text)
        }
        _ => None,
    }
}

/// One step of the running task on the task card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepStatus {
    Done,
    Active,
    Waiting,
    Todo,
    Failed,
}

/// One row of the task card: a command the task ran or waits on.
#[derive(Debug, Clone, PartialEq)]
pub struct CardStep {
    pub id: String,
    pub line: String,
    pub text: String,
    pub status: StepStatus,
    pub ok: bool,
    pub error: Option<String>,
    pub seconds: Option<f64>,
    pub wait_seconds: Option<u64>,
    pub wait_until: Option<std::time::Instant>,
}

/// The task card: title, state, elapsed time, steps and notes, built from the
/// brain's task updates, step events, clock reports and confirmations. Pure and
/// unit-testable; times are passed in.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CardModel {
    pub title: String,
    pub state: String,
    pub task_id: Option<String>,
    pub started: Option<std::time::Instant>,
    pub ended: Option<std::time::Instant>,
    pub steps: Vec<CardStep>,
    pub notes: Vec<String>,
    /// The latest answer for the Answer actions (Copy / Insert / Dismiss): a
    /// `say` reply or a finished `done "…"` summary.
    pub answer: Option<String>,
}

fn wait_left(until: Instant, now: Instant) -> u64 {
    until.saturating_duration_since(now).as_secs_f64().ceil() as u64
}

fn clean_summary(summary: &str) -> &str {
    let s = summary.trim();
    if s.ends_with(')')
        && let Some(i) = s.rfind(" (held:")
    {
        return s[..i].trim_end();
    }
    s
}

impl CardModel {
    /// A task update: an active task starts a fresh card when its id differs
    /// from the current one or when the previous one ended; done and stopped
    /// keep the steps and notes and record when the task ended.
    pub fn apply_task(&mut self, t: &TaskUpdate, now: Instant) {
        match t.state.as_str() {
            "active" => {
                let same = self.task_id.as_deref() == Some(t.task_id.as_str());
                let fresh = !same || matches!(self.state.as_str(), "done" | "stopped");
                if fresh {
                    self.steps.clear();
                    self.notes.clear();
                    self.answer = None;
                    self.task_id = Some(t.task_id.clone());
                    self.started = Some(now);
                    self.ended = None;
                } else if self.started.is_none() {
                    self.started = Some(now);
                    self.ended = None;
                }
                self.title = t.title.clone();
                self.state = t.state.clone();
            }
            "done" | "stopped" => {
                self.state = t.state.clone();
                self.title = t.title.clone();
                self.ended = Some(now);
                if self.task_id.is_none() {
                    self.task_id = Some(t.task_id.clone());
                }
            }
            _ => {}
        }
    }

    /// A command is about to run: reuse its row (a waiting one, say) or add it.
    pub fn apply_step_start(&mut self, ev: &StepEvent) {
        let text = step_words(&ev.line);
        let line = shown_step_line(&ev.line);
        if let Some(s) = self.steps.iter_mut().find(|s| s.id == ev.cmd_id) {
            s.line = line;
            s.text = text;
            s.status = StepStatus::Active;
            s.ok = true;
            s.error = None;
            s.seconds = None;
            s.wait_seconds = None;
            s.wait_until = None;
            return;
        }
        self.steps.push(CardStep {
            id: ev.cmd_id.clone(),
            line,
            text,
            status: StepStatus::Active,
            ok: true,
            error: None,
            seconds: None,
            wait_seconds: None,
            wait_until: None,
        });
    }

    /// A command finished: record its outcome and duration in seconds.
    pub fn apply_step_done(&mut self, ev: &StepEvent) {
        let status = if ev.ok { StepStatus::Done } else { StepStatus::Failed };
        let seconds = (ev.ms > 0.0).then(|| ev.ms / 1000.0);
        if ev.ok
            && let Some(answer) = done_answer(&ev.line)
        {
            self.answer = Some(answer);
        }
        if let Some(s) = self.steps.iter_mut().find(|s| s.id == ev.cmd_id) {
            s.ok = ev.ok;
            s.error = ev.error.clone();
            s.status = status;
            if let Some(secs) = seconds {
                s.seconds = Some(secs);
            }
            s.wait_seconds = None;
            s.wait_until = None;
            return;
        }
        self.steps.push(CardStep {
            id: ev.cmd_id.clone(),
            line: shown_step_line(&ev.line),
            text: step_words(&ev.line),
            status,
            ok: ev.ok,
            error: ev.error.clone(),
            seconds,
            wait_seconds: None,
            wait_until: None,
        });
    }

    /// The brain's stage clocks for a command: their sum, when positive, is
    /// the step's duration (a clock report with no timings keeps the wall-clock
    /// seconds already recorded).
    pub fn apply_clock(&mut self, c: &ClockReport) {
        let Some(s) = self.steps.iter_mut().find(|s| s.id == c.cmd_id) else {
            return;
        };
        let sum: f64 = [c.obs, c.net, c.inf, c.disp, c.app, c.fb].into_iter().flatten().sum();
        if sum > 0.0 {
            s.seconds = Some(sum / 1000.0);
        }
    }

    /// A confirmation is waiting on the person: show a waiting row (reusing
    /// the command's row when it exists) counting down to `until`.
    pub fn apply_waiting(&mut self, cmd_id: Option<&str>, summary: &str, until: Instant, now: Instant) {
        let cleaned = clean_summary(summary);
        let id = match cmd_id {
            Some(id) => id.to_string(),
            None => format!("confirm:{cleaned}"),
        };
        let wait_seconds = wait_left(until, now);
        if let Some(s) = self.steps.iter_mut().find(|s| s.id == id) {
            s.status = StepStatus::Waiting;
            s.text = cleaned.to_string();
            s.ok = true;
            s.error = None;
            s.wait_seconds = Some(wait_seconds);
            s.wait_until = Some(until);
            return;
        }
        self.steps.push(CardStep {
            id,
            line: cleaned.to_string(),
            text: cleaned.to_string(),
            status: StepStatus::Waiting,
            ok: true,
            error: None,
            seconds: None,
            wait_seconds: Some(wait_seconds),
            wait_until: Some(until),
        });
    }

    /// The person answered: an approved wait becomes the active step, a
    /// declined one fails as not confirmed. Only the latest waiting step is
    /// resolved: an older superseded row keeps its history.
    pub fn apply_confirm_result(&mut self, approved: bool) {
        let Some(s) = self.steps.iter_mut().rev().find(|s| s.status == StepStatus::Waiting) else {
            return;
        };
        s.wait_seconds = None;
        s.wait_until = None;
        if approved {
            s.status = StepStatus::Active;
        } else {
            s.status = StepStatus::Failed;
            s.ok = false;
            s.error = Some("Not confirmed".into());
        }
    }

    /// Refresh the countdown of every waiting step; an expired one stays at 0
    /// until the confirmation's outcome arrives.
    pub fn tick(&mut self, now: Instant) {
        for s in &mut self.steps {
            if s.status == StepStatus::Waiting
                && let Some(until) = s.wait_until
            {
                s.wait_seconds = Some(wait_left(until, now));
            }
        }
    }

    /// A reply from the brain becomes the card's answer and a note.
    pub fn apply_say(&mut self, text: &str) {
        let answer = text.trim();
        if !answer.is_empty() {
            self.answer = Some(answer.to_string());
        }
        self.apply_note(text);
    }

    /// The person dismissed the answer: Copy / Insert actions are hidden until
    /// the next reply (the step and notes stay on the card).
    pub fn dismiss_answer(&mut self) {
        self.answer = None;
    }

    /// Add a note, keeping only the newest few.
    pub fn apply_note(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        self.notes.push(line.to_string());
        let overflow = self.notes.len().saturating_sub(MAX_NOTES);
        if overflow > 0 {
            self.notes.drain(..overflow);
        }
    }

    /// Listening or Paused ends the running step: anything unfinished becomes
    /// a todo step again. Other labels do not touch the steps.
    pub fn apply_label(&mut self, label: &str) {
        if matches!(label, "Listening" | "Paused") {
            self.finish_unfinished();
        }
    }

    /// Active and waiting steps are left as todo steps: the task was
    /// interrupted or its outcome is unknown.
    pub fn finish_unfinished(&mut self) {
        for s in &mut self.steps {
            if matches!(s.status, StepStatus::Active | StepStatus::Waiting) {
                s.status = StepStatus::Todo;
                s.wait_seconds = None;
                s.wait_until = None;
            }
        }
    }

    /// The task ended without a `task.updated` done/stopped (Stop button, Esc
    /// twice, Paused/Listening, mode or settings change): finish running steps
    /// and stop the card's timer. A later `task.updated` done/stopped still
    /// updates the state and title; an already finished card is left alone.
    pub fn stop(&mut self, now: Instant) {
        self.finish_unfinished();
        if self.is_active() {
            self.state = "stopped".into();
            self.ended = Some(now);
        }
    }

    /// Nothing on the card yet: no title, notes or steps.
    pub fn is_empty(&self) -> bool {
        self.title.is_empty() && self.notes.is_empty() && self.steps.is_empty()
    }

    /// The task is still running.
    pub fn is_active(&self) -> bool {
        self.state == "active"
    }

    /// The task's running time as "M:SS", up to `ended` or `now`.
    pub fn elapsed_text(&self, now: Instant) -> String {
        let Some(started) = self.started else {
            return "0:00".into();
        };
        let end = self.ended.unwrap_or(now);
        let secs = end.saturating_duration_since(started).as_secs();
        format!("{}:{:02}", secs / 60, secs % 60)
    }

    pub fn has_steps(&self) -> bool {
        !self.steps.is_empty()
    }

    /// The README example: "Search for Jev", started 6 s ago, three finished
    /// steps, "Press Search" waiting 3 s and "Check the results" still todo.
    pub fn demo(now: Instant) -> CardModel {
        let started = now.checked_sub(Duration::from_secs(6)).unwrap_or(now);
        let wait_until = now.checked_add(Duration::from_secs(3)).unwrap_or(now);
        let step = |id: &str, line: &str, text: &str, status: StepStatus, seconds: Option<f64>| CardStep {
            id: id.into(),
            line: line.into(),
            text: text.into(),
            status,
            ok: true,
            error: None,
            seconds,
            wait_seconds: None,
            wait_until: None,
        };
        CardModel {
            title: "Search for Jev".into(),
            state: "active".into(),
            task_id: Some("demo".into()),
            started: Some(started),
            ended: None,
            notes: Vec::new(),
            answer: None,
            steps: vec![
                step(
                    "c1",
                    r#"say "search for Jev""#,
                    r#"Heard "search for Jev""#,
                    StepStatus::Done,
                    Some(0.9),
                ),
                step(
                    "c2",
                    "click 712 116",
                    "Clicked the search field",
                    StepStatus::Done,
                    Some(1.1),
                ),
                step("c3", r#"type "Jev""#, r#"Typed "Jev""#, StepStatus::Done, Some(0.8)),
                CardStep {
                    id: "c4".into(),
                    line: "click 852 116".into(),
                    text: "Press Search".into(),
                    status: StepStatus::Waiting,
                    ok: true,
                    error: None,
                    seconds: None,
                    wait_seconds: Some(3),
                    wait_until: Some(wait_until),
                },
                step(
                    "c5",
                    r#"done "Check the results""#,
                    "Check the results",
                    StepStatus::Todo,
                    None,
                ),
            ],
        }
    }
}

/// How long a confirmation waits, as the macOS app: the brain's countdown,
/// at most the person's limit; an unusable value takes the limit, then 10 s.
pub fn confirm_wait(requested: f64, limit: f64) -> f64 {
    let cap = if limit.is_finite() && limit > 0.0 { limit } else { 10.0 };
    let asked = if requested.is_finite() && requested > 0.0 {
        requested
    } else {
        cap
    };
    asked.min(cap)
}

/// The countdown pill's text.
pub fn countdown_text(summary: &str, left: f64) -> String {
    let left = left.ceil().max(0.0) as u64;
    format!("{summary} in {left} s. Choose Now to do it; otherwise Freefall does not.")
}

/// The brain to start when nothing answers on the brain port: the installed
/// one next to this app (`bin\..\brain\python`, as `freefall-brain.cmd`), else
/// the Python in `FREEFALL_PYTHON` (a source checkout). Isolated (-I) for the
/// installed copy, so nothing on the machine can load code into it.
pub fn brain_launch(
    exe: &Path,
    model: &str,
    env: &dyn Fn(&str) -> Option<String>,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<(PathBuf, Vec<String>)> {
    let serve = |mut args: Vec<String>| {
        args.extend(["-m", "freefall.cli", "serve", "--provider", model].map(String::from));
        args
    };
    let (python, isolated) = brain_python(exe, env, exists)?;
    let flags = if isolated {
        vec!["-I".into(), "-B".into()]
    } else {
        vec!["-B".into()]
    };
    Some((python, serve(flags)))
}

/// The source checkout this executable lives in, if any: the nearest ancestor
/// folder holding `src/freefall/__init__.py`. Used to put exactly this checkout
/// on PYTHONPATH, even when Freefall was launched without Start-Freefall.cmd
/// and the venv has an older editable install.
pub fn source_root(exe: &Path, exists: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut dir = exe.parent();
    while let Some(d) = dir {
        if d.as_os_str().is_empty() {
            break;
        }
        if exists(&d.join("src").join("freefall").join("__init__.py")) {
            return Some(d.to_path_buf());
        }
        dir = d.parent();
    }
    None
}

/// The Python of a source checkout around `exe`: its own `.venv`/`venv`, or
/// the sibling `freefall` checkout's `.venv` (the worktree layout used on the
/// Windows development machine).
fn checkout_python(exe: &Path, exists: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut dir = exe.parent();
    while let Some(d) = dir {
        if d.as_os_str().is_empty() {
            break;
        }
        for candidate in [
            d.join(".venv").join("Scripts").join("python.exe"),
            d.join("venv").join("Scripts").join("python.exe"),
        ] {
            if exists(&candidate) {
                return Some(candidate);
            }
        }
        if let Some(parent) = d.parent() {
            let sibling = parent.join("freefall");
            let candidate = sibling.join(".venv").join("Scripts").join("python.exe");
            if exists(&sibling.join("src").join("freefall").join("__init__.py")) && exists(&candidate) {
                return Some(candidate);
            }
        }
        dir = d.parent();
    }
    None
}

/// The Python interpreter for auxiliary brain modules (ChatGPT readiness,
/// Voice checks): installed copy, then FREEFALL_PYTHON, then the source
/// checkout around the executable. The bool is true when it is the installed,
/// isolated copy (run it with `-I`).
pub fn brain_python(
    exe: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<(PathBuf, bool)> {
    // A short path without a grandparent (e.g. `freefall-app.exe`) still falls
    // back to FREEFALL_PYTHON / the checkout instead of giving up.
    let installed = exe
        .parent()
        .and_then(Path::parent)
        .map(|p| p.join("brain").join("python").join("python.exe"));
    if let Some(installed) = installed
        && exists(&installed)
    {
        return Some((installed, true));
    }
    if let Some(python) = env("FREEFALL_PYTHON").filter(|p| !p.trim().is_empty()) {
        let path = PathBuf::from(python);
        if exists(&path) {
            return Some((path, false));
        }
    }
    checkout_python(exe, exists).map(|p| (p, false))
}

/// The environment variable a model's key goes in, as the brain reads it
/// (`config.py`'s DEFAULT_KEY_ENVS); None for models that need no key.
pub fn key_env(model: &str) -> Option<&'static str> {
    match model.split(':').next().unwrap_or_default() {
        "chatgpt" | "codex" => None,
        "openai" | "openai-realtime" => Some("OPENAI_API_KEY"),
        "anthropic" => Some("ANTHROPIC_API_KEY"),
        "gemini" | "gemini-live" | "gemini-computer-use" => Some("GEMINI_API_KEY"),
        "openrouter" => Some("OPENROUTER_API_KEY"),
        "deepseek" => Some("DEEPSEEK_API_KEY"),
        "openai-compatible" => Some("OPENAI_COMPATIBLE_API_KEY"),
        _ => None,
    }
}

/// The modes the window offers; Drive only after the person allowed it.
pub fn modes(drive_allowed: bool) -> Vec<Mode> {
    let mut m = vec![Mode::Background, Mode::DryRun, Mode::Guide];
    if drive_allowed {
        m.push(Mode::Drive);
    }
    m
}

/// The mode a session really gets, as on macOS (`BrainLaunch.effectiveMode`).
/// The Demo model (`fake:*`) is a fixed script that clicks and types blindly:
/// it only ever gets Dry-run, or Guide (which never acts). Drive needs the
/// person's consent; without it the session drops to Background.
pub fn effective_mode(requested: Mode, model: &str, drive_allowed: bool) -> Mode {
    let scripted = model.split(':').next() == Some("fake");
    if scripted {
        return if requested == Mode::Guide {
            Mode::Guide
        } else {
            Mode::DryRun
        };
    }
    if requested == Mode::Drive && !drive_allowed {
        Mode::Background
    } else {
        requested
    }
}

pub fn mode_name(m: Mode) -> &'static str {
    match m {
        Mode::DryRun => "Dry-run: plans, clicks nothing",
        Mode::Background => "Background: works in the app, pointer stays",
        Mode::Guide => "Guide: explains and points, never acts",
        Mode::Drive => "Drive: real mouse and keyboard",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freefall_client_core::protocol::{Commands, ErrorEvent, LabelUpdated, Say, TaskUpdated};
    use freefall_client_core::session::StepPhase;

    #[test]
    fn compatible_servers_do_not_reuse_provider_consent() {
        let mut s = Settings {
            model: "openai-compatible:test".into(),
            ..Settings::default()
        };
        assert_eq!(s.provider(), "the configured OpenAI-compatible server");
        s.disclosed_to = Some(s.provider());
        assert!(s.needs_disclosure());
    }

    #[test]
    fn the_window_shows_labels_replies_errors_and_task_ends() {
        let label = BrainEvent::Label(LabelUpdated {
            label: "Thinking".into(),
            detail: None,
        });
        assert!(matches!(describe(&label), Some(ToUi::Status(s)) if s == "Thinking"));
        let say = BrainEvent::Say(Say { text: "Hi".into() });
        assert!(matches!(describe(&say), Some(ToUi::Say(s)) if s == "Hi"));
        let err = BrainEvent::Error(ErrorEvent {
            code: "audio".into(),
            message: "No speech heard".into(),
        });
        assert!(matches!(describe(&err), Some(ToUi::Line(s)) if s == "Error: No speech heard"));
        let task = |state: &str| {
            BrainEvent::TaskUpdated(TaskUpdated {
                task_id: serde_json::json!(1),
                state: state.into(),
                title: "Search".into(),
            })
        };
        let done = describe(&task("done")).unwrap();
        match done {
            ToUi::Task(t) => {
                assert_eq!(t.task_id, "1");
                assert_eq!(t.state, "done");
                assert_eq!(t.title, "Search");
            }
            other => panic!("{other:?}"),
        }
        let running = describe(&task("running")).unwrap();
        assert!(matches!(running, ToUi::Task(t) if t.state == "running" && t.title == "Search"));
        assert!(task_ended(&task("done")) && task_ended(&task("stopped")));
        assert!(!task_ended(&task("running")));
        assert!(task_ended(&BrainEvent::Label(LabelUpdated {
            label: "Listening".into(),
            detail: None
        })));
        assert!(!task_ended(&label), "Thinking is still working");
        // A new task is only ended by an idle label after it actually began.
        assert!(task_began(&task("running")) && task_began(&task("active")));
        assert!(!task_began(&task("done")) && !task_began(&task("stopped")));
        let idle = BrainEvent::Label(LabelUpdated {
            label: "Listening".into(),
            detail: None,
        });
        let paused = BrainEvent::Label(LabelUpdated {
            label: "Paused".into(),
            detail: None,
        });
        let working = BrainEvent::Label(LabelUpdated {
            label: "Working".into(),
            detail: None,
        });
        assert!(idle_label(&idle) && idle_label(&paused) && !idle_label(&label));
        assert!(working_label(&label) && working_label(&working) && !working_label(&idle));
    }

    #[test]
    fn a_confirmation_waits_like_the_mac_app_and_says_what_happens_at_zero() {
        assert_eq!(confirm_wait(30.0, 3.0), 3.0);
        assert_eq!(confirm_wait(2.0, 3.0), 2.0);
        assert_eq!(confirm_wait(f64::NAN, 3.0), 3.0);
        assert_eq!(confirm_wait(0.0, 0.0), 10.0);
        let t = countdown_text("Press Search", 2.2);
        assert!(t.starts_with("Press Search in 3 s"), "{t}");
        assert!(t.contains("otherwise Freefall does not"), "{t}");
    }

    #[test]
    fn the_installed_brain_wins_then_the_source_checkout() {
        // Unix-style paths, so this decision is tested on Linux and macOS too.
        let exe = Path::new("/opt/freefall/bin/freefall-app.exe");
        let installed = Path::new("/opt/freefall/brain/python/python.exe");
        let none = |_: &str| None;
        let (py, args) = brain_launch(exe, "fake:demo", &none, &|p| p == installed).unwrap();
        assert_eq!(py, installed);
        assert_eq!(
            args,
            ["-I", "-B", "-m", "freefall.cli", "serve", "--provider", "fake:demo"],
            "isolated, as freefall-brain.cmd"
        );
        let dev = |k: &str| (k == "FREEFALL_PYTHON").then(|| "/opt/src/freefall/.venv/Scripts/python.exe".to_string());
        let (py, args) = brain_launch(exe, "openai:x", &dev, &|p| !p.starts_with("/opt/freefall")).unwrap();
        assert_eq!(py, Path::new("/opt/src/freefall/.venv/Scripts/python.exe"));
        assert_eq!(args[0], "-B");
        assert!(
            brain_launch(exe, "x", &none, &|_| false).is_none(),
            "nothing found: say so, start nothing"
        );
        assert!(
            brain_launch(exe, "x", &dev, &|_| false).is_none(),
            "a missing python is not run"
        );
    }

    #[test]
    fn speech_selection_is_independent_and_requires_fresh_consent() {
        let mut s = Settings::parse("model=chatgpt:gpt-6.1-terra");
        assert_eq!(s.speech_model(), CHATGPT_SPEECH);
        s.disclosed_to = Some(s.consent_id());
        s.speech = "whisper:small".into();
        assert!(s.needs_disclosure());
        assert_eq!(Settings::parse(&s.format()).speech_model(), "whisper:small");
        s.model = "openai:gpt-6".into();
        s.speech = AUTO_SPEECH.into();
        assert_eq!(s.speech_model(), "parakeet:v3");
        s.speech = "openai:gpt-4o-mini-transcribe".into();
        assert_eq!(
            speech_key(s.speech_model()).as_deref(),
            Some("FREEFALL_VOICE_OPENAI_API_KEY")
        );
        assert_ne!(speech_key(s.speech_model()).as_deref(), key_env(&s.model));
        assert!(!valid_speech("unknown:bad"));
    }

    #[test]
    fn chatgpt_uses_plan_sign_in() {
        assert_eq!(key_env("chatgpt:"), None);
        assert_eq!(provider_name("chatgpt:"), "ChatGPT via Codex");
        assert_eq!(
            Settings::parse(&format!("model={CHATGPT_MODEL}\n")).model,
            CHATGPT_MODEL
        );
        assert_eq!(key_env(CHATGPT_MODEL), None);
    }

    #[test]
    fn keys_go_in_the_variable_the_brain_reads() {
        assert_eq!(
            key_env("openrouter:google/gemini-3.1-flash-lite"),
            Some("OPENROUTER_API_KEY")
        );
        assert_eq!(key_env("anthropic:claude-haiku-5-5"), Some("ANTHROPIC_API_KEY"));
        assert_eq!(key_env("fake:demo"), None);
        assert_eq!(key_env("ollama:llama4"), None, "local models need no key");
    }

    #[test]
    fn settings_round_trip_and_never_start_in_drive_unless_allowed() {
        let s = Settings {
            model: "openrouter:google/gemini-3.1-flash-lite".into(),
            speech: AUTO_SPEECH.into(),
            mode: Mode::Guide,
            drive_allowed: true,
            speak: true,
            private: "notepad".into(),
            disclosed_to: Some("OpenRouter | parakeet:v3".into()),
        };
        assert_eq!(Settings::parse(&s.format()), s);
        assert_eq!(Settings::parse(""), Settings::default());
        let sneaky = Settings::parse("mode=drive\ndrive_allowed=false\n");
        assert_eq!(sneaky.mode, Mode::Background, "Drive needs its own consent");
        assert!(!s.needs_disclosure());
        let other = Settings {
            model: "openai:gpt-6".into(),
            ..s
        };
        assert!(other.needs_disclosure(), "a new provider is asked again");
        assert!(other.disclosure_text().contains("locally"));
    }

    #[test]
    fn background_works_in_the_private_app_or_the_app_in_front() {
        let mut s = Settings::default();
        assert_eq!(choose_target(&s, Some(7)), TargetChoice::Front(7));
        assert_eq!(choose_target(&s, None), TargetChoice::Missing);
        s.private = " notepad ".into();
        assert_eq!(
            choose_target(&s, Some(7)),
            TargetChoice::Named("notepad".into()),
            "Private wins"
        );
        s.private.clear();
        s.mode = Mode::DryRun;
        assert_eq!(
            choose_target(&s, Some(7)),
            TargetChoice::None,
            "full screen outside Background"
        );
        assert_eq!(app_name(r"C:\Windows\System32\notepad.exe"), "notepad");
        assert_eq!(app_name("Calc.EXE"), "Calc");
    }

    #[test]
    fn the_icon_is_a_round_opaque_disc_on_a_clear_square() {
        let px = icon_pixels(32);
        assert_eq!(px.len(), 32 * 32);
        let alpha = |x: usize, y: usize| px[y * 32 + x] >> 24;
        assert_eq!(alpha(0, 0), 0, "corners are clear");
        assert_eq!(alpha(16, 16), 255);
        assert_eq!(px[16 * 32 + 16] & 0x00FF_FFFF, 0x00FF_FFFF, "a white dot in the middle");
        assert_eq!(px[16 * 32 + 4] & 0x00FF_FFFF, 0x003B_8AF5, "Freefall blue around it");
    }

    #[test]
    fn guide_ink_lands_where_the_frame_pixels_are_on_screen() {
        // A 960x540 frame of a 1920x1080 display whose origin is (100, 0).
        let m = Mapping {
            region: [100.0, 0.0, 1920.0, 1080.0],
            frame: [960, 540],
        };
        assert_eq!(
            ink("circle 10 20 5", &m),
            Some(Ink::Circle {
                center: [121.0, 41.0],
                radius: 10.0
            })
        );
        assert_eq!(
            ink("arrow 0 0 10 0", &m),
            Some(Ink::Arrow {
                from: [101.0, 1.0],
                to: [121.0, 1.0]
            })
        );
        assert_eq!(
            ink("highlight 10 20 30 40", &m),
            Some(Ink::Highlight {
                rect: [121.0, 41.0, 60.0, 80.0]
            })
        );
        assert_eq!(ink("clear", &m), Some(Ink::Clear));
        for not_ink in [
            "click 10 20",
            "circle 10 20 0",
            "circle 5000 20 5",
            "box 1 2 3 4",
            "say \"circle 1 2 3\"",
        ] {
            assert_eq!(ink(not_ink, &m), None, "{not_ink}");
        }
    }

    #[test]
    fn drive_is_offered_only_when_allowed() {
        assert!(!modes(false).contains(&Mode::Drive));
        assert_eq!(modes(true).last(), Some(&Mode::Drive));
        assert_eq!(modes(false)[0], Mode::Background, "the app default, as on macOS");
    }

    #[test]
    fn demo_never_gets_a_mode_that_acts() {
        // The scripted Demo model clicks and types blindly: only Guide (which
        // never acts) or Dry-run, whatever the picker says (macOS effectiveMode).
        assert_eq!(effective_mode(Mode::Background, DEMO_MODEL, true), Mode::DryRun);
        assert_eq!(effective_mode(Mode::Drive, DEMO_MODEL, true), Mode::DryRun);
        assert_eq!(effective_mode(Mode::DryRun, DEMO_MODEL, true), Mode::DryRun);
        assert_eq!(effective_mode(Mode::Guide, DEMO_MODEL, true), Mode::Guide);
        // Any fake:* test model is scripted too.
        assert_eq!(effective_mode(Mode::Background, "fake:other", true), Mode::DryRun);
        // Real models keep what the person chose; Drive still needs consent.
        assert_eq!(
            effective_mode(Mode::Background, "openai:gpt-6", false),
            Mode::Background
        );
        assert_eq!(effective_mode(Mode::Guide, "openai:gpt-6", false), Mode::Guide);
        assert_eq!(effective_mode(Mode::Drive, "openai:gpt-6", true), Mode::Drive);
        assert_eq!(effective_mode(Mode::Drive, "openai:gpt-6", false), Mode::Background);
        // A provider whose model name merely contains "fake" is not scripted.
        assert_eq!(
            effective_mode(Mode::Background, "openai:fake-model", false),
            Mode::Background
        );
        assert_eq!(
            effective_mode(Mode::Drive, "openai-compatible:fake:demo", true),
            Mode::Drive
        );
    }

    #[test]
    fn whisper_local_needs_a_model_name() {
        assert!(!local_speech("whisper-local:"));
        assert!(!valid_speech("whisper-local:"));
        assert!(local_speech("whisper-local:whisper-1"));
        assert!(valid_speech("whisper-local:whisper-1"));
    }

    #[test]
    fn brain_python_and_launch_find_the_installed_copy_then_the_env() {
        let exe = Path::new("/x/bin/freefall-app");
        let installed = PathBuf::from("/x/brain/python/python.exe");
        let none = |_: &str| None;
        let (py, isolated) = brain_python(exe, &none, &|p| p == installed.as_path()).unwrap();
        assert_eq!((py, isolated), (installed.clone(), true));
        let (py, args) = brain_launch(exe, "fake:demo", &none, &|p| p == installed.as_path()).unwrap();
        assert_eq!(py, installed);
        assert_eq!(
            args,
            ["-I", "-B", "-m", "freefall.cli", "serve", "--provider", "fake:demo"]
        );

        let dev = PathBuf::from("/opt/python/python.exe");
        let env = |k: &str| (k == "FREEFALL_PYTHON").then(|| "/opt/python/python.exe".to_string());
        let exists = |p: &Path| p == dev.as_path();
        let (py, isolated) = brain_python(exe, &env, &exists).unwrap();
        assert_eq!((py, isolated), (dev.clone(), false));
        let (py, args) = brain_launch(exe, "openai:x", &env, &exists).unwrap();
        assert_eq!(py, dev);
        assert_eq!(args, ["-B", "-m", "freefall.cli", "serve", "--provider", "openai:x"]);

        assert!(brain_python(exe, &none, &|_| false).is_none());
        assert!(brain_python(exe, &env, &|_| false).is_none());
        assert!(brain_launch(exe, "x", &env, &|_| false).is_none());

        // A bare executable name has no parent directory to look for an
        // installed copy next to, but FREEFALL_PYTHON still works.
        let bare = Path::new("freefall-app.exe");
        assert_eq!(brain_python(bare, &env, &exists), Some((dev, false)));
    }

    #[test]
    fn checkout_discovery_works_when_launched_without_the_launcher_env() {
        let exe = Path::new("/repo/clients/target/release/freefall-app.exe");
        let none = |_: &str| None;
        let own = PathBuf::from("/repo/.venv/Scripts/python.exe");
        let (py, isolated) = brain_python(exe, &none, &|p| p == own.as_path()).unwrap();
        assert_eq!((py, isolated), (own, false));
        let root = PathBuf::from("/repo");
        assert_eq!(
            source_root(exe, &|p| p == root.join("src/freefall/__init__.py").as_path()),
            Some(root)
        );

        // A worktree sibling `freefall` checkout with its own venv.
        let worktree_exe = Path::new("/work/freefall-pr930/clients/target/release/freefall-app.exe");
        let sibling = PathBuf::from("/work/freefall");
        let sibling_venv = sibling.join(".venv/Scripts/python.exe");
        let sibling_init = sibling.join("src/freefall/__init__.py");
        let exists = |p: &Path| p == sibling_venv.as_path() || p == sibling_init.as_path();
        let (py, isolated) = brain_python(worktree_exe, &none, &exists).unwrap();
        assert_eq!((py, isolated), (sibling_venv.clone(), false));
        assert_eq!(
            source_root(worktree_exe, &exists),
            None,
            "worktree has no src of its own"
        );
    }

    #[test]
    fn model_labels_and_validation_are_explicit() {
        assert_eq!(
            model_label("openai-compatible:deepseek-v4.1-flash", "OpenCode Go"),
            "OpenCode Go · deepseek-v4.1-flash"
        );
        assert_eq!(model_label("chatgpt:gpt-6.1-terra", "x"), "ChatGPT · gpt-6.1-terra");
        assert_eq!(model_label("fake:demo", "x"), "Demo · offline");
        assert_eq!(
            compat_server_label("https://opencode.ai/inference/go/openai/v1"),
            "OpenCode Go"
        );
        assert_eq!(compat_server_label("https://opencode.ai/zen/v1"), "OpenCode");
        assert_eq!(compat_server_label("http://127.0.0.1:8000/v1"), "Local server");
        assert!(valid_model("openai-compatible:deepseek-v4.1-flash"));
        assert!(valid_model("chatgpt:gpt-6.1-terra"));
        assert!(valid_model("fake:demo"));
        assert!(!valid_model("deepseek"));
        assert!(!valid_model("made-up:model"));
        assert!(!valid_model("openai:bad model"));
        assert!(!valid_model("deepseek:"));
        assert!(!needs_chatgpt_speech(
            "openai-compatible:deepseek-v4.1-flash",
            AUTO_SPEECH
        ));
        assert!(!needs_chatgpt_speech("chatgpt:gpt-6.1-terra", "parakeet:v3"));
        assert!(needs_chatgpt_speech("chatgpt:gpt-6.1-terra", AUTO_SPEECH));
        assert!(needs_chatgpt_speech("openai:gpt-6", CHATGPT_SPEECH));
        assert_eq!(effective_speech("openai:gpt-6", AUTO_SPEECH), "parakeet:v3");
    }

    fn clock(cmd_id: &str) -> ClockReport {
        ClockReport {
            cmd_id: cmd_id.into(),
            obs: None,
            net: None,
            inf: None,
            line: None,
            disp: None,
            app: None,
            fb: None,
        }
    }

    fn step_event(cmd_id: &str, line: &str, phase: StepPhase, ok: bool, error: Option<&str>, ms: f64) -> StepEvent {
        StepEvent {
            cmd_id: cmd_id.into(),
            line: line.into(),
            phase,
            ok,
            error: error.map(str::to_string),
            ms,
        }
    }

    fn task_update(id: &str, state: &str, title: &str) -> TaskUpdate {
        TaskUpdate {
            task_id: id.into(),
            state: state.into(),
            title: title.into(),
        }
    }

    #[test]
    fn step_words_turns_lines_into_plain_words() {
        // Typed text can be a secret: only its length is shown or kept.
        assert_eq!(step_words(r#"type "Jev""#), "Typed 3 characters");
        assert_eq!(step_words(r#"type #2 "Jev""#), "Typed 3 characters");
        let long = format!("type \"{}\"", "a".repeat(50));
        assert_eq!(step_words(&long), "Typed 50 characters");
        assert_eq!(shown_step_line(r#"type "hunter2""#), r#"type "7 characters""#);
        assert_eq!(shown_step_line("click 10 20"), "click 10 20");
        assert_eq!(step_words("click 712 116"), "Clicked");
        assert_eq!(step_words("double 1 2"), "Double-clicked");
        assert_eq!(step_words("drag 1 2 3 4"), "Dragged");
        assert_eq!(step_words("scroll 0 0 0 3"), "Scrolled");
        assert_eq!(step_words("move 1 2"), "Moved");
        assert_eq!(step_words("press cmd+shift+t"), "Pressed cmd+shift+t");
        assert_eq!(step_words("hold control"), "Held control");
        assert_eq!(step_words("release all"), "Released all");
        assert_eq!(step_words("release mouse"), "Released mouse_left");
        assert_eq!(step_words("wait 250"), "Waited 250 ms");
        assert_eq!(step_words("press #3"), "Pressed");
        assert_eq!(step_words("focus #9"), "Focused");
        assert_eq!(step_words(r#"open "Notepad""#), "Opened Notepad");
        assert_eq!(step_words("circle 1 2 3"), "circle at (1, 2), radius 3");
        assert_eq!(step_words(r#"say "search for Jev""#), r#"Said "search for Jev""#);
        assert_eq!(step_words("say"), "Said");
        assert_eq!(step_words("inspect"), "Looked closer");
        assert_eq!(step_words("inspect the menu"), "Looked closer");
        assert_eq!(step_words(r#"done "Check the results""#), "Check the results");
        assert_eq!(step_words("done"), "Done");
        assert_eq!(step_words("note remember this"), "note remember this");
        assert_eq!(step_words("  not a command  "), "not a command");
        assert_eq!(step_words(""), "");
    }

    #[test]
    fn clock_report_adds_the_stage_times_to_the_right_step() {
        let now = Instant::now();
        let mut card = CardModel::demo(now);
        let mut c = clock("c2");
        c.obs = Some(100.0);
        c.net = Some(200.5);
        c.inf = Some(1000.0);
        c.line = Some(999.0);
        c.disp = Some(55.5);
        c.app = Some(300.0);
        c.fb = Some(44.0);
        card.apply_clock(&c);
        let seconds = |card: &CardModel, id: &str| card.steps.iter().find(|s| s.id == id).unwrap().seconds;
        assert_eq!(
            seconds(&card, "c2"),
            Some(1700.0 / 1000.0),
            "the six stage clocks sum; line is not a stage"
        );
        assert_eq!(seconds(&card, "c1"), Some(0.9), "other steps keep their seconds");
        card.apply_clock(&clock("c3"));
        assert_eq!(
            seconds(&card, "c3"),
            Some(0.8),
            "an empty report keeps the wall-clock seconds"
        );
        card.apply_clock(&clock("nope"));
        assert_eq!(card.steps.len(), 5, "an unknown command changes nothing");
    }

    #[test]
    fn a_waiting_step_counts_down_to_zero_until_confirmed() {
        let t0 = Instant::now();
        let mut card = CardModel::demo(t0);
        let c4 = |card: &CardModel| card.steps.iter().find(|s| s.id == "c4").unwrap().clone();
        card.tick(t0);
        assert_eq!(c4(&card).wait_seconds, Some(3));
        card.tick(t0 + Duration::from_secs(1));
        assert_eq!(c4(&card).wait_seconds, Some(2));
        assert_eq!(c4(&card).status, StepStatus::Waiting);
        card.tick(t0 + Duration::from_millis(2500));
        assert_eq!(c4(&card).wait_seconds, Some(1), "2.5 s left rounds up");
        card.tick(t0 + Duration::from_secs(4));
        assert_eq!(
            c4(&card).wait_seconds,
            Some(0),
            "expired stays at 0 until the answer arrives"
        );
        assert_eq!(c4(&card).status, StepStatus::Waiting);

        let mut fresh = CardModel::default();
        fresh.apply_waiting(Some("c9"), "Delete the file", t0 + Duration::from_secs(5), t0);
        let s = &fresh.steps[0];
        assert_eq!(
            (s.id.as_str(), s.text.as_str(), s.status, s.wait_seconds),
            ("c9", "Delete the file", StepStatus::Waiting, Some(5))
        );
        assert_eq!(s.wait_until, Some(t0 + Duration::from_secs(5)));

        let mut anon = CardModel::default();
        anon.apply_waiting(
            None,
            "Press Search (held: deleted text)",
            t0 + Duration::from_secs(3),
            t0,
        );
        assert_eq!(anon.steps[0].id, "confirm:Press Search");
        assert_eq!(anon.steps[0].text, "Press Search");
        assert_eq!(anon.steps[0].wait_seconds, Some(3));
    }

    #[test]
    fn approving_a_waiting_step_activates_it_until_it_finishes() {
        let t0 = Instant::now();
        let mut card = CardModel::demo(t0);
        card.apply_confirm_result(true);
        let c4 = card.steps.iter().find(|s| s.id == "c4").unwrap();
        assert_eq!(c4.status, StepStatus::Active);
        assert_eq!((c4.wait_seconds, c4.wait_until), (None, None));
        assert_eq!(c4.text, "Press Search");
        assert_eq!(card.steps[0].status, StepStatus::Done, "finished steps stay done");

        card.apply_step_done(&step_event(
            "c4",
            "click 852 116",
            StepPhase::Finished,
            true,
            None,
            120.0,
        ));
        let c4 = card.steps.iter().find(|s| s.id == "c4").unwrap();
        assert_eq!(c4.status, StepStatus::Done);
        assert!(c4.ok && c4.error.is_none());
        assert_eq!(c4.seconds, Some(0.12));
        assert_eq!(c4.text, "Press Search", "the waiting summary stays the step's words");
    }

    #[test]
    fn declining_a_waiting_step_fails_it() {
        let t0 = Instant::now();
        let mut card = CardModel::demo(t0);
        card.apply_confirm_result(false);
        let c4 = card.steps.iter().find(|s| s.id == "c4").unwrap();
        assert_eq!(c4.status, StepStatus::Failed);
        assert!(!c4.ok);
        assert_eq!(c4.error.as_deref(), Some("Not confirmed"));
        assert_eq!((c4.wait_seconds, c4.wait_until), (None, None));
        assert_eq!(card.steps[0].status, StepStatus::Done, "other steps unchanged");
    }

    #[test]
    fn steps_start_reuse_a_waiting_row_and_done_records_the_outcome() {
        let t0 = Instant::now();
        let mut card = CardModel::default();
        card.apply_task(&task_update("1", "active", "Search"), t0);
        card.apply_waiting(Some("c4"), "Press Search", t0 + Duration::from_secs(3), t0);
        card.apply_step_start(&step_event("c4", "click 852 116", StepPhase::Started, true, None, 0.0));
        let c4 = card.steps.iter().find(|s| s.id == "c4").unwrap();
        assert_eq!(c4.line, "click 852 116");
        assert_eq!(c4.text, "Clicked");
        assert_eq!(c4.status, StepStatus::Active);
        assert_eq!((c4.wait_seconds, c4.wait_until), (None, None));
        assert_eq!(card.steps.len(), 1, "reused the waiting row");

        // A finished step with no duration keeps whatever the clock report set.
        card.apply_clock(&ClockReport {
            obs: Some(200.0),
            net: Some(50.0),
            ..clock("c4")
        });
        card.apply_step_done(&step_event("c4", "click 852 116", StepPhase::Finished, true, None, 0.0));
        let c4 = card.steps.iter().find(|s| s.id == "c4").unwrap();
        assert_eq!(c4.status, StepStatus::Done);
        assert_eq!(c4.seconds, Some(0.25));

        // A step that fails carries its error.
        card.apply_step_start(&step_event("c5", "bad", StepPhase::Started, true, None, 0.0));
        card.apply_step_done(&step_event("c5", "bad", StepPhase::Finished, false, Some("boom"), 40.0));
        let c5 = card.steps.iter().find(|s| s.id == "c5").unwrap();
        assert_eq!(c5.status, StepStatus::Failed);
        assert!(!c5.ok);
        assert_eq!(c5.error.as_deref(), Some("boom"));
        assert_eq!(c5.seconds, Some(0.04));

        // A finish without a start still creates its row.
        card.apply_step_done(&step_event("c6", "press return", StepPhase::Finished, true, None, 10.0));
        let c6 = card.steps.iter().find(|s| s.id == "c6").unwrap();
        assert_eq!(c6.status, StepStatus::Done);
        assert_eq!(c6.text, "Pressed return");
    }

    #[test]
    fn listening_or_paused_leaves_unfinished_steps_as_todo() {
        let t0 = Instant::now();
        let mut card = CardModel::demo(t0);
        card.apply_label("Thinking");
        assert_eq!(card.steps[3].status, StepStatus::Waiting, "other labels change nothing");
        card.apply_label("Listening");
        let statuses: Vec<StepStatus> = card.steps.iter().map(|s| s.status).collect();
        assert_eq!(
            statuses,
            [
                StepStatus::Done,
                StepStatus::Done,
                StepStatus::Done,
                StepStatus::Todo,
                StepStatus::Todo
            ]
        );
        assert_eq!((card.steps[3].wait_seconds, card.steps[3].wait_until), (None, None));

        let mut other = CardModel::demo(t0);
        other.apply_step_start(&step_event("c6", "press return", StepPhase::Started, true, None, 0.0));
        other.apply_label("Paused");
        assert_eq!(
            other.steps.iter().find(|s| s.id == "c6").unwrap().status,
            StepStatus::Todo
        );
        assert_eq!(
            other.steps.iter().find(|s| s.id == "c4").unwrap().status,
            StepStatus::Todo
        );

        let mut ending = CardModel::demo(t0);
        ending.apply_step_start(&step_event("c6", "press return", StepPhase::Started, true, None, 0.0));
        ending.finish_unfinished();
        assert_eq!(
            ending.steps.iter().find(|s| s.id == "c6").unwrap().status,
            StepStatus::Todo
        );
        assert_eq!(
            ending.steps.iter().find(|s| s.id == "c4").unwrap().status,
            StepStatus::Todo
        );
        assert_eq!(ending.steps[0].status, StepStatus::Done, "finished steps stay done");
    }

    #[test]
    fn a_new_active_task_starts_a_fresh_card_and_say_becomes_a_note() {
        let t0 = Instant::now();
        let mut card = CardModel::demo(t0);
        card.apply_say(r#"  Heard "search for Jev"  "#);
        card.apply_note("  ");
        card.apply_note("One result.");
        assert_eq!(card.notes, [r#"Heard "search for Jev""#, "One result."]);

        let active = |id: &str, title: &str| task_update(id, "active", title);
        card.apply_task(&active("demo", "Search for Jev"), t0 + Duration::from_secs(2));
        assert_eq!(card.steps.len(), 5, "same active task keeps its steps");
        assert_eq!(card.title, "Search for Jev");
        assert_eq!(card.started, Some(t0 - Duration::from_secs(6)), "start time kept");

        card.apply_task(
            &task_update("demo", "done", "Search for Jev"),
            t0 + Duration::from_secs(6),
        );
        assert_eq!(card.state, "done");
        assert_eq!(card.ended, Some(t0 + Duration::from_secs(6)));
        assert_eq!(card.steps.len(), 5, "done keeps steps and notes");
        assert_eq!(card.notes.len(), 2);
        assert_eq!(card.elapsed_text(t0 + Duration::from_secs(100)), "0:12");
        assert!(!card.is_active());

        let t1 = t0 + Duration::from_secs(20);
        card.apply_task(&task_update("2", "active", "Open Notepad"), t1);
        assert_eq!(card.task_id.as_deref(), Some("2"));
        assert_eq!(card.title, "Open Notepad");
        assert_eq!(card.state, "active");
        assert_eq!(card.started, Some(t1));
        assert_eq!(card.ended, None);
        assert!(
            card.steps.is_empty() && card.notes.is_empty(),
            "a new card clears the old task"
        );
        assert!(card.is_active() && !card.has_steps());

        // Re-running a finished task id starts fresh too.
        card.apply_task(&active("new", "Search again"), t1 + Duration::from_secs(1));
        assert!(card.steps.is_empty());
        card.apply_task(&task_update("new", "done", "Search again"), t1 + Duration::from_secs(2));
        card.apply_task(&active("new", "Search again"), t1 + Duration::from_secs(3));
        assert_eq!(card.started, Some(t1 + Duration::from_secs(3)));
        assert_eq!(card.ended, None);
        assert!(card.notes.is_empty(), "notes belong to the old card");

        assert!(CardModel::default().is_empty());
        assert_eq!(CardModel::default().elapsed_text(t0), "0:00");
        let mut capped = CardModel::default();
        for i in 0..10 {
            capped.apply_note(&format!("note {i}"));
        }
        assert_eq!(capped.notes.len(), 8);
        assert_eq!(capped.notes[0], "note 2", "keeps the newest notes");
        assert_eq!(capped.notes[7], "note 9");
    }

    #[test]
    fn demo_is_the_readme_task_card() {
        let now = Instant::now();
        let card = CardModel::demo(now);
        assert_eq!(card.title, "Search for Jev");
        assert_eq!(card.state, "active");
        assert_eq!(card.task_id.as_deref(), Some("demo"));
        assert_eq!(card.started, Some(now - Duration::from_secs(6)));
        assert_eq!(card.ended, None);
        assert!(card.is_active() && card.has_steps() && !card.is_empty());
        assert_eq!(card.elapsed_text(now), "0:06");
        assert!(card.notes.is_empty());
        let ids: Vec<&str> = card.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["c1", "c2", "c3", "c4", "c5"]);
        let texts: Vec<&str> = card.steps.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                r#"Heard "search for Jev""#,
                "Clicked the search field",
                r#"Typed "Jev""#,
                "Press Search",
                "Check the results"
            ]
        );
        let statuses: Vec<StepStatus> = card.steps.iter().map(|s| s.status).collect();
        assert_eq!(
            statuses,
            [
                StepStatus::Done,
                StepStatus::Done,
                StepStatus::Done,
                StepStatus::Waiting,
                StepStatus::Todo
            ]
        );
        assert_eq!(
            (card.steps[0].seconds, card.steps[1].seconds, card.steps[2].seconds),
            (Some(0.9), Some(1.1), Some(0.8))
        );
        assert!(card.steps[..3].iter().all(|s| s.ok && s.error.is_none()));
        let c4 = &card.steps[3];
        assert_eq!(c4.wait_seconds, Some(3));
        assert_eq!(c4.wait_until, Some(now + Duration::from_secs(3)));
        assert_eq!((c4.seconds, c4.ok, c4.error.as_deref()), (None, true, None));
        let c5 = &card.steps[4];
        assert_eq!(
            (c5.seconds, c5.wait_seconds, c5.wait_until, c5.ok),
            (None, None, None, true)
        );
    }

    #[test]
    fn describe_turns_task_updates_and_clock_reports_into_ui_messages() {
        let numeric = BrainEvent::TaskUpdated(TaskUpdated {
            task_id: serde_json::json!(7),
            state: "active".into(),
            title: "Search".into(),
        });
        match describe(&numeric) {
            Some(ToUi::Task(t)) => {
                assert_eq!(
                    (t.task_id.as_str(), t.state.as_str(), t.title.as_str()),
                    ("7", "active", "Search")
                );
            }
            other => panic!("{other:?}"),
        }
        let named = BrainEvent::TaskUpdated(TaskUpdated {
            task_id: serde_json::json!("task-a"),
            state: "done".into(),
            title: "Done thing".into(),
        });
        match describe(&named) {
            Some(ToUi::Task(t)) => {
                assert_eq!(
                    (t.task_id.as_str(), t.state.as_str(), t.title.as_str()),
                    ("task-a", "done", "Done thing")
                );
            }
            other => panic!("{other:?}"),
        }
        let report = ClockReport {
            obs: Some(12.0),
            ..clock("c3")
        };
        match describe(&BrainEvent::Clock(report.clone())) {
            Some(ToUi::Clock(c)) => assert_eq!(c, report),
            other => panic!("{other:?}"),
        }
        let commands = BrainEvent::Commands(Commands {
            cmds: Vec::new(),
            frame_seq: None,
        });
        assert!(describe(&commands).is_none());
        assert_eq!(task_id_string(&serde_json::json!(12)), "12");
        assert_eq!(task_id_string(&serde_json::json!("x")), "x");
    }

    #[test]
    fn stop_ends_an_active_card_and_keeps_finished_cards() {
        let t0 = Instant::now();
        let mut card = CardModel::demo(t0);
        card.apply_confirm_result(true);
        card.stop(t0 + Duration::from_secs(2));
        assert!(!card.is_active());
        assert_eq!(card.state, "stopped");
        assert_eq!(card.ended, Some(t0 + Duration::from_secs(2)));
        assert_eq!(card.elapsed_text(t0 + Duration::from_secs(60)), "0:08");
        assert_eq!(card.steps[3].status, StepStatus::Todo, "active step becomes todo");
        assert_eq!(card.steps[0].status, StepStatus::Done, "finished steps stay done");

        let mut done = CardModel::demo(t0);
        done.apply_task(
            &task_update("demo", "done", "Search for Jev"),
            t0 + Duration::from_secs(3),
        );
        done.stop(t0 + Duration::from_secs(9));
        assert_eq!(done.state, "done");
        assert_eq!(done.ended, Some(t0 + Duration::from_secs(3)));

        let mut notes_only = CardModel::default();
        notes_only.apply_note("hello");
        notes_only.stop(t0 + Duration::from_secs(1));
        assert_eq!(notes_only.state, "");
        assert!(!notes_only.is_active());
        assert_eq!(notes_only.ended, None);
    }

    #[test]
    fn confirm_result_resolves_only_the_latest_waiting_step() {
        let t0 = Instant::now();
        let mut card = CardModel::demo(t0);
        card.apply_waiting(Some("c5"), "Delete it", t0 + Duration::from_secs(5), t0);
        card.apply_confirm_result(false);
        assert_eq!(card.steps[3].status, StepStatus::Waiting, "older waiting row untouched");
        let latest = card.steps.iter().find(|s| s.id == "c5").unwrap();
        assert_eq!(latest.status, StepStatus::Failed);
        assert_eq!(latest.error.as_deref(), Some("Not confirmed"));
    }

    #[test]
    fn answers_come_from_say_and_finished_done_steps_and_can_be_dismissed() {
        let t0 = Instant::now();
        let mut card = CardModel::default();
        card.apply_task(&task_update("t1", "active", "Explain"), t0);
        card.apply_say("  It is in the second folder.  ");
        assert_eq!(card.answer.as_deref(), Some("It is in the second folder."));
        assert_eq!(
            card.notes.last().map(String::as_str),
            Some("It is in the second folder.")
        );
        card.dismiss_answer();
        assert_eq!(card.answer, None);
        assert_eq!(card.notes.len(), 1, "dismissing keeps the note");

        card.apply_step_done(&step_event(
            "c1",
            r#"done "Check the results""#,
            StepPhase::Finished,
            true,
            None,
            200.0,
        ));
        assert_eq!(card.answer.as_deref(), Some("Check the results"));
        card.apply_step_done(&step_event("c2", "click 10 10", StepPhase::Finished, true, None, 100.0));
        assert_eq!(
            card.answer.as_deref(),
            Some("Check the results"),
            "other steps keep the answer"
        );
        card.apply_task(&task_update("t2", "active", "Next task"), t0 + Duration::from_secs(1));
        assert_eq!(card.answer, None, "a fresh task clears the answer");
    }
}
