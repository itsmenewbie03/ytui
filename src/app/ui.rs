use super::{
    ACCENT_COLORS, App, CookieInputKind, NAV_ITEMS, PLAYER_TABS, SPINNER_FRAMES, SettingsPage,
};
use crate::app::model::{Focus, NotificationMode, PlaybackStatus, Screen};
use crate::config::{MiniPlayerLayout, SponsorBlockCategory};
use crate::lyrics::{LyricLine, Lyrics, LyricsTiming};
use crate::mix::MixKind;
use crate::soundproof::{ArtistAssessment, ArtistStatus, LiveState, status_label};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, BorderType, Borders, Clear, LineGauge, List, ListItem, Padding, Paragraph, Wrap,
    },
};
use unicode_segmentation::UnicodeSegmentation;

const COMPACT_MINI_PLAYER_WIDTH: u16 = 100;
const MINIMAL_MINI_PLAYER_WIDTH: u16 = 56;
/// The rich settings page stacks appearance, account and every playback toggle,
/// so below this height the playback section is rendered as a scrolling list
/// instead of being clipped.
const FULL_SETTINGS_MIN_HEIGHT: u16 = 48;
const INSTRUMENTAL_GAP_MS: u64 = 7_000;
const INTERLUDE_START_DELAY_MS: u64 = 310;
const INTERLUDE_END_LEAD_MS: u64 = 660;
const INTERLUDE_DOT: &str = "";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MiniPlayerMode {
    Standard,
    Compact,
    Minimal,
}

impl App {
    pub(super) fn render(&mut self, frame: &mut Frame) {
        match self.screen {
            Screen::Main => self.render_main(frame),
            Screen::Player => self.render_player_screen(frame),
        }
        self.render_notification(frame);
        self.render_cookie_modal(frame);
        self.render_quit_confirmation(frame);
    }

