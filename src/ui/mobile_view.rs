//! Phone layout (Android). The default screen is the library as a list of finger-sized
//! items with a mini player at the bottom; tapping the mini player opens the full-screen
//! player with every cover, visualizer and playback control. Same app state and actions
//! as the desktop layout, arranged for a narrow touch screen.

use crate::app::App;
use crate::app::local::{EntryStatus, LocalLocation, LocalRowKey, LocalView};
use crate::core::lyrics::LyricsState;
use crate::core::types::{RepeatMode, SourceTab, TrackMeta, TransportState, format_time_ms};
use crate::ui::art_widget::AsciiFrameWidget;
use crate::ui::cover_pane::{self, request_cover};
use crate::ui::hitboxes::{HitAction, HitLayer};
use crate::ui::icons::{ControlIcons, cells, fit_cells};
use crate::ui::settings::{PhoneRow, SettingsAction};
use crate::ui::terminal_graphics::Surface;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

/// Rows of one list item: title, subtitle, gap. About a fingertip tall.
pub const ITEM_ROWS: u16 = 3;
/// Height of a tappable bar (tabs, chips, buttons): the label sits on the middle row.
const BAR_ROWS: u16 = 3;
const MINI_ROWS: u16 = 5;

/// Text the phone draws in a smaller font (artist, album, hints). The desktop never uses
/// blinking text, so the modifier is free to carry this meaning to the Android renderer.
pub const SMALL: Modifier = Modifier::SLOW_BLINK;

const TEXT: Color = Color::Rgb(220, 225, 234);
const DIM: Color = Color::Rgb(128, 138, 156);
const FAINT: Color = Color::Rgb(66, 72, 86);
const ACCENT: Color = Color::Cyan;
const PANEL: Color = Color::Rgb(20, 23, 30);
const FIELD: Color = Color::Rgb(28, 32, 41);
const FRAME: Color = Color::Rgb(58, 64, 80);

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    if app.mobile_player {
        draw_player(frame, app, area);
        return;
    }
    let [tabs, body, mini] = Layout::vertical([
        Constraint::Length(BAR_ROWS),
        Constraint::Min(0),
        Constraint::Length(MINI_ROWS),
    ])
    .areas(area);
    draw_tabs(frame, app, tabs);
    match app.active_tab {
        SourceTab::Local => draw_local(frame, app, body),
        SourceTab::YouTube => super::ytm_view::draw(frame, app, body),
        SourceTab::SoundCloud => draw_soundcloud(frame, app, body),
        SourceTab::Radio => draw_radio(frame, app, body),
    }
    draw_mini(frame, app, mini);
}

/// A tap target. The phone pages (settings, folders) are modal, so their targets go to the
/// modal layer; nothing else is drawn under them.
fn add_hit(app: &mut App, rect: Rect, action: HitAction) {
    if app.has_modal() {
        app.hitboxes.register(rect, rect, action, HitLayer::Modal);
    } else {
        app.hitboxes.add(rect, action);
    }
}

/// One line of left-aligned text, cut to fit.
fn text_line(frame: &mut Frame, rect: Rect, text: &str, style: Style) {
    frame.render_widget(
        Paragraph::new(fit_cells(text, rect.width)).style(style),
        rect,
    );
}

/// A page header: a framed back button and the page title.
fn draw_page_header(frame: &mut Frame, app: &mut App, area: Rect, title: &str, back: HitAction) {
    let button = Rect::new(area.x + 1, area.y, 7.min(area.width), area.height);
    draw_frame(
        frame,
        button,
        "‹",
        Style::new().fg(TEXT).add_modifier(Modifier::BOLD),
        FRAME,
    );
    add_hit(app, button, back);
    let title_rect = Rect::new(
        button.right() + 2,
        middle(area).y,
        area.right().saturating_sub(button.right() + 2),
        1,
    );
    text_line(
        frame,
        title_rect,
        title,
        Style::new().fg(TEXT).add_modifier(Modifier::BOLD),
    );
}

/// Full-screen settings: one finger-sized item per setting, a title with its value under it.
pub fn draw_settings_page(frame: &mut Frame, app: &mut App, area: Rect) {
    frame.render_widget(Clear, area);
    let mut rest = area;
    take(&mut rest, 1);
    let header = take(&mut rest, BAR_ROWS);
    draw_page_header(
        frame,
        app,
        header,
        "Настройки",
        HitAction::Settings(SettingsAction::Close),
    );
    take(&mut rest, 1);
    let list = rest;
    add_hit(app, list, HitAction::SettingsViewport);
    let rows = crate::ui::settings::phone_rows(app);
    let start = app.mobile_settings_scroll.min(rows.len().saturating_sub(1));
    app.mobile_settings_scroll = start;
    let inner_x = list.x + 2;
    let inner_w = list.width.saturating_sub(4);
    let mut y = list.y;
    let mut shown = start;
    for row in rows.iter().skip(start) {
        let height = match row {
            PhoneRow::Section(_) => 2,
            PhoneRow::Action(..) => ITEM_ROWS,
            PhoneRow::Info(_, value) if value.is_empty() => 2,
            PhoneRow::Info(..) => ITEM_ROWS,
        };
        if y + height > list.bottom() {
            break;
        }
        let line = |offset: u16| Rect::new(inner_x, y + offset, inner_w, 1);
        match row {
            PhoneRow::Section(name) => text_line(
                frame,
                line(0),
                &name.to_uppercase(),
                small(ACCENT).add_modifier(Modifier::BOLD),
            ),
            PhoneRow::Action(action, title, value, on) => {
                let title_style = if *on {
                    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
                } else {
                    Style::new().fg(TEXT)
                };
                let marker = if *on { "● " } else { "" };
                text_line(frame, line(0), &format!("{marker}{title}"), title_style);
                if !value.is_empty() {
                    text_line(frame, line(1), value, small(DIM));
                }
                add_hit(
                    app,
                    Rect::new(list.x, y, list.width, height),
                    HitAction::Settings(action.clone()),
                );
            }
            PhoneRow::Info(title, value) => {
                text_line(frame, line(0), title, Style::new().fg(DIM));
                if !value.is_empty() {
                    text_line(frame, line(1), value, small(FAINT));
                }
            }
        }
        y += height;
        shown += 1;
    }
    if shown < rows.len() && list.height > 0 {
        let arrow = Rect::new(list.right().saturating_sub(3), list.bottom() - 1, 2, 1);
        text_line(frame, arrow, "↓", Style::new().fg(DIM));
    }
}

