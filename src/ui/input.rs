use crate::app::local::LocalView;
use crate::app::{App, Knob, KnobDrag};
use crate::core::audio::speed::{self, SPEED_STEP};
use crate::core::types::{PlayerView, SourceTab};
use crate::core::ytm::model::BrowseTarget;
use crate::ui::hitboxes::HitAction;
use crate::ui::keymap::{command_key, is_quit_shortcut};
use crate::ui::settings::{self, SettingsAction};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Position;

pub fn handle_event(app: &mut App, evt: Event) {
    match evt {
        Event::Key(key) if key.kind != KeyEventKind::Release => handle_key(app, key),
        Event::Resize(..) => {
            app.hitboxes.invalidate();
            app.graphics.resize();
        }
        Event::Mouse(mouse) => handle_mouse(app, mouse),
        Event::Paste(text) => {
            if let Some(crate::app::ytm_account::Dialog::Edit(form)) = &mut app.ytm.account.dialog {
                if let Some(field) = form.field() {
                    field.insert(&text);
                }
            } else if app.show_folder_picker {
                app.folder_input.insert(&text);
            } else if app.search_focused && !app.has_modal() {
                app.search_field_mut().insert(&text);
                refresh_local_search(app);
            }
        }
        _ => {}
    }
}

fn refresh_local_search(app: &mut App) {
    if app.active_tab == SourceTab::Local {
        app.rebuild_library_view();
    }
}

