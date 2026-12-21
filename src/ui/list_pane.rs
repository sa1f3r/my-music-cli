use crate::app::App;
use crate::app::local::{EntryStatus, LocalLocation, LocalRowKey, LocalView};
use crate::core::types::{SourceTab, format_time_ms};
use crate::ui::hitboxes::HitAction;
use crate::ui::icons::fit_cells;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph};
use unicode_width::UnicodeWidthStr;

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    if app.active_tab == SourceTab::YouTube {
        super::ytm_view::draw(frame, app, area);
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // Search + Sort
            Constraint::Length(1), // Thin divider
            Constraint::Min(3),    // Track / YouTube / Radio list
        ])
        .split(area);

    draw_search_and_sort(frame, app, chunks[0]);

    let divider = "─".repeat(chunks[1].width as usize);
    frame.render_widget(
        Paragraph::new(divider).style(Style::default().fg(Color::Rgb(42, 46, 56))),
        chunks[1],
    );

    match app.active_tab {
        SourceTab::Local => draw_local(frame, app, chunks[2]),
        SourceTab::YouTube => unreachable!(),
        SourceTab::SoundCloud => draw_sc_list(frame, app, chunks[2]),
        SourceTab::Radio => draw_radio_list(frame, app, chunks[2]),
    }
}

fn draw_search_and_sort(frame: &mut Frame, app: &mut App, area: Rect) {
    let right_hint = match app.active_tab {
        SourceTab::Local => format!(
            "сорт: {} {}",
            app.config.sort_field.label().to_lowercase(),
            app.config.sort_dir.arrow()
        ),
        SourceTab::YouTube => unreachable!(),
        SourceTab::SoundCloud => format!("{}  d: скачать", app.config.stream_view.label()),
        SourceTab::Radio => "enter: играть · b: ★".to_string(),
    };
    let right_w = right_hint.width() as u16 + 1;

    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(10), Constraint::Length(right_w)])
        .split(area);

    app.hitboxes.add(chunks[0], HitAction::Search);
    if app.active_tab == SourceTab::Local {
        app.hitboxes.add(chunks[1], HitAction::Sort);
    }
    if app.active_tab == SourceTab::SoundCloud {
        let switch = Rect {
            width: (app.config.stream_view.label().width() as u16).min(chunks[1].width),
            ..chunks[1]
        };
        app.hitboxes.add(switch, HitAction::StreamView);
    }

    let placeholder = match app.active_tab {
        SourceTab::Local => "/ поиск в списке...",
        SourceTab::YouTube => "/ поиск youtube или ссылка + enter...",
        SourceTab::SoundCloud => "/ поиск soundcloud или ссылка",
        SourceTab::Radio => "/ поиск радио (жанр / url) + enter...",
    };

    let field = app.search_field();
    let search_line = if app.search_focused {
        let (before, after) = field.visible_parts(chunks[0].width.saturating_sub(2));
        Line::from(vec![
            Span::styled(
                "/ ",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(before, Style::default().fg(Color::White)),
            Span::styled("▌", Style::default().fg(Color::Cyan)),
            Span::styled(after, Style::default().fg(Color::White)),
        ])
    } else if field.as_str().is_empty() {
        Line::from(Span::styled(
            placeholder,
            Style::default().fg(Color::Rgb(85, 92, 108)),
        ))
    } else {
        Line::from(vec![
            Span::styled("/ ", Style::default().fg(Color::Cyan)),
            Span::styled(field.as_str(), Style::default().fg(Color::White)),
        ])
    };

    frame.render_widget(Paragraph::new(search_line), chunks[0]);
    frame.render_widget(
        Paragraph::new(right_hint).style(Style::default().fg(Color::Rgb(130, 142, 162))),
        chunks[1],
    );
}