/// Full-screen folder browser: quick places, "up" and "choose", then the subfolders to tap.
pub fn draw_folder_page(frame: &mut Frame, app: &mut App, area: Rect) {
    frame.render_widget(Clear, area);
    let mut rest = area;
    take(&mut rest, 1);
    let header = take(&mut rest, BAR_ROWS);
    draw_page_header(
        frame,
        app,
        header,
        "Папка с музыкой",
        HitAction::FolderClose,
    );
    let current = app.folder_browse_path();
    let path_line = take(&mut rest, 1);
    let path = current.display().to_string();
    let width = usize::from(path_line.width.saturating_sub(4));
    let count = path.chars().count();
    let path = if count > width && width > 1 {
        format!(
            "…{}",
            path.chars().skip(count - width + 1).collect::<String>()
        )
    } else {
        path
    };
    text_line(
        frame,
        Rect::new(
            path_line.x + 2,
            path_line.y,
            path_line.width.saturating_sub(4),
            1,
        ),
        &path,
        Style::new().fg(DIM),
    );
    take(&mut rest, 1);
    let places: Vec<_> = app
        .folder_places()
        .into_iter()
        .enumerate()
        .map(|(i, (name, path))| (name, HitAction::FolderPlace(i), path == current))
        .collect();
    if !places.is_empty() {
        let row = take(&mut rest, BAR_ROWS);
        draw_boxes(frame, app, row, &places);
    }
    let row = take(&mut rest, BAR_ROWS);
    draw_boxes(
        frame,
        app,
        row,
        &[
            ("↑ вверх".to_owned(), HitAction::FolderUp, false),
            ("✓ выбрать эту".to_owned(), HitAction::FolderChoose, true),
        ],
    );
    take(&mut rest, 1);
    let list = rest;
    add_hit(app, list, HitAction::FolderList);
    let dirs = app.folder_children();
    if dirs.is_empty() {
        centered(frame, middle(list), "здесь нет папок", Style::new().fg(DIM));
        return;
    }
    let start = app.folder_scroll.min(dirs.len() - 1);
    let fit = usize::from(list.height / ITEM_ROWS);
    for (slot, (index, name)) in dirs.iter().enumerate().skip(start).take(fit).enumerate() {
        let rect = Rect::new(
            list.x,
            list.y + slot as u16 * ITEM_ROWS,
            list.width,
            ITEM_ROWS,
        );
        let line = Rect::new(rect.x + 2, middle(rect).y, rect.width.saturating_sub(4), 1);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("▸ ", Style::new().fg(ACCENT)),
                Span::styled(
                    fit_cells(name, line.width.saturating_sub(2)),
                    Style::new().fg(TEXT),
                ),
            ])),
            line,
        );
        add_hit(app, rect, HitAction::FolderEnter(index));
    }
    if start + fit < dirs.len() {
        let arrow = Rect::new(list.right().saturating_sub(3), list.bottom() - 1, 2, 1);
        text_line(frame, arrow, "↓", Style::new().fg(DIM));
    }
}

fn small(color: Color) -> Style {
    Style::new().fg(color).add_modifier(SMALL)
}

fn take(area: &mut Rect, rows: u16) -> Rect {
    let rows = rows.min(area.height);
    let line = Rect {
        height: rows,
        ..*area
    };
    area.y += rows;
    area.height -= rows;
    line
}

/// The middle row of a bar.
fn middle(rect: Rect) -> Rect {
    Rect::new(
        rect.x,
        rect.y + rect.height.saturating_sub(1) / 2,
        rect.width,
        rect.height.min(1),
    )
}

fn centered(frame: &mut Frame, rect: Rect, text: &str, style: Style) {
    frame.render_widget(
        Paragraph::new(fit_cells(text, rect.width))
            .style(style)
            .alignment(Alignment::Center),
        rect,
    );
}

/// A rounded frame with a label in the middle: a button, the size of a fingertip.
fn draw_frame(frame: &mut Frame, rect: Rect, label: &str, text: Style, border: Color) {
    use ratatui::widgets::{Block, BorderType};
    if rect.width < 3 || rect.height < 3 {
        centered(frame, middle(rect), label, text);
        return;
    }
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(border));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    centered(frame, middle(inner), label, text);
}

/// Framed buttons spread evenly over a bar, a cell apart; "on" ones get an accent frame.
fn draw_boxes(frame: &mut Frame, app: &mut App, area: Rect, items: &[(String, HitAction, bool)]) {
    let count = items.len() as u16;
    if count == 0 || area.is_empty() {
        return;
    }
    let inner = Rect::new(
        area.x + 1,
        area.y,
        area.width.saturating_sub(2),
        area.height,
    );
    let width = inner.width / count;
    for (i, (label, action, on)) in items.iter().enumerate() {
        let i = i as u16;
        let w = if i + 1 == count {
            inner.width - width * i
        } else {
            width
        };
        let slot = Rect::new(inner.x + width * i, inner.y, w, inner.height);
        let rect = Rect {
            width: slot.width.saturating_sub(u16::from(i + 1 < count)),
            ..slot
        };
        let (text, border) = if *on {
            (Style::new().fg(ACCENT).add_modifier(Modifier::BOLD), ACCENT)
        } else {
            (Style::new().fg(TEXT), FRAME)
        };
        draw_frame(frame, rect, label, text, border);
        add_hit(app, slot, action.clone());
    }
}

/// Plain tappable labels spread evenly over a bar (no frames); "on" ones in accent colour.
fn draw_plain(frame: &mut Frame, app: &mut App, area: Rect, items: &[(String, HitAction, bool)]) {
    let count = items.len() as u16;
    if count == 0 || area.is_empty() {
        return;
    }
    let width = area.width / count;
    for (i, (label, action, on)) in items.iter().enumerate() {
        let i = i as u16;
        let w = if i + 1 == count {
            area.width - width * i
        } else {
            width
        };
        let rect = Rect::new(area.x + width * i, area.y, w, area.height);
        let style = if *on {
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(DIM)
        };
        centered(frame, middle(rect), label, style);
        add_hit(app, rect, action.clone());
    }
}

