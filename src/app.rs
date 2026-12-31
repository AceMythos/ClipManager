use chrono::{DateTime, Duration, Local};
use cosmic::iced::core::text::{Ellipsize, EllipsizeHeightLimit, Wrapping};
use cosmic::{
    app::Core,
    iced::{self, futures::SinkExt, Alignment, Length, Subscription},
    theme, widget, Element, Task,
};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use tokio::io::AsyncReadExt;

const APP_ID: &str = "com.github.igris.ClipManager";
const MAX_HISTORY: usize = 10000;
const MAX_AGE_HOURS: i64 = 48;
/// Max expired entries dropped in a single prune pass. A long absence and a
/// forward clock jump look identical at startup, so instead of refusing to prune
/// we cap the blast radius and converge over a few passes.
const PRUNE_BATCH: usize = 200;
const NOTIFICATION_ID: &str = "41042";
const SEARCH_INPUT_ID: &str = "clipboard-search";
const SCROLL_ID: &str = "clipboard-scroll";
/// Rapid copies inside this window collapse into a single disk write.
const SAVE_DEBOUNCE_MS: u64 = 800;
const PANEL_PREVIEW_CHARS: usize = 14;
const POPUP_PREVIEW_CHARS: usize = 120;
const POPUP_WIDTH: f32 = 392.0;
const POPUP_HEIGHT: f32 = 520.0;
const MAX_HTML_BYTES: usize = 1024 * 1024;

/// Mime types we can faithfully re-offer when re-claiming clipboard ownership.
/// A payload offering anything else (text/uri-list, x-special/gnome-copied-files,
/// image/*, ...) must be left alone — re-copying it as plain text destroys the
/// richer types and breaks pasting (e.g. file copies become "Pasted Text.txt").
const SERVABLE_MIME_TYPES: &[&str] = &[
    "text/plain",
    "text/plain;charset=utf-8",
    "text/html",
    "UTF8_STRING",
    "TEXT",
    "STRING",
];

// --- Frost design tokens ---
const RADIUS_POPUP: f32 = 21.0;
const RADIUS_ROW: f32 = 10.0;
const RADIUS_BTN: f32 = 8.0;
const RADIUS_SEARCH: f32 = 11.0;
const SPACING_OUTER: f32 = 16.0;
const HEIGHT_SEARCH: f32 = 38.0;
const ROW_HEIGHT: f32 = 46.0;
const SECTION_HEIGHT: f32 = 34.0;
const DIVIDER_HEIGHT: f32 = 1.0;
/// Used until the scrollable reports its real viewport height.
const LIST_VIEWPORT_FALLBACK: f32 = 411.0;

const ICON_CLIPBOARD: &[u8] = include_bytes!("../assets/icons/clipboard.svg");
const ICON_PRIVATE: &[u8] = include_bytes!("../assets/icons/clipboard-private.svg");
const ICON_SEARCH: &[u8] = include_bytes!("../assets/icons/search.svg");
const ICON_PIN: &[u8] = include_bytes!("../assets/icons/pin.svg");
const ICON_CLEAR: &[u8] = include_bytes!("../assets/icons/clear.svg");
const ICON_CHECK: &[u8] = include_bytes!("../assets/icons/check.svg");
const ICON_CODE: &[u8] = include_bytes!("../assets/icons/code.svg");
const ICON_LINK: &[u8] = include_bytes!("../assets/icons/link.svg");
const ICON_TEXT: &[u8] = include_bytes!("../assets/icons/text.svg");
const ICON_FILE: &[u8] = include_bytes!("../assets/icons/file.svg");
const ICON_COLOR: &[u8] = include_bytes!("../assets/icons/color.svg");
const ICON_MAIL: &[u8] = include_bytes!("../assets/icons/mail.svg");
const ICON_SETTINGS: &[u8] = include_bytes!("../assets/icons/settings.svg");
const ICON_BACK: &[u8] = include_bytes!("../assets/icons/back.svg");

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoryEntry {
    text: String,
    #[serde(default)]
    html: Option<String>,
    kind: EntryKind,
    copied_at: DateTime<Local>,
    pinned: bool,
}

#[derive(Clone, Debug)]
pub struct ClipData {
    text: String,
    html: Option<String>,
    /// False when the source offered mime types we cannot re-serve, so we must
    /// not take clipboard ownership.
    can_serve: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    Text,
    Url,
    Command,
    Code,
    File,
    Color,
    Email,
}

impl EntryKind {
    fn icon(self) -> &'static [u8] {
        match self {
            EntryKind::Text => ICON_TEXT,
            EntryKind::Url => ICON_LINK,
            EntryKind::Command | EntryKind::Code => ICON_CODE,
            EntryKind::File => ICON_FILE,
            EntryKind::Color => ICON_COLOR,
            EntryKind::Email => ICON_MAIL,
        }
    }
}

/// How the applet renders itself in the COSMIC panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PanelDisplay {
    /// Icon plus a short preview of the newest copy.
    #[default]
    IconAndText,
    /// Icon only; hovering still opens the popup.
    IconOnly,
}

#[derive(Default)]
pub struct AppModel {
    core: Core,
    popup: Option<iced::window::Id>,
    history: VecDeque<HistoryEntry>,
    current: String,
    search: String,
    private_mode: bool,
    send_notifications: bool,
    confirm_clear: bool,
    panel_display: PanelDisplay,
    settings_open: bool,
    selected: Option<usize>,
    hovered_row: Option<usize>,
    scroll_offset: f32,
    viewport_height: Option<f32>,
    save_generation: u64,
}

#[derive(Debug, Clone)]
pub enum Message {
    TogglePopup,
    PopupClosed(iced::window::Id),
    ClipChanged(ClipData),
    ActivateEntry(usize),
    TogglePin(usize),
    DeleteEntry(usize),
    ClearHistory,
    SearchChanged(String),
    TogglePrivateMode,
    ToggleSettings,
    Escape,
    MoveSelection(i32),
    ActivateSelected,
    FocusSearch,
    HoverRow { index: usize, entered: bool },
    Scrolled { offset: f32, viewport_height: f32 },
    HistoryLoaded(Vec<HistoryEntry>),
    ConfigLoaded(crate::storage::Config),
    SetPanelDisplay(PanelDisplay),
    SetSendNotifications(bool),
    SaveHistory(u64, Vec<HistoryEntry>),
    PruneTimer,
}

impl cosmic::Application for AppModel {
    type Executor = cosmic::SingleThreadExecutor;
    type Flags = ();
    type Message = Message;
    const APP_ID: &'static str = APP_ID;

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn init(core: Core, _flags: Self::Flags) -> (Self, Task<cosmic::Action<Self::Message>>) {
        let app = Self {
            core,
            send_notifications: true,
            ..Default::default()
        };
        let task = Task::batch(vec![
            Task::perform(async { crate::storage::load_history().await }, |entries| {
                cosmic::Action::from(Message::HistoryLoaded(entries))
            }),
            Task::perform(async { crate::storage::load_config().await }, |config| {
                cosmic::Action::from(Message::ConfigLoaded(config))
            }),
        ]);
        (app, task)
    }

    fn on_close_requested(&self, id: iced::window::Id) -> Option<Message> {
        Some(Message::PopupClosed(id))
    }

