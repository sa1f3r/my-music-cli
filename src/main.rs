use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use crossterm::{cursor::Show, execute};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use term_player::app::App;
use term_player::ui;
use term_player::ui::terminal_graphics::{GraphicsProtocol, probe};

#[derive(Default)]
struct TerminalSession {
    protocol: GraphicsProtocol,
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        if std::thread::panicking() {
            let _ = ui::terminal_graphics::erase_all(self.protocol, &mut stdout);
        }
        let _ = execute!(
            stdout,
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen,
            Show
        );
        let _ = disable_raw_mode();
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli_paths: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();

    let mut app = App::new(cli_paths).map_err(|e| io::Error::other(e))?;

    enable_raw_mode()?;
    let mut session = TerminalSession::default();
    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    let (caps, replay) = probe(&mut stdout);
    session.protocol = caps.protocol();
    app.graphics.set_caps(caps);
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let mut replay = replay.into_iter();

    let frame_budget = Duration::from_millis(33); // ~30 fps
    let mut last_tick = Instant::now();

    let res = (|| -> io::Result<()> {
        while !app.should_quit {
            let now = Instant::now();
            let dt = now.duration_since(last_tick).as_secs_f32().min(0.1);
            last_tick = now;

            app.tick(dt);
            terminal.draw(|f| ui::draw(f, &mut app))?;
            if app.graphics.prepare_output(terminal.backend_mut())? {
                terminal.clear()?;
                terminal.draw(|f| ui::draw(f, &mut app))?;
            }
            app.graphics.present(terminal.backend_mut())?;
            for event in replay.by_ref() {
                ui::input::handle_event(&mut app, event);
                if app.should_quit {
                    return Ok(());
                }
            }

            let elapsed = now.elapsed();
            let timeout = frame_budget.saturating_sub(elapsed);
            if event::poll(timeout)? {
                let evt = event::read()?;
                ui::input::handle_event(&mut app, evt);
                // Drain any queued input events in the same frame
                while event::poll(Duration::ZERO)? {
                    let next = event::read()?;
                    ui::input::handle_event(&mut app, next);
                    if app.should_quit {
                        break;
                    }
                }
            }
        }
        Ok(())
    })();

    let cleanup = app.graphics.cleanup(terminal.backend_mut());
    if res.is_err() || cleanup.is_err() {
        let _ = ui::terminal_graphics::erase_all(session.protocol, terminal.backend_mut());
    }
    drop(session);
    let config_error = app.shutdown();
    if let Some(error) = config_error {
        eprintln!("{error}");
    }
    res?;
    cleanup?;
    Ok(())
}