/// Tappable labels spread over a bar, the spare room shared equally; the active one is underlined with an accent.
fn draw_bar(frame: &mut Frame, app: &mut App, area: Rect, items: &[(String, HitAction, bool)]) {
    if items.is_empty() || area.is_empty() {
        return;
    }
    let labels: u16 = items.iter().map(|(label, ..)| cells(label)).sum();
    let mut spare = area.width.saturating_sub(labels);
    let mut x = area.x;
    for (i, (label, action, active)) in items.iter().enumerate() {
        let extra = spare / (items.len() - i) as u16;
        spare -= extra;
        let w = (cells(label) + extra).min(area.right().saturating_sub(x));
        let rect = Rect::new(x, area.y, w, area.height);
        x += w;
        let style = if *active {
            Style::new().fg(TEXT).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(DIM)
        };
        centered(frame, middle(rect), label, style);
        if *active && rect.height >= 3 {
            let line = "━".repeat(usize::from(cells(label).min(rect.width)));
            centered(
                frame,
                Rect {
                    y: middle(rect).y + 1,
                    height: 1,
                    ..rect
                },
                &line,
                Style::new().fg(ACCENT),
            );
        }
        add_hit(app, rect, action.clone());
    }
}

fn draw_tabs(frame: &mut Frame, app: &mut App, area: Rect) {
    let mut items = [
        (SourceTab::Local, "Музыка"),
        (SourceTab::YouTube, "YouTube"),
        (SourceTab::SoundCloud, "SoundCloud"),
        (SourceTab::Radio, "Радио"),
    ]
    .map(|(tab, label)| (label.to_owned(), HitAction::Tab(tab), app.active_tab == tab))
    .to_vec();
    items.push(("≡ меню".to_owned(), HitAction::YtmOpenSettings, false));
    draw_bar(frame, app, area, &items);
}

fn draw_search(frame: &mut Frame, app: &mut App, area: Rect, placeholder: &str) {
    use ratatui::widgets::{Block, BorderType};
    let sort = (app.active_tab == SourceTab::Local).then(|| {
        format!(
            "{} {}",
            app.config.sort_field.label().to_lowercase(),
            app.config.sort_dir.arrow()
        )
    });
    let sort_w = sort.as_ref().map_or(0, |s| cells(s) + 4);
    let field = Rect::new(
        area.x + 1,
        area.y,
        area.width
            .saturating_sub(sort_w + 2 + u16::from(sort.is_some())),
        area.height,
    );
    let border = if app.search_focused { ACCENT } else { FRAME };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(border))
        .style(Style::new().bg(FIELD));
    let inner = block.inner(field);
    frame.render_widget(block, field);
    let row = middle(inner);
    let text = app.search_field();
    let line = if app.search_focused {
        let (before, after) = text.visible_parts(row.width.saturating_sub(4));
        Line::from(vec![
            Span::styled(" ⌕ ", Style::new().fg(ACCENT)),
            Span::styled(before, Style::new().fg(TEXT)),
            Span::styled("▌", Style::new().fg(ACCENT)),
            Span::styled(after, Style::new().fg(TEXT)),
        ])
    } else if text.as_str().is_empty() {
        Line::from(vec![
            Span::styled(" ⌕ ", Style::new().fg(DIM)),
            Span::styled(placeholder.to_owned(), Style::new().fg(DIM)),
        ])
    } else {
        Line::from(vec![
            Span::styled(" ⌕ ", Style::new().fg(ACCENT)),
            Span::styled(text.as_str().to_owned(), Style::new().fg(TEXT)),
        ])
    };
    frame.render_widget(Paragraph::new(line), row);
    add_hit(app, field, HitAction::Search);
    if let Some(sort) = sort {
        let rect = Rect::new(
            field.right() + 1,
            area.y,
            area.right().saturating_sub(field.right() + 2),
            area.height,
        );
        draw_frame(frame, rect, &sort, Style::new().fg(DIM), FRAME);
        add_hit(app, rect, HitAction::Sort);
    }
}