fn draw_local(frame: &mut Frame, app: &mut App, mut area: Rect) {
    const LOCAL_TAB_GAP: u16 = 3;
    let labels = LocalView::ALL.map(|view| format!("F{} {}", view.index() + 1, view.label()));
    let tabs_width = labels.iter().map(|label| label.width()).sum::<usize>()
        + labels.len().saturating_sub(1) * usize::from(LOCAL_TAB_GAP);
    let wrap = usize::from(area.width) < tabs_width && area.height > 2;
    let mut tabs = take_line(&mut area);
    let mut x = tabs.x;
    for (i, (view, label)) in LocalView::ALL.into_iter().zip(&labels).enumerate() {
        if wrap && i == 2 {
            tabs = take_line(&mut area);
            x = tabs.x;
        }
        let style = if view == app.local.view {
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            Style::default().fg(Color::Rgb(130, 142, 162))
        };
        x = draw_local_link(
            frame,
            app,
            tabs,
            x,
            label,
            style,
            Some(HitAction::LocalTab(view)),
        ) + LOCAL_TAB_GAP;
    }

    if app.local.depth() > 0 && area.height > 1 {
        let bar = take_line(&mut area);
        let crumbs = app.local_breadcrumbs();
        let mut x = bar.x;
        let style = Style::default().fg(Color::Cyan);
        for (i, crumb) in crumbs.iter().enumerate() {
            let remaining = crumbs.len() - i;
            let cells = usize::from(bar.right().saturating_sub(x));
            let separators = (remaining - 1).min(cells.saturating_sub(remaining));
            let width = (cells.saturating_sub(separators) / remaining).max(1);
            let clipped = truncate_width(crumb, width);
            let link = (remaining > 1).then_some(HitAction::LocalBreadcrumb(i));
            x = draw_local_link(frame, app, bar, x, &clipped, style, link);
            if separators > 0 {
                x = draw_local_link(
                    frame,
                    app,
                    bar,
                    x,
                    "›",
                    Style::default().fg(Color::DarkGray),
                    None,
                );
            }
        }
    }

    if area.height > 1 && matches!(app.local.location(), Some(LocalLocation::Folder(_))) {
        let line = take_line(&mut area);
        draw_local_link(
            frame,
            app,
            line,
            line.x,
            "F5 Играть папку",
            Style::default().fg(Color::Cyan),
            Some(HitAction::PlayFolder),
        );
    }

    draw_local_list(frame, app, area);
}

fn take_line(area: &mut Rect) -> Rect {
    let line = Rect {
        height: area.height.min(1),
        ..*area
    };
    area.y += line.height;
    area.height -= line.height;
    line
}

fn draw_local_link(
    frame: &mut Frame,
    app: &mut App,
    bar: Rect,
    x: u16,
    label: &str,
    style: Style,
    action: Option<HitAction>,
) -> u16 {
    let label = truncate_width(label, usize::from(bar.right().saturating_sub(x)));
    let rect = Rect::new(x, bar.y, label.width() as u16, bar.height);
    if !rect.is_empty() {
        frame.render_widget(Paragraph::new(label).style(style), rect);
        if let Some(action) = action {
            app.hitboxes.add(rect, action);
        }
    }
    rect.right()
}

