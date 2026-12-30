//! Runs the player without a real terminal: the app ticks and draws into an in-memory
//! ratatui buffer on its own thread, and a host (the Android app) shows that buffer as a
//! grid of character cells and feeds touches and keys back as mouse and key events.

use crate::app::App;
use crate::core::types::TransportState;
use crate::skin::{Exporter, Skin, TERMINAL};
use crate::ui;
use crate::ui::terminal_graphics::{NativeImage, TerminalCaps};
use crossbeam_channel::{Receiver, Sender, unbounded};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const FLAG_BOLD: u8 = 1;
pub const FLAG_UNDERLINE: u8 = 2;
pub const FLAG_ITALIC: u8 = 4;
pub const FLAG_CROSSED: u8 = 8;
/// Drawn in a smaller font: see [`ui::mobile_view::SMALL`].
pub const FLAG_SMALL: u8 = 16;

/// Campbell scheme (Windows Terminal default), the colours the desktop player is tuned for.
const ANSI: [u32; 16] = [
    0x0C0C0C, 0xC50F1F, 0x13A10E, 0xC19C00, 0x0037DA, 0x881798, 0x3A96DD, 0xCCCCCC, 0x767676,
    0xE74856, 0x16C60C, 0xF9F1A5, 0x3B78FF, 0xB4009E, 0x61D6D6, 0xF2F2F2,
];
pub const DEFAULT_FG: u32 = 0xCCCCCC;
pub const DEFAULT_BG: u32 = 0x0C0C0C;

/// One rendered screen.
#[derive(Default, Clone)]
pub struct Frame {
    pub seq: u64,
    pub cols: u16,
    pub rows: u16,
    /// Unicode scalar per cell; 0 for the second half of a wide character.
    pub chars: Vec<u32>,
    pub fg: Vec<u32>,
    pub bg: Vec<u32>,
    pub flags: Vec<u8>,
    /// HD covers placed over the cells.
    pub images: Vec<NativeImage>,
    /// A text field has focus: show the on-screen keyboard.
    pub keyboard: bool,
}

/// What the media notification shows.
#[derive(Default, Clone, PartialEq)]
pub struct NowPlaying {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    /// The next track is loading and will start by itself.
    pub loading: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
}

#[derive(Clone, Copy, Debug)]
pub enum Touch {
    Down,
    Up,
    Drag,
    ScrollUp,
    ScrollDown,
}

enum Input {
    Event(Event),
    Resize(u16, u16),
    /// Size of a character cell in pixels, for HD covers.
    Cell(u16, u16),
    Save,
    Quit,
    /// The sign-in page wrote the account's cookies (Netscape format) to this file.
    SignIn(std::path::PathBuf),
    /// Android audio focus: pause or resume (not a toggle, so it never lands in a text field).
    Playing(bool),
    /// Android audio focus: another app speaks briefly (a voice message), play quietly.
    Duck(f32),
    /// What the app's updater is doing, for the settings page.
    Update(String),
    /// A command of the themed screens ([`crate::skin`]).
    Command(String),
    /// The app is on the screen: in the background only the music is looked after.
    Visible(bool),
}

/// [`Engine::finished`] after the user closed the player.
pub const QUIT: &str = "quit";

/// A request from the player to the phone app: "sign-in" opens Google's page, "update" checks
/// for a new version or installs the downloaded one, "update-auto" checks quietly, "theme"
/// switches between the terminal and the themed screens.
static REQUEST: Mutex<Option<&'static str>> = Mutex::new(None);

/// The auto-update setting: -1 until the config is read, then 0 or 1.
static AUTO_UPDATE: AtomicI32 = AtomicI32::new(-1);

pub fn auto_update() -> i32 {
    AUTO_UPDATE.load(Ordering::Relaxed)
}

/// The chosen look, empty until the config is read.
static THEME: Mutex<String> = Mutex::new(String::new());