    fn view(&self) -> Element<'_, Self::Message> {
        let suggested = self.core.applet.suggested_size(false);
        let icon = custom_icon(
            if self.private_mode {
                ICON_PRIVATE
            } else {
                ICON_CLIPBOARD
            },
            suggested.1.saturating_sub(4),
        );

        let content: Element<'_, Message> = match self.panel_display {
            PanelDisplay::IconOnly => icon.into(),
            PanelDisplay::IconAndText => {
                let preview = if self.private_mode {
                    "Private".to_string()
                } else {
                    panel_preview(&self.current)
                };
                widget::row::with_children(vec![
                    icon.into(),
                    widget::text::caption(preview).size(13).into(),
                ])
                .spacing(7)
                .align_y(Alignment::Center)
                .into()
            }
        };

        let btn = self
            .core
            .applet
            .button_from_element(content, true)
            .width(Length::Shrink)
            .on_press(Message::TogglePopup);

        self.core.applet.autosize_window(btn).into()
    }

    fn view_window(&self, _id: iced::window::Id) -> Element<'_, Self::Message> {
        if self.settings_open {
            return self.settings_view();
        }

        let filtered_entries = self.filtered_entries();

        let search = widget::text_input::text_input("Search clipboard", &self.search)
            .id(cosmic::iced::core::id::Id::new(SEARCH_INPUT_ID))
            .on_input(Message::SearchChanged)
            .padding([7, 2])
            .size(14)
            .width(Length::Fill)
            .style(theme::TextInput::Inline);

        let search_bar = widget::container(
            widget::row::with_children(vec![
                custom_icon(ICON_SEARCH, 17).into(),
                search.into(),
            ])
            .spacing(9)
            .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .height(Length::Fixed(HEIGHT_SEARCH))
        .padding([0, 12])
        .style(search_shell_style);

        let search_section = widget::container(search_bar)
            .width(Length::Fill)
            .padding([14, 14, 4, 14]);

        let mut list_children: Vec<Element<'_, Message>> = Vec::new();
        if filtered_entries.is_empty() {
            list_children.push(self.empty_state());
        } else {
            let has_pinned = filtered_entries.iter().any(|(_, e)| e.pinned);
            let has_normal = filtered_entries.iter().any(|(_, e)| !e.pinned);

            let mut added_pinned = false;
            let mut added_normal = false;

            for (index, entry) in &filtered_entries {
                if has_pinned && entry.pinned && !added_pinned {
                    list_children.push(section_header("Pinned"));
                    added_pinned = true;
                }
                if has_normal && !entry.pinned && !added_normal {
                    if added_pinned {
                        let div = widget::container(
                            widget::Space::new()
                                .width(Length::Fill)
                                .height(Length::Fixed(DIVIDER_HEIGHT)),
                        )
                        .width(Length::Fill)
                        .padding([0, 12])
                        .style(divider_style);
                        list_children.push(div.into());
                    }
                    list_children.push(section_header("Recent"));
                    added_normal = true;
                }
                list_children.push(self.history_row(entry, *index));
            }
        }

        let scrollable = widget::scrollable(
            widget::column::with_children(list_children).spacing(0),
        )
        .id(cosmic::iced::core::id::Id::new(SCROLL_ID))
        .on_scroll(|viewport| Message::Scrolled {
            offset: viewport.absolute_offset().y,
            viewport_height: viewport.bounds().height,
        })
        .height(Length::Fill)
        .width(Length::Fill)
        .class(theme::style::iced::Scrollable::Minimal);

        let scroll_area = widget::container(scrollable)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding([0, 7, 8, 7]);

        let content = widget::column::with_children(vec![
            search_section.into(),
            scroll_area.into(),
            self.footer(filtered_entries.len()),
        ])
        .spacing(0);

        self.core
            .applet
            .popup_container(
                widget::container(content)
                    .padding(0)
                    .width(Length::Fill)
                    .height(Length::Fixed(POPUP_HEIGHT))
                    .style(popup_style),
            )
            .limits(popup_limits())
            .into()
    }

    fn style(&self) -> Option<cosmic::iced::theme::Style> {
        Some(cosmic::applet::style())
    }

    fn subscription(&self) -> Subscription<Self::Message> {
        Subscription::batch(vec![
            clip_sub().map(Message::ClipChanged),
            prune_sub().map(|_| Message::PruneTimer),
            key_sub(),
            signal_sub(),
        ])
    }

    fn update(&mut self, message: Self::Message) -> Task<cosmic::Action<Self::Message>> {
        match message {
            Message::TogglePopup => {
                if let Some(id) = self.popup.take() {
                    return cosmic::iced::platform_specific::shell::commands::popup::destroy_popup(id);
                }

                let new_id = iced::window::Id::unique();
                self.popup.replace(new_id);
                self.search.clear();
                self.selected = None;
                self.hovered_row = None;

                let Some(main_window_id) = self.core.main_window_id() else {
                    tracing::error!("no main window id; cannot open popup");
                    self.popup = None;
                    return Task::none();
                };

                let mut settings = self.core.applet.get_popup_settings(
                    main_window_id,
                    new_id,
                    Some((POPUP_WIDTH as u32, POPUP_HEIGHT as u32)),
                    None,
                    None,
                );
                settings.positioner.size_limits = popup_limits();

                let mut tasks = vec![
                    cosmic::iced::platform_specific::shell::commands::popup::get_popup(settings),
                ];
                tasks.push(iced::window::enable_blur(new_id));
                tasks.push(
                    widget::text_input::focus(cosmic::iced::core::id::Id::new(SEARCH_INPUT_ID))
                        .map(cosmic::Action::App),
                );
                return Task::batch(tasks);
            }
            Message::PopupClosed(id) => {
                if self.popup.as_ref() == Some(&id) {
                    self.popup = None;
                    self.confirm_clear = false;
                    self.settings_open = false;
                    self.hovered_row = None;
                }
            }
            Message::ClipChanged(data) => {
                let cleaned = data.text.trim().to_string();
                if cleaned.is_empty() || cleaned == self.current {
                    return Task::none();
                }

                self.current = cleaned.clone();
                self.selected = None;

                if self.private_mode {
                    return Task::none();
                }

                let kind = detect_kind(&cleaned);
                let pinned = self
                    .history
                    .iter()
                    .find(|entry| entry.text == cleaned)
                    .map(|entry| entry.pinned)
                    .unwrap_or(false);

                self.history.retain(|entry| entry.text != cleaned);
                let html = data.html.clone();
                self.history.push_front(HistoryEntry {
                    text: cleaned,
                    html,
                    kind,
                    copied_at: Local::now(),
                    pinned,
                });

                self.prune_expired();

                while self.history.len() > MAX_HISTORY {
                    if let Some(idx) = self.history.iter().rposition(|e| !e.pinned) {
                        self.history.remove(idx);
                    } else {
                        break;
                    }
                }

                let claim_clipboard = if data.can_serve {
                    let current_text = self.current.clone();
                    let current_html = data.html.clone();
                    Task::perform(
                        async move {
                            wl_copy(&current_text, current_html.as_deref()).await;
                        },
                        |_| cosmic::Action::None,
                    )
                } else {
                    tracing::info!("leaving clipboard with original owner (unservable mime types)");
                    Task::none()
                };

                let mut tasks = vec![self.schedule_save_debounced()];
                if self.send_notifications {
                    tasks.push(notify_task(
                        "Copied to clipboard",
                        &entry_preview(&self.current),
                        "edit-paste-symbolic",
                    ));
                }
                tasks.push(claim_clipboard);
                return Task::batch(tasks);
            }
            Message::ActivateEntry(i) => {
                if let Some(entry) = self.history.get(i) {
                    let entry_text = entry.text.clone();
                    let entry_html = entry.html.clone();
                    self.current = entry_text.clone();
                    return Task::perform(
                        async move {
                            wl_copy(&entry_text, entry_html.as_deref()).await;
                        },
                        |_| cosmic::Action::None,
                    );
                }
            }
            Message::TogglePin(i) => {
                if let Some(entry) = self.history.get(i) {
                    let new_pinned = !entry.pinned;

                    let notification_task = if self.send_notifications {
                        let (summary, icon) = if new_pinned {
                            ("Pinned to clipboard", "cpin-filled-symbolic")
                        } else {
                            ("Unpinned from clipboard", "cpin-outline-symbolic")
                        };
                        let body = entry_preview(&entry.text);
                        Some(notify_task(summary, &body, icon))
                    } else {
                        None
                    };

                    if let Some(entry) = self.history.get_mut(i) {
                        entry.pinned = new_pinned;
                    }
                    self.selected = None;

                    let mut tasks = vec![self.schedule_save()];
                    tasks.extend(notification_task);

                    return Task::batch(tasks);
                }
                return self.schedule_save();
            }
            Message::DeleteEntry(i) => {
                self.selected = None;
                self.hovered_row = None;
                let is_pinned = self.history.get(i).is_some_and(|e| e.pinned);
                if !is_pinned {
                    if let Some(removed) = self.history.remove(i) {
                        if removed.text == self.current {
                            self.current = self
                                .history
                                .front()
                                .map(|entry| entry.text.clone())
                                .unwrap_or_default();
                        }
                    }
                }
                return self.schedule_save();
            }
            Message::ClearHistory => {
                if self.confirm_clear {
                    self.history.retain(|e| e.pinned);
                    self.selected = None;
                    self.hovered_row = None;
                    if !self.history.iter().any(|e| e.text == self.current) {
                        self.current.clear();
                    }
                    self.confirm_clear = false;
                    return self.schedule_save();
                } else {
                    self.confirm_clear = true;
                }
            }
            Message::PruneTimer => {
                if self.prune_expired() {
                    return self.schedule_save();
                }
            }
            Message::SearchChanged(value) => {
                self.search = value;
                self.confirm_clear = false;
                self.selected = None;
                self.hovered_row = None;
            }
            Message::TogglePrivateMode => {
                self.private_mode = !self.private_mode;
            }
            Message::ToggleSettings => {
                self.settings_open = !self.settings_open;
                self.confirm_clear = false;
                self.hovered_row = None;
            }
            Message::SetSendNotifications(on) => {
                self.send_notifications = on;
                let config = crate::storage::Config {
                    panel_display: self.panel_display,
                    send_notifications: on,
                };
                return Task::perform(
                    async move { crate::storage::save_config(config).await },
                    |_| cosmic::Action::None,
                );
            }
            Message::Escape => {
                if self.popup.is_none() {
                    return Task::none();
                }
                if self.settings_open {
                    self.settings_open = false;
                    return widget::text_input::focus(cosmic::iced::core::id::Id::new(
                        SEARCH_INPUT_ID,
                    ))
                    .map(cosmic::Action::App);
                }
                if !self.search.is_empty() {
                    self.search.clear();
                    self.selected = None;
                    return widget::text_input::focus(cosmic::iced::core::id::Id::new(
                        SEARCH_INPUT_ID,
                    ))
                    .map(cosmic::Action::App);
                }
                if let Some(id) = self.popup.take() {
                    self.confirm_clear = false;
                    return cosmic::iced::platform_specific::shell::commands::popup::destroy_popup(
                        id,
                    );
                }
            }
            Message::MoveSelection(delta) => {
                if self.popup.is_some() && !self.settings_open {
                    if let Some(target) = self.move_selection(delta) {
                        return cosmic::iced::widget::scrollable::scroll_to(
                            cosmic::iced::core::id::Id::new(SCROLL_ID),
                            cosmic::iced::widget::scrollable::AbsoluteOffset {
                                x: None,
                                y: Some(target),
                            },
                        )
                        .map(cosmic::Action::App);
                    }
                }
            }
            Message::ActivateSelected => {
                if self.popup.is_none() || self.settings_open {
                    return Task::none();
                }
                let index = self
                    .selected
                    .or_else(|| self.filtered_entries().first().map(|(index, _)| *index));
                if let Some(index) = index {
                    let close = self
                        .popup
                        .take()
                        .map(cosmic::iced::platform_specific::shell::commands::popup::destroy_popup)
                        .unwrap_or_else(Task::none);
                    let activate = self.update(Message::ActivateEntry(index));
                    return Task::batch(vec![activate, close]);
                }
            }
            Message::FocusSearch => {
                if self.popup.is_some() && !self.settings_open {
                    return widget::text_input::focus(cosmic::iced::core::id::Id::new(
                        SEARCH_INPUT_ID,
                    ))
                    .map(cosmic::Action::App);
                }
            }
            Message::HoverRow { index, entered } => {
                if entered {
                    self.hovered_row = Some(index);
                } else if self.hovered_row == Some(index) {
                    self.hovered_row = None;
                }
            }
            Message::Scrolled {
                offset,
                viewport_height,
            } => {
                self.scroll_offset = offset;
                self.viewport_height = Some(viewport_height);
            }
            Message::HistoryLoaded(entries) => {
                self.history = VecDeque::from(entries);
                self.selected = None;
                self.hovered_row = None;
                let needs_save = self.prune_expired();
                self.current = self
                    .history
                    .front()
                    .map(|e| e.text.clone())
                    .unwrap_or_default();
                if needs_save {
                    return self.schedule_save();
                }
            }
            Message::ConfigLoaded(config) => {
                self.panel_display = config.panel_display;
                self.send_notifications = config.send_notifications;
            }
            Message::SetPanelDisplay(display) => {
                self.panel_display = display;
                let config = crate::storage::Config {
                    panel_display: display,
                    send_notifications: self.send_notifications,
                };
                return Task::perform(
                    async move { crate::storage::save_config(config).await },
                    |_| cosmic::Action::None,
                );
            }
            Message::SaveHistory(generation, entries) => {
                if generation == self.save_generation {
                    return Task::perform(
                        async move { crate::storage::save_history(&entries).await },
                        |_| cosmic::Action::None,
                    );
                }
            }
        }

        Task::none()
    }
}