    fn render_main(&mut self, frame: &mut Frame) {
        let accent = self.accent_color();
        let mini_player_mode = self
            .playback
            .track
            .as_ref()
            .map(|_| mini_player_mode(self.config.mini_player_layout, frame.area().width));
        let mini_height = mini_player_mode.map_or(0, mini_player_height);
        let [body, mini_player, help] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(3),
                Constraint::Length(mini_height),
                Constraint::Length(1),
            ])
            .areas(frame.area());
        let [nav_area, workspace] = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(20), Constraint::Min(20)])
            .areas(body);
        let nav = List::new(NAV_ITEMS.map(ListItem::new))
            .block(
                Block::default()
                    .title("  ytui ")
                    .title_style(Style::default().bold())
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(if self.focus == Focus::Nav {
                        accent
                    } else {
                        Color::DarkGray
                    })),
            )
            .highlight_symbol(" ")
            .highlight_style(if self.focus == Focus::Nav {
                Style::default().fg(accent).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::DarkGray)
            });
        frame.render_stateful_widget(nav, nav_area, &mut self.nav);

        self.render_main_content(frame, workspace);
        if let Some(mode) = mini_player_mode {
            self.render_mini_player(frame, mini_player, mode);
        }
        let help_text = if self.search_editing {
            " type query  Enter: search  Esc: cancel "
        } else if self.cookie_input.is_some() {
            " type or paste input  Enter: validate  Esc: cancel "
        } else if self.focus == Focus::Nav {
            " j/k: navigate  l/Enter: content  /: search  P: player  q: quit "
        } else if self.is_home_list() {
            " h/l: shelf  j/k: select  Enter: play  Esc: navigation  P: player "
        } else if self.album_page.is_some() {
            " j/k: track  Enter: play album from track  Esc: back  P: player "
        } else if self.album_view_open() {
            " Esc: back  /: new search  Space: pause  P: player "
        } else if self.artist_page.is_some() {
            " h/l: section  j/k: select  Enter: open/play  Esc: search results  P: player "
        } else if self.artist_view_open() {
            " Esc: search results  /: new search  Space: pause  P: player "
        } else if self.is_search_list() {
            " j/k: select  Enter: play  /: search  Space: pause  P: player  Esc: navigation "
        } else if self.is_settings() {
            if self.settings_page == SettingsPage::SponsorBlock {
                " j/k: category  Space/Enter: toggle  h/Esc: settings "
            } else {
                " j/k: setting  h/l: change  Enter: select  c: paste cookie  d: remove  Esc: navigation "
            }
        } else {
            " Space: pause  [/] seek  n/p: track  c: copy link  P: player  Esc: navigation "
        };
        frame.render_widget(
            Paragraph::new(Line::from(help_text)).style(Style::default().fg(Color::DarkGray)),
            help,
        );
    }

    fn render_main_content(&mut self, frame: &mut Frame, area: Rect) {
        match self.nav.selected().unwrap_or_default() {
            0 => self.render_home(frame, area),
            1 => self.render_search(frame, area),
            2 => self.render_settings(frame, area),
            _ => unreachable!(),
        }
    }

    fn render_home(&mut self, frame: &mut Frame, area: Rect) {
        let accent = self.accent_color();
        if self.home_shelves.is_empty() {
            let (message, loading) = if let Some(error) = &self.home_error {
                (error.clone(), false)
            } else if self.init_receiver.is_some() {
                ("Initializing YouTube Music...".to_owned(), true)
            } else if self.home_receiver.is_some() {
                ("Loading your home feed...".to_owned(), true)
            } else {
                (
                    "No playable tracks were found in the home feed.".to_owned(),
                    false,
                )
            };
            let message = if loading {
                format!("{}  {message}", self.spinner_frame())
            } else {
                message
            };
            let message_area = Rect::new(area.x, area.y + area.height / 2, area.width, 1);
            frame.render_widget(
                Paragraph::new(message)
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(if loading { accent } else { Color::DarkGray })),
                message_area,
            );
            return;
        }

        let [shelf_tabs, list_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(1)])
            .areas(area);
        let labels = self
            .home_shelves
            .iter()
            .map(|s| s.title.as_str())
            .collect::<Vec<_>>();
        let is_focused = self.focus == Focus::Content;
        render_bubble_tabs(
            frame,
            shelf_tabs,
            &labels,
            self.home_shelf,
            is_focused,
            accent,
        );
        let shelf_window = Block::default()
            .borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(if is_focused { accent } else { Color::DarkGray }));
        let shelf_content = shelf_window.inner(list_area);
        frame.render_widget(shelf_window, list_area);
        let shelf = &self.home_shelves[self.home_shelf];
        if shelf.items.is_empty() {
            frame.render_widget(
                Paragraph::new("This shelf has no items.")
                    .style(Style::default().fg(Color::DarkGray)),
                shelf_content,
            );
            return;
        }
        let selected = self.home_state.selected();
        let items = shelf.items.iter().enumerate().map(|(index, item)| {
            let is_selected = selected == Some(index);
            let title_style = if is_selected && is_focused {
                Style::default().fg(accent).add_modifier(Modifier::BOLD)
            } else if is_selected {
                Style::default()
                    .fg(Color::Gray)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().add_modifier(Modifier::BOLD)
            };
            let detail_style = if is_selected && is_focused {
                Style::default().fg(accent)
            } else {
                Style::default().fg(Color::DarkGray)
            };
            ListItem::new(vec![
                Line::styled(item.title().to_owned(), title_style),
                Line::styled(format!("{} - {}", item.kind(), item.detail()), detail_style),
            ])
        });
        let list = List::new(items)
            .highlight_symbol("│ ")
            .highlight_style(Style::default().fg(if is_focused { accent } else { Color::Gray }))
            .repeat_highlight_symbol(true);
        frame.render_stateful_widget(list, shelf_content, &mut self.home_state);
    }

    fn render_settings(&mut self, frame: &mut Frame, area: Rect) {
        if self.settings_page == SettingsPage::SponsorBlock {
            self.render_sponsorblock_settings(frame, area);
            return;
        }
        let accent = self.accent_color();
        let is_focused = self.focus == Focus::Content;
        let appearance_focused = is_focused && self.settings_row == 0;
        let container = Block::default()
            .title(" Settings ")
            .title_style(Style::default().add_modifier(Modifier::BOLD))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(if is_focused { accent } else { Color::DarkGray }))
            .padding(Padding::horizontal(1));
        let container_inner = container.inner(area);
        frame.render_widget(container, area);
        let margin = 1.min(container_inner.width / 2);
        let inner = Rect::new(
            container_inner.x + margin,
            container_inner.y,
            container_inner.width.saturating_sub(margin * 2),
            container_inner.height,
        );
        if inner.height < FULL_SETTINGS_MIN_HEIGHT && self.settings_row >= 2 {
            self.render_compact_playback_settings(frame, inner, accent, is_focused);
            return;
        }
        let header = "APPEARANCE ";
        let rule = "─".repeat(usize::from(inner.width).saturating_sub(header.chars().count()));
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    header,
                    Style::default()
                        .fg(if appearance_focused {
                            accent
                        } else {
                            Color::DarkGray
                        })
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(rule, Style::default().fg(Color::DarkGray)),
            ])),
            Rect::new(inner.x, inner.y, inner.width, 1),
        );

        let selected = self.settings_state.selected().unwrap_or_default();
        let setting_width = inner.width.saturating_sub(1);
        let option_lines = accent_option_lines(
            setting_width.saturating_sub(5),
            selected,
            appearance_focused,
            accent,
        );
        let setting_height = u16::try_from(option_lines.len())
            .unwrap_or(u16::MAX)
            .saturating_add(3)
            .min(inner.height.saturating_sub(2));
        let setting_area = Rect::new(
            inner.x,
            inner.y.saturating_add(2),
            setting_width,
            setting_height,
        );
        let setting_block = Block::default()
            .borders(Borders::LEFT)
            .border_style(Style::default().fg(if appearance_focused {
                accent
            } else {
                Color::DarkGray
            }))
            .padding(Padding::horizontal(2));
        let setting_inner = setting_block.inner(setting_area);
        frame.render_widget(setting_block, setting_area);

        let mut lines = vec![Line::styled(
            "Accent Color",
            Style::default()
                .fg(if is_focused {
                    if appearance_focused {
                        Color::White
                    } else {
                        Color::Gray
                    }
                } else {
                    Color::Gray
                })
                .add_modifier(Modifier::BOLD),
        )];
        lines.extend(option_lines);
        lines.push(Line::styled(
            "[←] [→] cycle accent color",
            Style::default().fg(Color::DarkGray),
        ));
        lines.push(Line::styled(
            "Applied across the interface and saved in your XDG config directory",
            Style::default().fg(Color::DarkGray),
        ));
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: true }),
            setting_inner,
        );

        let account_header_y = setting_area.bottom().saturating_add(1);
        if account_header_y >= inner.bottom() {
            return;
        }
        let account_focused = is_focused && self.settings_row == 1;
        let account_header = "ACCOUNT ";
        let account_rule =
            "─".repeat(usize::from(inner.width).saturating_sub(account_header.chars().count()));
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    account_header,
                    Style::default()
                        .fg(if account_focused {
                            accent
                        } else {
                            Color::DarkGray
                        })
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(account_rule, Style::default().fg(Color::DarkGray)),
            ])),
            Rect::new(inner.x, account_header_y, inner.width, 1),
        );

        let account_y = account_header_y.saturating_add(2);
        let title_style = Style::default()
            .fg(if account_focused {
                Color::White
            } else {
                Color::Gray
            })
            .add_modifier(Modifier::BOLD);
        let mut account_lines = vec![Line::styled("YouTube Music Account", title_style)];
        if self.auth_receiver.is_some() {
            account_lines.push(Line::styled(
                format!("{}  Validating browser cookie...", self.spinner_frame()),
                Style::default().fg(accent),
            ));
        } else if let Some(identity) = &self.account_identity {
            account_lines.push(Line::from(vec![
                Span::styled("Signed in as: ", Style::default().fg(Color::DarkGray)),
                Span::raw(match &identity.username {
                    Some(username) => format!("{} ({username})", identity.display_name),
                    None => identity.display_name.clone(),
                }),
            ]));
        } else if self.has_credentials {
            account_lines.push(Line::styled(
                "Saved cookie needs to be replaced",
                Style::default().fg(Color::Yellow),
            ));
        } else {
            account_lines.push(Line::styled(
                "Not signed in",
                Style::default().fg(Color::DarkGray),
            ));
        }
        account_lines.push(Line::styled(
            "[Enter] import cookies.txt    [c] paste cookie header",
            Style::default().fg(if account_focused {
                accent
            } else {
                Color::DarkGray
            }),
        ));
        if self.has_credentials || self.account_identity.is_some() {
            account_lines.push(Line::styled(
                "[d] remove local cookie",
                Style::default().fg(Color::DarkGray),
            ));
        }
        let account_height = u16::try_from(account_lines.len())
            .unwrap_or(u16::MAX)
            .saturating_add(2)
            .min(inner.bottom().saturating_sub(account_y));
        let account_area = Rect::new(inner.x, account_y, setting_width, account_height);
        let account_block = Block::default()
            .borders(Borders::LEFT)
            .border_style(Style::default().fg(if account_focused {
                accent
            } else {
                Color::DarkGray
            }))
            .padding(Padding::horizontal(2));
        let account_inner = account_block.inner(account_area);
        frame.render_widget(account_block, account_area);
        frame.render_widget(
            Paragraph::new(account_lines).wrap(Wrap { trim: true }),
            account_inner,
        );

        let playback_header_y = account_area.bottom().saturating_add(1);
        if playback_header_y >= inner.bottom() {
            return;
        }
        let playback_focused = is_focused && matches!(self.settings_row, 2..=11);
        let sponsorblock_focused = is_focused && self.settings_row == 2;
        let watch_history_focused = is_focused && self.settings_row == 3;
        let mini_player_focused = is_focused && self.settings_row == 4;
        let soundproof_enabled_focused = is_focused && self.settings_row == 5;
        let soundproof_skip_focused = is_focused && self.settings_row == 6;
        let automix_enabled_focused = is_focused && self.settings_row == 7;
        let automix_bars_focused = is_focused && self.settings_row == 8;
        let automix_bass_focused = is_focused && self.settings_row == 9;
        let automix_vocal_focused = is_focused && self.settings_row == 10;
        let automix_stemmed_focused = is_focused && self.settings_row == 11;
        let playback_header = "PLAYBACK ";
        let playback_rule =
            "─".repeat(usize::from(inner.width).saturating_sub(playback_header.chars().count()));
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    playback_header,
                    Style::default()
                        .fg(if playback_focused {
                            accent
                        } else {
                            Color::DarkGray
                        })
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(playback_rule, Style::default().fg(Color::DarkGray)),
            ])),
            Rect::new(inner.x, playback_header_y, inner.width, 1),
        );

        let playback_y = playback_header_y.saturating_add(2);
        let playback_area = Rect::new(
            inner.x,
            playback_y,
            setting_width,
            inner.bottom().saturating_sub(playback_y),
        );
        let playback_block = Block::default()
            .borders(Borders::LEFT)
            .border_style(Style::default().fg(if playback_focused {
                accent
            } else {
                Color::DarkGray
            }))
            .padding(Padding::horizontal(2));
        let playback_inner = playback_block.inner(playback_area);
        frame.render_widget(playback_block, playback_area);

        let enabled_categories = self.config.sponsorblock.enabled_count();
        let mut playback_lines = vec![Line::from(vec![
            Span::styled(
                "› ",
                Style::default().fg(if sponsorblock_focused {
                    accent
                } else {
                    Color::DarkGray
                }),
            ),
            Span::styled(
                "SponsorBlock",
                Style::default()
                    .fg(if sponsorblock_focused {
                        Color::White
                    } else {
                        Color::Gray
                    })
                    .add_modifier(Modifier::BOLD),
            ),
        ])];
        playback_lines.push(Line::styled(
            if enabled_categories == 0 {
                "Off · [Enter] configure".to_owned()
            } else {
                format!("{enabled_categories} categories enabled · [Enter] configure")
            },
            Style::default().fg(Color::DarkGray),
        ));
        playback_lines.push(Line::from(vec![
            Span::styled(
                if self.config.watch_history {
                    "● "
                } else {
                    "○ "
                },
                Style::default().fg(if watch_history_focused {
                    accent
                } else {
                    Color::DarkGray
                }),
            ),
            Span::styled(
                "Sync watch history",
                Style::default()
                    .fg(if watch_history_focused {
                        Color::White
                    } else {
                        Color::Gray
                    })
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        if self.config.watch_history && self.account_identity.is_none() {
            playback_lines.push(Line::styled(
                "Requires a signed-in account",
                Style::default().fg(Color::Yellow),
            ));
        }
        playback_lines.push(Line::styled(
            "Report plays to YouTube Music. [←] [→] [Enter] toggle",
            Style::default().fg(Color::DarkGray),
        ));
        playback_lines.push(Line::from(vec![
            Span::styled(
                if self.config.mini_player_layout == MiniPlayerLayout::Compact {
                    "● "
                } else {
                    "○ "
                },
                Style::default().fg(if mini_player_focused {
                    accent
                } else {
                    Color::DarkGray
                }),
            ),
            Span::styled(
                "Compact mini player",
                Style::default()
                    .fg(if mini_player_focused {
                        Color::White
                    } else {
                        Color::Gray
                    })
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        playback_lines.push(Line::styled(
            "Always use the dense layout. [←] [→] [Enter] toggle",
            Style::default().fg(Color::DarkGray),
        ));

        let sp_status = if self.config.soundproof.enabled {
            if self.soundproof_state.loading && self.soundproof_state.directory.is_none() {
                "Enabled · loading database".to_owned()
            } else if let Some(error) = &self.soundproof_state.last_error {
                if self.soundproof_state.directory.is_some() {
                    "Enabled · using cached database".to_owned()
                } else {
                    format!("Enabled · {}", trim_with_ellipsis(error, 40))
                }
            } else if self.soundproof_state.directory.is_some() {
                "Enabled · dump database ready".to_owned()
            } else {
                "Enabled".to_owned()
            }
        } else {
            "Off · checks current artist against SoundProof dump".to_owned()
        };
        playback_lines.push(Line::from(vec![
            Span::styled(
                if self.config.soundproof.enabled {
                    "● "
                } else {
                    "○ "
                },
                Style::default().fg(if soundproof_enabled_focused {
                    accent
                } else {
                    Color::DarkGray
                }),
            ),
            Span::styled(
                "SoundProof (AI artist detection)",
                Style::default()
                    .fg(if soundproof_enabled_focused {
                        Color::White
                    } else {
                        Color::Gray
                    })
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        playback_lines.push(Line::styled(
            format!("{sp_status}. [←] [→] [Enter] toggle"),
            Style::default().fg(Color::DarkGray),
        ));

        playback_lines.push(Line::from(vec![
            Span::styled(
                if self.config.soundproof.auto_skip {
                    "● "
                } else {
                    "○ "
                },
                Style::default().fg(if soundproof_skip_focused {
                    accent
                } else {
                    Color::DarkGray
                }),
            ),
            Span::styled(
                "Auto-skip flagged AI artists",
                Style::default()
                    .fg(if soundproof_skip_focused {
                        Color::White
                    } else {
                        Color::Gray
                    })
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        playback_lines.push(Line::styled(
            "Uses dump data only (daily freshness). [←] [→] [Enter] toggle",
            Style::default().fg(Color::DarkGray),
        ));

        let automix_status = if !self.config.automix.enabled {
            "Off · beat-matched DJ transitions between queued tracks".to_owned()
        } else if let Some(transition) = &self.mix.transition {
            format!("Mixing {}", transition.plan.tempo_label())
        } else if self.mix.plan.is_some() {
            "Enabled · next transition is planned".to_owned()
        } else {
            "Enabled · analysing the queue".to_owned()
        };
        playback_lines.push(Line::from(vec![
            Span::styled(
                if self.config.automix.enabled {
                    "● "
                } else {
                    "○ "
                },
                Style::default().fg(if automix_enabled_focused {
                    accent
                } else {
                    Color::DarkGray
                }),
            ),
            Span::styled(
                "Automix (beat-matched transitions)",
                Style::default()
                    .fg(if automix_enabled_focused {
                        Color::White
                    } else {
                        Color::Gray
                    })
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        playback_lines.push(Line::styled(
            format!("{automix_status}. [←] [→] [Enter] toggle"),
            Style::default().fg(Color::DarkGray),
        ));
        playback_lines.push(Line::from(vec![
            Span::styled(
                "◆ ",
                Style::default().fg(if automix_bars_focused {
                    accent
                } else {
                    Color::DarkGray
                }),
            ),
            Span::styled(
                format!("Blend length: {} bars", self.config.automix.blend_bars),
                Style::default()
                    .fg(if automix_bars_focused {
                        Color::White
                    } else {
                        Color::Gray
                    })
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        playback_lines.push(Line::styled(
            "Phrase-aligned overlap. [←] [→] [Enter] cycle 4/8/16/32",
            Style::default().fg(Color::DarkGray),
        ));
        playback_lines.push(Line::from(vec![
            Span::styled(
                if self.config.automix.bass_swap {
                    "● "
                } else {
                    "○ "
                },
                Style::default().fg(if automix_bass_focused {
                    accent
                } else {
                    Color::DarkGray
                }),
            ),
            Span::styled(
                "Bass swap during the mix",
                Style::default()
                    .fg(if automix_bass_focused {
                        Color::White
                    } else {
                        Color::Gray
                    })
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        playback_lines.push(Line::styled(
            "Moves the low end to the incoming track. [←] [→] [Enter] toggle",
            Style::default().fg(Color::DarkGray),
        ));
        let vocal_status = if !self.config.automix.vocal_separation {
            "Off · vocal clashes use the normal blend".to_owned()
        } else if let Some(plan) = self.mix.plan.as_ref().or_else(|| {
            self.mix
                .transition
                .as_ref()
                .map(|transition| &transition.plan)
        }) {
            format!(
                "{:.0}% of this blend has both tracks singing",
                plan.vocal_overlap * 100.0
            )
        } else {
            "On · measured when the next track is analysed".to_owned()
        };
        playback_lines.push(Line::from(vec![
            Span::styled(
                if self.config.automix.vocal_separation {
                    "● "
                } else {
                    "○ "
                },
                Style::default().fg(if automix_vocal_focused {
                    accent
                } else {
                    Color::DarkGray
                }),
            ),
            Span::styled(
                "Avoid overlapping vocals",
                Style::default()
                    .fg(if automix_vocal_focused {
                        Color::White
                    } else {
                        Color::Gray
                    })
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        playback_lines.push(Line::styled(
            format!("{vocal_status}. [←] [→] [Enter] toggle"),
            Style::default().fg(Color::DarkGray),
        ));
        playback_lines.push(Line::from(vec![
            Span::styled(
                if self.config.automix.stemmed_transitions {
                    "● "
                } else {
                    "○ "
                },
                Style::default().fg(if automix_stemmed_focused {
                    accent
                } else {
                    Color::DarkGray
                }),
            ),
            Span::styled(
                "Stemmed transitions (experimental)",
                Style::default()
                    .fg(if automix_stemmed_focused {
                        Color::White
                    } else {
                        Color::Gray
                    })
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        playback_lines.push(Line::styled(
            "Separates transition regions; any failure uses normal Automix. [←] [→] [Enter] toggle",
            Style::default().fg(Color::DarkGray),
        ));
        frame.render_widget(
            Paragraph::new(playback_lines).wrap(Wrap { trim: true }),
            playback_inner,
        );
    }

    fn render_compact_playback_settings(
        &self,
        frame: &mut Frame,
        area: Rect,
        accent: Color,
        is_focused: bool,
    ) {
        let enabled_categories = self.config.sponsorblock.enabled_count();
        let sp_status = if self.config.soundproof.enabled {
            if self.soundproof_state.directory.is_some() {
                "dump ready"
            } else if self.soundproof_state.loading {
                "loading dump"
            } else {
                "enabled"
            }
        } else {
            "off"
        };
        let rows = [
            (
                "›".to_owned(),
                "SponsorBlock".to_owned(),
                if enabled_categories == 0 {
                    "Off · [Enter] configure".to_owned()
                } else {
                    format!("{enabled_categories} categories enabled · [Enter] configure")
                },
            ),
            (
                if self.config.watch_history {
                    "●"
                } else {
                    "○"
                }
                .to_owned(),
                "Sync watch history".to_owned(),
                "Report plays to YouTube Music. [←] [→] [Enter] toggle".to_owned(),
            ),
            (
                if self.config.mini_player_layout == MiniPlayerLayout::Compact {
                    "●"
                } else {
                    "○"
                }
                .to_owned(),
                "Compact mini player".to_owned(),
                "Always use the dense layout. [←] [→] [Enter] toggle".to_owned(),
            ),
            (
                if self.config.soundproof.enabled {
                    "●"
                } else {
                    "○"
                }
                .to_owned(),
                "SoundProof".to_owned(),
                format!("AI artist detection ({sp_status}). [←] [→] [Enter] toggle"),
            ),
            (
                if self.config.soundproof.auto_skip {
                    "●"
                } else {
                    "○"
                }
                .to_owned(),
                "Auto-skip AI artists".to_owned(),
                "Skip flagged artists using dump data. [←] [→] [Enter] toggle".to_owned(),
            ),
            (
                if self.config.automix.enabled {
                    "●"
                } else {
                    "○"
                }
                .to_owned(),
                "Automix".to_owned(),
                "Beat-matched DJ transitions between queued tracks. [←] [→] [Enter] toggle"
                    .to_owned(),
            ),
            (
                "◆".to_owned(),
                format!("Blend length: {} bars", self.config.automix.blend_bars),
                "Phrase-aligned overlap. [←] [→] [Enter] cycle 4/8/16/32".to_owned(),
            ),
            (
                if self.config.automix.bass_swap {
                    "●"
                } else {
                    "○"
                }
                .to_owned(),
                "Bass swap during the mix".to_owned(),
                "Moves the low end to the incoming track. [←] [→] [Enter] toggle".to_owned(),
            ),
            (
                if self.config.automix.vocal_separation {
                    "●"
                } else {
                    "○"
                }
                .to_owned(),
                "Avoid overlapping vocals".to_owned(),
                "Filter a vocal clash instead of stacking both leads. [←] [→] [Enter] toggle"
                    .to_owned(),
            ),
            (
                if self.config.automix.stemmed_transitions {
                    "●"
                } else {
                    "○"
                }
                .to_owned(),
                "Stemmed transitions (experimental)".to_owned(),
                "Separate overlap regions; failures use normal Automix. [←] [→] [Enter] toggle"
                    .to_owned(),
            ),
        ];
        let items = rows.into_iter().map(|(marker, label, detail)| {
            ListItem::new(vec![
                Line::from(vec![
                    Span::styled(format!("{marker} "), Style::default().fg(accent)),
                    Span::styled(label, Style::default().add_modifier(Modifier::BOLD)),
                ]),
                Line::styled(detail, Style::default().fg(Color::DarkGray)),
            ])
        });
        let list = List::new(items)
            .block(
                Block::default()
                    .title(" PLAYBACK ")
                    .borders(Borders::LEFT)
                    .border_style(Style::default().fg(accent))
                    .padding(Padding::horizontal(2)),
            )
            .highlight_symbol("│ ")
            .highlight_style(if is_focused {
                Style::default().fg(accent).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Gray)
            });
        let mut state = ratatui::widgets::ListState::default()
            .with_selected(Some(self.settings_row.saturating_sub(2)));
        frame.render_stateful_widget(list, area, &mut state);
    }

    fn render_sponsorblock_settings(&mut self, frame: &mut Frame, area: Rect) {
        let accent = self.accent_color();
        let container = Block::default()
            .title(" Settings / SponsorBlock ")
            .title_style(Style::default().add_modifier(Modifier::BOLD))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(accent))
            .padding(Padding::horizontal(2));
        let inner = container.inner(area);
        frame.render_widget(container, area);
        let [description, categories, help] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(4),
                Constraint::Min(3),
                Constraint::Length(2),
            ])
            .areas(inner);
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(
                    "Automatically skip community-reported video segments.",
                    Style::default().fg(Color::Gray),
                ),
                Line::styled(
                    "Enabled playback sends the YouTube video ID to SponsorBlock.",
                    Style::default().fg(Color::DarkGray),
                ),
            ])
            .wrap(Wrap { trim: true }),
            description,
        );
        let items = SponsorBlockCategory::ALL.map(|category| {
            let marker = if self.config.sponsorblock.is_enabled(category) {
                "[x] "
            } else {
                "[ ] "
            };
            ListItem::new(Line::from(vec![
                Span::styled(marker, Style::default().fg(accent)),
                Span::raw(category.label()),
            ]))
        });
        let list = List::new(items)
            .highlight_symbol("│ ")
            .highlight_style(Style::default().fg(accent).add_modifier(Modifier::BOLD));
        frame.render_stateful_widget(list, categories, &mut self.sponsorblock_state);
        frame.render_widget(
            Paragraph::new("[Space/Enter] toggle    [Esc] back")
                .style(Style::default().fg(Color::DarkGray)),
            help,
        );
    }

    fn render_mini_player(&self, frame: &mut Frame, area: Rect, mode: MiniPlayerMode) {
        let Some(track) = &self.playback.track else {
            return;
        };
        let accent = self.accent_color();
        let block = Block::default()
            .title(" Now playing ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(accent));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let strip_style = Style::default().fg(Color::Gray);
        let play_icon = if matches!(self.playback.status, PlaybackStatus::Paused) {
            ""
        } else {
            ""
        };
        let control_style = strip_style.fg(accent).add_modifier(Modifier::BOLD);
        match mode {
            MiniPlayerMode::Standard => {
                let [transport_area, track_area, time_area, actions_area] = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Length(15),
                        Constraint::Min(20),
                        Constraint::Length(30),
                        Constraint::Length(17),
                    ])
                    .areas(inner);
                let transport_row = Rect::new(
                    transport_area.x,
                    transport_area.y + transport_area.height / 2,
                    transport_area.width,
                    1,
                );
                frame.render_widget(
                    Paragraph::new(Line::styled(format!("󰒮  {play_icon}  󰒭"), control_style))
                        .alignment(Alignment::Center),
                    transport_row,
                );
                let mut info_lines = vec![
                    Line::styled(
                        track.title.clone(),
                        strip_style.add_modifier(Modifier::BOLD),
                    ),
                    Line::styled(track.artist.clone(), strip_style.fg(Color::DarkGray)),
                    Line::styled(
                        format!(
                            "{} views  {} likes",
                            format_count(track.views),
                            format_count(track.likes)
                        ),
                        strip_style.fg(Color::DarkGray),
                    ),
                ];
                if let Some(verdict) = self.soundproof_now_playing_label() {
                    info_lines.push(Line::styled(verdict, strip_style.fg(Color::DarkGray)));
                }
                if let Some(mix) = self.mix_now_playing_label() {
                    info_lines.push(Line::styled(mix, strip_style.fg(Color::DarkGray)));
                }
                frame.render_widget(Paragraph::new(info_lines), track_area);
                let progress_row = Rect::new(
                    time_area.x,
                    time_area.y + time_area.height / 2,
                    time_area.width,
                    1,
                );
                let [gauge_area, timestamp_area] = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Min(8), Constraint::Length(15)])
                    .areas(progress_row);
                frame.render_widget(
                    LineGauge::default()
                        .ratio(self.playback_ratio())
                        .filled_style(Style::default().fg(accent))
                        .unfilled_style(Style::default().fg(Color::DarkGray))
                        .label(""),
                    gauge_area,
                );
                frame.render_widget(
                    Paragraph::new(format!(
                        "{} / {}",
                        format_time(self.playback.position),
                        format_time(self.playback.duration)
                    ))
                    .alignment(Alignment::Right)
                    .style(strip_style.fg(accent)),
                    timestamp_area,
                );
                let actions_row = Rect::new(
                    actions_area.x,
                    actions_area.y + actions_area.height / 2,
                    actions_area.width,
                    1,
                );
                frame.render_widget(
                    Paragraph::new("[-10s  +10s]  P")
                        .alignment(Alignment::Center)
                        .style(strip_style),
                    actions_row,
                );
            }
            MiniPlayerMode::Compact => {
                let [transport_area, track_area, time_area] = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Length(11),
                        Constraint::Min(12),
                        Constraint::Length(26),
                    ])
                    .areas(inner);
                frame.render_widget(
                    Paragraph::new(Line::styled(format!("󰒮 {play_icon} 󰒭"), control_style))
                        .alignment(Alignment::Center),
                    transport_area,
                );
                let mut spans = vec![
                    Span::styled(
                        track.title.clone(),
                        strip_style.add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("  ·  {}", track.artist),
                        strip_style.fg(Color::DarkGray),
                    ),
                ];
                if let Some(verdict) = self.soundproof_now_playing_label() {
                    spans.push(Span::styled(
                        format!("  ·  {verdict}"),
                        strip_style.fg(Color::DarkGray),
                    ));
                }
                if let Some(mix) = self.mix_now_playing_label() {
                    spans.push(Span::styled(
                        format!("  ·  {mix}"),
                        strip_style.fg(Color::DarkGray),
                    ));
                }
                frame.render_widget(Paragraph::new(Line::from(spans)), track_area);
                let [gauge_area, timestamp_area] = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Min(6), Constraint::Length(13)])
                    .areas(time_area);
                frame.render_widget(
                    LineGauge::default()
                        .ratio(self.playback_ratio())
                        .filled_style(Style::default().fg(accent))
                        .unfilled_style(Style::default().fg(Color::DarkGray))
                        .label(""),
                    gauge_area,
                );
                frame.render_widget(
                    Paragraph::new(format!(
                        "{} / {}",
                        format_time(self.playback.position),
                        format_time(self.playback.duration)
                    ))
                    .alignment(Alignment::Right)
                    .style(strip_style.fg(accent)),
                    timestamp_area,
                );
            }
            MiniPlayerMode::Minimal => {
                let [control_area, track_area, time_area] = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Length(5),
                        Constraint::Min(4),
                        Constraint::Length(8),
                    ])
                    .areas(inner);
                frame.render_widget(
                    Paragraph::new(play_icon)
                        .alignment(Alignment::Center)
                        .style(control_style),
                    control_area,
                );
                let mut title = track.title.clone();
                if let Some(verdict) = self.soundproof_now_playing_short_label() {
                    title = format!("{title} · {verdict}");
                }
                frame.render_widget(
                    Paragraph::new(title).style(strip_style.add_modifier(Modifier::BOLD)),
                    track_area,
                );
                frame.render_widget(
                    Paragraph::new(format_time(self.playback.position))
                        .alignment(Alignment::Right)
                        .style(strip_style.fg(accent)),
                    time_area,
                );
            }
        }
    }

    fn render_player_screen(&mut self, frame: &mut Frame) {
        let accent = self.accent_color();
        let summary_height = if frame.area().height >= 20 {
            11
        } else if frame.area().height >= 18 {
            9
        } else {
            7
        };
        let [summary, tabs, content, help] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(summary_height),
                Constraint::Length(3),
                Constraint::Min(3),
                Constraint::Length(1),
            ])
            .areas(frame.area());
        self.render_player_summary(frame, summary);
        render_bubble_tabs(frame, tabs, &PLAYER_TABS, self.player_tab, true, accent);
        let block = Block::default()
            .borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(accent))
            .padding(Padding::proportional(1));
        let inner = block.inner(content);
        frame.render_widget(block, content);
        match self.player_tab {
            0 => self.render_lyrics(frame, inner),
            1 => self.render_up_next(frame, inner),
            2 => render_player_empty_state(
                frame,
                inner,
                "Comments unavailable",
                "The conversation around this track is coming later.",
                accent,
            ),
            3 => render_player_empty_state(
                frame,
                inner,
                "Nothing related yet",
                "More music like this will appear here.",
                accent,
            ),
            _ => unreachable!(),
        }
        let mut help_text = match (self.player_tab, self.up_next_move) {
            (0, _) => {
                " h/l or Tab: section  j/k: scroll  r: refresh lyrics  Space: pause  [/] seek  c: copy link  Esc/P: back  q: quit "
            }
            (1, true) => {
                " MOVE MODE  j/k: move  v, Enter, or Esc: keep  h/l or Tab: section  q: quit "
            }
            (1, false) => {
                " h/l or Tab: section  j/k: select  Enter: play  v: move  N: play next  c: copy link  Esc/P: back  q: quit "
            }
            _ => {
                " h/l or Tab: section  Space: pause  [/] seek  c: copy link  n/p: track  Esc/P: back  q: quit "
            }
        }
        .to_owned();
        if self.config.soundproof.enabled {
            help_text.push_str("  H/A: vote SoundProof  R: refresh votes ");
        }
        frame.render_widget(
            Paragraph::new(help_text).style(Style::default().fg(Color::DarkGray)),
            help,
        );
    }

    fn render_player_summary(&self, frame: &mut Frame, area: Rect) {
        let accent = self.accent_color();
        let block = Block::default()
            .title(" NOW PLAYING ")
            .title_style(Style::default().fg(accent).add_modifier(Modifier::BOLD))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(accent))
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if self.playback.track.is_none() {
            let message_area = Rect::new(inner.x, inner.y + inner.height / 2, inner.width, 1);
            frame.render_widget(
                Paragraph::new("Nothing playing  ·  choose a track from Home or Search")
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(Color::DarkGray)),
                message_area,
            );
            return;
        }

        if inner.width >= 84 && inner.height >= 7 {
            let [identity, transport] = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(52), Constraint::Percentage(48)])
                .areas(inner);
            self.render_player_identity(frame, identity);
            self.render_player_transport(frame, transport, true);
        } else {
            self.render_player_compact(frame, inner);
        }
    }

    fn render_player_identity(&self, frame: &mut Frame, area: Rect) {
        let Some(track) = &self.playback.track else {
            return;
        };
        let [title, artist, album_area, soundproof_area, _spacer, details] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(0),
                Constraint::Length(1),
            ])
            .areas(area);
        frame.render_widget(
            Paragraph::new(track.title.as_str()).style(
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            title,
        );
        frame.render_widget(
            Paragraph::new(track.artist.as_str()).style(Style::default().fg(Color::Gray)),
            artist,
        );
        if let Some(album) = distinct_album(track.artist.as_str(), track.album.as_deref()) {
            frame.render_widget(
                Paragraph::new(album).style(Style::default().fg(Color::DarkGray)),
                album_area,
            );
        }
        if let Some(votes) = self.soundproof_vote_line() {
            frame.render_widget(Paragraph::new(votes), soundproof_area);
        }
        let mut detail = format!(
            "{} views   {} likes",
            format_count(track.views),
            format_count(track.likes)
        );
        if let Some(verdict) = self.soundproof_now_playing_label() {
            detail.push_str("   ");
            detail.push_str(&verdict);
        }
        if let Some(mix) = self.mix_now_playing_label() {
            detail.push_str("   ");
            detail.push_str(&mix);
        }
        frame.render_widget(
            Paragraph::new(detail).style(Style::default().fg(Color::DarkGray)),
            details,
        );
    }

    fn render_player_transport(&self, frame: &mut Frame, area: Rect, divided: bool) {
        let accent = self.accent_color();
        let container = if divided {
            Block::default()
                .borders(Borders::LEFT)
                .border_style(Style::default().fg(Color::DarkGray))
                .padding(Padding::left(2))
        } else {
            Block::default()
        };
        let inner = container.inner(area);
        if divided {
            frame.render_widget(container, area);
        }
        let [
            status,
            _visualizer_gap,
            controls,
            _spacer,
            progress,
            timestamps,
            hint,
        ] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Min(0),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(1),
            ])
            .areas(inner);
        if let Some(error) = &self.playback.error {
            frame.render_widget(
                Paragraph::new(error.as_str())
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(Color::Red)),
                status,
            );
        } else {
            render_spectrum(
                frame,
                status,
                &self.playback.spectrum,
                matches!(self.playback.status, PlaybackStatus::Playing),
                accent,
            );
        }
        let play_icon = if matches!(self.playback.status, PlaybackStatus::Paused) {
            ""
        } else {
            ""
        };
        frame.render_widget(
            Paragraph::new(format!("󰒮       {play_icon}       󰒭"))
                .alignment(Alignment::Center)
                .style(Style::default().fg(accent).add_modifier(Modifier::BOLD)),
            controls,
        );
        frame.render_widget(
            LineGauge::default()
                .ratio(self.playback_ratio())
                .filled_style(Style::default().fg(accent))
                .unfilled_style(Style::default().fg(Color::DarkGray))
                .label(""),
            progress,
        );
        self.render_player_timestamps(frame, timestamps);
        frame.render_widget(
            Paragraph::new("[ / ] seek  ·  Space pause  ·  n / p skip  ·  c copy link")
                .alignment(Alignment::Center)
                .style(Style::default().fg(Color::DarkGray)),
            hint,
        );
    }

    fn render_player_compact(&self, frame: &mut Frame, area: Rect) {
        let Some(track) = &self.playback.track else {
            return;
        };
        if area.height == 0 {
            return;
        }
        let row = |offset| Rect::new(area.x, area.y + offset, area.width, 1);
        frame.render_widget(
            Paragraph::new(track.title.as_str())
                .alignment(Alignment::Center)
                .style(
                    Style::default()
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                ),
            row(0),
        );
        if area.height >= 2 {
            let mut metadata = distinct_album(track.artist.as_str(), track.album.as_deref())
                .map_or_else(
                    || track.artist.clone(),
                    |album| format!("{}  ·  {album}", track.artist),
                );
            if let Some(verdict) = self.soundproof_now_playing_label() {
                metadata = format!("{metadata}  ·  {verdict}");
            }
            frame.render_widget(
                Paragraph::new(metadata)
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(Color::DarkGray)),
                row(1),
            );
        }
        let show_visualizer = area.height >= 9;
        if show_visualizer {
            render_spectrum(
                frame,
                Rect::new(area.x, area.y + 2, area.width, 3),
                &self.playback.spectrum,
                matches!(self.playback.status, PlaybackStatus::Playing),
                self.accent_color(),
            );
        }
        let controls_offset = if show_visualizer { 6 } else { 2 };
        if area.height > controls_offset {
            let play_icon = if matches!(self.playback.status, PlaybackStatus::Paused) {
                ""
            } else {
                ""
            };
            frame.render_widget(
                Paragraph::new(format!("󰒮     {play_icon}     󰒭"))
                    .alignment(Alignment::Center)
                    .style(
                        Style::default()
                            .fg(self.accent_color())
                            .add_modifier(Modifier::BOLD),
                    ),
                row(controls_offset),
            );
        }
        if area.height > controls_offset + 1 {
            frame.render_widget(
                LineGauge::default()
                    .ratio(self.playback_ratio())
                    .filled_style(Style::default().fg(self.accent_color()))
                    .unfilled_style(Style::default().fg(Color::DarkGray))
                    .label(""),
                row(controls_offset + 1),
            );
        }
        if area.height > controls_offset + 2 {
            self.render_player_timestamps(frame, row(controls_offset + 2));
        }
    }

    fn render_player_timestamps(&self, frame: &mut Frame, area: Rect) {
        let [elapsed, queue, remaining] = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(8),
                Constraint::Min(1),
                Constraint::Length(8),
            ])
            .areas(area);
        let style = Style::default().fg(Color::DarkGray);
        frame.render_widget(
            Paragraph::new(format_time(self.playback.position)).style(style),
            elapsed,
        );
        frame.render_widget(
            Paragraph::new(self.queue_position())
                .alignment(Alignment::Center)
                .style(style),
            queue,
        );
        frame.render_widget(
            Paragraph::new(format_remaining(
                self.playback.position,
                self.playback.duration,
            ))
            .alignment(Alignment::Right)
            .style(style),
            remaining,
        );
    }

    fn queue_position(&self) -> String {
        self.playback.queue_index.map_or_else(
            || "No queue".to_owned(),
            |index| format!("Track {} of {}", index + 1, self.playback.queue.len()),
        )
    }

    fn playback_ratio(&self) -> f64 {
        if self.playback.duration > 0.0 {
            (self.playback.position / self.playback.duration).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    fn spinner_frame(&self) -> &'static str {
        let frame = (self.animation_started.elapsed().as_millis() / 100) as usize;
        SPINNER_FRAMES[frame % SPINNER_FRAMES.len()]
    }

    fn soundproof_now_playing_label(&self) -> Option<String> {
        if !self.config.soundproof.enabled || self.playback.track.is_none() {
            return None;
        }
        Some(format_soundproof_label(
            &self.soundproof_assessment,
            self.soundproof_state.loading && self.soundproof_state.directory.is_none(),
        ))
    }

    fn mix_now_playing_label(&self) -> Option<String> {
        if !self.config.automix.enabled {
            return None;
        }
        if let Some(transition) = &self.mix.transition {
            let bpms = transition.plan.tempo_label();
            let stem = if transition.stem_active {
                "STEM · "
            } else {
                ""
            };
            return Some(match transition.plan.kind {
                MixKind::Beatmatched => {
                    format!("MIX {stem}{} bars · {bpms}", transition.plan.bars)
                }
                MixKind::DjFilter => format!("MIX {stem}filter handoff · {bpms}"),
                MixKind::Crossfade => format!("MIX {stem}crossfade · {bpms}"),
            });
        }
        let track = self.playback.track.as_ref()?;
        let analysis = self.mix.analysis(&track.video_id)?;
        let mut label = format!("{:.0} BPM", analysis.bpm);
        if let Some(key) = analysis.key_label() {
            label.push_str(" · ");
            label.push_str(&key);
        }
        Some(label)
    }

    fn soundproof_vote_line(&self) -> Option<Line<'static>> {
        if !self.config.soundproof.enabled || self.playback.track.is_none() {
            return None;
        }
        let live = &self.soundproof_live;
        let dim = Style::default().fg(Color::DarkGray);
        let mut spans = vec![Span::styled("SoundProof ", dim)];
        if live.voting() {
            spans.push(Span::styled(
                "submitting vote…",
                Style::default().fg(Color::Yellow),
            ));
            return Some(Line::from(spans));
        }
        match live.state() {
            LiveState::Loading => spans.push(Span::styled("checking votes…", dim)),
            LiveState::Failed => {
                spans.push(Span::styled("live votes unavailable  ·  R to retry", dim))
            }
            LiveState::Idle => spans.push(Span::styled("R to check votes", dim)),
            LiveState::Ready => match live.status() {
                Some(status) => {
                    let vote_style = if status.human_votes == 0 && status.ai_votes == 0 {
                        dim
                    } else if status.ai_votes >= status.human_votes {
                        Style::default().fg(Color::Red)
                    } else {
                        Style::default().fg(Color::Green)
                    };
                    spans.push(Span::styled(
                        format!(
                            "votes: {} human · {} AI",
                            status.human_votes, status.ai_votes
                        ),
                        vote_style,
                    ));
                    if let Some(my_vote) = status.my_vote {
                        spans.push(Span::styled(
                            format!("  ·  your vote: {}", my_vote.label()),
                            Style::default().fg(Color::Yellow),
                        ));
                    }
                    if status.verified {
                        spans.push(Span::styled("  ·  vote locked (verified)", dim));
                    } else {
                        spans.push(Span::styled("  ·  H: human  A: AI", dim));
                    }
                }
                None => {
                    spans.push(Span::styled("no community votes yet", dim));
                    spans.push(Span::styled("  ·  H: human  A: AI", dim));
                }
            },
        }
        Some(Line::from(spans))
    }

    fn soundproof_now_playing_short_label(&self) -> Option<String> {
        if !self.config.soundproof.enabled || self.playback.track.is_none() {
            return None;
        }
        Some(format_soundproof_short_label(
            &self.soundproof_assessment,
            self.soundproof_state.loading && self.soundproof_state.directory.is_none(),
        ))
    }

    fn render_lyrics(&self, frame: &mut Frame, area: Rect) {
        let accent = self.accent_color();
        let highlight = complementary_highlight(accent);
        if self.lyrics_loading {
            render_player_empty_state(
                frame,
                area,
                "Loading lyrics",
                &format!("{}  Checking synchronized sources...", self.spinner_frame()),
                accent,
            );
            return;
        }
        if let Some(error) = &self.lyrics_error {
            render_player_empty_state(
                frame,
                area,
                "Lyrics unavailable",
                &format!("{error}  ·  Press r to retry"),
                Color::Red,
            );
            return;
        }
        let Some(lyrics) = &self.lyrics else {
            render_player_empty_state(
                frame,
                area,
                "Lyrics unavailable",
                "No matching lyrics were found for this track.  ·  Press r to retry",
                accent,
            );
            return;
        };

        let body = area;
        let position_ms = (self.playback.position.max(0.0) * 1_000.0) as u64;
        let active = active_lyric_indices(lyrics, position_ms);
        let visible = usize::from(body.height.max(1));
        let interlude = instrumental_interlude(lyrics, position_ms);
        let interlude_index = interlude.map(|interlude| interlude.insert_before);
        let lyric_display_len = lyrics.lines.len() + usize::from(interlude_index.is_some());
        let footer = lyrics_footer_lines(lyrics);
        let display_len = lyric_display_len + footer.len();
        let anchor = interlude_index.or_else(|| {
            lyric_anchor_index(lyrics, &active, position_ms)
                .map(|index| display_index_for_lyric(index, interlude_index))
        });
        let start = anchor
            .map(|index| {
                index
                    .saturating_sub(visible / 2)
                    .min(display_len.saturating_sub(visible))
            })
            .unwrap_or(self.lyrics_scroll);
        let take = if lyrics.timing == LyricsTiming::Plain {
            display_len
        } else {
            visible
        };
        let lines = (start..display_len)
            .take(take)
            .filter_map(|display_index| {
                if display_index >= lyric_display_len {
                    return footer.get(display_index - lyric_display_len).cloned();
                }
                if interlude_index == Some(display_index) {
                    let interlude = interlude.expect("interlude index requires interlude timing");
                    return Some(render_instrumental_interlude(
                        position_ms,
                        interlude.start_ms,
                        interlude.end_ms,
                        highlight,
                    ));
                }
                let lyric_index = lyric_index_for_display(display_index, interlude_index)?;
                let line = lyrics.lines.get(lyric_index)?;
                Some(render_lyric_line(
                    line,
                    active.contains(&lyric_index),
                    position_ms,
                    accent,
                    highlight,
                ))
            })
            .collect::<Vec<_>>();
        frame.render_widget(
            Paragraph::new(lines)
                .alignment(Alignment::Center)
                .scroll((0, 0)),
            body,
        );
    }

    fn render_up_next(&mut self, frame: &mut Frame, area: Rect) {
        if self.playback.queue.is_empty() {
            frame.render_widget(Paragraph::new("The queue is empty."), area);
            return;
        }
        let accent = self.accent_color();
        let [status, queue] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(1)])
            .areas(area);
        let status_text = if self.up_next_move {
            "MOVE MODE  ·  j/k: move  v, Enter, or Esc: keep this order".to_owned()
        } else if self.playback.queue_loading {
            format!("{}  Building Automix...", self.spinner_frame())
        } else if let Some(error) = &self.playback.queue_error {
            error.clone()
        } else {
            format!("AUTOMIX  ·  {} tracks", self.playback.queue.len())
        };
        frame.render_widget(
            Paragraph::new(status_text).style(Style::default().fg(
                if self.playback.queue_error.is_some() {
                    Color::Red
                } else if self.up_next_move {
                    accent
                } else {
                    Color::DarkGray
                },
            )),
            status,
        );
        let current = self.playback.queue_index;
        let soundproof_enabled = self.config.soundproof.enabled;
        let soundproof_policy = self.soundproof_policy();
        let soundproof_directory = self.soundproof_state.directory.as_ref();
        let items = self
            .playback
            .queue
            .iter()
            .enumerate()
            .map(|(index, track)| {
                let is_current = current == Some(index);
                let detail = match &track.duration {
                    Some(duration) if !duration.is_empty() => {
                        format!("{}  ·  {duration}", track.artist)
                    }
                    _ => track.artist.clone(),
                };
                let is_slop = soundproof_enabled
                    && soundproof_policy
                        .assess_credit(soundproof_directory, Some(&track.artist))
                        .status
                        == ArtistStatus::Ai;
                let mut title_spans = vec![
                    Span::styled(
                        if is_current {
                            "  ".to_owned()
                        } else {
                            format!("{:02}  ", index + 1)
                        },
                        Style::default().fg(if is_current { accent } else { Color::DarkGray }),
                    ),
                    Span::styled(
                        track.title.clone(),
                        Style::default()
                            .fg(if is_current { accent } else { Color::White })
                            .add_modifier(Modifier::BOLD),
                    ),
                ];
                if is_slop {
                    title_spans.push(slop_label());
                }
                ListItem::new(vec![
                    Line::from(title_spans),
                    Line::styled(
                        format!("    {detail}"),
                        Style::default().fg(Color::DarkGray),
                    ),
                ])
            });
        let list = List::new(items)
            .highlight_symbol("│ ")
            .highlight_style(Style::default().fg(accent).add_modifier(Modifier::BOLD))
            .repeat_highlight_symbol(true);
        frame.render_stateful_widget(list, queue, &mut self.up_next_state);
    }

    fn render_search(&mut self, frame: &mut Frame, area: Rect) {
        if self.album_view_open() {
            self.render_album(frame, area);
            return;
        }
        if self.artist_view_open() {
            self.render_artist(frame, area);
            return;
        }
        let accent = self.accent_color();
        let [query_area, results_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(1)])
            .areas(area);
        let query = if self.search_query.is_empty() && !self.search_editing {
            "What do you want to listen to?".to_owned()
        } else if self.search_editing {
            format!("{}|", self.search_query)
        } else {
            self.search_query.clone()
        };
        let query_style = if self.search_editing {
            Style::default().fg(accent)
        } else {
            Style::default()
        };
        frame.render_widget(
            Paragraph::new(query).style(query_style).block(
                Block::default()
                    .title(" Search ")
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(if self.search_editing {
                        accent
                    } else {
                        Color::DarkGray
                    }))
                    .padding(Padding::horizontal(1)),
            ),
            query_area,
        );
        let results_focused = self.focus == Focus::Content && !self.search_editing;
        let results_block = Block::default()
            .title(" Results ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(if results_focused {
                accent
            } else {
                Color::DarkGray
            }));
        let results_inner = results_block.inner(results_area);
        frame.render_widget(results_block, results_area);
        if self.search_receiver.is_some() {
            let loading_area = Rect::new(
                results_inner.x,
                results_inner.y + results_inner.height / 2,
                results_inner.width,
                1,
            );
            frame.render_widget(
                Paragraph::new(format!(
                    "{}  Searching YouTube Music...",
                    self.spinner_frame()
                ))
                .alignment(Alignment::Center)
                .style(Style::default().fg(accent)),
                loading_area,
            );
        } else if let Some(error) = &self.search_error {
            let error_area = Rect::new(
                results_inner.x,
                results_inner.y + results_inner.height / 2,
                results_inner.width,
                1,
            );
            frame.render_widget(
                Paragraph::new(error.as_str())
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(Color::Red)),
                error_area,
            );
        } else if !self.search_items.is_empty() {
            let [count_area, list_area] = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(1)])
                .areas(results_inner);
            frame.render_widget(
                Paragraph::new(format!("{} results", self.search_items.len()))
                    .alignment(Alignment::Right)
                    .style(Style::default().fg(Color::DarkGray)),
                count_area,
            );
            let selected = self.search_state.selected();
            let soundproof_enabled = self.config.soundproof.enabled;
            let soundproof_policy = self.soundproof_policy();
            let soundproof_directory = self.soundproof_state.directory.as_ref();
            let items = self.search_items.iter().enumerate().map(|(index, item)| {
                let is_selected = selected == Some(index);
                let title_style = if is_selected && results_focused {
                    Style::default().fg(accent).add_modifier(Modifier::BOLD)
                } else if is_selected {
                    Style::default()
                        .fg(Color::Gray)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().add_modifier(Modifier::BOLD)
                };
                let detail_style = if is_selected && results_focused {
                    Style::default().fg(accent)
                } else {
                    Style::default().fg(Color::DarkGray)
                };
                let is_slop = soundproof_enabled
                    && item.soundproof_credit().is_some_and(|credit| {
                        soundproof_policy
                            .assess_credit(soundproof_directory, Some(credit))
                            .status
                            == ArtistStatus::Ai
                    });
                let mut title_line = vec![Span::styled(item.title.clone(), title_style)];
                if is_slop {
                    title_line.push(slop_label());
                }
                ListItem::new(vec![
                    Line::from(title_line),
                    Line::styled(format!("{} - {}", item.kind, item.detail), detail_style),
                ])
            });
            frame.render_stateful_widget(
                List::new(items)
                    .highlight_symbol("│ ")
                    .highlight_style(Style::default().fg(if results_focused {
                        accent
                    } else {
                        Color::Gray
                    }))
                    .repeat_highlight_symbol(true),
                list_area,
                &mut self.search_state,
            );
        } else if self.search_complete {
            let empty_area = Rect::new(
                results_inner.x,
                results_inner.y + results_inner.height / 2,
                results_inner.width,
                1,
            );
            frame.render_widget(
                Paragraph::new("No results found.")
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(Color::DarkGray)),
                empty_area,
            );
        } else {
            let hint_area = Rect::new(
                results_inner.x,
                results_inner.y + results_inner.height.saturating_sub(2) / 2,
                results_inner.width,
                2,
            );
            frame.render_widget(
                Paragraph::new(vec![
                    Line::styled(
                        "Find something to play",
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Line::styled(
                        "Songs, videos, albums, artists, and playlists",
                        Style::default().fg(Color::DarkGray),
                    ),
                ])
                .alignment(Alignment::Center),
                hint_area,
            );
        }
    }

    fn render_artist(&mut self, frame: &mut Frame, area: Rect) {
        let accent = self.accent_color();
        if self.artist_receiver.is_some() {
            let loading_area = Rect::new(area.x, area.y + area.height / 2, area.width, 1);
            frame.render_widget(
                Paragraph::new(format!("{}  Loading artist...", self.spinner_frame()))
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(accent)),
                loading_area,
            );
            return;
        }
        if let Some(error) = &self.artist_error {
            let error_area = Rect::new(area.x, area.y + area.height / 2, area.width, 1);
            frame.render_widget(
                Paragraph::new(error.as_str())
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(Color::Red)),
                error_area,
            );
            return;
        }
        let Some(page) = &self.artist_page else {
            return;
        };
        let [header_area, sections_area, items_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(6),
                Constraint::Length(2),
                Constraint::Min(3),
            ])
            .areas(area);
        let mut header = vec![Line::styled(
            page.name.clone(),
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        )];
        if let Some(subscribers) = &page.subscribers {
            header.push(Line::styled(
                subscribers.clone(),
                Style::default().fg(Color::Gray),
            ));
        }
        if let Some(description) = &page.description {
            header.push(Line::styled(
                description.clone(),
                Style::default().fg(Color::DarkGray),
            ));
        }
        frame.render_widget(
            Paragraph::new(header).wrap(Wrap { trim: true }).block(
                Block::default()
                    .title(" Artist ")
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(accent))
                    .padding(Padding::horizontal(1)),
            ),
            header_area,
        );
        let section_tabs = page
            .shelves
            .iter()
            .enumerate()
            .flat_map(|(index, shelf)| {
                let style = if index == self.artist_shelf {
                    Style::default().fg(accent).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::DarkGray)
                };
                [
                    Span::styled(format!(" {} ", shelf.title), style),
                    Span::raw(" "),
                ]
            })
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(Line::from(section_tabs)), sections_area);
        let Some(shelf) = page.shelves.get(self.artist_shelf) else {
            frame.render_widget(
                Paragraph::new("No artist content found.")
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(Color::DarkGray)),
                items_area,
            );
            return;
        };
        let focused = self.focus == Focus::Content;
        let items = shelf.items.iter().map(|item| {
            ListItem::new(vec![
                Line::styled(item.title(), Style::default().add_modifier(Modifier::BOLD)),
                Line::styled(
                    format!("{} - {}", item.kind(), item.detail()),
                    Style::default().fg(Color::DarkGray),
                ),
            ])
        });
        frame.render_stateful_widget(
            List::new(items)
                .block(
                    Block::default()
                        .title(format!(" {} ", shelf.title))
                        .borders(Borders::ALL)
                        .border_type(BorderType::Rounded)
                        .border_style(Style::default().fg(if focused {
                            accent
                        } else {
                            Color::DarkGray
                        })),
                )
                .highlight_symbol("│ ")
                .highlight_style(Style::default().fg(accent).add_modifier(Modifier::BOLD))
                .repeat_highlight_symbol(true),
            items_area,
            &mut self.artist_state,
        );
    }

    fn render_album(&mut self, frame: &mut Frame, area: Rect) {
        let accent = self.accent_color();
        if self.album_receiver.is_some() {
            let loading_area = Rect::new(area.x, area.y + area.height / 2, area.width, 1);
            frame.render_widget(
                Paragraph::new(format!("{}  Loading album...", self.spinner_frame()))
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(accent)),
                loading_area,
            );
            return;
        }
        if let Some(error) = &self.album_error {
            let error_area = Rect::new(area.x, area.y + area.height / 2, area.width, 1);
            frame.render_widget(
                Paragraph::new(error.as_str())
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(Color::Red)),
                error_area,
            );
            return;
        }
        let Some(page) = &self.album_page else {
            return;
        };
        let [header_area, tracks_area] = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(6), Constraint::Min(3)])
            .areas(area);
        let mut metadata = page.artist.clone();
        if let Some(year) = &page.year {
            metadata.push_str(" · ");
            metadata.push_str(year);
        }
        metadata.push_str(&format!(" · {} tracks", page.tracks.len()));
        let mut header = vec![
            Line::styled(
                page.title.clone(),
                Style::default().fg(accent).add_modifier(Modifier::BOLD),
            ),
            Line::styled(metadata, Style::default().fg(Color::Gray)),
        ];
        if let Some(description) = &page.description {
            header.push(Line::styled(
                description.clone(),
                Style::default().fg(Color::DarkGray),
            ));
        }
        frame.render_widget(
            Paragraph::new(header).wrap(Wrap { trim: true }).block(
                Block::default()
                    .title(" Album ")
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(accent))
                    .padding(Padding::horizontal(1)),
            ),
            header_area,
        );
        if page.tracks.is_empty() {
            frame.render_widget(
                Paragraph::new("This album has no playable tracks.")
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(Color::DarkGray)),
                tracks_area,
            );
            return;
        }
        let focused = self.focus == Focus::Content;
        let tracks = page.tracks.iter().enumerate().map(|(index, track)| {
            let duration = track
                .duration
                .as_deref()
                .map(|duration| format!(" · {duration}"))
                .unwrap_or_default();
            ListItem::new(vec![
                Line::styled(
                    format!("{}. {}", index + 1, track.title),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Line::styled(
                    format!("{}{}", track.artist, duration),
                    Style::default().fg(Color::DarkGray),
                ),
            ])
        });
        frame.render_stateful_widget(
            List::new(tracks)
                .block(
                    Block::default()
                        .title(" Tracks ")
                        .borders(Borders::ALL)
                        .border_type(BorderType::Rounded)
                        .border_style(Style::default().fg(if focused {
                            accent
                        } else {
                            Color::DarkGray
                        })),
                )
                .highlight_symbol("│ ")
                .highlight_style(Style::default().fg(accent).add_modifier(Modifier::BOLD))
                .repeat_highlight_symbol(true),
            tracks_area,
            &mut self.album_state,
        );
    }

    fn render_notification(&self, frame: &mut Frame) {
        let Some(notification) = &self.notification else {
            return;
        };
        let area = frame.area();
        if area.width < 12 || area.height < 3 {
            return;
        }
        let max_width = area.width.saturating_sub(2).min(52);
        let preferred_width = notification
            .message
            .lines()
            .map(|line| line.chars().count())
            .max()
            .unwrap_or_default()
            .max(notification.title.chars().count() + 2)
            + 4;
        let width = preferred_width
            .min(usize::from(max_width))
            .max(usize::from(max_width.min(12))) as u16;
        let content_width = usize::from(width.saturating_sub(4).max(1));
        let mut lines = match notification.mode {
            NotificationMode::Trim => {
                vec![trim_with_ellipsis(&notification.message, content_width)]
            }
            NotificationMode::Wrap => wrap_text(&notification.message, content_width),
        };
        let vertical_margin = u16::from(area.height >= 5);
        let max_popup_height = area.height.saturating_sub(vertical_margin * 2);
        let max_lines = usize::from(max_popup_height.saturating_sub(2).max(1));
        if lines.len() > max_lines {
            lines.truncate(max_lines);
            if let Some(last) = lines.last_mut() {
                *last = trim_with_ellipsis(&format!("{last}..."), content_width);
            }
        }
        let height = u16::try_from(lines.len()).unwrap_or(u16::MAX) + 2;
        let popup = Rect::new(
            area.right().saturating_sub(width + 1),
            area.y.saturating_add(vertical_margin),
            width,
            height,
        );
        frame.render_widget(Clear, popup);
        frame.render_widget(
            Paragraph::new(lines.into_iter().map(Line::from).collect::<Vec<_>>()).block(
                Block::default()
                    .title(format!(" {} ", notification.title))
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(
                        Style::default().fg(notification.color.unwrap_or(self.accent_color())),
                    )
                    .padding(Padding::horizontal(1)),
            ),
            popup,
        );
    }

    fn render_cookie_modal(&self, frame: &mut Frame) {
        let Some(input) = &self.cookie_input else {
            return;
        };
        let area = frame.area();
        if area.width < 32 || area.height < 10 {
            return;
        }
        let width = area.width.saturating_sub(4).min(76);
        let height = area.height.saturating_sub(2).min(17);
        let popup = Rect::new(
            area.x + area.width.saturating_sub(width) / 2,
            area.y + area.height.saturating_sub(height) / 2,
            width,
            height,
        );
        let input_status = if input.is_empty() {
            match self.cookie_input_kind {
                CookieInputKind::NetscapeFile => "Waiting for file path...".to_owned(),
                CookieInputKind::Header => "Waiting for paste...".to_owned(),
            }
        } else {
            match self.cookie_input_kind {
                CookieInputKind::NetscapeFile => input.clone(),
                CookieInputKind::Header => format!("{} characters captured", input.len()),
            }
        };
        let (title, instructions, input_label) = match self.cookie_input_kind {
            CookieInputKind::NetscapeFile => (
                " Import cookies.txt ",
                vec![
                    "1. Open one private browser tab and sign into YouTube",
                    "2. In that tab, visit youtube.com/robots.txt",
                    "3. Export youtube.com cookies in Netscape format",
                    "4. Close the private window, then enter the exported path",
                ],
                "Path: ",
            ),
            CookieInputKind::Header => (
                " Browser Cookie Sign-In ",
                vec![
                    "1. Sign in at music.youtube.com",
                    "2. Open Developer Tools > Network and reload",
                    "3. Open a youtubei/v1/browse request",
                    "4. Copy the complete Cookie request-header value",
                ],
                "Input: ",
            ),
        };
        let mut lines = instructions
            .into_iter()
            .map(|line| Line::styled(line, Style::default().fg(Color::Gray)))
            .collect::<Vec<_>>();
        lines.extend([
            Line::default(),
            Line::from(vec![
                Span::styled(input_label, Style::default().fg(Color::DarkGray)),
                Span::styled(input_status, Style::default().fg(self.accent_color())),
            ]),
        ]);
        match self.cookie_input_kind {
            CookieInputKind::NetscapeFile => lines.extend([
                Line::styled(
                    "Only a filtered private credential is saved; the export is not copied.",
                    Style::default().fg(Color::Yellow),
                ),
                Line::styled(
                    "The source file stays unchanged. Delete it after a successful import.",
                    Style::default().fg(Color::Yellow),
                ),
            ]),
            CookieInputKind::Header => lines.push(Line::styled(
                "The cookie is hidden and saved with owner-only permissions.",
                Style::default().fg(Color::Yellow),
            )),
        }
        lines.extend([
            Line::default(),
            Line::styled(
                "Enter: validate and save    Esc: cancel",
                Style::default().fg(Color::DarkGray),
            ),
        ]);
        frame.render_widget(Clear, popup);
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: true }).block(
                Block::default()
                    .title(title)
                    .title_style(Style::default().add_modifier(Modifier::BOLD))
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(self.accent_color()))
                    .padding(Padding::horizontal(1)),
            ),
            popup,
        );
    }

    fn render_quit_confirmation(&self, frame: &mut Frame) {
        if !self.quit_confirmation {
            return;
        }
        let area = frame.area();
        let width = area.width.saturating_sub(4).min(46);
        let height = area.height.saturating_sub(2).min(7);
        let popup = Rect::new(
            area.x + area.width.saturating_sub(width) / 2,
            area.y + area.height.saturating_sub(height) / 2,
            width,
            height,
        );
        let lines = vec![
            Line::styled(
                "Press q again to quit and stop playback",
                Style::default().fg(Color::White),
            ),
            Line::default(),
            Line::from(vec![
                Span::styled("q/Enter/y", Style::default().fg(self.accent_color()).bold()),
                Span::styled(" quit    ", Style::default().fg(Color::DarkGray)),
                Span::styled("Esc/n", Style::default().fg(Color::Gray).bold()),
                Span::styled(" cancel", Style::default().fg(Color::DarkGray)),
            ]),
        ];
        frame.render_widget(Clear, popup);
        frame.render_widget(
            Paragraph::new(lines).alignment(Alignment::Center).block(
                Block::default()
                    .title(" Confirm Quit ")
                    .title_style(Style::default().add_modifier(Modifier::BOLD))
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(self.accent_color()))
                    .padding(Padding::horizontal(1)),
            ),
            popup,
        );
    }
}

