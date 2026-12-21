pub mod art_widget;
mod compact_player;
pub mod cover_pane;
pub mod hitboxes;
pub mod icons;
pub mod input;
pub mod keymap;
pub mod list_pane;
pub mod mobile_view;
pub mod player_pane;
pub mod scope;
pub mod settings;
pub mod terminal_graphics;
pub mod text_input;
mod ytm_account;
mod ytm_view;
pub mod zen_view;

use crate::app::App;
use crate::core::types::{PlayerView, SourceTab};
use hitboxes::HitAction;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    app.hitboxes.begin_frame(area, app.has_modal());
    let context = terminal_graphics::FrameContext {
        area,
        tab: app.active_tab,
        view: app.view_mode,
        ytm: app.showing_ytm(),
        palette: app.config.glyph_palette,
    };
    let modal = app.has_modal();
    app.graphics.begin_frame(context, modal);
    if app.mobile {
        if app.mobile_player || app.active_tab != SourceTab::YouTube {
            app.ytm.thumbnails.visible(&[], &[], false);
        }
        if app.show_folder_picker && app.ytm.account.dialog.is_none() {
            mobile_view::draw_folder_page(frame, app, area);
            return;
        }
        if app.show_settings && app.ytm.account.dialog.is_none() {
            mobile_view::draw_settings_page(frame, app, area);
            return;
        }
        mobile_view::draw(frame, app, area);
    } else {
        draw_desktop(frame, app, area);
    }

    if !modal {
        draw_knob_strip(frame, app, area);
    }

    if app.ytm.account.dialog.is_some() {
        ytm_account::draw(frame, app, area);
    } else if app.show_folder_picker {
        draw_folder_picker(frame, app, area);
    } else if app.show_settings {
        settings::draw_settings_overlay(frame, app, area);
    } else if app.show_help {
        draw_help_overlay(frame, area, app.active_tab);
    }
}

fn draw_desktop(frame: &mut Frame, app: &mut App, area: Rect) {
    let [header, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    if app.view_mode == PlayerView::Split || app.showing_ytm() {
        draw_source_header(frame, app, header);
    }
    if app.view_mode != PlayerView::Split || app.active_tab != SourceTab::YouTube {
        app.ytm.thumbnails.visible(&[], &[], false);
    }
    if app.showing_ytm() {
        let [content, player] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(3)]).areas(body);
        ytm_view::draw(frame, app, content);
        compact_player::draw(frame, app, player);
    } else {
        let root_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(10),   // Main content
                Constraint::Length(1), // Thin divider
                Constraint::Length(1), // Status / key hints
            ])
            .split(body);

        let main_area = root_chunks[0];
        let sep_area = root_chunks[1];
        let footer_area = root_chunks[2];

        if app.view_mode != PlayerView::Split {
            zen_view::draw(frame, app, main_area);
        } else {
            // Clean CLI split: left player (~42%), 3-col divider with subtle vertical line, right list (~58%)
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Length(2),      // Left margin
                    Constraint::Percentage(40), // Player column
                    Constraint::Length(3),      // Subtle vertical separator
                    Constraint::Min(20),        // Library column
                    Constraint::Length(2),      // Right margin
                ])
                .split(main_area);

            player_pane::draw(frame, app, cols[1]);

            let vlines: Vec<Line> = (0..cols[2].height)
                .map(|_| {
                    Line::from(Span::styled(
                        " │ ",
                        Style::default().fg(Color::Rgb(42, 46, 56)),
                    ))
                })
                .collect();
            frame.render_widget(Paragraph::new(vlines), cols[2]);

            list_pane::draw(frame, app, cols[3]);
        }

        // Subtle horizontal separator above footer
        let hline = "─".repeat(sep_area.width as usize);
        frame.render_widget(
            Paragraph::new(hline).style(Style::default().fg(Color::Rgb(42, 46, 56))),
            sep_area,
        );

        draw_footer(frame, app, footer_area);
    }
}