pub fn theme() -> String {
    THEME.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// What the player asks the phone app to do, once.
pub fn take_request() -> Option<&'static str> {
    REQUEST.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// How to run the yt-dlp the phone app ships (Python, the yt-dlp zipapp, QuickJS, environment).
pub fn set_yt_dlp(
    python: std::path::PathBuf,
    script: std::path::PathBuf,
    quickjs: std::path::PathBuf,
    env: Vec<(String, String)>,
) {
    crate::core::stream::youtube::set_launcher(crate::core::stream::youtube::Launcher {
        python,
        script,
        quickjs,
        env,
    });
}

pub struct Engine {
    tx: Sender<Input>,
    frame: Arc<Mutex<Frame>>,
    now: Arc<Mutex<NowPlaying>>,
    quit: Arc<Mutex<Option<String>>>,
    skin: Arc<Mutex<Skin>>,
}

impl Engine {
    /// Starts the player on its own thread with a `cols`×`rows` screen.
    pub fn start(cols: u16, rows: u16) -> Self {
        let (tx, rx) = unbounded();
        let frame = Arc::new(Mutex::new(Frame::default()));
        let now = Arc::new(Mutex::new(NowPlaying::default()));
        let quit = Arc::new(Mutex::new(None));
        let skin = Arc::new(Mutex::new(Skin::default()));
        let (f, n, q, s) = (frame.clone(), now.clone(), quit.clone(), skin.clone());
        std::thread::Builder::new()
            .name("player".into())
            .spawn(move || {
                // A panic must end the app like any other failure, not leave dead buttons.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(cols.max(1), rows.max(1), rx, &f, &n, &s)
                }));
                let reason = match result {
                    Ok(Ok(())) => QUIT.to_owned(),
                    Ok(Err(e)) => e,
                    Err(_) => "внутренняя ошибка плеера".to_owned(),
                };
                *q.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason);
            })
            .expect("player thread");
        Self {
            tx,
            frame,
            now,
            quit,
            skin,
        }
    }

    /// The app came to the screen or left it.
    pub fn show(&self, visible: bool) {
        let _ = self.tx.send(Input::Visible(visible));
    }

    /// A command of the themed screens.
    pub fn command(&self, json: String) {
        let _ = self.tx.send(Input::Command(json));
    }

    /// What changed on the themed screens after revision `after`, as JSON.
    pub fn skin_since(&self, after: u64) -> Option<String> {
        self.skin.lock().ok()?.since(after)
    }

    /// The sound of this moment for the visualizers.
    pub fn skin_sound(&self) -> Vec<u8> {
        self.skin
            .lock()
            .map(|mut skin| skin.listen())
            .unwrap_or_default()
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        let _ = self.tx.send(Input::Resize(cols.max(1), rows.max(1)));
    }

    pub fn cell_size(&self, width: u16, height: u16) {
        let _ = self.tx.send(Input::Cell(width.max(1), height.max(1)));
    }

    pub fn touch(&self, kind: Touch, col: u16, row: u16) {
        let kind = match kind {
            Touch::Down => MouseEventKind::Down(MouseButton::Left),
            Touch::Up => MouseEventKind::Up(MouseButton::Left),
            Touch::Drag => MouseEventKind::Drag(MouseButton::Left),
            Touch::ScrollUp => MouseEventKind::ScrollUp,
            Touch::ScrollDown => MouseEventKind::ScrollDown,
        };
        let _ = self.tx.send(Input::Event(Event::Mouse(MouseEvent {
            kind,
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        })));
    }

    /// A key press. `code` is a character, or one of the names in [`key_code`].
    pub fn key(&self, code: KeyCode, modifiers: KeyModifiers) {
        let _ = self.tx.send(Input::Event(Event::Key(KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        })));
    }

    pub fn paste(&self, text: String) {
        let _ = self.tx.send(Input::Event(Event::Paste(text)));
    }

    pub fn save(&self) {
        let _ = self.tx.send(Input::Save);
    }

    pub fn stop(&self) {
        let _ = self.tx.send(Input::Quit);
    }

    pub fn set_playing(&self, playing: bool) {
        let _ = self.tx.send(Input::Playing(playing));
    }

    pub fn duck(&self, gain: f32) {
        let _ = self.tx.send(Input::Duck(gain));
    }

    pub fn update_status(&self, status: String) {
        let _ = self.tx.send(Input::Update(status));
    }

    pub fn sign_in(&self, cookies: std::path::PathBuf) {
        let _ = self.tx.send(Input::SignIn(cookies));
    }

    /// Copies the latest frame into `out` if it is newer than `out.seq`.
    pub fn frame_into(&self, out: &mut Frame) -> bool {
        let f = self.frame.lock().unwrap_or_else(|e| e.into_inner());
        if f.seq == out.seq {
            return false;
        }
        out.clone_from(&f);
        true
    }

    pub fn now_playing(&self) -> NowPlaying {
        self.now.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Why the player stopped, once it has: [`QUIT`] if the user closed it.
    pub fn finished(&self) -> Option<String> {
        self.quit.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Maps a host key name ("enter", "esc", "left", "f5", …) to a key code.
pub fn key_code(name: &str) -> Option<KeyCode> {
    Some(match name {
        "enter" => KeyCode::Enter,
        "esc" => KeyCode::Esc,
        "tab" => KeyCode::Tab,
        "backtab" => KeyCode::BackTab,
        "backspace" => KeyCode::Backspace,
        "delete" => KeyCode::Delete,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" => KeyCode::PageUp,
        "pagedown" => KeyCode::PageDown,
        _ => {
            if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
                KeyCode::F(n)
            } else {
                let mut chars = name.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => KeyCode::Char(c),
                    _ => return None,
                }
            }
        }
    })
}