/// Indices of expired unpinned entries, newest-first, capped at [`PRUNE_BATCH`].
/// Oldest entries sit at the tail of the newest-first deque, so the caller
/// reverse-iterates to keep indices valid.
fn expired_unpinned_indices(history: &VecDeque<HistoryEntry>, cutoff: DateTime<Local>) -> Vec<usize> {
    history
        .iter()
        .enumerate()
        .filter(|(_, e)| !e.pinned && e.copied_at <= cutoff)
        .map(|(i, _)| i)
        .take(PRUNE_BATCH)
        .collect()
}

fn count_expired_unpinned(history: &VecDeque<HistoryEntry>, cutoff: DateTime<Local>) -> usize {
    history
        .iter()
        .filter(|e| !e.pinned && e.copied_at <= cutoff)
        .count()
}

impl AppModel {
    fn prune_expired(&mut self) -> bool {
        let cutoff = Local::now() - Duration::hours(MAX_AGE_HOURS);
        let before = self.history.len();

        let total_expired = count_expired_unpinned(&self.history, cutoff);
        let victims = expired_unpinned_indices(&self.history, cutoff);

        for i in victims.into_iter().rev() {
            self.history.remove(i);
        }

        if total_expired > PRUNE_BATCH {
            tracing::info!(
                "prune hit the {PRUNE_BATCH} cap ({total_expired} expired); remainder drops on the next pass"
            );
        }

        let removed = before - self.history.len();
        if removed > 0 {
            tracing::info!("pruned {removed} expired entries (kept {})", self.history.len());
            if !self.history.front().map(|e| e.text == self.current).unwrap_or(false) {
                self.current = self.history.front().map(|e| e.text.clone()).unwrap_or_default();
            }
            true
        } else {
            false
        }
    }