fn draw_source_header(frame: &mut Frame, app: &mut App, area: Rect) {
    let dim = Style::new().fg(Color::Rgb(150, 161, 181));
    let tabs = [
        (SourceTab::Local, "1 локальные", 0),
        (SourceTab::YouTube, "2 youtube", 14),
        (SourceTab::SoundCloud, "3 soundcloud", 26),
        (SourceTab::Radio, "4 радио", 41),
    ];
    for (tab, label, offset) in tabs {
        let rect = Rect::new(
            area.x.saturating_add(offset),
            area.y,
            icons::cells(label),
            1,
        )
        .intersection(area);
        let style = if app.active_tab == tab {
            Style::new()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            dim
        };
        frame.render_widget(Paragraph::new(label).style(style), rect);
        app.hitboxes.add(rect, HitAction::Tab(tab));
    }

    let count = match app.active_tab {
        SourceTab::Local if app.scanning => format!("Скан: {}…", app.scanned_count),
        SourceTab::Local => app.visible_ids.len().to_string(),
        SourceTab::YouTube
            if app.ytm.current.status == crate::core::ytm::model::YtmShelfStatus::Loading =>
        {
            "Загрузка…".into()
        }
        SourceTab::YouTube => app.ytm.current.grid_len().to_string(),
        SourceTab::SoundCloud if app.sc.busy && app.sc.tracks.is_empty() => "Загрузка…".into(),
        SourceTab::SoundCloud if app.sc.has_more() => format!("{}+", app.sc.tracks.len()),
        SourceTab::SoundCloud => app.sc.tracks.len().to_string(),
        SourceTab::Radio if app.radio_busy => "Загрузка…".into(),
        SourceTab::Radio => app.radio_stations.len().to_string(),
    };
    let width = icons::cells(&count);
    if area.width >= 50_u16.saturating_add(width) {
        let rect = Rect::new(area.right() - width, area.y, width, area.height);
        frame.render_widget(Paragraph::new(count).style(dim), rect);
    }
}