/// Every line live at `position_ms`. A duet overlaps two voices, and ad-libs
/// overlap their lead, so this is a set rather than the single line the viewport
/// scrolls to.
fn active_lyric_indices(lyrics: &Lyrics, position_ms: u64) -> Vec<usize> {
    if lyrics.timing == LyricsTiming::Plain {
        return Vec::new();
    }
    lyrics
        .lines
        .iter()
        .enumerate()
        .filter(|(_, line)| {
            line.start_ms
                .is_some_and(|start_ms| start_ms <= position_ms)
                && line.end_ms.is_none_or(|end_ms| position_ms < end_ms)
        })
        .map(|(index, _)| index)
        .collect()
}

/// The active line the viewport centres on: the earliest-starting one, so the
/// view does not jump when a concurrent voice begins or ends.
fn lyric_anchor_index(lyrics: &Lyrics, active: &[usize], position_ms: u64) -> Option<usize> {
    active
        .iter()
        .copied()
        .min_by_key(|index| lyrics.lines[*index].start_ms)
        .or_else(|| last_started_lyric_index(lyrics, position_ms))
}

fn last_started_lyric_index(lyrics: &Lyrics, position_ms: u64) -> Option<usize> {
    lyrics.lines.iter().rposition(|line| {
        line.start_ms
            .is_some_and(|start_ms| start_ms <= position_ms)
    })
}