    fn move_selection(&mut self, delta: i32) -> Option<f32> {
        let (visible, layout) = {
            let entries = self.filtered_entries();
            (
                entries.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
                entries
                    .iter()
                    .map(|(index, entry)| (*index, entry.pinned))
                    .collect::<Vec<_>>(),
            )
        };

        if visible.is_empty() {
            self.selected = None;
            return None;
        }

        let next = match self
            .selected
            .and_then(|selected| visible.iter().position(|index| *index == selected))
        {
            Some(position) => {
                (position as i32 + delta).clamp(0, visible.len() as i32 - 1) as usize
            }
            None if delta > 0 => 0,
            None => visible.len() - 1,
        };

        let selected = visible[next];
        let top = row_offset(&layout, selected);
        self.selected = Some(selected);
        let top = top?;
        let viewport = self.viewport_height.unwrap_or(LIST_VIEWPORT_FALLBACK);
        let bottom = top + ROW_HEIGHT;

        if top < self.scroll_offset {
            Some(top)
        } else if bottom > self.scroll_offset + viewport {
            Some(bottom - viewport)
        } else {
            None
        }
    }

    fn schedule_save(&mut self) -> Task<cosmic::Action<Message>> {
        self.save_generation = self.save_generation.wrapping_add(1);
        let entries: Vec<HistoryEntry> = self.history.iter().cloned().collect();
        Task::perform(
            async move { crate::storage::save_history(&entries).await },
            |_| cosmic::Action::None,
        )
    }

    /// Coalesce rapid copies into one disk write. The newest schedule wins;
    /// older snapshots are dropped once their generation no longer matches.
    fn schedule_save_debounced(&mut self) -> Task<cosmic::Action<Message>> {
        self.save_generation = self.save_generation.wrapping_add(1);
        let generation = self.save_generation;
        let entries: Vec<HistoryEntry> = self.history.iter().cloned().collect();
        Task::perform(
            async move {
                tokio::time::sleep(std::time::Duration::from_millis(SAVE_DEBOUNCE_MS)).await;
                (generation, entries)
            },
            |(generation, entries)| cosmic::Action::from(Message::SaveHistory(generation, entries)),
        )
    }

    fn filtered_entries(&self) -> Vec<(usize, &HistoryEntry)> {
        let query = self.search.trim().to_lowercase();
        let filtered_entries: Vec<_> = self
            .history
            .iter()
            .enumerate()
            .filter(|(_, entry)| query.is_empty() || entry.text.to_lowercase().contains(&query))
            .collect();

        let mut pinned = Vec::new();
        let mut normal = Vec::new();

        for entry in filtered_entries {
            if entry.1.pinned {
                pinned.push(entry);
            } else {
                normal.push(entry);
            }
        }

        pinned.into_iter().chain(normal).collect()
    }

    fn empty_state(&self) -> Element<'_, Message> {
        let (title, caption) = if self.history.is_empty() {
            ("Nothing copied yet", "Anything you copy will appear here.")
        } else {
            ("No results", "Try a different search term.")
        };

        let icon = widget::container(custom_icon(ICON_CLIPBOARD, 36))
            .style(|theme| {
                let on: iced::Color = theme.cosmic().background(false).on.into();
                iced::widget::container::Style {
                    text_color: Some(iced::Color { a: 0.38, ..on }),
                    icon_color: Some(iced::Color { a: 0.38, ..on }),
                    ..Default::default()
                }
            });