fn handle_key(app: &mut App, key: KeyEvent) {
    if app.show_folder_picker {
        app.folder_input.handle_key(key);
    }

    if is_quit_shortcut(key) {
        app.should_quit = true;
        return;
    }

    if app.show_folder_picker {
        match command_key(key) {
            Some(KeyCode::Esc) => {
                app.close_folder_picker();
            }
            Some(KeyCode::Up) => {
                app.folder_preset_idx = app.folder_preset_idx.saturating_sub(1);
                if let Some((_, p)) = app.folder_presets.get(app.folder_preset_idx) {
                    app.folder_input.set(&p.to_string_lossy());
                }
            }
            Some(KeyCode::Down) => {
                if !app.folder_presets.is_empty() {
                    app.folder_preset_idx =
                        (app.folder_preset_idx + 1).min(app.folder_presets.len() - 1);
                    if let Some((_, p)) = app.folder_presets.get(app.folder_preset_idx) {
                        app.folder_input.set(&p.to_string_lossy());
                    }
                }
            }
            Some(KeyCode::Enter) => {
                let raw = app.folder_input.path_on_submit();
                let target = if !raw.is_empty() {
                    crate::config::expand_user_path(raw)
                } else if let Some((_, p)) = app.folder_presets.get(app.folder_preset_idx) {
                    p.clone()
                } else {
                    return;
                };
                app.set_library_folder(target);
            }
            _ => {}
        }
        return;
    }

    if app.ytm.account.dialog.is_some() {
        crate::ui::ytm_account::handle_key(app, key);
        app.hitboxes.invalidate();
        return;
    }

    if app.show_settings {
        if let Some(code) = command_key(key) {
            let action = match code {
                KeyCode::Esc | KeyCode::Char('o' | 'O' | 'q' | 'Q') => Some(SettingsAction::Close),
                KeyCode::Char('c' | 'C') => Some(SettingsAction::LibraryFolder),
                #[cfg(windows)]
                KeyCode::Char('m' | 'M') => Some(SettingsAction::OutputMode),
                KeyCode::Char('i' | 'I') => Some(SettingsAction::InstallHelper),
                KeyCode::Char('a' | 'A') => Some(SettingsAction::Icons),
                KeyCode::Char('t' | 'T') => Some(SettingsAction::SpeedPitch),
                KeyCode::Char('f' | 'F') => Some(SettingsAction::DownloadFormat),
                KeyCode::Char('l' | 'L') => Some(SettingsAction::InstallLame),
                KeyCode::Enter => Some(settings::focused(app)),
                _ => None,
            };
            if let Some(action) = action {
                settings::activate(app, action);
            } else {
                match code {
                    KeyCode::BackTab => settings::move_focus(app, -1, true),
                    KeyCode::Tab => settings::move_focus(
                        app,
                        if key.modifiers.contains(KeyModifiers::SHIFT) {
                            -1
                        } else {
                            1
                        },
                        true,
                    ),
                    KeyCode::Down | KeyCode::Char('j' | 'J') => settings::move_focus(app, 1, false),
                    KeyCode::Up | KeyCode::Char('k' | 'K') => settings::move_focus(app, -1, false),
                    _ => {}
                }
            }
        }
        return;
    }

    let code = command_key(key);
    if app.search_focused {
        if app.search_field_mut().handle_key(key) {
            refresh_local_search(app);
        }
        match code {
            Some(KeyCode::Esc) => app.search_focused = false,
            Some(KeyCode::Enter) => app.submit_search(),
            _ => {}
        }
        return;
    }

    let Some(code) = code else {
        return;
    };
    if app.show_help {
        if matches!(code, KeyCode::Esc | KeyCode::Char('?' | ',' | 'q' | 'Q')) {
            app.show_help = false;
            app.hitboxes.invalidate();
        }
        return;
    }

    if app.active_tab == SourceTab::Local && app.view_mode == PlayerView::Split {
        match code {
            KeyCode::F(n @ 1..=4) => {
                app.switch_local_view(LocalView::ALL[usize::from(n - 1)]);
                return;
            }
            KeyCode::F(5) => {
                app.play_local_folder();
                return;
            }
            _ => {}
        }
    }

    if app.active_tab == SourceTab::YouTube
        && app.view_mode == PlayerView::Split
        && let KeyCode::F(n @ 1..=4) = code
    {
        let sections = [
            BrowseTarget::Home,
            BrowseTarget::Explore,
            BrowseTarget::Library,
            BrowseTarget::Likes,
        ];
        app.ytm_section(sections[usize::from(n - 1)].clone());
        return;
    }

    if app.showing_ytm() && code == KeyCode::F(5) {
        app.open_ytm_collections();
        return;
    }

    if app.mobile {
        // Phone: Back (Esc) closes the full-screen player, Tab opens and closes it.
        match code {
            KeyCode::Esc if app.mobile_player => {
                app.mobile_player = false;
                app.hitboxes.invalidate();
                return;
            }
            KeyCode::Tab | KeyCode::Char('f' | 'F') => {
                app.mobile_player = !app.mobile_player;
                app.hitboxes.invalidate();
                return;
            }
            _ => {}
        }
    }

    match code {
        KeyCode::Char('q') | KeyCode::Char('Q') => app.should_quit = true,
        KeyCode::Char('?' | ',') => {
            app.show_help = true;
            app.hitboxes.invalidate();
        }
        KeyCode::Char('o') | KeyCode::Char('O') => app.open_settings(),
        KeyCode::Char('/' | '.') => {
            app.show_split();
            app.search_focused = true;
        }
        KeyCode::Esc => {
            if app.view_mode != PlayerView::Split {
                app.show_split();
            } else if !app.search_field().as_str().is_empty() {
                app.search_field_mut().clear();
                refresh_local_search(app);
            }
        }
        KeyCode::Tab | KeyCode::Char('f') | KeyCode::Char('F') => app.cycle_player_view(),
        KeyCode::Char(' ') => app.toggle_pause(),
        KeyCode::Enter => {
            if app.view_mode == PlayerView::Split {
                app.play_current_tab_selection();
            }
        }
        KeyCode::Backspace => {
            if app.view_mode == PlayerView::Split {
                match app.active_tab {
                    SourceTab::Local => app.go_up_local(),
                    SourceTab::YouTube => app.ytm_back(),
                    SourceTab::SoundCloud | SourceTab::Radio => {}
                }
            }
        }
        KeyCode::Down | KeyCode::Char('j' | 'J') => {
            if app.view_mode != PlayerView::Split {
                app.scroll_lyrics(1);
            } else {
                app.move_active_list(1);
            }
        }
        KeyCode::Up | KeyCode::Char('k' | 'K') => {
            if app.view_mode != PlayerView::Split {
                app.scroll_lyrics(-1);
            } else {
                app.move_active_list(-1);
            }
        }
        KeyCode::PageDown => app.move_active_list(15),
        KeyCode::PageUp => app.move_active_list(-15),
        KeyCode::Home => {
            app.hitboxes.invalidate();
            match app.active_tab {
                SourceTab::Local => app.selected_idx = 0,
                SourceTab::YouTube => app.ytm_move_card(app.ytm.current.shelf, isize::MIN),
                SourceTab::SoundCloud => app.sc.selected = 0,
                SourceTab::Radio => app.radio_selected = 0,
            }
        }
        KeyCode::End => {
            app.hitboxes.invalidate();
            match app.active_tab {
                SourceTab::Local if !app.local_rows.is_empty() => {
                    app.selected_idx = app.local_rows.len() - 1;
                }
                SourceTab::YouTube => app.ytm_move_card(app.ytm.current.shelf, isize::MAX),
                SourceTab::SoundCloud => app.sc_select_last(),
                SourceTab::Radio if !app.radio_stations.is_empty() => {
                    app.radio_selected = app.radio_stations.len() - 1;
                }
                _ => {}
            }
        }
        KeyCode::Right => {
            if key.modifiers.contains(KeyModifiers::SHIFT) {
                app.next_track();
            } else if app.active_tab == SourceTab::YouTube && app.view_mode == PlayerView::Split {
                app.ytm_move_grid(1, 0);
            } else if sc_cards(app) {
                app.sc_move(1);
            } else {
                app.seek_relative_ms(10_000);
            }
        }
        KeyCode::Left => {
            if key.modifiers.contains(KeyModifiers::SHIFT) {
                app.prev_track();
            } else if app.active_tab == SourceTab::YouTube && app.view_mode == PlayerView::Split {
                app.ytm_move_grid(-1, 0);
            } else if sc_cards(app) {
                app.sc_move(-1);
            } else {
                app.seek_relative_ms(-10_000);
            }
        }
        KeyCode::Char('n') | KeyCode::Char('N') => app.next_track(),
        KeyCode::Char('p') | KeyCode::Char('P') => app.prev_track(),
        KeyCode::Char('+' | '=' | ']' | '}') => app.adjust_volume(0.05),
        KeyCode::Char('-' | '[' | '{') => app.adjust_volume(-0.05),
        KeyCode::Char('x') => app.adjust_speed(-SPEED_STEP),
        KeyCode::Char('c') => app.adjust_speed(SPEED_STEP),
        KeyCode::Char('X' | 'C') => app.set_speed(1.0),
        KeyCode::Char('u' | 'U') => app.refresh_local_library(),
        KeyCode::Char('z') | KeyCode::Char('Z') => app.toggle_shuffle(),
        KeyCode::Char('r') | KeyCode::Char('R') => app.cycle_repeat(),
        KeyCode::Char('v') | KeyCode::Char('V') => app.cycle_cover_mode(),
        KeyCode::Char('g') | KeyCode::Char('G') => app.cycle_glyph_palette(),
        KeyCode::Char('h' | 'H') => app.toggle_zen_hands(),
        KeyCode::Char('e') | KeyCode::Char('E') => app.cycle_visualizer_mode(),
        KeyCode::Char('m' | 'M')
            if app.active_tab == SourceTab::YouTube && app.view_mode == PlayerView::Split =>
        {
            app.ytm_start_mix()
        }
        KeyCode::Char('d') | KeyCode::Char('D') => app.download_selected_yt(),
        KeyCode::Char('l' | 'L')
            if matches!(app.active_tab, SourceTab::YouTube | SourceTab::SoundCloud)
                && app.view_mode == PlayerView::Split =>
        {
            app.toggle_stream_view()
        }
        KeyCode::Char('i') | KeyCode::Char('I') => {
            if app.active_tab == SourceTab::YouTube && !app.ytm.capabilities.helper {
                app.install_yt_dlp();
            }
        }
        KeyCode::Char('b') | KeyCode::Char('B') => app.toggle_favorite_radio(),
        KeyCode::Char('s') => app.cycle_sort(false),
        KeyCode::Char('S') => app.cycle_sort(true),
        KeyCode::Char('1') => app.switch_tab(SourceTab::Local),
        KeyCode::Char('2') => app.switch_tab(SourceTab::YouTube),
        KeyCode::Char('3') => app.switch_tab(SourceTab::SoundCloud),
        KeyCode::Char('4') => app.switch_tab(SourceTab::Radio),
        _ => {}
    }
}