fn run(
    cols: u16,
    rows: u16,
    rx: Receiver<Input>,
    frame: &Mutex<Frame>,
    now: &Mutex<NowPlaying>,
    skin: &Mutex<Skin>,
) -> Result<(), String> {
    let mut app = App::new(Vec::new())?;
    app.mobile = true;
    // TestBackend never fails (its error type is uninhabited).
    let Ok(mut terminal) = Terminal::new(TestBackend::new(cols, rows));
    let mut visible = true;
    let mut last_tick = Instant::now();
    let mut last_save = Instant::now();
    let mut seq = 0u64;
    let mut out = Frame::default();
    let mut exporter = Exporter::default();

    loop {
        let start = Instant::now();
        let dt = start.duration_since(last_tick).as_secs_f32().min(0.1);
        last_tick = start;

        loop {
            match rx.try_recv() {
                Ok(Input::Event(event)) => ui::input::handle_event(&mut app, event),
                Ok(Input::Resize(w, h)) => {
                    terminal.backend_mut().resize(w, h);
                    let Ok(()) = terminal.resize(Rect::new(0, 0, w, h));
                }
                Ok(Input::Cell(w, h)) => set_cell(&mut app, w, h),
                Ok(Input::Save) => app.save_config(),
                Ok(Input::Quit) => app.should_quit = true,
                Ok(Input::SignIn(path)) => app.sign_in_with_cookie_file(path),
                Ok(Input::Playing(playing)) => app.set_playing(playing),
                Ok(Input::Duck(gain)) => app.duck(gain),
                Ok(Input::Update(status)) => app.update_status = status,
                Ok(Input::Visible(on)) => visible = on,
                Ok(Input::Command(json)) => {
                    crate::skin::command(&mut app, &json);
                    exporter.hurry();
                }
                Err(_) => break,
            }
        }
        if app.should_quit {
            app.shutdown();
            return Ok(());
        }
        // Settings changes are cheap to write; keep them safe from the process being killed.
        if last_save.elapsed() > Duration::from_secs(5) {
            app.save_config();
            last_save = Instant::now();
        }

        let themed = app.config.theme != TERMINAL;
        let listened = !themed || skin.lock().is_ok_and(|skin| skin.listened());
        app.analyze = visible && listened;
        app.tick(dt);
        if !visible {
            // Nothing to show.
        } else if themed {
            exporter.export(&mut app, skin);
        } else {
            let Ok(_) = terminal.draw(|f| ui::draw(f, &mut app));
            seq += 1;
            export(terminal.backend().buffer(), seq, &mut out);
            out.images = app.graphics.native_images();
            out.keyboard = app.wants_keyboard();
        }
        {
            let mut theme = THEME.lock().unwrap_or_else(|e| e.into_inner());
            if *theme != app.config.theme {
                theme.clone_from(&app.config.theme);
            }
        }
        AUTO_UPDATE.store(i32::from(app.config.auto_update), Ordering::Relaxed);
        if let Some(request) = app.platform_request.take() {
            *REQUEST.lock().unwrap_or_else(|e| e.into_inner()) = Some(request);
        }
        if visible && !themed {
            std::mem::swap(&mut *frame.lock().unwrap(), &mut out);
        }

        let playing = NowPlaying {
            title: app
                .current_track()
                .map(|t| t.title.clone())
                .unwrap_or_default(),
            artist: app
                .current_track()
                .map(|t| t.artist.clone())
                .unwrap_or_default(),
            playing: app.snapshot.state == TransportState::Playing,
            loading: app.opening(),
            // As the listener's clock goes: the phone counts on from it by itself.
            position_ms: app.shown_ms(app.snapshot.position_ms),
            duration_ms: app.shown_ms(app.snapshot.duration_ms.unwrap_or(0)),
        };
        {
            let mut n = now.lock().unwrap_or_else(|e| e.into_inner());
            if *n != playing {
                *n = playing;
            }
        }

        let elapsed = start.elapsed();
        // Input wakes the loop early, so touches and headset buttons feel immediate anyway.
        let frame_budget = Duration::from_millis(match (visible, listened) {
            // Visualizers on the phone are drawn sixty times a second.
            (true, true) if themed => 16,
            (true, true) => 33,
            (true, false) => 50,
            (false, _) if now.lock().is_ok_and(|now| now.playing) => 100,
            (false, _) => 400,
        });
        let timeout = frame_budget.saturating_sub(elapsed);
        if let Ok(input) = rx.recv_timeout(timeout) {
            match input {
                Input::Event(event) => ui::input::handle_event(&mut app, event),
                Input::Resize(w, h) => {
                    terminal.backend_mut().resize(w, h);
                    let Ok(()) = terminal.resize(Rect::new(0, 0, w, h));
                }
                Input::Cell(w, h) => set_cell(&mut app, w, h),
                Input::Save => app.save_config(),
                Input::Quit => app.should_quit = true,
                Input::SignIn(path) => app.sign_in_with_cookie_file(path),
                Input::Playing(playing) => app.set_playing(playing),
                Input::Duck(gain) => app.duck(gain),
                Input::Update(status) => app.update_status = status,
                Input::Visible(on) => visible = on,
                Input::Command(json) => {
                    crate::skin::command(&mut app, &json);
                    exporter.hurry();
                }
            }
        }
    }
}