        widget::container(
            widget::column::with_children(vec![
                icon.into(),
                widget::Space::new().height(Length::Fixed(14.0)).into(),
                widget::text::heading(title).size(16).into(),
                widget::Space::new().height(Length::Fixed(4.0)).into(),
                widget::text::caption(caption).size(13).into(),
            ])
            .width(Length::Fill)
            .align_x(Alignment::Center),
        )
        .width(Length::Fill)
        .padding([44, 0])
        .style(popup_text_style)
        .into()
    }

    fn footer(&self, result_count: usize) -> Element<'_, Message> {
        let divider = widget::container(
            widget::Space::new()
                .width(Length::Fill)
                .height(Length::Fixed(DIVIDER_HEIGHT)),
        )
        .width(Length::Fill)
        .padding([0, SPACING_OUTER as u16])
        .style(divider_style);

        let info = widget::container(widget::text::caption(format!("{result_count} items")).size(13))
            .style(|theme| {
                let on: iced::Color = theme.cosmic().background(false).on.into();
                iced::widget::container::Style {
                    text_color: Some(iced::Color { a: 0.72, ..on }),
                    ..Default::default()
                }
            });

        let private_toggle = widget::row::with_children(vec![
            widget::text::body("Private mode").size(13).into(),
            widget::toggler(self.private_mode)
                .size(28)
                .on_toggle(|_| Message::TogglePrivateMode)
                .into(),
        ])
        .spacing(8)
        .align_y(Alignment::Center);

        let inner = widget::row::with_children(vec![
            info.into(),
            widget::Space::new().width(Length::Fill).into(),
            private_toggle.into(),
            widget::Space::new().width(Length::Fixed(6.0)).into(),
            icon_button(ICON_CLEAR, self.confirm_clear)
                .on_press(Message::ClearHistory)
                .into(),
            widget::Space::new().width(Length::Fixed(2.0)).into(),
            icon_button(ICON_SETTINGS, false)
                .on_press(Message::ToggleSettings)
                .into(),
        ])
        .align_y(Alignment::Center);

        widget::column::with_children(vec![
            divider.into(),
            widget::container(inner)
                .width(Length::Fill)
                .padding([10, SPACING_OUTER as u16])
                .into(),
        ])
        .into()
    }

    fn settings_view(&self) -> Element<'_, Message> {
        let header = widget::row::with_children(vec![
            icon_button(ICON_BACK, false)
                .on_press(Message::ToggleSettings)
                .into(),
            widget::text::heading("Settings").size(16).into(),
        ])
        .spacing(8)
        .align_y(Alignment::Center);

        let preview_on = matches!(self.panel_display, PanelDisplay::IconAndText);
        let panel_toggle = widget::settings::item(
            "Show preview text in panel",
            widget::toggler(preview_on).on_toggle(|on| {
                Message::SetPanelDisplay(if on {
                    PanelDisplay::IconAndText
                } else {
                    PanelDisplay::IconOnly
                })
            }),
        );

        let panel_hint = widget::container(
            widget::text::caption("The panel icon opens this popup in both modes.").size(12),
        )
        .padding([0, 12]);

        let notif_toggle = widget::settings::item(
            "Show notifications",
            widget::toggler(self.send_notifications).on_toggle(|on| {
                Message::SetSendNotifications(on)
            }),
        );

        let notif_hint = widget::container(
            widget::text::caption("Show a notification with the copied text.").size(12),
        )
        .padding([0, 12]);

        let divider = widget::container(
            widget::Space::new()
                .width(Length::Fill)
                .height(Length::Fixed(DIVIDER_HEIGHT)),
        )
        .width(Length::Fill)
        .style(divider_style);

        let content = widget::column::with_children(vec![
            header.into(),
            widget::Space::new().height(Length::Fixed(14.0)).into(),
            panel_toggle.into(),
            panel_hint.into(),
            widget::Space::new().height(Length::Fixed(10.0)).into(),
            divider.into(),
            widget::Space::new().height(Length::Fixed(10.0)).into(),
            notif_toggle.into(),
            notif_hint.into(),
        ]);

        self.core
            .applet
            .popup_container(
                widget::container(content)
                    .padding(SPACING_OUTER)
                    .width(Length::Fill)
                    .height(Length::Fixed(POPUP_HEIGHT))
                    .style(popup_style),
            )
            .limits(popup_limits())
            .into()
    }

    fn history_row(&self, entry: &HistoryEntry, index: usize) -> Element<'_, Message> {
        let is_active = entry.text == self.current;
        let is_selected = self.selected == Some(index);
        let is_hovered = self.hovered_row == Some(index);
        let reveal_actions = is_hovered || is_selected;

        let leading = widget::container(custom_icon(
            if is_active {
                ICON_CHECK
            } else {
                entry.kind.icon()
            },
            18,
        ))
        .style(move |theme| {
            let cosmic = theme.cosmic();
            let on: iced::Color = cosmic.background(false).on.into();
            let accent: iced::Color = cosmic.accent.base.into();
            let color = if is_active || is_selected {
                accent
            } else {
                iced::Color { a: 0.8, ..on }
            };
            iced::widget::container::Style {
                text_color: Some(color),
                icon_color: Some(color),
                ..Default::default()
            }
        });

        let activate = widget::button::custom(
            widget::row::with_children(vec![
                leading.into(),
                widget::text::body(entry_preview(&entry.text))
                    .size(14)
                    .width(Length::Fill)
                    .wrapping(Wrapping::None)
                    .ellipsize(Ellipsize::End(EllipsizeHeightLimit::Lines(1)))
                    .into(),
            ])
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .padding([0, 9])
        .height(Length::Fixed(ROW_HEIGHT))
        .width(Length::Fill)
        .class(theme::Button::Custom {
            active: Box::new(|focused, theme| row_activate_style(theme, focused)),
            disabled: Box::new(|theme| row_activate_style(theme, false)),
            hovered: Box::new(|_focused, theme| row_activate_style(theme, false)),
            pressed: Box::new(|_focused, theme| row_activate_style(theme, false)),
        })
        .on_press(Message::ActivateEntry(index));

        let trailing: Element<'_, Message> = if reveal_actions {
            let mut action_children: Vec<Element<'_, Message>> = vec![
                icon_button(ICON_PIN, entry.pinned)
                    .on_press(Message::TogglePin(index))
                    .into(),
            ];
            if !entry.pinned {
                action_children.push(
                    icon_button(ICON_CLEAR, false)
                        .on_press(Message::DeleteEntry(index))
                        .into(),
                );
            }
            widget::row::with_children(action_children)
                .spacing(2)
                .align_y(Alignment::Center)
                .into()
        } else {
            widget::container(widget::text::caption(time_ago(entry.copied_at)).size(12))
                .padding([0, 10])
                .style(move |theme| {
                    let cosmic = theme.cosmic();
                    let on: iced::Color = cosmic.background(false).on.into();
                    let accent: iced::Color = cosmic.accent.base.into();
                    let color = if is_active {
                        accent
                    } else {
                        iced::Color { a: 0.65, ..on }
                    };
                    iced::widget::container::Style {
                        text_color: Some(color),
                        ..Default::default()
                    }
                })
                .into()
        };

        let row = widget::container(
            widget::row::with_children(vec![activate.into(), trailing])
                .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .height(Length::Fixed(ROW_HEIGHT))
        .style(move |theme| row_style(theme, is_active, is_selected, is_hovered));

        widget::mouse_area(row)
            .on_enter(Message::HoverRow {
                index,
                entered: true,
            })
            .on_exit(Message::HoverRow {
                index,
                entered: false,
            })
            .into()
    }
}

fn row_offset(entries: &[(usize, bool)], target: usize) -> Option<f32> {
    let has_pinned = entries.iter().any(|(_, pinned)| *pinned);
    let has_normal = entries.iter().any(|(_, pinned)| !*pinned);
    let mut y = 0.0;
    let mut added_pinned = false;
    let mut added_normal = false;

    for (index, pinned) in entries {
        if has_pinned && *pinned && !added_pinned {
            y += SECTION_HEIGHT;
            added_pinned = true;
        }
        if has_normal && !*pinned && !added_normal {
            if added_pinned {
                y += DIVIDER_HEIGHT;
            }
            y += SECTION_HEIGHT;
            added_normal = true;
        }

        if *index == target {
            return Some(y);
        }
        y += ROW_HEIGHT;
    }

    None
}

fn popup_limits() -> iced::Limits {
    iced::Limits::NONE
        .min_width(POPUP_WIDTH)
        .max_width(POPUP_WIDTH)
        .min_height(POPUP_HEIGHT)
        .max_height(POPUP_HEIGHT)
}

fn custom_icon(bytes: &'static [u8], size: u16) -> widget::icon::Icon {
    widget::icon::from_svg_bytes(bytes)
        .symbolic(true)
        .icon()
        .size(size)
}