fn draw_local(frame: &mut Frame, app: &mut App, mut area: Rect) {
    let chips = take(&mut area, BAR_ROWS);
    let items = LocalView::ALL.map(|view| {
        let label = match view {
            LocalView::Tracks => "Треки",
            LocalView::Albums => "Альбомы",
            LocalView::Artists => "Артисты",
            LocalView::Folders => "Плейлисты",
        };
        (
            label.to_owned(),
            HitAction::LocalTab(view),
            app.local.view == view,
        )
    });
    draw_boxes(frame, app, chips, &items);
    let search = take(&mut area, BAR_ROWS);
    draw_search(frame, app, search, "поиск по трекам");

    if app.local.depth() > 0 && area.height > BAR_ROWS {
        let bar = take(&mut area, BAR_ROWS);
        let depth = app.local.depth();
        let back = Rect {
            width: bar.width.min(4),
            ..bar
        };
        centered(
            frame,
            middle(back),
            "‹",
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        );
        app.hitboxes
            .add(back, HitAction::LocalBreadcrumb(depth - 1));
        let folder = matches!(app.local.location(), Some(LocalLocation::Folder(_)));
        let play = if folder {
            "▶ играть всё"
        } else {
            ""
        };
        let play_w = cells(play) + 2;
        let crumbs = app.local_breadcrumbs();
        let title = crumbs.last().cloned().unwrap_or_default();
        let path = crumbs[..crumbs.len().saturating_sub(1)].join(" › ");
        let text_w = bar.width.saturating_sub(back.width + play_w);
        let text = Rect::new(back.right(), bar.y, text_w, bar.height);
        let row = middle(text);
        frame.render_widget(
            Paragraph::new(fit_cells(&title, text_w))
                .style(Style::new().fg(TEXT).add_modifier(Modifier::BOLD)),
            row,
        );
        if row.y + 1 < bar.bottom() {
            frame.render_widget(
                Paragraph::new(fit_cells(&path, text_w)).style(small(DIM)),
                Rect {
                    y: row.y + 1,
                    ..row
                },
            );
        }
        if folder {
            let rect = Rect::new(text.right(), bar.y, play_w, bar.height);
            centered(frame, middle(rect), play, Style::new().fg(ACCENT));
            add_hit(app, rect, HitAction::PlayFolder);
        }
    }

    if app.local_rows.is_empty() {
        let msg = if app.scanning {
            "сканирую папку с музыкой…"
        } else if !app.search_field().as_str().is_empty() {
            "ничего не найдено"
        } else {
            "треков нет · ≡ → папка с музыкой"
        };
        centered(
            frame,
            middle(Rect { height: 3, ..area }),
            msg,
            Style::new().fg(DIM),
        );
        return;
    }
    let playing = app.snapshot.track_id;
    let items: Vec<Item> = app
        .local_rows
        .iter()
        .map(|row| match row.track.and_then(|id| app.local_track(id)) {
            Some(track) => Item {
                mark: if playing == Some(track.id) { "▶" } else { "" },
                title: if track.title.is_empty() {
                    row.label.clone()
                } else {
                    track.title.clone()
                },
                subtitle: byline(track),
                right: track.duration_ms.map(format_time_ms).unwrap_or_default(),
                active: playing == Some(track.id),
                warn: false,
            },
            None => {
                let (mark, subtitle) = match (&row.key, row.status) {
                    (_, Some(EntryStatus::Missing)) => ("!", "нет файла"),
                    (_, Some(EntryStatus::Unsupported)) => ("!", "формат не поддерживается"),
                    (LocalRowKey::Back, _) => ("‹", "назад"),
                    (LocalRowKey::Open(LocalLocation::Folder(_)), _) => ("▸", "папка"),
                    (LocalRowKey::Open(LocalLocation::Imported(_)), _) => ("≡", "плейлист"),
                    (LocalRowKey::Open(LocalLocation::Album(_)), _) => ("◉", "альбом"),
                    (LocalRowKey::Open(LocalLocation::Artist(_)), _) => ("♪", "исполнитель"),
                    _ => ("›", ""),
                };
                Item {
                    mark,
                    title: row.label.clone(),
                    subtitle: subtitle.to_owned(),
                    right: String::new(),
                    active: false,
                    warn: row.status.is_some(),
                }
            }
        })
        .collect();
    app.list_scroll = draw_items(frame, app, area, &items, app.list_scroll);
}

fn draw_soundcloud(frame: &mut Frame, app: &mut App, mut area: Rect) {
    let search = take(&mut area, BAR_ROWS);
    draw_search(frame, app, search, "поиск или ссылка soundcloud");
    if app.sc.tracks.is_empty() {
        let msg = if app.sc.busy {
            "ищу…"
        } else {
            app.sc
                .error
                .as_deref()
                .unwrap_or("найди трек или вставь ссылку")
        };
        centered(
            frame,
            middle(Rect { height: 3, ..area }),
            msg,
            Style::new().fg(DIM),
        );
        return;
    }
    let playing = app.snapshot.track_id;
    let items: Vec<Item> = app
        .sc
        .tracks
        .iter()
        .map(|track| {
            let id = track.queue_id();
            let active = playing == Some(crate::core::queue::ytm_track_id(&id));
            Item {
                mark: if active {
                    "▶"
                } else if app.yt_downloading.contains(&id) {
                    "↓"
                } else if app.yt_downloaded.contains(&id) {
                    "✓"
                } else {
                    ""
                },
                title: track.title.clone(),
                subtitle: if track.preview_only {
                    format!("превью 30с · {}", track.artist)
                } else {
                    track.artist.clone()
                },
                right: track.duration_ms.map(format_time_ms).unwrap_or_default(),
                active,
                warn: false,
            }
        })
        .collect();
    app.sc.scroll = draw_items(frame, app, area, &items, app.sc.scroll);
}

fn draw_radio(frame: &mut Frame, app: &mut App, mut area: Rect) {
    let search = take(&mut area, BAR_ROWS);
    draw_search(frame, app, search, "жанр, станция или ссылка");
    if app.radio_stations.is_empty() {
        let msg = if app.radio_busy {
            "загружаю станции…"
        } else {
            "найди радио: lofi, rock, synthwave…"
        };
        centered(
            frame,
            middle(Rect { height: 3, ..area }),
            msg,
            Style::new().fg(DIM),
        );
        return;
    }
    let items: Vec<Item> = app
        .radio_stations
        .iter()
        .map(|station| {
            let favorite = app
                .config
                .favorite_stations
                .iter()
                .any(|f| f.uuid == station.uuid);
            let mut subtitle = station.codec.clone();
            if station.bitrate > 0 {
                subtitle.push_str(&format!(" {}k", station.bitrate));
            }
            if !station.country.is_empty() {
                subtitle.push_str(" · ");
                subtitle.push_str(&station.country);
            }
            Item {
                mark: if favorite { "★" } else { "" },
                title: station.name.clone(),
                subtitle,
                right: String::new(),
                active: favorite,
                warn: false,
            }
        })
        .collect();
    app.radio_scroll = draw_items(frame, app, area, &items, app.radio_scroll);
}