/// SoundCloud cards on screen: ← / → walk them instead of seeking.
fn sc_cards(app: &App) -> bool {
    app.active_tab == SourceTab::SoundCloud
        && app.view_mode == PlayerView::Split
        && app.config.stream_view == crate::core::types::StreamView::Covers
        && !app.sc.tracks.is_empty()
}

/// Volume change per cell of a sideways drag on the volume knob.
pub const VOLUME_DRAG_STEP: f32 = 0.02;

/// A held knob follows the pointer wherever it goes, until the button is released.
fn drag_knob(app: &mut App, mouse: MouseEvent) -> bool {
    let Some(mut drag) = app.knob_drag else {
        return false;
    };
    match mouse.kind {
        MouseEventKind::Drag(MouseButton::Left) => {
            let dx = i32::from(mouse.column) - i32::from(drag.col);
            drag.moved |= dx != 0;
            app.knob_drag = Some(drag);
            match drag.knob {
                Knob::Speed => {
                    let next = speed::clamp_speed(drag.start + dx as f32 * SPEED_STEP);
                    if next != app.config.playback_speed {
                        app.set_speed(next);
                    }
                }
                Knob::Volume => {
                    let next = (drag.start + dx as f32 * VOLUME_DRAG_STEP).clamp(0.0, 1.0);
                    if (next - app.config.volume).abs() > 0.001 {
                        app.adjust_volume(next - app.config.volume);
                    }
                }
            }
        }
        MouseEventKind::Up(MouseButton::Left) => {
            app.knob_drag = None;
            // A plain click (tap) on the speed resets it, as before.
            if !drag.moved && drag.knob == Knob::Speed {
                app.set_speed(1.0);
            }
        }
        MouseEventKind::Moved => return false,
        _ => {
            app.knob_drag = None;
            return false;
        }
    }
    app.hitboxes.invalidate();
    true
}

fn grab_knob(app: &mut App, knob: Knob, point: Position) {
    let start = match knob {
        Knob::Speed => app.config.playback_speed,
        Knob::Volume => app.config.volume,
    };
    app.knob_drag = Some(KnobDrag {
        knob,
        col: point.x,
        row: point.y,
        start,
        moved: false,
    });
}