fn row_style(
    theme: &cosmic::Theme,
    active: bool,
    selected: bool,
    hovered: bool,
) -> iced::widget::container::Style {
    let on: iced::Color = theme.cosmic().background(false).on.into();
    let dark = theme.theme_type.is_dark();
    let alpha = if selected {
        if dark { 0.14 } else { 0.11 }
    } else if active {
        if dark { 0.10 } else { 0.08 }
    } else if hovered {
        if dark { 0.07 } else { 0.055 }
    } else {
        0.0
    };

    iced::widget::container::Style {
        background: (alpha > 0.0).then_some(iced::Background::Color(iced::Color { a: alpha, ..on })),
        text_color: Some(on),
        icon_color: Some(on),
        border: iced::Border {
            radius: RADIUS_ROW.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn row_activate_style(theme: &cosmic::Theme, focused: bool) -> widget::button::Style {
    let on: iced::Color = theme.cosmic().background(false).on.into();
    widget::button::Style {
        background: focused.then_some(iced::Background::Color(iced::Color {
            a: if theme.theme_type.is_dark() { 0.07 } else { 0.055 },
            ..on
        })),
        border_radius: RADIUS_ROW.into(),
        text_color: Some(on),
        icon_color: Some(on),
        ..Default::default()
    }
}

fn icon_button<'a>(icon_bytes: &'static [u8], active: bool) -> widget::Button<'a, Message> {
    widget::button::custom(custom_icon(icon_bytes, 18))
        .class(theme::Button::Custom {
            active: Box::new(move |focused, theme| {
                icon_button_style(theme, active, focused, false)
            }),
            disabled: Box::new(move |theme| icon_button_style(theme, active, false, false)),
            hovered: Box::new(move |_focused, theme| {
                icon_button_style(theme, active, true, false)
            }),
            pressed: Box::new(move |_focused, theme| {
                icon_button_style(theme, active, true, true)
            }),
        })
        .padding([6, 6])
}

fn icon_button_style(
    theme: &cosmic::Theme,
    active: bool,
    highlighted: bool,
    pressed: bool,
) -> widget::button::Style {
    let on: iced::Color = theme.cosmic().background(false).on.into();
    let accent: iced::Color = theme.cosmic().accent.base.into();
    let alpha = if pressed {
        0.14
    } else if highlighted {
        0.08
    } else {
        0.0
    };

    widget::button::Style {
        background: (alpha > 0.0).then_some(iced::Background::Color(iced::Color { a: alpha, ..on })),
        border_radius: RADIUS_BTN.into(),
        border_width: 0.0,
        text_color: Some(on),
        icon_color: Some(if active { accent } else { on }),
        ..Default::default()
    }
}

fn section_header(label: &'static str) -> Element<'static, Message> {
    widget::container(
        widget::text::caption_heading(label)
            .size(12)
            .width(Length::Fill),
    )
    .padding([10, 12, 4, 12])
    .width(Length::Fill)
    .height(Length::Fixed(SECTION_HEIGHT))
    .style(|theme| {
        let on: iced::Color = theme.cosmic().background(false).on.into();
        iced::widget::container::Style {
            text_color: Some(iced::Color { a: 0.72, ..on }),
            ..Default::default()
        }
    })
    .into()
}

fn popup_style(theme: &cosmic::Theme) -> iced::widget::container::Style {
    let cosmic = theme.cosmic();
    let on: iced::Color = cosmic.background(false).on.into();
    let dark = theme.theme_type.is_dark();
    let high_contrast = theme.theme_type.is_high_contrast();

    let base: iced::Color = if theme.transparent && !high_contrast {
        cosmic.background(true).base.into()
    } else {
        cosmic.background(false).base.into()
    };
    let bg = iced::Background::Color(if theme.transparent && !high_contrast {
        iced::Color {
            a: if dark { 0.67 } else { 0.73 },
            ..base
        }
    } else {
        iced::Color { a: 1.0, ..base }
    });

    iced::widget::container::Style {
        background: Some(bg),
        text_color: Some(on),
        icon_color: Some(on),
        border: iced::Border {
            radius: RADIUS_POPUP.into(),
            width: 1.0,
            color: iced::Color {
                a: if dark { 0.13 } else { 0.11 },
                ..on
            },
        },
        shadow: iced::Shadow {
            color: iced::Color::from_rgba(0.0, 0.0, 0.0, if dark { 0.22 } else { 0.15 }),
            offset: iced::Vector::new(0.0, 5.0),
            blur_radius: 16.0,
        },
        ..Default::default()
    }
}

fn popup_text_style(theme: &cosmic::Theme) -> iced::widget::container::Style {
    let on: iced::Color = theme.cosmic().background(false).on.into();
    iced::widget::container::Style {
        text_color: Some(on),
        icon_color: Some(on),
        ..Default::default()
    }
}

fn divider_style(theme: &cosmic::Theme) -> iced::widget::container::Style {
    let on: iced::Color = theme.cosmic().background(false).on.into();
    iced::widget::container::Style {
        background: Some(iced::Background::Color(iced::Color {
            a: if theme.theme_type.is_dark() { 0.10 } else { 0.08 },
            ..on
        })),
        ..Default::default()
    }
}

fn search_shell_style(theme: &cosmic::Theme) -> iced::widget::container::Style {
    let on: iced::Color = theme.cosmic().background(false).on.into();

    iced::widget::container::Style {
        background: Some(iced::Background::Color(iced::Color { a: 0.06, ..on })),
        text_color: Some(on),
        icon_color: Some(on),
        border: iced::Border {
            radius: RADIUS_SEARCH.into(),
            width: 1.0,
            color: iced::Color { a: 0.12, ..on },
        },
        ..Default::default()
    }
}


fn detect_kind(text: &str) -> EntryKind {
    let trimmed = text.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        EntryKind::Url
    } else if trimmed.contains('\n') || trimmed.contains("fn ") || trimmed.contains("let ") {
        EntryKind::Code
    } else if trimmed.starts_with("file://")
        || trimmed.starts_with('/')
        || trimmed.starts_with("~/")
    {
        // cosmic-files puts the bare path in text/plain on a file copy
        EntryKind::File
    } else if trimmed.starts_with("#") || trimmed.starts_with("rgb") || trimmed.starts_with("hsl") {
        EntryKind::Color
    } else if trimmed.contains('@') && trimmed.contains('.') {
        EntryKind::Email
    } else {
        EntryKind::Text
    }
}

fn key_sub() -> Subscription<Message> {
    use cosmic::iced::{
        event::{self, Event},
        keyboard::{key::Named, Event as KeyboardEvent, Key},
    };

    event::listen_raw(|event, _status, _window| {
        let Event::Keyboard(KeyboardEvent::KeyPressed { key, modifiers, .. }) = event else {
            return None;
        };

        match key {
            Key::Named(Named::Escape) => Some(Message::Escape),
            Key::Named(Named::ArrowUp) => Some(Message::MoveSelection(-1)),
            Key::Named(Named::ArrowDown) => Some(Message::MoveSelection(1)),
            Key::Named(Named::Enter) => Some(Message::ActivateSelected),
            Key::Character(c) if modifiers.control() && c.eq_ignore_ascii_case("n") => {
                Some(Message::MoveSelection(1))
            }
            Key::Character(c) if modifiers.control() && c.eq_ignore_ascii_case("p") => {
                Some(Message::MoveSelection(-1))
            }
            Key::Character(c) if modifiers.control() && c.eq_ignore_ascii_case("f") => {
                Some(Message::FocusSearch)
            }
            _ => None,
        }
    })
}

fn clip_sub() -> Subscription<ClipData> {
    Subscription::run(|| {
        iced::stream::channel(
            100,
            |mut out: iced::futures::channel::mpsc::Sender<ClipData>| async move {
                // wl-paste --watch fires once on start and once per selection change.
                // The command must drain stdin: wl-paste feeds it the clipboard data,
                // and exiting early closes the transfer fd. The clipboard owner then
                // gets EPIPE, which wl-clipboard-rs treats as fatal and drops the
                // selection (clearing the clipboard). After draining, print a byte so
                // the watcher loop below still gets one trigger per change.
                let mut child = match tokio::process::Command::new("wl-paste")
                    .arg("--watch")
                    .arg("sh")
                    .arg("-c")
                    .arg("cat >/dev/null; echo x")
                    .stdout(std::process::Stdio::piped())
                    .spawn()
                {
                    Ok(child) => child,
                    Err(e) => {
                        tracing::error!("failed to spawn wl-paste --watch: {e}");
                        return;
                    }
                };

                let Some(mut stdout) = child.stdout.take() else {
                    tracing::error!("wl-paste --watch produced no stdout");
                    return;
                };

                let mut buf = [0u8; 64];
                let mut last_seen = String::new();

                loop {
                    match stdout.read(&mut buf).await {
                        Ok(0) => {
                            tracing::warn!("wl-paste --watch exited; clipboard watching stopped");
                            break;
                        }
                        Err(e) => {
                            tracing::error!("wl-paste --watch read failed: {e}");
                            break;
                        }
                        Ok(_) => {
                            if let Some(data) = read_clipboard().await {
                                if !data.text.is_empty() && data.text != last_seen {
                                    last_seen = data.text.clone();
                                    let _ = out.send(data).await;
                                }
                            }
                        }
                    }
                }
            },
        )
    })
}

/// True when every offered mime type can be faithfully re-served by [`wl_copy`].
/// If any type is outside [`SERVABLE_MIME_TYPES`], taking clipboard ownership
/// would silently drop it.
fn can_serve_mime_types(types: &str) -> bool {
    types
        .lines()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .all(|t| SERVABLE_MIME_TYPES.iter().any(|s| s.eq_ignore_ascii_case(t)))
}

async fn read_clipboard() -> Option<ClipData> {
    let types_output = tokio::process::Command::new("wl-paste")
        .arg("--list-types")
        .output()
        .await
        .ok()?;
    if !types_output.status.success() {
        return None;
    }
    let types = String::from_utf8_lossy(&types_output.stdout);
    let has_plain = types.lines().any(|t| t.starts_with("text/plain"));
    let has_html = types.lines().any(|t| t.starts_with("text/html"));
    if !has_plain && !has_html {
        return None;
    }

    let can_serve = can_serve_mime_types(&types);

    let text = if has_plain {
        let out = tokio::process::Command::new("wl-paste")
            .arg("--no-newline")
            .output()
            .await
            .ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8_lossy(&out.stdout).to_string()
    } else {
        String::new()
    };

    let html = if has_html {
        let out = tokio::process::Command::new("wl-paste")
            .arg("--no-newline")
            .arg("--type")
            .arg("text/html")
            .output()
            .await
            .ok()?;
        if out.status.success() && out.stdout.len() <= MAX_HTML_BYTES {
            Some(String::from_utf8_lossy(&out.stdout).to_string())
        } else {
            None
        }
    } else {
        None
    };

    Some(ClipData { text, html, can_serve })
}

fn prune_sub() -> Subscription<()> {
    Subscription::run(|| {
        iced::stream::channel(
            100,
            |mut out: iced::futures::channel::mpsc::Sender<()>| async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(1800)).await;
                    let _ = out.send(()).await;
                }
            },
        )
    })
}