fn draw_local_list(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.is_empty() {
        return;
    }
    if app.local_rows.is_empty() {
        let msg = if app.scanning {
            "сканируем папку с музыкой..."
        } else if !app.search_field().as_str().is_empty() {
            "ничего не найдено"
        } else {
            "треков не найдено · нажми o → c чтобы выбрать папку"
        };
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(""),
                Line::from(Span::styled(
                    msg,
                    Style::default().fg(Color::Rgb(100, 108, 122)),
                )),
            ]),
            area,
        );
        return;
    }

    let visible_h = area.height as usize;
    if visible_h > 0 {
        if app.selected_idx < app.list_scroll {
            app.list_scroll = app.selected_idx;
        } else if app.selected_idx >= app.list_scroll + visible_h {
            app.list_scroll = app.selected_idx + 1 - visible_h;
        }
    }

    let playing_id = app.snapshot.track_id;
    let total_w = area.width as usize;

    let items: Vec<ListItem> = app
        .local_rows
        .iter()
        .skip(app.list_scroll)
        .take(visible_h.max(1))
        .enumerate()
        .map(|(offset, row)| {
            let abs_idx = app.list_scroll + offset;
            let is_selected = abs_idx == app.selected_idx;

            if let Some(t) = row.track.and_then(|id| app.local_track(id)) {
                let is_playing = playing_id == Some(t.id);
                let prefix = if is_playing {
                    "▶ "
                } else if is_selected {
                    "> "
                } else {
                    "  "
                };
                let dur = t
                    .duration_ms
                    .map(format_time_ms)
                    .unwrap_or_else(|| "--:--".to_string());
                let badge = t.quality_badge();
                let right = format!("  {badge}  {dur}");
                let right_w = right.width();
                let left_budget = total_w.saturating_sub(right_w + 2);
                let label = if row.label.is_empty() {
                    format!("{} — {}", t.artist, t.title)
                } else {
                    row.label.clone()
                };
                let truncated = truncate_width(&label, left_budget);
                let pad = left_budget.saturating_sub(truncated.width());

                let row_style = if is_selected {
                    Style::default()
                        .bg(Color::Rgb(28, 34, 46))
                        .fg(if is_playing {
                            Color::Cyan
                        } else {
                            Color::White
                        })
                        .add_modifier(Modifier::BOLD)
                } else if is_playing {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::Rgb(190, 198, 212))
                };

                let badge_style = if is_selected {
                    Style::default()
                        .bg(Color::Rgb(28, 34, 46))
                        .fg(Color::Rgb(125, 140, 165))
                } else {
                    Style::default().fg(Color::Rgb(90, 98, 114))
                };

                ListItem::new(Line::from(vec![
                    Span::styled(prefix, row_style),
                    Span::styled(truncated, row_style),
                    Span::styled(" ".repeat(pad), row_style),
                    Span::styled(right, badge_style),
                ]))
            } else {
                let marker = match (&row.key, row.status) {
                    (_, Some(EntryStatus::Missing)) => "Нет файла · ",
                    (_, Some(EntryStatus::Unsupported)) => "Не поддерживается · ",
                    (LocalRowKey::Back, _) => "← ",
                    (LocalRowKey::Open(LocalLocation::Folder(_)), _) => "▸ ",
                    (LocalRowKey::Open(LocalLocation::Imported(_)), _) => "≡ ",
                    _ => "› ",
                };
                let color = if row.status.is_some() {
                    Color::Yellow
                } else {
                    Color::Cyan
                };
                let mut style = Style::default().fg(color);
                if is_selected {
                    style = style
                        .bg(Color::Rgb(28, 34, 46))
                        .add_modifier(Modifier::BOLD);
                }
                let prefix = if is_selected { "> " } else { "  " };
                let label = truncate_width(&format!("{prefix}{marker}{}", row.label), total_w);
                ListItem::new(Line::from(Span::styled(label, style)))
            }
        })
        .collect();

    let hit_area = Rect {
        height: area.height.min(items.len() as u16),
        ..area
    };
    app.hitboxes.add(hit_area, HitAction::TrackList);
    let mut state = ListState::default();
    frame.render_stateful_widget(List::new(items), area, &mut state);
}