fn handle_mouse(app: &mut App, mouse: MouseEvent) {
    if drag_knob(app, mouse) {
        return;
    }
    let point = Position::new(mouse.column, mouse.row);
    let modal = app.has_modal();
    app.hitboxes.point_at(point);
    if !app.hitboxes.is_current(point, modal) {
        return;
    }

    let scroll = match mouse.kind {
        MouseEventKind::ScrollUp => -1,
        MouseEventKind::ScrollDown => 1,
        _ => 0,
    };
    let target = app.hitboxes.hit(point, modal).cloned();
    if modal && scroll != 0 {
        if app.show_folder_picker && app.mobile {
            app.folder_scroll_by(scroll);
            return;
        }
        if app.ytm.account.dialog.is_some() {
            crate::ui::ytm_account::scroll(app, scroll);
            app.hitboxes.invalidate();
            return;
        }
        if let Some(target) = target
            && matches!(
                target.action,
                HitAction::SettingsViewport | HitAction::Settings(_)
            )
            && target.action != HitAction::Settings(SettingsAction::Close)
        {
            settings::scroll(app, scroll * 3);
        } else {
            app.hitboxes.invalidate();
        }
        return;
    }

    if !modal && mouse.kind == MouseEventKind::Down(MouseButton::Left) {
        app.search_focused = false;
    }
    let Some(target) = target else { return };
    if scroll != 0 {
        match target.action {
            HitAction::Volume => app.adjust_volume(-0.05 * scroll as f32),
            HitAction::Speed => app.adjust_speed(-SPEED_STEP * scroll as f32),
            HitAction::TrackList => app.move_active_list(scroll * 3),
            HitAction::MobileList => app.scroll_mobile_list(scroll),
            HitAction::YtmCard(..) => app.ytm_move_grid(0, scroll),
            HitAction::ScCard(..) => app.sc_move_rows(scroll),
            _ => {}
        }
        app.hitboxes.invalidate();
    } else if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
        match target.action {
            HitAction::Settings(action) => settings::activate(app, action),
            HitAction::Back10 => app.seek_relative_ms(-10_000),
            HitAction::Previous => app.prev_track(),
            HitAction::PlayPause => app.toggle_pause(),
            HitAction::Next => app.next_track(),
            HitAction::Forward10 => app.seek_relative_ms(10_000),
            HitAction::Shuffle => app.toggle_shuffle(),
            HitAction::Repeat => app.cycle_repeat(),
            HitAction::CoverMode => app.cycle_cover_mode(),
            HitAction::GlyphMode => app.cycle_glyph_palette(),
            HitAction::ToggleZenHands => app.toggle_zen_hands(),
            HitAction::Visualizer => app.cycle_visualizer_mode(),
            HitAction::PlayerView => app.cycle_player_view(),
            HitAction::Progress => {
                if let Some(duration) = app.snapshot.duration_ms {
                    let relative =
                        f64::from(point.x - target.rect.x) / f64::from(target.rect.width);
                    app.seek_to_ms((duration as f64 * relative) as u64);
                }
            }
            HitAction::Tab(tab) => app.switch_tab(tab),
            HitAction::LocalTab(view) => app.switch_local_view(view),
            HitAction::LocalBreadcrumb(depth) => app.go_to_local_depth(depth),
            HitAction::PlayFolder => app.play_local_folder(),
            HitAction::Search => app.search_focused = true,
            HitAction::YtmWave => app.ytm_play_wave(),
            HitAction::YtmCollections => app.open_ytm_collections(),
            HitAction::YtmOpenSettings => app.open_settings(),
            HitAction::YtmCollectionAction(action) => {
                crate::ui::ytm_account::click_collection(app, action)
            }
            HitAction::YtmDialogField(index) => crate::ui::ytm_account::click_field(app, index),
            HitAction::YtmDialogSubmit => app.submit_ytm_dialog(),
            HitAction::YtmDialogCancel => app.cancel_ytm_dialog(),
            HitAction::YtmBack => app.ytm_back(),
            HitAction::YtmCard(shelf, card) => {
                app.ytm_focus_card(shelf, card);
                app.ytm_activate();
            }
            HitAction::ScCard(index) => {
                app.sc.selected = index;
                app.sc_play_selected();
            }
            HitAction::StreamView => app.toggle_stream_view(),
            HitAction::YtmMood(index) => app.ytm_mood(index),
            HitAction::YtmMoodScroll(delta) => {
                app.ytm.current.mood_scroll = app
                    .ytm
                    .current
                    .mood_scroll
                    .saturating_add_signed(delta)
                    .min(app.ytm.moods().len().saturating_sub(1));
                app.hitboxes.invalidate();
            }
            HitAction::Sort => app.cycle_sort(false),
            HitAction::Speed => grab_knob(app, Knob::Speed, point),
            HitAction::TrackList => app.click_active_list_row(usize::from(point.y - target.rect.y)),
            HitAction::Volume if app.showing_ytm() => {
                let fraction = f32::from(point.x - target.rect.x)
                    / f32::from(target.rect.width.saturating_sub(1).max(1));
                app.adjust_volume(fraction - app.config.volume);
                grab_knob(app, Knob::Volume, point);
            }
            HitAction::Volume => grab_knob(app, Knob::Volume, point),
            HitAction::SettingsViewport => {}
            HitAction::MobileList => {
                let item = (point.y - target.rect.y) / crate::ui::mobile_view::ITEM_ROWS;
                app.click_active_list_row(usize::from(item));
            }
            HitAction::MobilePrevious => app.tap_previous(),
            HitAction::MobileOpenPlayer => {
                app.mobile_player = true;
                app.search_focused = false;
            }
            HitAction::MobileClosePlayer => app.mobile_player = false,
            HitAction::MobileLyrics => app.mobile_lyrics = !app.mobile_lyrics,
            HitAction::MobileDownload => app.download_selected_yt(),
            HitAction::FolderClose => app.close_folder_picker(),
            HitAction::FolderUp => app.folder_up(),
            HitAction::FolderChoose => {
                let path = app.folder_browse_path();
                app.set_library_folder(path);
            }
            HitAction::FolderPlace(index) => {
                if let Some((_, path)) = app.folder_places().into_iter().nth(index) {
                    app.folder_go(path);
                }
            }
            HitAction::FolderEnter(index) => app.folder_enter(index),
            HitAction::FolderList => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::core::types::VisualizerMode;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn press(app: &mut App, code: KeyCode) {
        handle_event(app, Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    fn click(app: &mut App, action: HitAction) {
        let rect = app.hitboxes.target(&action).unwrap().rect;
        handle_event(
            app,
            Event::Mouse(MouseEvent {
                column: rect.x,
                row: rect.y,
                kind: MouseEventKind::Down(MouseButton::Left),
                modifiers: KeyModifiers::NONE,
            }),
        );
    }

    #[test]
    fn source_switch_restores_the_youtube_browser_or_player_view() {
        let (mut app, _, _) = App::for_test(AppConfig::default());
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.view_mode, PlayerView::CoverLyrics);

        press(&mut app, KeyCode::Char('2'));
        assert!(app.showing_ytm());
        press(&mut app, KeyCode::Tab);
        assert!(!app.showing_ytm());
        assert_eq!(app.view_mode, PlayerView::Split);

        press(&mut app, KeyCode::Char('1'));
        assert_eq!(app.view_mode, PlayerView::CoverLyrics);
        press(&mut app, KeyCode::Char('2'));
        assert!(!app.showing_ytm());
        assert_eq!(app.view_mode, PlayerView::Split);

        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Char('3'));
        assert_eq!(app.view_mode, PlayerView::Split);
        press(&mut app, KeyCode::Char('2'));
        assert_eq!(app.view_mode, PlayerView::CoverLyrics);

        press(&mut app, KeyCode::Char('2'));
        assert!(app.showing_ytm());
        assert_eq!(app.view_mode, PlayerView::Split);
    }

    #[test]
    fn tab_f_russian_f_and_click_follow_the_same_view_cycle() {
        let (mut app, _commands, _events) = App::for_test(AppConfig::default());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let moves = [
            (KeyCode::Tab, PlayerView::CoverLyrics),
            (KeyCode::Char('f'), PlayerView::SideLyrics),
            (KeyCode::Char('А'), PlayerView::CoverOnly),
            (KeyCode::Char('F'), PlayerView::Split),
        ];
        for (code, expected) in moves {
            press(&mut app, code);
            assert_eq!(app.view_mode, expected);
        }
        for (_, expected) in moves {
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
            click(&mut app, HitAction::PlayerView);
            assert_eq!(app.view_mode, expected);
        }
    }

    #[test]
    fn e_and_button_share_visualizer_cycle_and_l_has_no_action() {
        let mut config = AppConfig::default();
        config.visualizer_mode = VisualizerMode::Perimeter;
        let (mut app, _commands, _events) = App::for_test(config);
        press(&mut app, KeyCode::Char('E'));
        assert_eq!(app.config.visualizer_mode, VisualizerMode::Bars);
        press(&mut app, KeyCode::Char('У'));
        assert_eq!(app.config.visualizer_mode, VisualizerMode::Scope);
        for expected in [
            VisualizerMode::Vectorscope,
            VisualizerMode::RingWave,
            VisualizerMode::Off,
        ] {
            press(&mut app, KeyCode::Char('e'));
            assert_eq!(app.config.visualizer_mode, expected);
        }
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        click(&mut app, HitAction::Visualizer);
        assert_eq!(app.config.visualizer_mode, VisualizerMode::Perimeter);

        for view in [
            PlayerView::Split,
            PlayerView::CoverLyrics,
            PlayerView::SideLyrics,
            PlayerView::CoverOnly,
        ] {
            app.view_mode = view;
            let config = app.config.clone();
            for unused in ['l', 'L', 'д', 'Д'] {
                press(&mut app, KeyCode::Char(unused));
                assert_eq!(app.view_mode, view);
                assert_eq!(app.config, config);
                assert!(!app.show_help && !app.show_settings && !app.search_focused);
            }
        }
    }

    fn release(app: &mut App, action: HitAction) {
        let rect = app.hitboxes.target(&action).unwrap().rect;
        handle_event(
            app,
            Event::Mouse(MouseEvent {
                column: rect.x,
                row: rect.y,
                kind: MouseEventKind::Up(MouseButton::Left),
                modifiers: KeyModifiers::NONE,
            }),
        );
    }

    fn mouse_at(app: &mut App, column: u16, row: u16, kind: MouseEventKind) {
        handle_event(
            app,
            Event::Mouse(MouseEvent {
                column,
                row,
                kind,
                modifiers: KeyModifiers::NONE,
            }),
        );
    }

    #[test]
    fn speed_and_volume_turn_by_dragging_sideways() {
        let (mut app, _commands, _events) = App::for_test(AppConfig::default());
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut draw = |app: &mut App| {
            terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        draw(&mut app);
        let rect = app.hitboxes.target(&HitAction::Speed).unwrap().rect;
        let (x, y) = (rect.x + 2, rect.y);
        mouse_at(&mut app, x, y, MouseEventKind::Down(MouseButton::Left));
        assert_eq!(
            app.config.playback_speed, 1.0,
            "pressing alone changes nothing"
        );
        // Five cells right: +5 steps. The pointer may leave the knob while held.
        mouse_at(
            &mut app,
            x + 5,
            y + 3,
            MouseEventKind::Drag(MouseButton::Left),
        );
        assert_eq!(app.config.playback_speed, 1.25);
        let screen = draw(&mut app);
        assert!(
            screen.contains("2.0x") && screen.contains("1.25x"),
            "the strip is shown"
        );
        mouse_at(
            &mut app,
            x.saturating_sub(40),
            y,
            MouseEventKind::Drag(MouseButton::Left),
        );
        assert_eq!(app.config.playback_speed, speed::MIN_SPEED);
        mouse_at(&mut app, x - 2, y, MouseEventKind::Drag(MouseButton::Left));
        mouse_at(&mut app, x - 2, y, MouseEventKind::Up(MouseButton::Left));
        assert!(app.knob_drag.is_none());
        assert_eq!(
            app.config.playback_speed, 0.9,
            "a drag does not reset on release"
        );
        assert!(!draw(&mut app).contains("2.0x"), "the strip goes away");

        let start = app.config.volume;
        let rect = app.hitboxes.target(&HitAction::Volume).unwrap().rect;
        mouse_at(
            &mut app,
            rect.x,
            rect.y,
            MouseEventKind::Down(MouseButton::Left),
        );
        mouse_at(
            &mut app,
            rect.x.saturating_sub(5),
            rect.y,
            MouseEventKind::Drag(MouseButton::Left),
        );
        mouse_at(
            &mut app,
            rect.x.saturating_sub(5),
            rect.y,
            MouseEventKind::Up(MouseButton::Left),
        );
        assert!((app.config.volume - (start - 0.1).max(0.0)).abs() < 0.001);
    }

    fn scroll(app: &mut App, action: HitAction, kind: MouseEventKind) {
        let rect = app.hitboxes.target(&action).unwrap().rect;
        handle_event(
            app,
            Event::Mouse(MouseEvent {
                column: rect.x,
                row: rect.y,
                kind,
                modifiers: KeyModifiers::NONE,
            }),
        );
    }

    #[test]
    fn speed_knob_works_like_volume_with_wheel_keys_and_reset() {
        use crate::core::audio::speed;
        let (mut app, _commands, _events) = App::for_test(AppConfig::default());
        assert_eq!(app.config.playback_speed, 1.0);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("» 1.00x"));

        scroll(&mut app, HitAction::Speed, MouseEventKind::ScrollUp);
        assert_eq!(app.config.playback_speed, 1.05);
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        for _ in 0..3 {
            scroll(&mut app, HitAction::Speed, MouseEventKind::ScrollDown);
            terminal
                .draw(|frame| crate::ui::draw(frame, &mut app))
                .unwrap();
        }
        assert_eq!(app.config.playback_speed, 0.9);
        // The wheel over anything else (here: the volume) leaves the speed alone.
        scroll(&mut app, HitAction::Volume, MouseEventKind::ScrollUp);
        assert_eq!(app.config.playback_speed, 0.9);
        assert_eq!(speed::speed(), 0.9);

        press(&mut app, KeyCode::Char('ч')); // x on the Russian layout
        assert_eq!(app.config.playback_speed, 0.85);
        press(&mut app, KeyCode::Char('c'));
        press(&mut app, KeyCode::Char('c'));
        assert_eq!(app.config.playback_speed, 0.95);
        for _ in 0..40 {
            press(&mut app, KeyCode::Char('x'));
        }
        assert_eq!(app.config.playback_speed, speed::MIN_SPEED);
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        click(&mut app, HitAction::Speed);
        release(&mut app, HitAction::Speed);
        assert_eq!(app.config.playback_speed, 1.0);
        press(&mut app, KeyCode::Char('c'));
        handle_event(
            &mut app,
            Event::Key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::SHIFT)),
        );
        assert_eq!(app.config.playback_speed, 1.0);

        assert!(app.config.speed_changes_pitch && speed::change_pitch());
        press(&mut app, KeyCode::Char('o'));
        press(&mut app, KeyCode::Char('t'));
        assert!(!app.config.speed_changes_pitch && !speed::change_pitch());
        press(&mut app, KeyCode::Char('t'));
        assert!(app.config.speed_changes_pitch);

        // Download format: opus by default, F switches to mp3 and back.
        assert!(!app.config.download_mp3);
        press(&mut app, KeyCode::Char('f'));
        assert!(app.config.download_mp3);
        press(&mut app, KeyCode::Char('F'));
        assert!(!app.config.download_mp3);
    }

    #[test]
    fn clocks_show_listening_time_at_the_current_speed() {
        let (mut app, _commands, _events) = App::for_test(AppConfig::default());
        app.snapshot.position_ms = 60_000;
        app.snapshot.duration_ms = Some(180_000);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut screen = |app: &mut App| -> String {
            terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect()
        };
        let normal = screen(&mut app);
        assert!(normal.contains("1:00") && normal.contains("3:00"));

        app.set_speed(0.75); // 3:00 of track lasts 4:00
        let slowed = screen(&mut app);
        assert!(
            slowed.contains("1:20") && slowed.contains("4:00"),
            "{slowed}"
        );

        app.set_speed(1.5);
        let fast = screen(&mut app);
        assert!(fast.contains("0:40") && fast.contains("2:00"));

        for view in [PlayerView::CoverLyrics, PlayerView::SideLyrics] {
            app.view_mode = view;
            let zen = screen(&mut app);
            assert!(zen.contains("0:40 / 2:00"), "{view:?}");
        }
    }

    #[test]
    fn escape_closes_the_top_layer_and_returns_each_zen_view_directly_to_split() {
        let (mut app, _commands, _events) = App::for_test(AppConfig::default());
        for view in [
            PlayerView::CoverLyrics,
            PlayerView::SideLyrics,
            PlayerView::CoverOnly,
        ] {
            app.view_mode = view;
            app.show_settings = true;
            app.show_folder_picker = true;
            press(&mut app, KeyCode::Esc);
            assert!(!app.show_folder_picker && app.show_settings);
            assert_eq!(app.view_mode, view);
            press(&mut app, KeyCode::Esc);
            assert!(!app.show_settings);
            assert_eq!(app.view_mode, view);
            press(&mut app, KeyCode::Esc);
            assert_eq!(app.view_mode, PlayerView::Split);
        }
        app.search_focused = true;
        press(&mut app, KeyCode::Esc);
        assert!(!app.search_focused);
    }
}