fn byline(track: &TrackMeta) -> String {
    [track.artist.as_str(), track.album.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

struct Item {
    mark: &'static str,
    title: String,
    subtitle: String,
    right: String,
    active: bool,
    warn: bool,
}

/// Draws the items from `scroll` on and returns the scroll clamped to the list.
fn draw_items(
    frame: &mut Frame,
    app: &mut App,
    area: Rect,
    items: &[Item],
    scroll: usize,
) -> usize {
    let visible = usize::from(area.height / ITEM_ROWS);
    if visible == 0 {
        return scroll;
    }
    let scroll = scroll.min(items.len().saturating_sub(visible));
    for (i, item) in items.iter().skip(scroll).take(visible).enumerate() {
        let rect = Rect::new(area.x, area.y + i as u16 * ITEM_ROWS, area.width, ITEM_ROWS);
        let mark = Rect::new(rect.x, rect.y, 3.min(rect.width), 1);
        let mark_style = if item.warn { Color::Yellow } else { ACCENT };
        centered(frame, mark, item.mark, Style::new().fg(mark_style));
        let right_w = cells(&item.right);
        let text_w = rect.width.saturating_sub(3 + right_w + 2);
        let title_style = if item.active {
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
        } else if item.warn {
            Style::new().fg(Color::Yellow)
        } else {
            Style::new().fg(TEXT)
        };
        frame.render_widget(
            Paragraph::new(fit_cells(&item.title, text_w)).style(title_style),
            Rect::new(rect.x + 3, rect.y, text_w, 1),
        );
        if right_w > 0 {
            frame.render_widget(
                Paragraph::new(item.right.as_str()).style(small(DIM)),
                Rect::new(rect.right().saturating_sub(right_w + 1), rect.y, right_w, 1),
            );
        }
        frame.render_widget(
            Paragraph::new(fit_cells(&item.subtitle, rect.width.saturating_sub(4)))
                .style(small(DIM)),
            Rect::new(rect.x + 3, rect.y + 1, rect.width.saturating_sub(4), 1),
        );
    }
    let used = (items.len() - scroll).min(visible) as u16 * ITEM_ROWS;
    add_hit(
        app,
        Rect {
            height: used,
            ..area
        },
        HitAction::MobileList,
    );
    scroll
}

/// The cover in the chosen mode and look (ASCII, pixels or HD), spinning like on the PC.
fn draw_cover(frame: &mut Frame, app: &mut App, rect: Rect, surface: Surface) {
    if rect.is_empty() {
        return;
    }
    let mode = app.config.cover_mode;
    if request_cover(app, rect, surface, mode) {
        return;
    }
    let palette = app.graphics.caps().effective(app.config.glyph_palette);
    let bass = app.analyzer.frame().bass;
    app.cover.render(
        rect.width.into(),
        rect.height.into(),
        mode,
        palette,
        bass,
        None,
    );
    frame.render_widget(
        AsciiFrameWidget {
            frame: &app.cover.frame,
        },
        rect,
    );
}

fn draw_mini(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.height < 2 {
        return;
    }
    let bar = Rect { height: 1, ..area };
    let body = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
    frame.render_widget(Paragraph::new("").style(Style::new().bg(PANEL)), body);
    add_hit(app, body, HitAction::MobileOpenPlayer);

    let duration = app.snapshot.duration_ms.filter(|&ms| ms > 0);
    let filled = duration.map_or(0, |duration| {
        (u64::from(bar.width) * app.snapshot.position_ms.min(duration) / duration) as usize
    });
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("━".repeat(filled), Style::new().fg(ACCENT)),
            Span::styled(
                "─".repeat(usize::from(bar.width) - filled),
                Style::new().fg(FAINT),
            ),
        ])),
        bar,
    );
    add_hit(app, bar, HitAction::Progress);

    let cover_h = body.height;
    let cover = Rect::new(body.x + 1, body.y, (cover_h * 2).min(body.width), cover_h);
    draw_cover(frame, app, cover, Surface::Compact);

    const BUTTON: u16 = 7;
    let buttons_x = body.right().saturating_sub(BUTTON * 3 + 1);
    let row = middle(body);
    let playing = app.snapshot.state == TransportState::Playing;
    for (i, (icon, action)) in [
        (Icon::Previous, HitAction::MobilePrevious),
        (
            if playing { Icon::Pause } else { Icon::Play },
            HitAction::PlayPause,
        ),
        (Icon::Next, HitAction::Next),
    ]
    .into_iter()
    .enumerate()
    {
        let rect = Rect::new(buttons_x + BUTTON * i as u16, body.y, BUTTON, body.height);
        draw_icon(
            frame,
            rect,
            icon,
            action == HitAction::PlayPause,
            BUTTON - 1,
        );
        add_hit(app, rect, action);
    }

    let text_x = cover.right() + 2;
    let text_w = buttons_x.saturating_sub(text_x + 1);
    let (title, sub) = match app.current_track() {
        Some(track) => (track.title.clone(), byline(track)),
        None => (
            "Ничего не играет".to_owned(),
            "выбери трек в списке".to_owned(),
        ),
    };
    let top = row.y.saturating_sub(u16::from(body.height > 3)).max(body.y);
    frame.render_widget(
        Paragraph::new(fit_cells(&title, text_w))
            .style(Style::new().fg(TEXT).bg(PANEL).add_modifier(Modifier::BOLD)),
        Rect::new(text_x, top, text_w, 1),
    );
    frame.render_widget(
        Paragraph::new(fit_cells(&sub, text_w)).style(small(DIM).bg(PANEL)),
        Rect::new(text_x, top + 1, text_w, 1),
    );
}

fn has_lyrics(app: &App) -> bool {
    matches!(
        app.lyrics,
        LyricsState::Synced { .. } | LyricsState::Plain { .. }
    )
}