fn display_index_for_lyric(lyric_index: usize, interlude_index: Option<usize>) -> usize {
    lyric_index + usize::from(interlude_index.is_some_and(|insert_at| lyric_index >= insert_at))
}

fn lyric_index_for_display(display_index: usize, interlude_index: Option<usize>) -> Option<usize> {
    match interlude_index {
        Some(insert_at) if display_index == insert_at => None,
        Some(insert_at) if display_index > insert_at => Some(display_index - 1),
        _ => Some(display_index),
    }
}

fn lyrics_footer_lines(lyrics: &Lyrics) -> Vec<Line<'static>> {
    let mut lines = Vec::with_capacity(lyrics.footer_line_count());
    lines.push(Line::default());
    if !lyrics.songwriters.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(
                "Written by: ",
                Style::default()
                    .fg(Color::Gray)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                lyrics.songwriters.join(", "),
                Style::default().fg(Color::DarkGray),
            ),
        ]));
    }
    lines.push(Line::from(vec![
        Span::styled(
            "Lyrics Provided By: ",
            Style::default()
                .fg(Color::Gray)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(lyrics.source.clone(), Style::default().fg(Color::DarkGray)),
    ]));
    lines
}

fn render_lyric_line(
    line: &LyricLine,
    active: bool,
    position_ms: u64,
    accent: Color,
    highlight: Color,
) -> Line<'static> {
    if active && !line.syllables.is_empty() {
        return Line::from(
            line.syllables
                .iter()
                .flat_map(|syllable| {
                    if position_ms >= syllable.end_ms {
                        return vec![
                            Span::styled(
                                syllable.text.clone(),
                                Style::default().fg(accent).add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                syllable.tail.clone(),
                                Style::default().fg(accent).add_modifier(Modifier::BOLD),
                            ),
                        ];
                    }
                    if position_ms < syllable.start_ms {
                        return vec![
                            Span::styled(syllable.text.clone(), Style::default().fg(Color::Gray)),
                            Span::styled(syllable.tail.clone(), Style::default().fg(Color::Gray)),
                        ];
                    }

                    let mut spans = render_syllable_wave(
                        &syllable.text,
                        position_ms,
                        syllable.start_ms,
                        syllable.end_ms,
                        accent,
                        highlight,
                    );
                    spans.push(Span::styled(
                        syllable.tail.clone(),
                        Style::default().fg(Color::Gray),
                    ));
                    spans
                })
                .collect::<Vec<_>>(),
        );
    }

    Line::styled(
        line.text.clone(),
        if active {
            Style::default().fg(accent).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::DarkGray)
        },
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InstrumentalInterlude {
    start_ms: u64,
    end_ms: u64,
    insert_before: usize,
}