#[cfg(test)]
mod local_tests {
    use super::*;
    use crate::app::local::{EntryStatus, LocalLocation};
    use crate::config::AppConfig;
    use crate::core::library::{
        LibraryEvent, ScanBatch, ScanUpdate, stable_track_id, tests::TestLibrary,
    };
    use crate::core::types::{AudioCommand, AudioEvent, SortDir, SortField, TrackSource};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::fs;

    fn press(app: &mut App, key: KeyCode) {
        handle_event(app, Event::Key(KeyEvent::new(key, KeyModifiers::NONE)));
    }

    fn click(app: &mut App, action: HitAction, offset: usize) {
        let rect = app.hitboxes.target(&action).unwrap().rect;
        assert!(offset < rect.height as usize);
        handle_event(
            app,
            Event::Mouse(MouseEvent {
                column: rect.right() - 1,
                row: rect.y + offset as u16,
                kind: MouseEventKind::Down(MouseButton::Left),
                modifiers: KeyModifiers::NONE,
            }),
        );
    }

    fn batch(app: &mut App, batch: ScanBatch) {
        let (tx, rx) = crossbeam_channel::bounded(1);
        tx.send(LibraryEvent {
            generation: 0,
            update: ScanUpdate::Batch(batch),
        })
        .unwrap();
        app.library_rx = rx;
        app.tick(0.0);
    }