fn set_cell(app: &mut App, width: u16, height: u16) {
    if app.graphics.caps().cell_size() != Some((width, height)) {
        let background = DEFAULT_BG.to_be_bytes();
        app.graphics.set_caps(TerminalCaps::native(
            (width, height),
            [background[1], background[2], background[3]],
        ));
        app.graphics.invalidate();
    }
}

fn export(buf: &ratatui::buffer::Buffer, seq: u64, out: &mut Frame) {
    let area = buf.area;
    let n = usize::from(area.width) * usize::from(area.height);
    out.seq = seq;
    out.cols = area.width;
    out.rows = area.height;
    out.chars.resize(n, 0);
    out.fg.resize(n, 0);
    out.bg.resize(n, 0);
    out.flags.resize(n, 0);
    for (i, cell) in buf.content().iter().enumerate().take(n) {
        let ch = cell.symbol().chars().next().map_or(0, u32::from);
        let mut fg = rgb(cell.fg, DEFAULT_FG);
        let mut bg = rgb(cell.bg, DEFAULT_BG);
        let m = cell.modifier;
        if m.contains(Modifier::REVERSED) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if m.contains(Modifier::DIM) {
            fg = mix(fg, bg, 0.5);
        }
        let mut flags = 0;
        if m.contains(Modifier::BOLD) {
            flags |= FLAG_BOLD;
        }
        if m.contains(Modifier::UNDERLINED) {
            flags |= FLAG_UNDERLINE;
        }
        if m.contains(Modifier::ITALIC) {
            flags |= FLAG_ITALIC;
        }
        if m.contains(Modifier::CROSSED_OUT) {
            flags |= FLAG_CROSSED;
        }
        if m.contains(ui::mobile_view::SMALL) {
            flags |= FLAG_SMALL;
        }
        out.chars[i] = ch;
        out.fg[i] = fg;
        out.bg[i] = bg;
        out.flags[i] = flags;
    }
}

fn rgb(color: Color, default: u32) -> u32 {
    match color {
        Color::Reset => default,
        Color::Black => ANSI[0],
        Color::Red => ANSI[1],
        Color::Green => ANSI[2],
        Color::Yellow => ANSI[3],
        Color::Blue => ANSI[4],
        Color::Magenta => ANSI[5],
        Color::Cyan => ANSI[6],
        Color::Gray => ANSI[7],
        Color::DarkGray => ANSI[8],
        Color::LightRed => ANSI[9],
        Color::LightGreen => ANSI[10],
        Color::LightYellow => ANSI[11],
        Color::LightBlue => ANSI[12],
        Color::LightMagenta => ANSI[13],
        Color::LightCyan => ANSI[14],
        Color::White => ANSI[15],
        Color::Rgb(r, g, b) => (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b),
        Color::Indexed(i) => indexed(i),
    }
}

fn indexed(i: u8) -> u32 {
    match i {
        0..=15 => ANSI[usize::from(i)],
        16..=231 => {
            let i = u32::from(i - 16);
            let level = |v: u32| if v == 0 { 0 } else { 55 + v * 40 };
            (level(i / 36) << 16) | (level(i / 6 % 6) << 8) | level(i % 6)
        }
        _ => {
            let v = 8 + 10 * u32::from(i - 232);
            (v << 16) | (v << 8) | v
        }
    }
}

fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |s: u32| {
        let x = ((a >> s) & 0xFF) as f32;
        let y = ((b >> s) & 0xFF) as f32;
        ((x + (y - x) * t).round() as u32) << s
    };
    ch(16) | ch(8) | ch(0)
}
