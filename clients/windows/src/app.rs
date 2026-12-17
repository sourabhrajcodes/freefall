//! The Windows app (`freefall-app`): a notification-area icon, a window to ask
//! in, confirmations, the companion and push to talk, around one brain
//! session. This module is the pure part (what the window shows, how the
//! brain is started, which key the brain needs), tested on any OS; the Win32
//! shell is `win/app.rs`.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

use freefall_client_core::lines::{self, Line};
use freefall_client_core::plan::Mapping;
use freefall_client_core::protocol::{BrainEvent, Mode};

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
    },
    /// The task ended: hide the companion.
    Idle,
    /// The Stop request was processed.
    StopProcessed,
    /// ChatGPT readiness: 0 ready, 2 no Codex, 3 not signed in, 4 model
    /// missing, any other value a failure.
    ChatGptReady(i32),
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

/// What the window shows for a brain event, if anything.
pub fn describe(event: &BrainEvent) -> Option<ToUi> {
    match event {
        BrainEvent::Label(l) => Some(ToUi::Status(l.label.clone())),
        BrainEvent::Say(s) => Some(ToUi::Say(s.text.clone())),
        BrainEvent::Error(e) => Some(ToUi::Line(format!("Error: {}", e.message))),
        BrainEvent::TaskUpdated(t) => match t.state.as_str() {
            "done" => Some(ToUi::Line(format!("Done: {}", t.title))),
            "stopped" => Some(ToUi::Line(format!("Stopped: {}", t.title))),
            _ => None,
        },
        _ => None,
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

/// The Python interpreter for auxiliary brain modules (ChatGPT readiness,
/// Voice checks): same discovery as [`brain_launch`]. The bool is true when it
/// is the installed, isolated copy (run it with `-I`).
pub fn brain_python(
    exe: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<(PathBuf, bool)> {
    // A short path without a grandparent (e.g. `freefall-app.exe`) still falls
    // back to FREEFALL_PYTHON instead of giving up.
    let installed = exe
        .parent()
        .and_then(Path::parent)
        .map(|p| p.join("brain").join("python").join("python.exe"));
    if let Some(installed) = installed
        && exists(&installed)
    {
        return Some((installed, true));
    }
    let python = PathBuf::from(env("FREEFALL_PYTHON").filter(|p| !p.trim().is_empty())?);
    exists(&python).then_some((python, false))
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
    use freefall_client_core::protocol::{ErrorEvent, LabelUpdated, Say, TaskUpdated};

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
        assert!(matches!(describe(&task("done")), Some(ToUi::Line(s)) if s == "Done: Search"));
        assert!(describe(&task("running")).is_none());
        assert!(task_ended(&task("done")) && task_ended(&task("stopped")));
        assert!(!task_ended(&task("running")));
        assert!(task_ended(&BrainEvent::Label(LabelUpdated {
            label: "Listening".into(),
            detail: None
        })));
        assert!(!task_ended(&label), "Thinking is still working");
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
}