    #[test]
    fn folders_support_six_levels_parent_actions_breadcrumbs_and_recursive_play() {
        let fixture = TestLibrary::new();
        let music = fixture.0.join("Музыка");
        let deep = "Музыка/01 длинное имя/02 очень длинное имя/03 уровень/04 уровень/05 уровень/06 уровень";
        let last = fixture.track(&format!("{deep}/last.mp3"));
        let top = fixture.track("Музыка/z.mp3");
        let pending = fixture.track("Музыка/00 появляется перед выбранной папкой/other.mp3");
        let mut config = AppConfig::default();
        config.shuffle = true;
        config.sort_field = SortField::Title;
        config.sort_dir = SortDir::Desc;
        let (mut app, audio, _) = App::for_test(config);
        app.roots = vec![music.clone()];
        batch(
            &mut app,
            ScanBatch {
                tracks: vec![top.clone(), last.clone()],
                ..ScanBatch::default()
            },
        );
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        for view in LocalView::ALL {
            assert!(app.hitboxes.target(&HitAction::LocalTab(view)).is_some());
        }
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("F1 все треки"));
        assert!(screen.contains("F4 плейлисты"));
        click(&mut app, HitAction::LocalTab(LocalView::Folders), 0);
        assert_eq!(app.visible_ids, [top.id]);
        let first = app.local_rows[app.selected_idx].key.clone();
        let old_index = app.selected_idx;
        batch(
            &mut app,
            ScanBatch {
                tracks: vec![pending.clone()],
                ..ScanBatch::default()
            },
        );
        assert!(app.selected_idx > old_index);
        assert_eq!(app.local_rows[app.selected_idx].key, first);