fn draw_footer(frame: &mut Frame, app: &App, area: Rect) {
    let status = app
        .config_save_error
        .as_deref()
        .or_else(|| app.status_msg.as_ref().map(|(message, _)| message.as_str()));
    let text = if let Some(msg) = status {
        Line::from(vec![
            Span::styled(
                "  ! ",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(msg, Style::default().fg(Color::Yellow)),
        ])
    } else {
        let out_info = app
            .snapshot
            .output_format
            .as_ref()
            .map(|o| {
                format!(
                    "{} · {:.1}kHz",
                    o.device_name,
                    o.sample_rate as f32 / 1000.0
                )
            })
            .unwrap_or_else(|| {
                #[cfg(windows)]
                {
                    "WASAPI".to_string()
                }
                #[cfg(not(windows))]
                {
                    "ALSA".to_string()
                }
            });
        let key = Style::default().fg(Color::Rgb(190, 198, 212));
        let dim = Style::default().fg(Color::Rgb(100, 108, 122));
        Line::from(vec![
            Span::styled("  space", key),
            Span::styled(" пауза  ", dim),
            Span::styled("←/→", key),
            Span::styled(" ±10с  ", dim),
            Span::styled("n/p", key),
            Span::styled(" трек  ", dim),
            Span::styled("tab", key),
            Span::styled(" вид  ", dim),
            Span::styled("v/g/e", key),
            Span::styled(" арт  ", dim),
            Span::styled("/ .", key),
            Span::styled(" поиск  ", dim),
            Span::styled("o", key),
            Span::styled(" цап/настр  ", dim),
            Span::styled("? ,", key),
            Span::styled(" справка  ", dim),
            Span::styled("q", key),
            Span::styled(" выход   ", dim),
            Span::styled(out_info, dim),
        ])
    };
    frame.render_widget(Paragraph::new(text), area);
}

fn draw_help_overlay(frame: &mut Frame, area: Rect, tab: SourceTab) {
    let popup = centered_rect(64, 68, area);
    frame.render_widget(Clear, popup);
    let rule = "─".repeat(popup.width as usize);
    let dim = Style::default().fg(Color::Rgb(110, 118, 132));
    let key = Style::default()
        .fg(Color::White)
        .add_modifier(Modifier::BOLD);

    let lines = vec![
        Line::from(Span::styled(&rule, dim)),
        Line::from(Span::styled("  term-player — управление", key)),
        Line::from(Span::styled(&rule, dim)),
        Line::from(""),
        if tab == SourceTab::YouTube {
            Line::from("  F1–F4  Главная / Навигатор / Библиотека / Лайки")
        } else {
            Line::from("  1 / 2 / 3 / 4     локальные / youtube / soundcloud / радио")
        },
        Line::from("  enter / 2×клик    воспроизвести выбранный трек"),
        Line::from("  space             пауза / продолжить"),
        Line::from("  ← / →             перемотка −10с / +10с (или клик по полосе)"),
        Line::from("  n / p             следующий / предыдущий трек"),
        Line::from("  - / +  ([ / ])    громкость −5% / +5%"),
        Line::from("  x / c             скорость −0.05x / +0.05x (shift — сброс 1.0x)"),
        Line::from("  u                 обновить список треков (новые файлы в папке)"),
        Line::from("  ↑ / ↓  (j / k)    навигация по списку (и колесо мыши)"),
        Line::from("  / или .           поиск (esc — выход)"),
        Line::from("  s / shift+s       сменить сортировку / направление"),
        Line::from("  z / r             перемешивание / повтор"),
        Line::from("  tab / f           сменить вид плеера (esc — Split)"),
        Line::from("  клик по «вид»     сменить вид плеера"),
        Line::from("  v / g / e         обложка · ASCII/Pixel/HD · визуализатор"),
        Line::from("  h / р              руки в Zen с обложкой по центру"),
        Line::from("  d / b / i         скачать трек youtube / soundcloud / ★ радио / yt-dlp"),
        Line::from("  l                 youtube и soundcloud: обложки / текстом"),
        #[cfg(windows)]
        Line::from("  o                 настройки (выбор ЦАП / WASAPI Shared & Exclusive)"),
        #[cfg(not(windows))]
        Line::from("  o                 настройки (выбор ЦАП / ALSA & PipeWire)"),
        Line::from("  ? / , / esc       закрыть справку"),
        Line::from("  q                 выход"),
        Line::from(""),
        Line::from(Span::styled(&rule, dim)),
    ];
    let p = Paragraph::new(lines).wrap(Wrap { trim: false });
    frame.render_widget(p, popup);
}

fn draw_folder_picker(frame: &mut Frame, app: &App, area: Rect) {
    let popup = centered_rect(72, 62, area);
    frame.render_widget(Clear, popup);
    let rule = "─".repeat(popup.width as usize);
    let dim = Style::default().fg(Color::Rgb(110, 118, 132));
    let key = Style::default()
        .fg(Color::White)
        .add_modifier(Modifier::BOLD);
    let (before, after) = app
        .folder_input
        .visible_parts(popup.width.saturating_sub(4));

    let mut lines = vec![
        Line::from(Span::styled(&rule, dim)),
        Line::from(Span::styled("  выбор папки с музыкой", key)),
        Line::from(Span::styled(&rule, dim)),
        Line::from(""),
        Line::from(Span::styled(
            "  введи или вставь путь (ctrl+v) и нажми enter — или выбери ниже (↑/↓):",
            dim,
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                "  > ",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(before, Style::default().fg(Color::White)),
            Span::styled("▌", Style::default().fg(Color::Cyan)),
            Span::styled(after, Style::default().fg(Color::White)),
        ]),
        Line::from(""),
    ];

    if !app.folder_presets.is_empty() {
        lines.push(Line::from(Span::styled("  быстрый выбор:", dim)));
        for (i, (label, _)) in app.folder_presets.iter().enumerate() {
            let is_sel = i == app.folder_preset_idx;
            let prefix = if is_sel { "  ▸ " } else { "    " };
            let st = if is_sel {
                Style::default()
                    .bg(Color::Rgb(28, 34, 46))
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Rgb(175, 185, 200))
            };
            lines.push(Line::from(Span::styled(format!("{prefix}{label}"), st)));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "  enter: открыть папку · ↑/↓: выбрать из списка · esc: закрыть (можно слушать youtube/радио)",
        dim,
    )));
    lines.push(Line::from(Span::styled(&rule, dim)));

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), popup);
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vert[1])[1]
}