fn draw_radio_list(frame: &mut Frame, app: &mut App, area: Rect) {
    if app.radio_stations.is_empty() {
        let msg = if app.radio_busy {
            "загружаю станции с radio-browser.info..."
        } else {
            "нажми / чтобы найти радио (lofi, rock, synthwave) или вставить прямой url"
        };
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(""),
                Line::from(Span::styled(
                    msg,
                    Style::default().fg(Color::Rgb(110, 118, 134)),
                )),
            ]),
            area,
        );
        return;
    }

    let visible_h = area.height as usize;
    if visible_h > 0 {
        if app.radio_selected < app.radio_scroll {
            app.radio_scroll = app.radio_selected;
        } else if app.radio_selected >= app.radio_scroll + visible_h {
            app.radio_scroll = app.radio_selected + 1 - visible_h;
        }
    }

    let total_w = area.width as usize;
    let items: Vec<ListItem> = app
        .radio_stations
        .iter()
        .skip(app.radio_scroll)
        .take(visible_h.max(1))
        .enumerate()
        .map(|(off, st)| {
            let abs = app.radio_scroll + off;
            let is_sel = abs == app.radio_selected;
            let is_fav = app
                .config
                .favorite_stations
                .iter()
                .any(|f| f.uuid == st.uuid);
            let prefix = if is_fav {
                "★ "
            } else if is_sel {
                "> "
            } else {
                "  "
            };
            let right = if st.bitrate > 0 {
                format!("  {} {}k  {}", st.codec, st.bitrate, st.country)
            } else {
                format!("  {}  {}", st.codec, st.country)
            };
            let left_budget = total_w.saturating_sub(right.width() + 2);
            let truncated = truncate_width(&st.name, left_budget);
            let pad = left_budget.saturating_sub(truncated.width());

            let row_style = if is_sel {
                Style::default()
                    .bg(Color::Rgb(28, 34, 46))
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD)
            } else if is_fav {
                Style::default().fg(Color::Cyan)
            } else {
                Style::default().fg(Color::Rgb(190, 198, 212))
            };
            let right_style = if is_sel {
                Style::default()
                    .bg(Color::Rgb(28, 34, 46))
                    .fg(Color::Rgb(130, 145, 170))
            } else {
                Style::default().fg(Color::Rgb(90, 98, 114))
            };

            ListItem::new(Line::from(vec![
                Span::styled(prefix, row_style),
                Span::styled(truncated, row_style),
                Span::styled(" ".repeat(pad), row_style),
                Span::styled(right, right_style),
            ]))
        })
        .collect();

    let hit_area = Rect {
        height: area.height.min(items.len() as u16),
        ..area
    };
    app.hitboxes.add(hit_area, HitAction::TrackList);
    let mut state = ListState::default();
    frame.render_stateful_widget(List::new(items), area, &mut state);
}