fn draw_player(frame: &mut Frame, app: &mut App, area: Rect) {
    let lyrics = if app.mobile_lyrics && has_lyrics(app) {
        4
    } else {
        0
    };
    let [
        top,
        chips,
        cover,
        lyrics_area,
        info,
        progress,
        transport,
        aux,
        _,
    ] = Layout::vertical([
        Constraint::Length(BAR_ROWS),
        Constraint::Length(BAR_ROWS),
        Constraint::Min(6),
        Constraint::Length(lyrics),
        Constraint::Length(3),
        Constraint::Length(BAR_ROWS),
        Constraint::Length(BAR_ROWS),
        Constraint::Length(BAR_ROWS),
        Constraint::Length(1),
    ])
    .areas(area);

    // Top bar: close, title, download (YouTube), menu.
    const ICON_W: u16 = 9;
    let close = Rect {
        width: ICON_W.min(top.width),
        ..top
    };
    draw_icon(frame, close, Icon::Close, false, 7);
    add_hit(app, close, HitAction::MobileClosePlayer);
    let menu = Rect::new(
        top.right().saturating_sub(ICON_W),
        top.y,
        ICON_W.min(top.width),
        top.height,
    );
    draw_icon(frame, menu, Icon::Menu, false, 7);
    add_hit(app, menu, HitAction::YtmOpenSettings);
    let mut title_right = menu.x;
    if app.playing_youtube() {
        let id = app
            .queue
            .current()
            .filter(|entry| app.snapshot.track_id == Some(entry.track_id))
            .and_then(|entry| match &entry.source {
                crate::core::queue::QueueSource::Ytm(item) => Some(item.id.clone()),
                _ => None,
            });
        let format = if app.config.download_mp3 {
            "mp3"
        } else {
            "opus"
        };
        let (label, color) = match id {
            Some(id) if app.yt_downloading.contains(&id) => ("… качаю".to_owned(), Color::Yellow),
            Some(id) if app.yt_downloaded.contains(&id) => (format!("✓ {format}"), Color::Green),
            _ => (format!("⤓ {format}"), ACCENT),
        };
        let width = cells(&label) + 4;
        let rect = Rect::new(menu.x.saturating_sub(width), top.y, width, top.height);
        centered(frame, middle(rect), &label, Style::new().fg(color));
        add_hit(app, rect, HitAction::MobileDownload);
        title_right = rect.x;
    }
    let source = match app.active_tab {
        SourceTab::Local => "сейчас играет",
        SourceTab::YouTube => "YouTube",
        SourceTab::SoundCloud => "SoundCloud",
        SourceTab::Radio => "радио",
    };
    centered(
        frame,
        middle(Rect::new(
            close.right(),
            top.y,
            title_right.saturating_sub(close.right()),
            top.height,
        )),
        source,
        small(DIM),
    );

    // Look of the cover: animation, rendering (ASCII / pixels / HD), visualizer, lyrics.
    let lyrics_label = if app.mobile_lyrics {
        "¶ текст"
    } else {
        "¶ без текста"
    };
    let items = [
        (
            format!("◐ {}", app.config.cover_mode.label()),
            HitAction::CoverMode,
            false,
        ),
        (
            format!("▦ {}", app.config.glyph_palette.display_name()),
            HitAction::GlyphMode,
            false,
        ),
        (
            format!("≋ {}", app.config.visualizer_mode.label()),
            HitAction::Visualizer,
            false,
        ),
        (lyrics_label.to_owned(), HitAction::MobileLyrics, false),
    ];
    draw_plain(frame, app, chips, &items);

    // Cover with its visualizer, as wide as fits (a cell is about twice as tall as wide).
    let width = cover.width.saturating_sub(2).min(cover.height * 2);
    let rect = Rect::new(
        cover.x + (cover.width - width) / 2,
        cover.y,
        width,
        cover.height,
    );
    let layout = cover_pane::layout_for(app, rect);
    cover_pane::draw_layout(frame, app, layout);

    if !lyrics_area.is_empty() {
        let inner = Rect::new(
            lyrics_area.x + 2,
            lyrics_area.y + 1,
            lyrics_area.width.saturating_sub(4),
            lyrics_area.height - 1,
        );
        super::zen_view::draw_karaoke_block(frame, app, inner, usize::from(inner.height));
    }

    // Title, then artist and album smaller.
    let (title, sub, badge) = match app.current_track() {
        Some(track) => (track.title.clone(), byline(track), track.quality_badge()),
        None => ("Ничего не играет".to_owned(), String::new(), String::new()),
    };
    let row = |n: u16| Rect::new(info.x + 2, info.y + n, info.width.saturating_sub(4), 1);
    centered(
        frame,
        row(0),
        &title,
        Style::new().fg(TEXT).add_modifier(Modifier::BOLD),
    );
    centered(frame, row(1), &sub, small(DIM));
    centered(frame, row(2), &badge, small(FAINT));

    draw_progress(frame, app, progress);

    draw_transport(frame, app, transport);

    let icons = ControlIcons::for_set(app.config.icon_set);
    let repeat = match app.config.repeat {
        RepeatMode::Off => format!("{} повтор", icons.repeat(RepeatMode::Off)),
        RepeatMode::All => format!("{} все", icons.repeat(RepeatMode::All)),
        RepeatMode::One => format!("{} трек", icons.repeat(RepeatMode::One)),
    };
    let volume = (app.config.volume.clamp(0.0, 1.0) * 100.0).round() as u32;
    let items = [
        (
            format!("{} микс", icons.shuffle(app.config.shuffle)),
            HitAction::Shuffle,
            app.config.shuffle,
        ),
        (
            repeat,
            HitAction::Repeat,
            app.config.repeat != RepeatMode::Off,
        ),
        (icons.volume(volume), HitAction::Volume, false),
        (
            icons.speed(app.config.playback_speed),
            HitAction::Speed,
            (app.config.playback_speed - 1.0).abs() > 0.001,
        ),
    ];
    draw_plain(frame, app, aux, &items);
}

#[derive(Clone, Copy)]
enum Icon {
    Play,
    Pause,
    Previous,
    Next,
    Close,
    Menu,
}

impl Icon {
    fn glyph(self) -> &'static str {
        match self {
            Self::Play => "▶",
            // Two 3/8-wide bars a cell apart: a clean pause sign.
            Self::Pause => "▍▍",
            Self::Previous => "|◀",
            Self::Next => "▶|",
            Self::Close => "▾",
            Self::Menu => "≡",
        }
    }
}

/// A framed button with an icon, centred in `rect`, at most `max_width` wide and 3 rows tall.
fn draw_icon(frame: &mut Frame, rect: Rect, icon: Icon, main: bool, max_width: u16) {
    let width = rect.width.min(max_width);
    let height = rect.height.min(3);
    let button = Rect::new(
        rect.x + (rect.width - width) / 2,
        rect.y + (rect.height - height) / 2,
        width,
        height,
    );
    let (text, border) = if main {
        (Style::new().fg(TEXT).add_modifier(Modifier::BOLD), TEXT)
    } else {
        (Style::new().fg(TEXT), FRAME)
    };
    draw_frame(frame, button, icon.glyph(), text, border);
}