/// While a knob is dragged sideways, a scale over its row shows the whole range. One cell is
/// one step, and the scale is placed so that its thumb stays under the finger or pointer.
fn draw_knob_strip(frame: &mut Frame, app: &App, area: Rect) {
    use crate::app::Knob;
    use crate::core::audio::speed::{MAX_SPEED, MIN_SPEED, SPEED_STEP};
    let Some(drag) = app.knob_drag.filter(|drag| drag.moved) else {
        return;
    };
    let (min, max, step, value, low, high, label) = match drag.knob {
        Knob::Speed => {
            let speed = app.config.playback_speed;
            (
                MIN_SPEED,
                MAX_SPEED,
                SPEED_STEP,
                speed,
                "0.5x",
                "2.0x",
                format!("{speed:.2}x"),
            )
        }
        Knob::Volume => {
            let volume = app.config.volume;
            let step = input::VOLUME_DRAG_STEP;
            (
                0.0,
                1.0,
                step,
                volume,
                "0%",
                "100%",
                format!("{:.0}%", volume * 100.0),
            )
        }
    };
    if app.mobile {
        let title = match drag.knob {
            Knob::Speed => "скорость",
            Knob::Volume => "громкость",
        };
        draw_knob_popup(
            frame,
            area,
            title,
            (value - min) / (max - min),
            low,
            high,
            &label,
        );
        return;
    }
    let cells_of = |v: f32| ((v - min) / step).round() as i32;
    let track = cells_of(max) + 1;
    let left = format!(" {low} ");
    let right = format!(" {high}  {label} ");
    let total = left.chars().count() as i32 + track + right.chars().count() as i32;
    if total > i32::from(area.width) || drag.row >= area.bottom() {
        return;
    }
    // Where the track starts so that the value the drag began at sits under the pointer.
    let track_x = i32::from(drag.col) - cells_of(drag.start);
    let x = (track_x - left.chars().count() as i32)
        .clamp(i32::from(area.x), i32::from(area.right()) - total) as u16;
    let thumb = cells_of(value).clamp(0, track - 1);
    let dim = Style::default().fg(Color::Rgb(70, 76, 90));
    let fill = Style::default().fg(Color::Cyan);
    let mut spans = vec![Span::styled(left, dim)];
    spans.push(Span::styled("━".repeat(thumb as usize), fill));
    spans.push(Span::styled(
        "●",
        Style::default()
            .fg(Color::White)
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled("─".repeat((track - thumb - 1) as usize), dim));
    spans.push(Span::styled(format!(" {high}  "), dim));
    spans.push(Span::styled(
        format!("{label} "),
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ));
    let rect = Rect::new(x, drag.row, total as u16, 1);
    frame.render_widget(ratatui::widgets::Clear, rect);
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(Color::Rgb(18, 20, 26))),
        rect,
    );
}

/// Phone: while a knob is dragged, its value shows big in the middle of the screen.
fn draw_knob_popup(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    fraction: f32,
    low: &str,
    high: &str,
    label: &str,
) {
    use ratatui::widgets::{Block, BorderType};
    let width = area.width.saturating_sub(6).min(42);
    if width < 20 || area.height < 8 {
        return;
    }
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + area.height / 2 - 3,
        width,
        7,
    );
    let panel = Style::default().bg(Color::Rgb(20, 23, 30));
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::Rgb(70, 78, 96)))
        .style(panel);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let dim = Style::default().fg(Color::Rgb(128, 138, 156));
    let track = usize::from(
        inner
            .width
            .saturating_sub(4 + (low.chars().count() + high.chars().count()) as u16),
    );
    let thumb = ((fraction.clamp(0.0, 1.0) * (track.saturating_sub(1)) as f32).round() as usize)
        .min(track.saturating_sub(1));
    let bar = Line::from(vec![
        Span::styled(format!("{low} "), dim),
        Span::styled("━".repeat(thumb), Style::default().fg(Color::Cyan)),
        Span::styled(
            "●",
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            "─".repeat(track.saturating_sub(thumb + 1)),
            Style::default().fg(Color::Rgb(66, 72, 86)),
        ),
        Span::styled(format!(" {high}"), dim),
    ]);
    let lines = vec![
        Line::from(Span::styled(
            title.to_owned(),
            dim.add_modifier(mobile_view::SMALL),
        )),
        Line::from(Span::styled(
            label.to_owned(),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        bar,
    ];
    frame.render_widget(
        Paragraph::new(lines).alignment(ratatui::layout::Alignment::Center),
        Rect::new(
            inner.x,
            inner.y + u16::from(inner.height > 4),
            inner.width,
            inner.height,
        ),
    );
}