fn draw_sc_list(frame: &mut Frame, app: &mut App, mut area: Rect) {
    let dim = Style::default().fg(Color::Rgb(110, 118, 134));
    if app.sc.tracks.is_empty() {
        let msg = if app.sc.busy {
            "ищу на soundcloud..."
        } else if let Some(error) = &app.sc.error {
            error.as_str()
        } else {
            "нажми / чтобы искать на soundcloud или вставить ссылку на трек, плейлист или профиль"
        };
        frame.render_widget(
            Paragraph::new(vec![Line::from(""), Line::from(Span::styled(msg, dim))]),
            area,
        );
        return;
    }
    if area.height > 2 && !app.sc.title.is_empty() {
        let title = take_line(&mut area);
        let more = if app.sc.busy {
            "  · загружаю ещё…"
        } else {
            ""
        };
        let text = truncate_width(&format!("{}{more}", app.sc.title), usize::from(title.width));
        frame.render_widget(
            Paragraph::new(Span::styled(
                text,
                Style::default().fg(Color::Rgb(255, 136, 64)),
            )),
            title,
        );
    }

    if app.config.stream_view == crate::core::types::StreamView::Covers {
        super::ytm_view::draw_sc_grid(frame, app, area);
        return;
    }
    app.sc.columns = 1;
    app.sc.thumbnails.visible(&[], &[], false);

    let visible_h = area.height as usize;
    if visible_h > 0 {
        if app.sc.selected < app.sc.scroll {
            app.sc.scroll = app.sc.selected;
        } else if app.sc.selected >= app.sc.scroll + visible_h {
            app.sc.scroll = app.sc.selected + 1 - visible_h;
        }
    }
    let playing = app
        .queue
        .current()
        .filter(|entry| app.snapshot.track_id == Some(entry.track_id))
        .and_then(|entry| match &entry.source {
            crate::core::queue::QueueSource::Ytm(item) => Some(item.id.clone()),
            _ => None,
        });

    let total_w = area.width as usize;
    let items: Vec<ListItem> = app
        .sc
        .tracks
        .iter()
        .enumerate()
        .skip(app.sc.scroll)
        .take(visible_h.max(1))
        .map(|(abs, track)| {
            let id = format!("{}{}", crate::core::soundcloud::ID_PREFIX, track.id);
            let is_sel = abs == app.sc.selected;
            let is_playing = playing.as_deref() == Some(id.as_str());
            let prefix = if is_playing {
                "▶ "
            } else if is_sel {
                "> "
            } else {
                "  "
            };
            let mark = if app.yt_downloading.contains(&id) {
                "  ↓…"
            } else if app.yt_downloaded.contains(&id) {
                "  ✓"
            } else {
                ""
            };
            let quality = if track.preview_only {
                "превью 30с".to_string()
            } else {
                track.quality.clone()
            };
            let duration = track.duration_ms.map(format_time_ms).unwrap_or_default();
            let right = format!("  {quality:>10}  {duration:>5}{mark:<4}");
            let left = format!("{} — {}", track.artist, track.title);
            let left_budget = total_w.saturating_sub(right.width() + 2);
            let truncated = truncate_width(&left, left_budget);
            let pad = left_budget.saturating_sub(truncated.width());

            let row_style = if is_sel {
                Style::default()
                    .bg(Color::Rgb(28, 34, 46))
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD)
            } else if is_playing {
                Style::default().fg(Color::Rgb(255, 136, 64))
            } else if track.preview_only {
                Style::default().fg(Color::Rgb(110, 118, 134))
            } else {
                Style::default().fg(Color::Rgb(190, 198, 212))
            };
            let right_style = if is_sel {
                Style::default()
                    .bg(Color::Rgb(28, 34, 46))
                    .fg(Color::Rgb(130, 145, 170))
            } else {
                Style::default().fg(Color::Rgb(90, 98, 114))
            };
            ListItem::new(Line::from(vec![
                Span::styled(prefix, row_style),
                Span::styled(truncated, row_style),
                Span::styled(" ".repeat(pad), row_style),
                Span::styled(right, right_style),
            ]))
        })
        .collect();

    let hit_area = Rect {
        height: area.height.min(items.len() as u16),
        ..area
    };
    app.hitboxes.add(hit_area, HitAction::TrackList);
    frame.render_stateful_widget(List::new(items), area, &mut ListState::default());
}