fn draw_transport(frame: &mut Frame, app: &mut App, area: Rect) {
    let playing = app.snapshot.state == TransportState::Playing;
    let slots: [(Option<Icon>, &str, HitAction); 5] = [
        (None, "-10", HitAction::Back10),
        (Some(Icon::Previous), "", HitAction::MobilePrevious),
        (
            Some(if playing { Icon::Pause } else { Icon::Play }),
            "",
            HitAction::PlayPause,
        ),
        (Some(Icon::Next), "", HitAction::Next),
        (None, "+10", HitAction::Forward10),
    ];
    let width = area.width / 5;
    for (i, (icon, label, action)) in slots.into_iter().enumerate() {
        let i = i as u16;
        let w = if i == 4 {
            area.width - width * 4
        } else {
            width
        };
        let rect = Rect::new(area.x + width * i, area.y, w, area.height);
        match icon {
            Some(icon) => draw_icon(frame, rect, icon, action == HitAction::PlayPause, 9),
            None => {
                let width = rect.width.min(7);
                let height = rect.height.min(3);
                let button = Rect::new(
                    rect.x + (rect.width - width) / 2,
                    rect.y + (rect.height - height) / 2,
                    width,
                    height,
                );
                centered(frame, middle(button), label, Style::new().fg(DIM));
            }
        }
        add_hit(app, rect, action);
    }
}

fn draw_progress(frame: &mut Frame, app: &mut App, area: Rect) {
    let row = middle(area);
    let position = app.snapshot.position_ms;
    let duration = app.snapshot.duration_ms.filter(|&ms| ms > 0);
    let left = format!(" {} ", format_time_ms(app.shown_ms(position)));
    let right = format!(
        " {} ",
        duration.map_or_else(|| "–:––".to_owned(), |d| format_time_ms(app.shown_ms(d)))
    );
    let (lw, rw) = (cells(&left), cells(&right));
    let bar = Rect::new(row.x + lw, row.y, row.width.saturating_sub(lw + rw), 1);
    frame.render_widget(
        Paragraph::new(left).style(small(DIM)),
        Rect { width: lw, ..row },
    );
    frame.render_widget(
        Paragraph::new(right).style(small(DIM)),
        Rect::new(bar.right(), row.y, rw, 1),
    );
    let width = usize::from(bar.width);
    if width == 0 {
        return;
    }
    let knob =
        duration.map(|d| ((position.min(d) as u128 * (width - 1) as u128) / d as u128) as usize);
    let line = match knob {
        Some(knob) => Line::from(vec![
            Span::styled("━".repeat(knob), Style::new().fg(ACCENT)),
            Span::styled("●", Style::new().fg(TEXT)),
            Span::styled("─".repeat(width - knob - 1), Style::new().fg(FAINT)),
        ]),
        None => Line::from(Span::styled("─".repeat(width), Style::new().fg(FAINT))),
    };
    frame.render_widget(Paragraph::new(line), bar);
    add_hit(
        app,
        Rect {
            y: area.y,
            height: area.height,
            ..bar
        },
        HitAction::Progress,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::core::library::{LibraryEvent, ScanBatch, ScanUpdate, tests::TestLibrary};
    use crate::ui::input::handle_event;
    use crossterm::event::{
        Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn draw(terminal: &mut Terminal<TestBackend>, app: &mut App) -> String {
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
        handle_event(
            app,
            Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }),
        );
    }

    fn tap(app: &mut App, action: HitAction) {
        let rect = app.hitboxes.target(&action).unwrap().rect;
        let (x, y) = (rect.x + rect.width / 2, rect.y + rect.height / 2);
        mouse(app, MouseEventKind::Down(MouseButton::Left), x, y);
        mouse(app, MouseEventKind::Up(MouseButton::Left), x, y);
    }

    #[test]
    fn soundcloud_has_a_tab_and_finger_sized_rows() {
        let (mut app, _commands, _events) = App::for_test(AppConfig::default());
        app.mobile = true;
        for width in [40, 54] {
            app.switch_tab(SourceTab::Local);
            app.sc.tracks.clear();
            let mut terminal = Terminal::new(TestBackend::new(width, 48)).unwrap();
            let screen = draw(&mut terminal, &mut app);
            for tab in ["Музыка", "YouTube", "SoundCloud", "Радио", "≡ меню"] {
                assert!(screen.contains(tab), "{tab} at {width}");
            }
            tap(&mut app, HitAction::Tab(SourceTab::SoundCloud));
            assert!(draw(&mut terminal, &mut app).contains("вставь ссылку"));
            app.sc.tracks = (0..30)
                .map(|id| crate::core::soundcloud::ScTrack {
                    title: format!("Трек {id:02}"),
                    ..crate::core::soundcloud::ScTrack::sample(id)
                })
                .collect();
            let screen = draw(&mut terminal, &mut app);
            assert!(screen.contains("Трек 00") && screen.contains("Трек 05"));
            let list = app.hitboxes.target(&HitAction::MobileList).unwrap().rect;
            mouse(
                &mut app,
                MouseEventKind::Down(MouseButton::Left),
                list.x + 5,
                list.y + ITEM_ROWS + 1,
            );
            assert_eq!(app.sc.selected, 1);
        }
    }

    #[test]
    fn phone_layout_lists_tracks_with_a_mini_player_and_opens_the_full_player() {
        let fixture = TestLibrary::new();
        let tracks: Vec<_> = (0..12)
            .map(|i| {
                let mut track = fixture.track(&format!("t{i:02}.mp3"));
                track.title = format!("Песня {i:02}");
                track.artist = "Исполнитель".into();
                track.album = "Альбом".into();
                track
            })
            .collect();
        let (mut app, _commands, _events) = App::for_test(AppConfig::default());
        app.mobile = true;
        app.roots = vec![fixture.0.clone()];
        let (tx, rx) = crossbeam_channel::bounded(1);
        tx.send(LibraryEvent {
            generation: 0,
            update: ScanUpdate::Batch(ScanBatch {
                tracks,
                ..ScanBatch::default()
            }),
        })
        .unwrap();
        app.library_rx = rx;
        app.tick(0.0);

        let mut terminal = Terminal::new(TestBackend::new(54, 48)).unwrap();
        let screen = draw(&mut terminal, &mut app);
        println!("{screen}");
        assert!(screen.contains("Музыка") && screen.contains("YouTube"));
        assert!(screen.contains("Песня 00") && screen.contains("Исполнитель · Альбом"));
        assert!(screen.contains("Ничего не играет"));
        let buffer = terminal.backend().buffer();
        let small_cells = buffer
            .content()
            .iter()
            .filter(|cell| cell.modifier.contains(SMALL))
            .count();
        assert!(small_cells > 0, "artist and album are small text");

        // A swipe moves the list itself by whole items.
        let list = app.hitboxes.target(&HitAction::MobileList).unwrap().rect;
        mouse(&mut app, MouseEventKind::ScrollDown, list.x + 5, list.y + 1);
        assert_eq!(app.list_scroll, 1);
        let screen = draw(&mut terminal, &mut app);
        assert!(!screen.contains("Песня 00") && screen.contains("Песня 01"));
        // A tap on the second visible item picks the third track.
        mouse(
            &mut app,
            MouseEventKind::Down(MouseButton::Left),
            list.x + 5,
            list.y + ITEM_ROWS + 1,
        );
        assert_eq!(app.selected_idx, 2);

        draw(&mut terminal, &mut app);
        tap(&mut app, HitAction::MobileOpenPlayer);
        assert!(app.mobile_player);
        let screen = draw(&mut terminal, &mut app);
        println!("{screen}");
        assert!(screen.contains("сейчас играет") && screen.contains("повтор"));
        assert!(app.hitboxes.target(&HitAction::GlyphMode).is_some());
        assert!(app.hitboxes.target(&HitAction::Speed).is_some());
        tap(&mut app, HitAction::Repeat);
        assert_eq!(app.config.repeat, RepeatMode::All);

        // Dragging the speed shows its value in the middle of the screen, not by the finger.
        draw(&mut terminal, &mut app);
        let speed = app.hitboxes.target(&HitAction::Speed).unwrap().rect;
        let (x, y) = (speed.x + 2, speed.y + 1);
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x + 5, y);
        assert_eq!(app.config.playback_speed, 1.25);
        let screen = draw(&mut terminal, &mut app);
        let popup_row = screen
            .lines()
            .position(|line| line.contains("скорость"))
            .expect("speed popup");
        assert!(popup_row > 10 && popup_row < 38, "popup sits mid-screen");
        assert!(screen.contains("1.25x"));
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x + 5, y);
        assert!(!draw(&mut terminal, &mut app).contains("скорость"));

        handle_event(
            &mut app,
            Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        );
        assert!(!app.mobile_player, "Back closes the player");
    }
}