fn signal_sub() -> Subscription<Message> {
    Subscription::run(|| {
        iced::stream::channel(
            1,
            |mut out: iced::futures::channel::mpsc::Sender<Message>| async move {
                let mut signal = match tokio::signal::unix::signal(
                    tokio::signal::unix::SignalKind::user_defined1(),
                ) {
                    Ok(signal) => signal,
                    Err(e) => {
                        tracing::error!("failed to listen for SIGUSR1: {e}");
                        return;
                    }
                };

                while signal.recv().await.is_some() {
                    if out.send(Message::TogglePopup).await.is_err() {
                        break;
                    }
                }
            },
        )
    })
}

fn compact_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let char_count = text.chars().count();
    if char_count <= max_chars {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(max_chars).collect::<String>())
    }
}

fn panel_preview(text: &str) -> String {
    let compact = compact_text(text);
    if compact.is_empty() {
        "Clipboard".to_string()
    } else {
        truncate_chars(&compact, PANEL_PREVIEW_CHARS)
    }
}

fn entry_preview(text: &str) -> String {
    let collapsed = compact_text(text).replace('\n', " ");
    let preview = collapsed.trim();
    if preview.starts_with("http://") || preview.starts_with("https://") {
        let trimmed = preview.split('/').take(3).collect::<Vec<_>>().join("/");
        truncate_chars(&trimmed, POPUP_PREVIEW_CHARS)
    } else {
        truncate_chars(preview, POPUP_PREVIEW_CHARS)
    }
}

fn time_ago(copied_at: DateTime<Local>) -> String {
    time_ago_at(Local::now(), copied_at)
}

/// Pure so the singular/plural edge cases are testable without a clock.
fn time_ago_at(now: DateTime<Local>, copied_at: DateTime<Local>) -> String {
    let duration = now.signed_duration_since(copied_at);

    if duration.num_seconds() < 60 {
        // Also covers a negative duration: the entry claims to be from the future.
        "just now".to_string()
    } else if duration.num_minutes() < 60 {
        relative(duration.num_minutes(), "minute")
    } else if duration.num_hours() < 24 {
        relative(duration.num_hours(), "hour")
    } else {
        relative(duration.num_days(), "day")
    }
}

fn relative(amount: i64, unit: &str) -> String {
    if amount == 1 {
        format!("1 {unit} ago")
    } else {
        format!("{amount} {unit}s ago")
    }
}

async fn wl_copy(text: &str, html: Option<&str>) {
    let mut sources = vec![wl_clipboard_rs::copy::MimeSource {
        source: wl_clipboard_rs::copy::Source::Bytes(text.as_bytes().to_vec().into()),
        mime_type: wl_clipboard_rs::copy::MimeType::Text,
    }];
    if let Some(html) = html {
        sources.push(wl_clipboard_rs::copy::MimeSource {
            source: wl_clipboard_rs::copy::Source::Bytes(html.as_bytes().to_vec().into()),
            mime_type: wl_clipboard_rs::copy::MimeType::Specific("text/html".to_string()),
        });
    }

    tokio::task::spawn_blocking(move || {
        if let Err(e) = wl_clipboard_rs::copy::copy_multi(wl_clipboard_rs::copy::Options::new(), sources)
        {
            tracing::warn!("wl-clipboard-rs copy_multi failed: {e}");
        }
    })
    .await
    .ok();
}

fn notify_task(summary: &'static str, body: &str, icon: &'static str) -> Task<cosmic::Action<Message>> {
    let body = body.to_string();

    Task::perform(
        async move {
            let _ = tokio::process::Command::new("notify-send")
                .arg("--replace-id")
                .arg(NOTIFICATION_ID)
                .arg("--transient")
                .arg("--expire-time=1600")
                .arg("--app-name=Clipboard Applet")
                .arg("--icon")
                .arg(icon)
                .arg(summary)
                .arg(body)
                .output()
                .await;
        },
        |_| cosmic::Action::None,
    )
}

#[cfg(test)]
mod tests {
    use super::can_serve_mime_types;

    /// Real type list from cosmic-files on a file copy
    /// (src/clipboard.rs:27-33). Regression: we must NOT claim ownership here,
    /// or the file payload is destroyed and Ctrl+V yields "Pasted Text.txt".
    #[test]
    fn cosmic_file_copy_is_not_servable() {
        let types = "text/plain\ntext/plain;charset=utf-8\nUTF8_STRING\ntext/uri-list\nx-special/gnome-copied-files\n";
        assert!(!can_serve_mime_types(types));
    }