fn truncate_width(s: &str, max_w: usize) -> String {
    if max_w == 0 {
        return String::new();
    }
    if s.width() <= max_w {
        return s.to_string();
    }
    let budget = u16::try_from(max_w - 1).unwrap_or(u16::MAX);
    format!("{}…", fit_cells(s, budget))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::core::soundcloud::ScTrack;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn track(id: u64, title: &str, quality: &str, preview_only: bool) -> ScTrack {
        ScTrack {
            id,
            title: title.into(),
            artist: "Artist".into(),
            permalink_url: String::new(),
            duration_ms: Some(215_000),
            artwork: None,
            genre: String::new(),
            year: None,
            plays: None,
            quality: quality.into(),
            preview_only,
        }
    }

    fn screen(app: &mut App, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|c| c.symbol()).collect())
            .collect()
    }

    fn press(app: &mut App, code: crossterm::event::KeyCode) {
        crate::ui::input::handle_event(
            app,
            crossterm::event::Event::Key(crossterm::event::KeyEvent::new(
                code,
                crossterm::event::KeyModifiers::NONE,
            )),
        );
    }

    #[test]
    fn soundcloud_covers_view_shows_cards_and_the_switch_flips_both_tabs() {
        use crate::core::types::StreamView;
        let (mut app, _, _) = App::for_test(AppConfig::default());
        assert_eq!(app.config.stream_view, StreamView::Covers);
        app.switch_tab(SourceTab::SoundCloud);
        app.sc.title = "Поиск: night".into();
        app.sc.tracks = (0..12)
            .map(|i| track(i, &format!("Song {i}"), "AAC 160k", false))
            .collect();
        let rows = screen(&mut app, 120, 36);
        let text = rows.join("\n");
        assert!(text.contains("▦ обложки  d: скачать"), "{text}");
        assert!(text.contains("Song 0") && text.contains("Song 3"), "{text}");
        let first = app.hitboxes.target(&HitAction::ScCard(0)).unwrap().rect;
        let second = app.hitboxes.target(&HitAction::ScCard(1)).unwrap().rect;
        assert_eq!(first.y, second.y, "cards side by side");
        assert!(app.sc.columns > 1);

        // ← / → walk the cards, ↓ jumps a row.
        press(&mut app, crossterm::event::KeyCode::Right);
        assert_eq!(app.sc.selected, 1);
        press(&mut app, crossterm::event::KeyCode::Down);
        assert_eq!(app.sc.selected, 1 + app.sc.columns);

        // The switch (or L) turns on the text view, for YouTube too.
        screen(&mut app, 120, 36);
        let switch = app.hitboxes.target(&HitAction::StreamView).unwrap().rect;
        crate::ui::input::handle_event(
            &mut app,
            crossterm::event::Event::Mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
                column: switch.x,
                row: switch.y,
                modifiers: crossterm::event::KeyModifiers::NONE,
            }),
        );
        assert_eq!(app.config.stream_view, StreamView::List);
        let text = screen(&mut app, 120, 36).join("\n");
        assert!(
            text.contains("≡ текст") && text.contains("Artist — Song 0"),
            "{text}"
        );
        assert!(app.hitboxes.target(&HitAction::ScCard(0)).is_none());
        assert_eq!(app.sc.columns, 1);
        press(&mut app, crossterm::event::KeyCode::Char('l'));
        assert_eq!(app.config.stream_view, StreamView::Covers);
        press(&mut app, crossterm::event::KeyCode::Char('д'));
        assert_eq!(app.config.stream_view, StreamView::List, "Russian layout");
    }

    #[test]
    fn soundcloud_rows_show_quality_length_and_download_state() {
        let (mut app, _, _) = App::for_test(AppConfig::default());
        app.config.stream_view = crate::core::types::StreamView::List;
        app.switch_tab(SourceTab::SoundCloud);
        app.sc.title = "Поиск: night".into();
        app.sc.tracks = vec![
            track(1, "Night Drive", "AAC 160k", false),
            track(2, "Go+ Only", "AAC 160k", true),
        ];
        app.yt_downloaded.insert("sc:1".into());
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let rows: Vec<String> = terminal
            .backend()
            .buffer()
            .content()
            .chunks(100)
            .map(|row| row.iter().map(|c| c.symbol()).collect())
            .collect();
        let find = |needle: &str| {
            rows.iter()
                .find(|row| row.contains(needle))
                .unwrap_or_else(|| panic!("no row with {needle}:\n{}", rows.join("\n")))
                .clone()
        };
        assert!(find("3 soundcloud").contains("4 радио"));
        find("Поиск: night");
        let first = find("Artist — Night Drive");
        assert!(
            first.starts_with("> ") || first.contains("> Artist"),
            "{first}"
        );
        assert!(first.contains("AAC 160k") && first.contains("3:35") && first.contains('✓'));
        assert!(find("Artist — Go+ Only").contains("превью 30с"));
        let list = app.hitboxes.target(&HitAction::TrackList).unwrap().rect;
        assert_eq!(list.height, 2, "one hit row per track, below the title");
    }
}