fn instrumental_interlude(lyrics: &Lyrics, position_ms: u64) -> Option<InstrumentalInterlude> {
    if lyrics.timing == LyricsTiming::Plain {
        return None;
    }
    let first_start = lyrics.lines.first()?.start_ms?;
    if first_start >= INSTRUMENTAL_GAP_MS && position_ms < first_start {
        let end_ms = first_start.saturating_sub(INTERLUDE_END_LEAD_MS);
        if position_ms >= end_ms {
            return None;
        }
        return Some(InstrumentalInterlude {
            start_ms: 0,
            end_ms,
            insert_before: 0,
        });
    }

    lyrics
        .lines
        .windows(2)
        .enumerate()
        .find_map(|(index, pair)| {
            let previous_end_ms = pair[0].end_ms?;
            let next_start_ms = pair[1].start_ms?;
            let start_ms = previous_end_ms.saturating_add(INTERLUDE_START_DELAY_MS);
            let end_ms = next_start_ms.saturating_sub(INTERLUDE_END_LEAD_MS);
            (next_start_ms.saturating_sub(previous_end_ms) >= INSTRUMENTAL_GAP_MS
                && (start_ms..end_ms).contains(&position_ms))
            .then_some(InstrumentalInterlude {
                start_ms,
                end_ms,
                insert_before: index + 1,
            })
        })
}