    /// Real type list observed from a terminal selection on this machine.
    #[test]
    fn terminal_text_is_servable() {
        let types = "text/plain;charset=utf-8\nTEXT\nUTF8_STRING\ntext/plain\nSTRING\n";
        assert!(can_serve_mime_types(types));
    }

    #[test]
    fn image_only_is_not_servable() {
        assert!(!can_serve_mime_types("image/png\n"));
    }

    #[test]
    fn text_with_html_is_servable() {
        assert!(can_serve_mime_types("text/plain\ntext/html\n"));
    }

    #[test]
    fn empty_and_mixed_case_are_handled() {
        assert!(can_serve_mime_types(""));
        assert!(can_serve_mime_types("TEXT/PLAIN\n"));
    }

    use super::detect_kind;

    #[test]
    fn file_paths_are_detected() {
        // the exact shape cosmic-files puts in text/plain on a file copy
        assert_eq!(
            detect_kind("/home/igris/Pictures/Screenshots/discharging3.png"),
            EntryKind::File
        );
        assert_eq!(detect_kind("~/notes.md"), EntryKind::File);
        assert_eq!(
            detect_kind("file:///home/igris/a.txt"),
            EntryKind::File
        );
    }

    #[test]
    fn detect_kind_still_behaves_for_other_kinds() {
        assert_eq!(detect_kind("https://example.com"), EntryKind::Url);
        assert_eq!(detect_kind("fn main() {}"), EntryKind::Code);
        assert_eq!(detect_kind("#ff0000"), EntryKind::Color);
        assert_eq!(detect_kind("a@b.com"), EntryKind::Email);
        assert_eq!(detect_kind("just some words"), EntryKind::Text);
    }

    use super::{
        count_expired_unpinned, expired_unpinned_indices, HistoryEntry, EntryKind, PRUNE_BATCH,
    };
    use chrono::{Duration, Local};
    use std::collections::VecDeque;

    #[test]
    fn time_ago_singular_and_plural() {
        use super::time_ago_at;

        let now = Local::now();
        assert_eq!(time_ago_at(now, now), "just now");
        assert_eq!(time_ago_at(now, now - Duration::minutes(1)), "1 minute ago");
        assert_eq!(time_ago_at(now, now - Duration::minutes(2)), "2 minutes ago");
        assert_eq!(time_ago_at(now, now - Duration::hours(1)), "1 hour ago");
        assert_eq!(time_ago_at(now, now - Duration::hours(2)), "2 hours ago");
        assert_eq!(time_ago_at(now, now - Duration::days(1)), "1 day ago");
        assert_eq!(time_ago_at(now, now - Duration::days(3)), "3 days ago");
    }

    #[test]
    fn time_ago_clamps_future_timestamps() {
        use super::time_ago_at;

        let now = Local::now();
        assert_eq!(time_ago_at(now, now + Duration::hours(5)), "just now");
    }

    fn entry(age_hours: i64, pinned: bool) -> HistoryEntry {
        HistoryEntry {
            text: format!("e{age_hours}h{}", if pinned { "p" } else { "" }),
            html: None,
            kind: EntryKind::Text,
            copied_at: Local::now() - Duration::hours(age_hours),
            pinned,
        }
    }

    /// Newest-first, like the real deque.
    fn history(ages: &[(i64, bool)]) -> VecDeque<HistoryEntry> {
        VecDeque::from(ages.iter().map(|(a, p)| entry(*a, *p)).collect::<Vec<_>>())
    }

    fn cutoff() -> chrono::DateTime<Local> {
        Local::now() - Duration::hours(48)
    }

    /// Regression for the old 0.9-ratio guard: when every unpinned entry is
    /// expired (long absence, or a clock jump) the old code refused to prune
    /// anything. It must now make progress instead.
    #[test]
    fn all_expired_still_prunes_up_to_the_cap() {
        let h = history(&[(100, false); 500]);
        let victims = expired_unpinned_indices(&h, cutoff());
        assert_eq!(count_expired_unpinned(&h, cutoff()), 500);
        assert_eq!(victims.len(), PRUNE_BATCH);
    }

    #[test]
    fn under_cap_removes_everything_expired() {
        let h = history(&[(1, false), (2, false), (100, false), (200, false), (300, false)]);
        assert_eq!(expired_unpinned_indices(&h, cutoff()).len(), 3);
    }

    #[test]
    fn nothing_expired_removes_nothing() {
        let h = history(&[(0, false), (1, false), (10, false), (47, false)]);
        assert!(expired_unpinned_indices(&h, cutoff()).is_empty());
        assert_eq!(count_expired_unpinned(&h, cutoff()), 0);
    }

    #[test]
    fn pinned_are_never_victims_even_when_old() {
        let h = history(&[(100, true), (500, true), (900, true)]);
        assert!(expired_unpinned_indices(&h, cutoff()).is_empty());
        assert_eq!(count_expired_unpinned(&h, cutoff()), 0);
    }

    /// Applying the victims must leave pinned and fresh entries untouched.
    #[test]
    fn applying_victims_spares_pinned_and_fresh() {
        let mut h = history(&[
            (1, false),   // fresh, keep
            (100, true),  // old but pinned, keep
            (200, false), // expired, drop
            (300, true),  // old but pinned, keep
            (400, false), // expired, drop
        ]);
        for i in expired_unpinned_indices(&h, cutoff()).into_iter().rev() {
            h.remove(i);
        }
        assert_eq!(h.len(), 3);
        let texts: Vec<&str> = h.iter().map(|e| e.text.as_str()).collect();
        assert!(texts.contains(&"e1h"));
        assert!(texts.contains(&"e100hp"));
        assert!(texts.contains(&"e300hp"));
        assert!(!texts.contains(&"e200h"));
        assert!(!texts.contains(&"e400h"));
    }

    /// Repeated passes must converge — the whole point of capping.
    #[test]
    fn repeated_passes_converge() {
        let mut h = history(&[(100, false); 500]);
        let mut passes = 0;
        while count_expired_unpinned(&h, cutoff()) > 0 {
            let v = expired_unpinned_indices(&h, cutoff());
            if v.is_empty() {
                break;
            }
            for i in v.into_iter().rev() {
                h.remove(i);
            }
            passes += 1;
            assert!(passes < 10, "should converge in a few passes");
        }
        assert!(h.is_empty());
        assert_eq!(passes, 3); // 500 / 200 -> 200, 200, 100
    }

    use super::row_offset;

    #[test]
    fn row_offset_without_pinned() {
        let layout = [(0, false), (1, false), (2, false)];
        assert_eq!(row_offset(&layout, 0), Some(34.0));
        assert_eq!(row_offset(&layout, 1), Some(80.0));
        assert_eq!(row_offset(&layout, 2), Some(126.0));
    }

    #[test]
    fn row_offset_with_pinned_and_recent() {
        let layout = [(0, true), (1, true), (2, false)];
        assert_eq!(row_offset(&layout, 0), Some(34.0));
        assert_eq!(row_offset(&layout, 1), Some(80.0));
        assert_eq!(row_offset(&layout, 2), Some(161.0));
    }
}