        let mut current = music.clone();
        for name in deep.split('/').skip(1) {
            press(&mut app, KeyCode::Enter);
            current.push(name);
            assert_eq!(
                app.local.location(),
                Some(&LocalLocation::Folder(current.clone()))
            );
        }
        assert_eq!(app.local.depth(), 6);
        assert_eq!(app.visible_ids, [last.id]);
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        click(&mut app, HitAction::TrackList, 1);
        let AudioCommand::Open { playable, .. } = audio.try_recv().unwrap() else {
            panic!("track not opened")
        };
        assert_eq!(playable.track_id, last.id);

        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Enter); // ..
        assert_eq!(app.local.depth(), 5);
        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.local.depth(), 4);
        // Jump from the fourth subfolder to the first folder playlist.
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        click(&mut app, HitAction::LocalBreadcrumb(1), 0);
        assert_eq!(app.local.depth(), 1);
        assert_eq!(
            app.local.location(),
            Some(&LocalLocation::Folder(
                music.join(deep.split('/').nth(1).unwrap())
            ))
        );
        assert!(app.visible_ids.is_empty());
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        click(&mut app, HitAction::PlayFolder, 0);
        assert_eq!(app.queue.track_ids(), [last.id]);
        assert_eq!(app.queue.position(), Some(0));
        let AudioCommand::Open { playable, .. } = audio.try_recv().unwrap() else {
            panic!("folder not opened")
        };
        assert_eq!(playable.track_id, last.id);
        press(&mut app, KeyCode::F(5));
        assert_eq!(app.queue.track_ids(), [last.id]);
    }

    #[test]
    fn local_search_is_per_view_and_cyrillic_commands_preserve_raw_input() {
        let fixture = TestLibrary::new();
        let mut track = fixture.track("Артист - Весна.mp3");
        track.album = "Сборник".into();
        let (mut app, _, _) = App::for_test(AppConfig::default());
        app.roots = vec![fixture.0.clone()];
        batch(
            &mut app,
            ScanBatch {
                tracks: vec![track.clone()],
                ..ScanBatch::default()
            },
        );
        press(&mut app, KeyCode::Char('ю'));
        handle_event(&mut app, Event::Paste("Весна".into()));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.visible_ids, [track.id]);
        assert_eq!(app.search_field().as_str(), "Весна");

        press(&mut app, KeyCode::F(2));
        press(&mut app, KeyCode::Char('.'));
        handle_event(&mut app, Event::Paste("Сборник".into()));
        press(&mut app, KeyCode::Enter);
        assert!(matches!(
            app.local.location(),
            Some(LocalLocation::Album(_))
        ));
        assert_eq!(app.visible_ids, [track.id]);
        assert!(app.search_field().as_str().is_empty());
        press(&mut app, KeyCode::F(1));
        assert_eq!(app.search_field().as_str(), "Весна");
        press(&mut app, KeyCode::F(2));
        assert_eq!(app.search_field().as_str(), "Сборник");
    }

    #[test]
    fn artist_view_opens_only_matching_album_tracks_and_keeps_loose_tracks() {
        let fixture = TestLibrary::new();
        let mut a = fixture.track("album/a.mp3");
        a.album = "Сборник".into();
        a.artist = "Анна".into();
        a.album_artist = Some("Разные артисты".into());
        let mut b = fixture.track("album/b.mp3");
        b.album.clone_from(&a.album);
        b.artist = "Борис".into();
        b.album_artist.clone_from(&a.album_artist);
        let mut loose = fixture.track("solo.mp3");
        loose.artist.clone_from(&a.artist);
        let (mut app, _, _) = App::for_test(AppConfig::default());
        app.roots = vec![fixture.0.clone()];
        batch(
            &mut app,
            ScanBatch {
                tracks: vec![a.clone(), b.clone(), loose.clone()],
                ..ScanBatch::default()
            },
        );
        press(&mut app, KeyCode::F(3));
        assert!(app.visible_ids.is_empty());
        assert_eq!(app.local_rows[app.selected_idx].label, a.artist);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.visible_ids, [loose.id]);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.visible_ids, [a.id]);

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        click(&mut app, HitAction::LocalBreadcrumb(0), 0);
        press(&mut app, KeyCode::End);
        assert_eq!(app.local_rows[app.selected_idx].label, "Разные артисты");
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.visible_ids, [a.id, b.id]);
    }

    #[test]
    fn imported_playlist_is_read_only_and_editing_hotkeys_have_no_effect() {
        let fixture = TestLibrary::new();
        let one = fixture.file("music/один.mp3", b"");
        let two = fixture.file("music/два.mp3", b"");
        let imported = fixture.file("music/list.m3u8",
            "\u{feff}#EXTM3U\r\n#EXTINF:-1,Один\r\nодин.mp3\r\nнет.mp3\r\nhttps://host.invalid/song.mp3\r\nвложенный.m3u\r\n#EXTINF:-1,Повтор\r\nодин.mp3\r\nдва.mp3\r\n".as_bytes());
        let original = fs::read(&imported).unwrap();
        let json = fixture.0.join("playlists.json");
        let (mut app, audio, events) = App::for_test(AppConfig::default());
        app.roots = vec![fixture.0.join("music")];
        batch(
            &mut app,
            ScanBatch {
                playlists: vec![imported.clone()],
                ..ScanBatch::default()
            },
        );
        press(&mut app, KeyCode::F(4));
        press(&mut app, KeyCode::Enter);
        assert!(matches!(
            app.local.location(),
            Some(LocalLocation::Imported(_))
        ));
        assert_eq!(app.local_rows[1].label, "Один");
        assert_eq!(app.local_rows[2].status, Some(EntryStatus::Missing));
        assert_eq!(app.local_rows[3].status, Some(EntryStatus::Unsupported));
        assert_eq!(app.local_rows[4].status, Some(EntryStatus::Unsupported));
        let (one_id, two_id) = (stable_track_id(&one), stable_track_id(&two));
        assert_eq!(app.visible_ids, [one_id, one_id, two_id]);
        app.selected_idx = 2;
        press(&mut app, KeyCode::Enter);
        assert!(audio.try_recv().is_err());

        let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let screen = buffer
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(screen.contains("Нет файла"));
        assert!(screen.contains("Не поддерживается"));
        click(&mut app, HitAction::TrackList, 1);
        assert_eq!(app.queue.position(), Some(0));
        let AudioCommand::Open {
            playable,
            request_id,
            ..
        } = audio.try_recv().unwrap()
        else {
            panic!("no command")
        };
        assert_eq!(playable.source, TrackSource::Local(one.clone()));
        let source_format = crate::core::types::SourceFormatInfo {
            codec: "MP3".into(),
            sample_rate: 48_000,
            channels: 2,
            bit_depth: None,
        };
        events
            .send(AudioEvent::Opened {
                track_id: one_id,
                request_id,
                source_format: source_format.clone(),
                capabilities: crate::core::types::SourceCapabilities::default(),
                generation: 1,
            })
            .unwrap();
        app.tick(0.0);
        let AudioCommand::PrimeNext {
            transition: Some(transition),
            ..
        } = audio.try_recv().unwrap()
        else {
            panic!("duplicate occurrence was not primed");
        };
        events
            .send(AudioEvent::TrackChanged {
                transition,
                track_id: one_id,
                source_format,
                capabilities: crate::core::types::SourceCapabilities::default(),
                generation: 1,
            })
            .unwrap();
        app.tick(0.0);
        assert_eq!(app.queue.position(), Some(1));
        assert_eq!(app.selected_idx, 5);
        assert!(
            matches!(audio.try_recv().unwrap(), AudioCommand::PrimeNext { playable: Some(next), .. } if next.track_id == two_id)
        );

        let selection = app.selected_idx;
        for key in 6..=9 {
            press(&mut app, KeyCode::F(key));
            assert_eq!(app.selected_idx, selection);
            assert_eq!(app.visible_ids, [one_id, one_id, two_id]);
            assert_eq!(
                app.local.location(),
                Some(&LocalLocation::Imported(imported.clone()))
            );
            assert!(!app.search_focused && !app.has_modal());
            assert!(audio.try_recv().is_err());
        }
        assert_eq!(fs::read(imported).unwrap(), original);
        assert!(!json.exists());
    }
}