#[cfg(test)]
mod phone_pages {
    use super::*;
    use crate::config::AppConfig;
    use crate::ui::input::handle_event;
    use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn screen(terminal: &mut Terminal<TestBackend>, app: &mut App) -> String {
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join(
                "
",
            )
    }

    fn tap(app: &mut App, action: HitAction) {
        let rect = app.hitboxes.target(&action).expect("tap target").rect;
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            handle_event(
                app,
                Event::Mouse(MouseEvent {
                    kind,
                    column: rect.x + rect.width / 2,
                    row: rect.y + rect.height / 2,
                    modifiers: KeyModifiers::NONE,
                }),
            );
        }
    }

    #[test]
    fn menu_and_folder_browser_work_by_taps() {
        let dir = std::env::temp_dir().join(format!("phone-pages-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Альбомы").join("Рок")).unwrap();
        std::fs::create_dir_all(dir.join(".скрытая")).unwrap();
        let (mut app, _c, _e) = App::for_test(AppConfig::default());
        app.mobile = true;
        let mut terminal = Terminal::new(TestBackend::new(40, 60)).unwrap();
        screen(&mut terminal, &mut app);
        tap(&mut app, HitAction::YtmOpenSettings);
        let page = screen(&mut terminal, &mut app);
        println!("{page}");
        assert!(page.contains("Настройки") && page.contains("Выбрать папку"));
        assert!(!page.contains("[C]") && !page.contains("из браузера"));

        tap(&mut app, HitAction::Settings(SettingsAction::LibraryFolder));
        assert!(app.show_folder_picker);
        app.folder_go(dir.clone());
        let page = screen(&mut terminal, &mut app);
        println!("{page}");
        assert!(page.contains("Папка с музыкой") && page.contains("▸ Альбомы"));
        assert!(!page.contains("скрытая"));

        tap(&mut app, HitAction::FolderEnter(0));
        let page = screen(&mut terminal, &mut app);
        assert!(page.contains("▸ Рок"), "{page}");
        tap(&mut app, HitAction::FolderUp);
        screen(&mut terminal, &mut app);
        tap(&mut app, HitAction::FolderEnter(0));
        screen(&mut terminal, &mut app);
        tap(&mut app, HitAction::FolderChoose);
        assert!(!app.show_folder_picker && !app.show_settings);
        assert!(app.roots[0].ends_with("Альбомы"), "{:?}", app.roots);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn updates_are_switched_and_checked_from_the_phone_settings() {
        let (mut app, _c, _e) = App::for_test(AppConfig::default());
        app.mobile = true;
        app.update_status = "0.4.0, последняя".into();
        let mut terminal = Terminal::new(TestBackend::new(44, 90)).unwrap();
        tap_ready(&mut terminal, &mut app);
        let page = screen(&mut terminal, &mut app);
        assert!(page.contains("Автообновление") && page.contains("0.4.0, последняя"));

        tap(&mut app, HitAction::Settings(SettingsAction::AutoUpdate));
        assert!(!app.config.auto_update && app.platform_request.is_none());
        screen(&mut terminal, &mut app);
        tap(&mut app, HitAction::Settings(SettingsAction::AutoUpdate));
        assert!(app.config.auto_update);
        assert_eq!(app.platform_request.take(), Some("update-auto"));
        screen(&mut terminal, &mut app);
        tap(&mut app, HitAction::Settings(SettingsAction::CheckUpdate));
        assert_eq!(app.platform_request.take(), Some("update"));
    }

    fn tap_ready(terminal: &mut Terminal<TestBackend>, app: &mut App) {
        screen(terminal, app);
        tap(app, HitAction::YtmOpenSettings);
    }
}