fn render_instrumental_interlude(
    position_ms: u64,
    start_ms: u64,
    end_ms: u64,
    highlight: Color,
) -> Line<'static> {
    let duration = end_ms.saturating_sub(start_ms).max(1);
    let progress = position_ms.saturating_sub(start_ms) as f64 / duration as f64;
    let dot_progress = progress.clamp(0.0, 1.0) * 3.0;
    let target = color_rgb(highlight);
    let mut spans = Vec::with_capacity(5);
    for index in 0..3 {
        let intensity = (dot_progress - index as f64).clamp(0.0, 1.0);
        spans.push(Span::styled(
            INTERLUDE_DOT,
            Style::default()
                .fg(interpolate_rgb((88, 91, 112), target, intensity))
                .add_modifier(Modifier::BOLD),
        ));
        if index < 2 {
            spans.push(Span::raw(" "));
        }
    }
    Line::from(spans)
}

fn render_syllable_wave(
    text: &str,
    position_ms: u64,
    start_ms: u64,
    end_ms: u64,
    accent: Color,
    highlight: Color,
) -> Vec<Span<'static>> {
    let graphemes = UnicodeSegmentation::graphemes(text, true).collect::<Vec<_>>();
    if graphemes.is_empty() {
        return Vec::new();
    }
    let duration = end_ms.saturating_sub(start_ms).max(1);
    let progress = position_ms.saturating_sub(start_ms) as f64 / duration as f64;
    let completed_count = (progress.clamp(0.0, 1.0) * graphemes.len() as f64).round() as usize;
    let mut spans = Vec::with_capacity(4);
    if completed_count == 0 {
        spans.push(Span::styled(
            text.to_owned(),
            Style::default().fg(Color::Gray),
        ));
        return spans;
    }

    let tip_index = completed_count.min(graphemes.len()) - 1;
    let glow_index = tip_index.checked_sub(1);
    let completed_end = glow_index.unwrap_or_default();
    let completed = graphemes[..completed_end].concat();
    let glow = glow_index.map(|index| graphemes[index].to_owned());
    let tip = graphemes[tip_index].to_owned();
    let remaining = graphemes[tip_index + 1..].concat();
    if !completed.is_empty() {
        spans.push(Span::styled(
            completed,
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(glow) = glow {
        spans.push(Span::styled(
            glow,
            Style::default()
                .fg(interpolate_rgb(
                    color_rgb(accent),
                    color_rgb(highlight),
                    0.65,
                ))
                .add_modifier(Modifier::BOLD),
        ));
    }
    spans.push(Span::styled(
        tip,
        Style::default().fg(highlight).add_modifier(Modifier::BOLD),
    ));
    if !remaining.is_empty() {
        spans.push(Span::styled(remaining, Style::default().fg(Color::Gray)));
    }
    spans
}

fn complementary_highlight(accent: Color) -> Color {
    let (red, green, blue) = color_rgb(accent);
    let (hue, saturation, lightness) = rgb_to_hsl(red, green, blue);
    let mut highlight = color_rgb(hsl_to_rgb(
        (hue + 0.5) % 1.0,
        saturation.max(0.45),
        (lightness + 0.12).clamp(0.7, 0.9),
    ));
    let minimum_brightness = (perceived_brightness((red, green, blue)) + 8.0).min(252.0);
    while perceived_brightness(highlight) <= minimum_brightness {
        highlight = (
            blend_channel_toward_white(highlight.0),
            blend_channel_toward_white(highlight.1),
            blend_channel_toward_white(highlight.2),
        );
    }
    Color::Rgb(highlight.0, highlight.1, highlight.2)
}

fn blend_channel_toward_white(channel: u8) -> u8 {
    let distance = 255_u16 - u16::from(channel);
    u8::try_from(u16::from(channel) + (distance / 5).max(1)).unwrap_or(255)
}

fn perceived_brightness((red, green, blue): (u8, u8, u8)) -> f64 {
    0.2126 * f64::from(red) + 0.7152 * f64::from(green) + 0.0722 * f64::from(blue)
}

fn rgb_to_hsl(red: u8, green: u8, blue: u8) -> (f64, f64, f64) {
    let red = f64::from(red) / 255.0;
    let green = f64::from(green) / 255.0;
    let blue = f64::from(blue) / 255.0;
    let max = red.max(green).max(blue);
    let min = red.min(green).min(blue);
    let delta = max - min;
    let lightness = (max + min) / 2.0;
    if delta == 0.0 {
        return (0.5, 0.0, lightness);
    }
    let hue = if max == red {
        ((green - blue) / delta).rem_euclid(6.0)
    } else if max == green {
        (blue - red) / delta + 2.0
    } else {
        (red - green) / delta + 4.0
    } / 6.0;
    let saturation = delta / (1.0 - (2.0 * lightness - 1.0).abs());
    (hue, saturation, lightness)
}

fn hsl_to_rgb(hue: f64, saturation: f64, lightness: f64) -> Color {
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let sector = hue * 6.0;
    let x = chroma * (1.0 - (sector.rem_euclid(2.0) - 1.0).abs());
    let (red, green, blue) = match sector as u8 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let offset = lightness - chroma / 2.0;
    Color::Rgb(
        ((red + offset) * 255.0).round() as u8,
        ((green + offset) * 255.0).round() as u8,
        ((blue + offset) * 255.0).round() as u8,
    )
}

fn color_rgb(color: Color) -> (u8, u8, u8) {
    match color {
        Color::Rgb(red, green, blue) => (red, green, blue),
        _ => (255, 255, 255),
    }
}

fn interpolate_rgb(from: (u8, u8, u8), to: (u8, u8, u8), amount: f64) -> Color {
    let channel = |from: u8, to: u8| {
        (f64::from(from) + (f64::from(to) - f64::from(from)) * amount)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color::Rgb(
        channel(from.0, to.0),
        channel(from.1, to.1),
        channel(from.2, to.2),
    )
}

fn mini_player_mode(layout: MiniPlayerLayout, width: u16) -> MiniPlayerMode {
    if width < MINIMAL_MINI_PLAYER_WIDTH {
        MiniPlayerMode::Minimal
    } else if layout == MiniPlayerLayout::Compact || width < COMPACT_MINI_PLAYER_WIDTH {
        MiniPlayerMode::Compact
    } else {
        MiniPlayerMode::Standard
    }
}

fn render_player_empty_state(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    detail: &str,
    accent: Color,
) {
    let height = area.height.min(3);
    let message_area = Rect::new(
        area.x,
        area.y + area.height.saturating_sub(height) / 2,
        area.width,
        height,
    );
    frame.render_widget(
        Paragraph::new(vec![
            Line::styled("", Style::default().fg(accent)),
            Line::styled(
                title.to_owned(),
                Style::default()
                    .fg(Color::Gray)
                    .add_modifier(Modifier::BOLD),
            ),
            Line::styled(detail.to_owned(), Style::default().fg(Color::DarkGray)),
        ])
        .alignment(Alignment::Center),
        message_area,
    );
}

const fn mini_player_height(mode: MiniPlayerMode) -> u16 {
    match mode {
        MiniPlayerMode::Standard => 5,
        MiniPlayerMode::Compact | MiniPlayerMode::Minimal => 3,
    }
}

fn trim_with_ellipsis(message: &str, max_width: usize) -> String {
    let characters = message.chars().collect::<Vec<_>>();
    if characters.len() <= max_width {
        return message.to_owned();
    }
    if max_width <= 3 {
        return ".".repeat(max_width);
    }
    characters[..max_width - 3]
        .iter()
        .chain(['.', '.', '.'].iter())
        .collect()
}

fn wrap_text(message: &str, max_width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in message.lines() {
        let characters = paragraph.chars().collect::<Vec<_>>();
        if characters.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut start = 0;
        while start < characters.len() {
            let mut end = (start + max_width).min(characters.len());
            if end < characters.len()
                && let Some(space) = characters[start..end].iter().rposition(|char| *char == ' ')
                && space > 0
            {
                end = start + space;
            }
            lines.push(characters[start..end].iter().collect());
            start = end;
            while start < characters.len() && characters[start] == ' ' {
                start += 1;
            }
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn slop_label() -> Span<'static> {
    Span::styled("  [ AI Slop ]", Style::default().fg(Color::Red))
}

fn format_soundproof_label(assessment: &ArtistAssessment, loading_without_data: bool) -> String {
    match assessment.status {
        ArtistStatus::Ai => {
            if let Some(artist) = &assessment.artist {
                format!("SoundProof: AI {}%", artist.ai_vote_percent())
            } else {
                "SoundProof: AI".to_owned()
            }
        }
        ArtistStatus::Human => "SoundProof: Human".to_owned(),
        ArtistStatus::Unknown => "SoundProof: No data".to_owned(),
        ArtistStatus::Unavailable => {
            if loading_without_data {
                "SoundProof: Loading".to_owned()
            } else {
                format!("SoundProof: {}", status_label(ArtistStatus::Unavailable))
            }
        }
    }
}

fn format_soundproof_short_label(
    assessment: &ArtistAssessment,
    loading_without_data: bool,
) -> String {
    match assessment.status {
        ArtistStatus::Ai => {
            if let Some(artist) = &assessment.artist {
                format!("AI {}%", artist.ai_vote_percent())
            } else {
                "AI".to_owned()
            }
        }
        ArtistStatus::Human => "Human".to_owned(),
        ArtistStatus::Unknown => "No data".to_owned(),
        ArtistStatus::Unavailable => {
            if loading_without_data {
                "SP: Loading".to_owned()
            } else {
                "SP: N/A".to_owned()
            }
        }
    }
}

fn format_time(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn format_remaining(position: f64, duration: f64) -> String {
    if duration <= 0.0 {
        "--:--".to_owned()
    } else {
        format!("-{}", format_time((duration - position).max(0.0)))
    }
}

fn render_spectrum(frame: &mut Frame, area: Rect, spectrum: &[f32], active: bool, color: Color) {
    let lines = spectrum_lines(spectrum, area.width, active)
        .into_iter()
        .map(Line::from)
        .collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(lines)
            .alignment(Alignment::Center)
            .style(Style::default().fg(color).add_modifier(Modifier::BOLD)),
        area,
    );
}

fn spectrum_lines(spectrum: &[f32], width: u16, active: bool) -> [String; 3] {
    if spectrum.is_empty() || width == 0 {
        return std::array::from_fn(|_| String::new());
    }
    let count = spectrum.len().min(usize::from(width).div_ceil(2)).max(1);
    let levels = (0..count).map(|index| {
        if active {
            spectrum[index * spectrum.len() / count].clamp(0.0, 1.0)
        } else {
            0.0
        }
    });

    // A centered mirrored mode needs font-safe upper fractional blocks to avoid
    // disconnected columns. Keep bars as the only shipped style until that is solved.
    std::array::from_fn(|row| {
        let units_below = (2 - row) * 8;
        levels
            .clone()
            .map(|level| {
                let units = (level * 24.0).round() as usize;
                let visible_units = units.saturating_sub(units_below).min(8);
                lower_block(if row == 2 {
                    visible_units.max(1)
                } else {
                    visible_units
                })
                .to_string()
            })
            .collect::<Vec<_>>()
            .join(" ")
    })
}

fn lower_block(level: usize) -> char {
    const LEVELS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    LEVELS[level.min(8)]
}

fn distinct_album<'a>(artist: &str, album: Option<&'a str>) -> Option<&'a str> {
    album.filter(|album| !album.eq_ignore_ascii_case(artist))
}

fn format_count(count: Option<u64>) -> String {
    let Some(count) = count else {
        return "—".to_owned();
    };
    let (divisor, suffix) = if count >= 1_000_000_000 {
        (1_000_000_000.0, "b")
    } else if count >= 1_000_000 {
        (1_000_000.0, "m")
    } else if count >= 1_000 {
        (1_000.0, "k")
    } else {
        return count.to_string();
    };
    let scaled = count as f64 / divisor;
    if scaled >= 100.0 || scaled.fract() < 0.05 {
        format!("{scaled:.0}{suffix}")
    } else {
        format!("{scaled:.1}{suffix}")
    }
}

fn accent_option_lines(
    width: u16,
    selected: usize,
    is_focused: bool,
    accent: Color,
) -> Vec<Line<'static>> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut spans = Vec::new();
    let mut used: u16 = 0;
    for (index, option) in ACCENT_COLORS.iter().enumerate() {
        let option_width = option.name.chars().count() as u16 + 4;
        if used > 0 && used.saturating_add(option_width) > width {
            lines.push(Line::from(std::mem::take(&mut spans)));
            used = 0;
        }
        let (bullet_style, name_style) = if is_focused {
            (
                Style::default().fg(option.color()),
                Style::default().fg(Color::Gray),
            )
        } else {
            (
                Style::default().fg(Color::DarkGray),
                Style::default().fg(Color::DarkGray),
            )
        };
        if index == selected {
            let selected_style = Style::default()
                .fg(if is_focused { accent } else { Color::Gray })
                .add_modifier(Modifier::BOLD);
            spans.push(Span::styled("● ", selected_style));
            spans.push(Span::styled(option.name, selected_style));
        } else {
            spans.push(Span::styled("○ ", bullet_style));
            spans.push(Span::styled(option.name, name_style));
        }
        spans.push(Span::raw("  "));
        used = used.saturating_add(option_width);
    }
    if !spans.is_empty() {
        lines.push(Line::from(spans));
    }
    lines
}

fn render_bubble_tabs(
    frame: &mut Frame,
    area: Rect,
    labels: &[&str],
    selected: usize,
    is_focused: bool,
    accent: Color,
) {
    if labels.is_empty() || area.width < 4 || area.height < 3 {
        return;
    }
    let widths = labels
        .iter()
        .map(|label| (label.chars().count() as u16 + 4).min(area.width))
        .collect::<Vec<_>>();
    let mut start = 0;
    while start < selected && widths[start..=selected].iter().copied().sum::<u16>() > area.width {
        start += 1;
    }
    let mut end = start;
    let mut used = 0;
    while end < labels.len() && used + widths[end] <= area.width {
        used += widths[end];
        end += 1;
    }
    let mut x = area.x;
    let bottom = area.y + 2;
    for (visible_index, index) in (start..end).enumerate() {
        let is_selected = index == selected;
        let mut label = labels[index].to_owned();
        if visible_index == 0 && start > 0 {
            label.insert_str(0, "< ");
        }
        if visible_index + 1 == end - start && end < labels.len() {
            label.push_str(" >");
        }
        let width = widths[index].min(area.right().saturating_sub(x));
        let tab_area = Rect::new(x, area.y, width, 3);
        let border_color = if is_focused { accent } else { Color::DarkGray };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(border_color));
        let style = if is_selected && is_focused {
            Style::default().fg(accent).add_modifier(Modifier::BOLD)
        } else if is_selected {
            Style::default()
                .fg(Color::Gray)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::DarkGray)
        };
        frame.render_widget(
            Paragraph::new(label)
                .alignment(Alignment::Center)
                .style(style)
                .block(block),
            tab_area,
        );
        let left = if visible_index == 0 {
            if is_selected { "│" } else { "├" }
        } else if is_selected {
            "┘"
        } else {
            "┴"
        };
        let reaches_right = x + width == area.right();
        let right = if reaches_right {
            if is_selected { "│" } else { "┤" }
        } else if is_selected {
            "└"
        } else {
            "┴"
        };
        let line = if is_selected { " " } else { "─" };
        let border_style = Style::default().fg(border_color);
        let buffer = frame.buffer_mut();
        buffer[(x, bottom)].set_symbol(left).set_style(border_style);
        for column in x + 1..x + width - 1 {
            buffer[(column, bottom)]
                .set_symbol(line)
                .set_style(border_style);
        }
        buffer[(x + width - 1, bottom)]
            .set_symbol(right)
            .set_style(border_style);
        x += width;
    }
    if x < area.right() {
        let border_style = Style::default().fg(if is_focused { accent } else { Color::DarkGray });
        let buffer = frame.buffer_mut();
        for column in x..area.right() - 1 {
            buffer[(column, bottom)]
                .set_symbol("─")
                .set_style(border_style);
        }
        buffer[(area.right() - 1, bottom)]
            .set_symbol("┐")
            .set_style(border_style);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_notifications_with_ellipsis() {
        assert_eq!(trim_with_ellipsis("abcdefgh", 6), "abc...");
        assert_eq!(trim_with_ellipsis("short", 6), "short");
    }

    #[test]
    fn wraps_notifications_on_word_boundaries() {
        assert_eq!(wrap_text("one two three", 7), ["one", "two", "three"]);
    }

    #[test]
    fn humanizes_engagement_counts() {
        assert_eq!(format_count(Some(999)), "999");
        assert_eq!(format_count(Some(6_900)), "6.9k");
        assert_eq!(format_count(Some(2_000_000)), "2m");
        assert_eq!(format_count(None), "—");
    }

    #[test]
    fn formats_remaining_playback_time() {
        assert_eq!(format_remaining(65.0, 185.0), "-2:00");
        assert_eq!(format_remaining(0.0, 0.0), "--:--");
        assert_eq!(format_remaining(200.0, 185.0), "-0:00");
    }

    #[test]
    fn hides_album_when_it_repeats_the_artist() {
        assert_eq!(
            distinct_album("David Archuleta", Some("David Archuleta")),
            None
        );
        assert_eq!(
            distinct_album("David Archuleta", Some("Crush")),
            Some("Crush")
        );
        assert_eq!(distinct_album("David Archuleta", None), None);
    }

    #[test]
    fn renders_three_row_spectrum_with_silence_baseline() {
        let spectrum = [0.0, 0.5, 1.0];

        assert_eq!(
            spectrum_lines(&spectrum, 5, true),
            ["    █", "  ▄ █", "▁ █ █"]
        );
        assert_eq!(
            spectrum_lines(&spectrum, 5, false),
            ["     ", "     ", "▁ ▁ ▁"]
        );
    }

    #[test]
    fn adapts_standard_mini_player_to_terminal_width() {
        assert_eq!(
            mini_player_mode(MiniPlayerLayout::Standard, 120),
            MiniPlayerMode::Standard
        );
        assert_eq!(
            mini_player_mode(MiniPlayerLayout::Standard, 80),
            MiniPlayerMode::Compact
        );
        assert_eq!(
            mini_player_mode(MiniPlayerLayout::Standard, 40),
            MiniPlayerMode::Minimal
        );
    }

    #[test]
    fn compact_preference_uses_dense_layout_at_wide_widths() {
        let mode = mini_player_mode(MiniPlayerLayout::Compact, 120);

        assert_eq!(mode, MiniPlayerMode::Compact);
        assert_eq!(mini_player_height(mode), 3);
    }

    #[test]
    fn selects_active_synced_line_from_absolute_position() {
        let lyrics = Lyrics {
            timing: LyricsTiming::LineSynced,
            source: "test".to_owned(),
            songwriters: Vec::new(),
            lines: vec![
                LyricLine {
                    text: "First".to_owned(),
                    start_ms: Some(1_000),
                    end_ms: Some(2_000),
                    syllables: Vec::new(),
                },
                LyricLine {
                    text: "Second".to_owned(),
                    start_ms: Some(3_000),
                    end_ms: Some(4_000),
                    syllables: Vec::new(),
                },
            ],
        };

        assert_eq!(active_lyric_indices(&lyrics, 500), [] as [usize; 0]);
        assert_eq!(active_lyric_indices(&lyrics, 1_500), [0]);
        assert_eq!(active_lyric_indices(&lyrics, 2_500), [] as [usize; 0]);
        assert_eq!(active_lyric_indices(&lyrics, 3_500), [1]);
        assert_eq!(active_lyric_indices(&lyrics, 10_000), [] as [usize; 0]);
        assert_eq!(last_started_lyric_index(&lyrics, 2_500), Some(0));
    }

    #[test]
    fn highlights_concurrent_voices_together() {
        // A duet: the two voices genuinely overlap from 1.4s to 3.1s, and the
        // highlight must not bounce between them as playback advances.
        let lyrics = Lyrics {
            timing: LyricsTiming::SyllableSynced,
            source: "test".to_owned(),
            songwriters: Vec::new(),
            lines: vec![
                LyricLine {
                    text: "Nothin' on you, baby".to_owned(),
                    start_ms: Some(1_000),
                    end_ms: Some(4_000),
                    syllables: Vec::new(),
                },
                LyricLine {
                    text: "No-no-no-nothin' on you".to_owned(),
                    start_ms: Some(1_400),
                    end_ms: Some(3_100),
                    syllables: Vec::new(),
                },
                LyricLine {
                    text: "Next".to_owned(),
                    start_ms: Some(4_100),
                    end_ms: Some(5_000),
                    syllables: Vec::new(),
                },
            ],
        };

        assert_eq!(active_lyric_indices(&lyrics, 1_200), [0]);
        for position in [1_500, 2_000, 2_900] {
            assert_eq!(
                active_lyric_indices(&lyrics, position),
                [0, 1],
                "both voices stay lit at {position}ms"
            );
        }
        assert_eq!(active_lyric_indices(&lyrics, 3_500), [0]);
        assert_eq!(active_lyric_indices(&lyrics, 4_200), [2]);
    }

    #[test]
    fn anchors_the_viewport_on_the_earliest_live_voice() {
        let lyrics = Lyrics {
            timing: LyricsTiming::SyllableSynced,
            source: "test".to_owned(),
            songwriters: Vec::new(),
            lines: vec![
                LyricLine {
                    text: "Lead".to_owned(),
                    start_ms: Some(1_000),
                    end_ms: Some(4_000),
                    syllables: Vec::new(),
                },
                LyricLine {
                    text: "Ad-lib".to_owned(),
                    start_ms: Some(1_400),
                    end_ms: Some(3_100),
                    syllables: Vec::new(),
                },
            ],
        };

        let active = active_lyric_indices(&lyrics, 2_000);
        assert_eq!(active, [0, 1]);
        assert_eq!(
            lyric_anchor_index(&lyrics, &active, 2_000),
            Some(0),
            "the earlier voice owns the scroll, so the view does not jump"
        );
        assert_eq!(
            lyric_anchor_index(&lyrics, &active_lyric_indices(&lyrics, 3_500), 3_500),
            Some(0)
        );
    }

    #[test]
    fn anchors_on_the_last_started_line_between_lyrics() {
        let lyrics = Lyrics {
            timing: LyricsTiming::LineSynced,
            source: "test".to_owned(),
            songwriters: Vec::new(),
            lines: vec![LyricLine {
                text: "Only".to_owned(),
                start_ms: Some(1_000),
                end_ms: Some(2_000),
                syllables: Vec::new(),
            }],
        };

        let active = active_lyric_indices(&lyrics, 2_500);
        assert!(active.is_empty());
        assert_eq!(lyric_anchor_index(&lyrics, &active, 2_500), Some(0));
    }

    #[test]
    fn finds_leading_and_between_line_instrumentals() {
        let lyrics = Lyrics {
            timing: LyricsTiming::LineSynced,
            source: "test".to_owned(),
            songwriters: Vec::new(),
            lines: vec![
                LyricLine {
                    text: "First".to_owned(),
                    start_ms: Some(8_000),
                    end_ms: Some(9_000),
                    syllables: Vec::new(),
                },
                LyricLine {
                    text: "Second".to_owned(),
                    start_ms: Some(17_000),
                    end_ms: Some(18_000),
                    syllables: Vec::new(),
                },
            ],
        };

        assert_eq!(
            instrumental_interlude(&lyrics, 1_000),
            Some(InstrumentalInterlude {
                start_ms: 0,
                end_ms: 7_340,
                insert_before: 0,
            })
        );
        assert_eq!(
            instrumental_interlude(&lyrics, 10_000),
            Some(InstrumentalInterlude {
                start_ms: 9_310,
                end_ms: 16_340,
                insert_before: 1,
            })
        );
        assert_eq!(instrumental_interlude(&lyrics, 7_500), None);
        assert_eq!(instrumental_interlude(&lyrics, 9_200), None);
        assert_eq!(instrumental_interlude(&lyrics, 16_500), None);
    }

    #[test]
    fn inserts_interlude_before_upcoming_line_then_removes_it() {
        let insert_at = Some(1);

        assert_eq!(lyric_index_for_display(0, insert_at), Some(0));
        assert_eq!(lyric_index_for_display(1, insert_at), None);
        assert_eq!(lyric_index_for_display(2, insert_at), Some(1));
        assert_eq!(display_index_for_lyric(1, insert_at), 2);
        assert_eq!(lyric_index_for_display(1, None), Some(1));
        assert_eq!(display_index_for_lyric(1, None), 1);
    }

    #[test]
    fn appends_writer_and_provider_attribution_after_lyrics() {
        let lyrics = Lyrics {
            timing: LyricsTiming::Plain,
            source: "Apple (via BiniLyrics)".to_owned(),
            songwriters: vec!["J. Tajor".to_owned()],
            lines: Vec::new(),
        };
        let footer = lyrics_footer_lines(&lyrics);
        let text = |line: &Line<'_>| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        };

        assert_eq!(footer.len(), 3);
        assert_eq!(text(&footer[0]), "");
        assert_eq!(text(&footer[1]), "Written by: J. Tajor");
        assert_eq!(
            text(&footer[2]),
            "Lyrics Provided By: Apple (via BiniLyrics)"
        );
    }

    #[test]
    fn uses_complementary_color_wave_without_underlining() {
        let accent = Color::Rgb(203, 166, 247);
        let highlight = complementary_highlight(accent);
        let spans = render_syllable_wave("hello", 1_500, 1_000, 2_000, accent, highlight);

        assert!(
            perceived_brightness(color_rgb(highlight)) > perceived_brightness(color_rgb(accent))
        );
        assert!(spans.iter().any(|span| span.style.fg == Some(highlight)));
        assert!(
            spans
                .iter()
                .all(|span| !span.style.add_modifier.contains(Modifier::UNDERLINED))
        );
    }

    #[test]
    fn complementary_highlights_are_brighter_for_every_theme() {
        for accent in ACCENT_COLORS {
            let color = accent.color();
            assert!(
                perceived_brightness(color_rgb(complementary_highlight(color)))
                    > perceived_brightness(color_rgb(color)),
                "{} highlight must be brighter",
                accent.name
            );
        }
    }

    #[test]
    fn wave_starts_unlit_and_preserves_grapheme_clusters() {
        let accent = Color::Rgb(203, 166, 247);
        let highlight = complementary_highlight(accent);
        let start = render_syllable_wave("e\u{301}x", 1_000, 1_000, 2_000, accent, highlight);
        let halfway = render_syllable_wave("e\u{301}x", 1_500, 1_000, 2_000, accent, highlight);

        assert_eq!(start.len(), 1);
        assert_eq!(start[0].style.fg, Some(Color::Gray));
        assert_eq!(halfway[0].content.as_ref(), "e\u{301}");
        assert_eq!(halfway[0].style.fg, Some(highlight));
    }

    #[test]
    fn brightens_interlude_dots_as_time_advances() {
        let highlight = Color::Rgb(244, 215, 250);
        let early = render_instrumental_interlude(0, 0, 3_000, highlight);
        let later = render_instrumental_interlude(2_000, 0, 3_000, highlight);

        assert_ne!(early.spans[0].style.fg, later.spans[0].style.fg);
        assert_eq!(later.spans[0].style.fg, Some(highlight));
    }
}
