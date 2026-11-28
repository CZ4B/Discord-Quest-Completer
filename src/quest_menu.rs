use super::{caption, heading};
use discord_quest_completer::{
    credentials::CredentialStore,
    database::{self, Game},
    quest_artwork::{QuestArtwork, asset_url},
    quests::{self, Quest, QuestList, Status, TaskCategory},
    scheduler::{QuestSession, SessionQueue},
};
use eframe::egui::{self, Color32, FontFamily, FontId, Pos2, Rect, RichText, Vec2};
use std::sync::mpsc::{self, Receiver, Sender};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use zeroize::{Zeroize, Zeroizing};

const CANVAS: Color32 = Color32::from_rgb(26, 26, 30);
const CARD: Color32 = Color32::from_rgb(35, 36, 41);
const LINE: Color32 = Color32::from_rgb(49, 50, 56);
const WHITE: Color32 = Color32::from_rgb(242, 243, 245);
const GRAY: Color32 = Color32::from_rgb(154, 157, 166);
const BLURPLE: Color32 = Color32::from_rgb(88, 101, 242);
const LAVENDER: Color32 = Color32::from_rgb(145, 153, 255);
const MINT: Color32 = Color32::from_rgb(104, 218, 164);
const CARD_HEIGHT: f32 = 380.0;
const GAP: f32 = 22.0;
const DISCORD_QUEST_HOME: &str = "https://discord.com/discovery/quests";
const DISCORD_QUEST_HOME_APP: &str = "discord://-/discovery/quests";
const WATCH_ON_DISCORD: &str = "Watch on Discord";
const LAUNCH_QUEST_IN_DISCORD: &str = "Launch quest in Discord";
enum LoadResult {
    Quests(Result<QuestList, String>),
    Application(Result<Game, String>),
    Enrollment {
        quest_id: String,
        result: Result<QuestList, String>,
    },
}
type Response = (u64, LoadResult);

enum CardAction {
    Run { quest_id: String, mode: LaunchMode },
    Accept { quest_id: String },
    OpenDiscord,
}

fn open_discord_quest_home(ctx: &egui::Context) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        let route: Vec<u16> = DISCORD_QUEST_HOME_APP
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                std::ptr::null(),
                route.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if result as isize > 32 {
            return;
        }
    }
    #[cfg(not(windows))]
    let _ = DISCORD_QUEST_HOME_APP;
    ctx.open_url(egui::OpenUrl::new_tab(DISCORD_QUEST_HOME));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchMode {
    Start,
    Queue,
}

#[derive(Clone)]
struct QuestRequest {
    quest: QuestSession,
    mode: LaunchMode,
}

pub struct QuestLaunch {
    pub game: Game,
    pub quest: QuestSession,
    pub mode: LaunchMode,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Sort {
    #[default]
    Suggested,
    EndingSoon,
    Name,
}

impl Sort {
    fn label(self) -> &'static str {
        match self {
            Self::Suggested => "Suggested",
            Self::EndingSoon => "Ending soon",
            Self::Name => "A - Z",
        }
    }
}

pub struct QuestMenu {
    token: Zeroizing<String>,
    credential_store: Option<CredentialStore>,
    remember_me: bool,
    remembered: bool,
    save_after_connect: bool,
    credential_error: Option<String>,
    query: String,
    filter: Option<Status>,
    sort: Sort,
    list: Option<QuestList>,
    error: Option<String>,
    loading: bool,
    enrolling: Option<String>,
    enrollment_notice: Option<String>,
    generation: u64,
    tx: Sender<Response>,
    rx: Receiver<Response>,
    artwork: Option<QuestArtwork>,
    resolving_application: Option<String>,
    applications: Vec<Game>,
    pending_request: Option<QuestRequest>,
    ready_launch: Option<QuestLaunch>,
    list_revision: u64,
    status_error: Option<String>,
    reset_scroll: bool,
}

impl Default for QuestMenu {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            token: Zeroizing::new(String::new()),
            credential_store: None,
            remember_me: false,
            remembered: false,
            save_after_connect: false,
            credential_error: None,
            query: String::new(),
            filter: None,
            sort: Sort::default(),
            list: None,
            error: None,
            loading: false,
            enrolling: None,
            enrollment_notice: None,
            generation: 0,
            tx,
            rx,
            artwork: None,
            resolving_application: None,
            applications: Vec::new(),
            pending_request: None,
            ready_launch: None,
            list_revision: 0,
            status_error: None,
            reset_scroll: true,
        }
    }
}

impl QuestMenu {
    pub fn restore_credentials(&mut self, ctx: &egui::Context, offline: bool) {
        self.credential_store = match CredentialStore::for_current_user() {
            Ok(store) => Some(store),
            Err(error) => {
                self.credential_error = Some(format!("Remember me unavailable: {error:#}"));
                None
            }
        };
        if offline {
            return;
        }
        if let Some(store) = &self.credential_store {
            match store.load() {
                Ok(Some(token)) => {
                    self.token = token;
                    self.remember_me = true;
                    self.remembered = true;
                    self.refresh(ctx, false);
                }
                Ok(None) => {}
                Err(error) => {
                    self.credential_error =
                        Some(format!("Could not restore saved login: {error:#}"))
                }
            }
        }
    }

    fn forget_saved_login(&mut self) {
        self.remembered = false;
        self.save_after_connect = false;
        if let Some(store) = &self.credential_store {
            self.credential_error = store.remove().err().map(|error| format!("{error:#}"));
        }
    }

    fn save_login(&mut self) {
        self.save_after_connect = false;
        let result = self
            .credential_store
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Encrypted Windows storage is unavailable"))
            .and_then(|store| store.save(&self.token));
        self.remembered = result.is_ok();
        self.credential_error = result
            .err()
            .map(|error| format!("Could not remember login: {error:#}"));
    }

    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.list = None;
        self.error = None;
        self.loading = false;
        self.enrolling = None;
        self.enrollment_notice = None;
        self.resolving_application = None;
        self.pending_request = None;
        self.ready_launch = None;
        self.status_error = None;
        self.reset_scroll = true;
        self.save_after_connect = false;
    }

    pub fn logout(&mut self) {
        self.token.zeroize();
        self.remember_me = false;
        self.query.clear();
        self.filter = None;
        self.sort = Sort::default();
        self.invalidate();
        self.forget_saved_login();
    }

    pub fn receive(&mut self) {
        while let Ok((generation, result)) = self.rx.try_recv() {
            if generation != self.generation {
                continue;
            }
            match result {
                LoadResult::Quests(result) => {
                    self.loading = false;
                    match result {
                        Ok(list) => {
                            self.list = Some(list);
                            self.list_revision = self.list_revision.wrapping_add(1);
                            self.status_error = None;
                            self.error = None;
                            if self.save_after_connect && self.remember_me {
                                self.save_login();
                            }
                        }
                        Err(error) => {
                            self.save_after_connect = false;
                            self.status_error = Some(error.clone());
                            self.error = Some(error);
                        }
                    }
                }
                LoadResult::Application(result) => {
                    self.resolving_application = None;
                    match result {
                        Ok(game) => {
                            if !self.applications.iter().any(|app| app.id == game.id) {
                                self.applications.push(game.clone());
                            }
                            if let Some(request) = self.pending_request.take() {
                                self.ready_launch = Some(QuestLaunch {
                                    game,
                                    quest: request.quest,
                                    mode: request.mode,
                                });
                            }
                            self.error = None;
                        }
                        Err(error) => {
                            self.pending_request = None;
                            self.error = Some(error);
                        }
                    }
                }
                LoadResult::Enrollment { quest_id, result } => {
                    if self.enrolling.as_deref() != Some(quest_id.as_str()) {
                        continue;
                    }
                    self.enrolling = None;
                    match result {
                        Ok(list) => {
                            self.list = Some(list);
                            self.list_revision = self.list_revision.wrapping_add(1);
                            self.error = None;
                            self.status_error = None;
                            self.enrollment_notice =
                                Some("Quest accepted. Choose how to continue on its card.".into());
                        }
                        Err(error) => {
                            self.error = Some(error);
                            self.enrollment_notice = None;
                        }
                    }
                }
            }
        }
    }

    fn refresh(&mut self, ctx: &egui::Context, offline: bool) {
        if offline || self.loading || self.enrolling.is_some() || self.token.trim().is_empty() {
            return;
        }
        self.loading = true;
        self.error = None;
        self.enrollment_notice = None;
        if let Some(artwork) = &mut self.artwork {
            artwork.retry_failed();
        }
        let generation = self.generation;
        let token = self.token.clone();
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = quests::fetch(&token).map_err(|error| format!("{error:#}"));
            let _ = tx.send((generation, LoadResult::Quests(result)));
            ctx.request_repaint();
        });
    }

    fn accept_quest(&mut self, ctx: &egui::Context, quest_id: &str, offline: bool) {
        if offline || self.token.trim().is_empty() {
            self.error = Some("Connect your account online to accept this quest.".into());
            return;
        }
        if self.loading || self.enrolling.is_some() || self.resolving_application.is_some() {
            return;
        }
        let target = self
            .list
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Refresh the quest list before accepting a quest."))
            .and_then(|list| list.enrollment_target(quest_id, OffsetDateTime::now_utc()));
        let metadata = match target {
            Ok(quest) if quest.has_video_task() => {
                self.error = Some(format!("Start this video quest using {WATCH_ON_DISCORD}."));
                return;
            }
            Ok(quest) if quest.has_activity_achievement_task() => {
                self.error = Some(format!(
                    "Start this activity using {LAUNCH_QUEST_IN_DISCORD}."
                ));
                return;
            }
            Ok(quest) => quest.traffic_metadata_sealed.clone(),
            Err(error) => {
                self.error = Some(error.to_string());
                return;
            }
        };
        self.enrolling = Some(quest_id.into());
        self.enrollment_notice = None;
        self.error = None;
        let (token, tx, ctx, generation, quest_id) = (
            self.token.clone(),
            self.tx.clone(),
            ctx.clone(),
            self.generation,
            quest_id.to_owned(),
        );
        std::thread::spawn(move || {
            let result = quests::enroll(&token, &quest_id, metadata.as_deref())
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send((generation, LoadResult::Enrollment { quest_id, result }));
            ctx.request_repaint();
        });
    }

    pub fn applications(&self) -> &[Game] {
        &self.applications
    }

    pub fn take_launch(&mut self) -> Option<QuestLaunch> {
        self.ready_launch.take()
    }
    pub fn account_generation(&self) -> u64 {
        self.generation
    }
    pub fn list_revision(&self) -> u64 {
        self.list_revision
    }
    pub fn quest(&self, id: &str) -> Option<&Quest> {
        self.list
            .as_ref()?
            .quests
            .iter()
            .find(|quest| quest.id == id)
    }
    pub fn take_status_error(&mut self) -> Option<String> {
        self.status_error.take()
    }
    pub fn poll_progress(&mut self, ctx: &egui::Context, offline: bool) -> bool {
        if offline || self.loading || self.enrolling.is_some() || self.token.trim().is_empty() {
            return false;
        }
        self.refresh(ctx, offline);
        true
    }

    fn resolve_application(
        &mut self,
        ctx: &egui::Context,
        request: QuestRequest,
        ids: Vec<String>,
        offline: bool,
    ) {
        if offline || self.resolving_application.is_some() {
            return;
        }
        self.resolving_application = Some(request.quest.id.clone());
        self.pending_request = Some(request);
        self.error = None;
        let (token, tx, ctx, generation) = (
            self.token.clone(),
            self.tx.clone(),
            ctx.clone(),
            self.generation,
        );
        std::thread::spawn(move || {
            let result = database::download_quest_application(&token, &ids)
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send((generation, LoadResult::Application(result)));
            ctx.request_repaint();
        });
    }

    fn prepare_quest(
        &mut self,
        ctx: &egui::Context,
        quest_id: &str,
        mode: LaunchMode,
        games: &[Game],
        offline: bool,
    ) -> Option<QuestLaunch> {
        if self.enrolling.is_some() {
            return None;
        }
        if offline || self.token.trim().is_empty() {
            self.error = Some("Connect your Discord account to track quest completion".into());
            return None;
        }
        let quest = self.quest(quest_id)?;
        let remaining = match quest.desktop_remaining(OffsetDateTime::now_utc()) {
            Ok(duration) => duration,
            Err(error) => {
                self.error = Some(error.to_string());
                return None;
            }
        };
        let request = QuestRequest {
            quest: QuestSession {
                id: quest.id.clone(),
                name: quest.name().into(),
                account_generation: self.generation,
                remaining,
            },
            mode,
        };
        if let Some(game) = matching_game(quest, games) {
            return Some(QuestLaunch {
                game: game.clone(),
                quest: request.quest,
                mode,
            });
        }
        let ids = quest.desktop_application_ids();
        self.resolve_application(ctx, request, ids, offline);
        None
    }

    fn connection_form(&mut self, ui: &mut egui::Ui, offline: bool) {
        ui.label(
            RichText::new("Connect your Discord account")
                .strong()
                .color(WHITE),
        );
        ui.label(
            RichText::new("Use Remember me to encrypt your login for this Windows account.")
                .size(11.0)
                .color(GRAY),
        );
        ui.horizontal_wrapped(|ui| {
            let input_width = (ui.available_width() - 110.0).clamp(180.0, 440.0);
            if token_input(ui, &mut self.token, input_width).changed() {
                self.invalidate();
                self.forget_saved_login();
            }
            if ui
                .add_enabled(
                    !offline && !self.loading && !self.token.trim().is_empty(),
                    egui::Button::new("Connect").fill(BLURPLE),
                )
                .clicked()
            {
                self.save_after_connect = self.remember_me;
                self.refresh(ui.ctx(), offline);
            }
            if self.loading {
                ui.spinner();
            }
        });
        ui.horizontal_wrapped(|ui| {
            let changed = ui
                .add_enabled(
                    self.credential_store.is_some(),
                    egui::Checkbox::new(&mut self.remember_me, "Remember me"),
                )
                .on_hover_text("Remembers your login on this Windows account. Logout removes it.")
                .changed();
            if changed {
                if self.remember_me {
                    self.save_after_connect = self.loading;
                } else {
                    self.forget_saved_login();
                }
            }
            if self.remembered && ui.small_button("Forget saved login").clicked() {
                self.logout();
                ui.ctx().request_repaint();
            }
        });
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        games: &[Game],
        offline: bool,
        queue: &SessionQueue,
    ) -> Option<QuestLaunch> {
        let artwork = self
            .artwork
            .get_or_insert_with(|| QuestArtwork::new(ui.ctx(), offline));
        artwork.receive(ui.ctx());
        let mut action = None;
        let resolution_enabled = !offline
            && !self.token.trim().is_empty()
            && self.resolving_application.is_none()
            && self.enrolling.is_none();
        let previous_filter = self.filter;
        let previous_sort = self.sort;
        egui::Frame::new()
            .fill(CANVAS)
            .corner_radius(12)
            .inner_margin(16)
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                gallery_style(ui);
                ui.horizontal(|ui| {
                    ui.label(heading(
                        if self.list.is_none() {
                            "My Quests"
                        } else if self.filter == Some(Status::Available) {
                            "Available Quests"
                        } else if self.filter.is_none() {
                            "All Quests"
                        } else {
                            "My Quests"
                        },
                        21.0,
                    ));
                    if let Some(list) = &self.list {
                        let now = OffsetDateTime::now_utc();
                        let available = list
                            .quests
                            .iter()
                            .filter(|quest| quest.status(now) == Status::Available)
                            .count();
                        ui.label(
                            RichText::new(format!(
                                "{} quest{} / {} available",
                                list.quests.len(),
                                if list.quests.len() == 1 { "" } else { "s" },
                                available,
                            ))
                            .size(12.0)
                            .color(GRAY),
                        )
                        .on_hover_text("Available quests have not been accepted yet. All Quests includes every status; scroll or search to find a card.");
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.list.is_none() {
                            return;
                        }
                        if self.list.is_some()
                            && ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Logout")
                                            .color(Color32::from_rgb(238, 160, 170)),
                                    )
                                    .fill(Color32::from_rgb(47, 32, 39)),
                                )
                                .on_hover_text(
                                    "Disconnect this account and stop its quest sessions",
                                )
                                .clicked()
                        {
                            self.logout();
                            ui.ctx().request_repaint();
                        }
                        ui.add_space(6.0);
                        ui.menu_button("Filters", |ui| {
                            ui.label(RichText::new("QUEST STATUS").size(10.0).color(GRAY));
                            ui.selectable_value(&mut self.filter, None, "All quests");
                            for status in [
                                Status::Available,
                                Status::InProgress,
                                Status::Completed,
                                Status::Claimed,
                                Status::Expired,
                                Status::Upcoming,
                            ] {
                                ui.selectable_value(&mut self.filter, Some(status), status.label());
                            }
                        });
                        egui::ComboBox::from_id_salt("quest_sort")
                            .width(110.0)
                            .selected_text(self.sort.label())
                            .show_ui(ui, |ui| {
                                for sort in [Sort::Suggested, Sort::EndingSoon, Sort::Name] {
                                    ui.selectable_value(&mut self.sort, sort, sort.label());
                                }
                            });
                    });
                });
                ui.add_space(12.0);
                if self.list.is_some() {
                    ui.horizontal(|ui| {
                        let query_width = (ui.available_width() * 0.42).clamp(240.0, 360.0);
                        if ui
                            .add_sized(
                                [query_width, 32.0],
                                egui::TextEdit::singleline(&mut self.query)
                                    .hint_text("Search quests or games..."),
                            )
                            .changed()
                        {
                            self.reset_scroll = true;
                        }
                        if let Some(status) = self.filter
                            && ui.button(format!("{}  ×", status.label())).clicked()
                        {
                            self.filter = None;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    !offline
                                        && !self.loading
                                        && self.enrolling.is_none()
                                        && !self.token.trim().is_empty(),
                                    egui::Button::new("Refresh"),
                                )
                                .clicked()
                            {
                                self.refresh(ui.ctx(), offline);
                            }
                            if self.loading {
                                ui.spinner();
                            }
                        });
                    });
                }
                if self.list.is_none() {
                    ui.add_space(12.0);
                    egui::Frame::new()
                        .fill(CARD)
                        .corner_radius(8)
                        .inner_margin(16)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            self.connection_form(ui, offline);
                        });
                }
                if offline {
                    ui.colored_label(
                        LAVENDER,
                        "Offline mode · Quest requests and artwork downloads are disabled.",
                    );
                }
                if let Some(error) = &self.error {
                    ui.colored_label(Color32::LIGHT_RED, error);
                }
                if let Some(notice) = &self.enrollment_notice {
                    ui.colored_label(MINT, notice);
                }
                if let Some(error) = self.credential_error.clone() {
                    ui.colored_label(Color32::from_rgb(241, 196, 120), error);
                    if self.credential_store.is_some()
                        && ui
                            .small_button(if self.remember_me && self.list.is_some() {
                                "Retry saving login"
                            } else {
                                "Remove saved login"
                            })
                            .clicked()
                    {
                        if self.remember_me && self.list.is_some() {
                            self.save_login();
                        } else {
                            self.forget_saved_login();
                        }
                    }
                }
                ui.add_space(18.0);
                let Some(list) = &self.list else {
                    empty_state(
                        ui,
                        if self.loading {
                            "Finding your next quest"
                        } else {
                            "Your next adventure starts here"
                        },
                        if self.loading {
                            "Loading your quest collection from Discord..."
                        } else {
                            "Connect your account to discover quests and track your rewards."
                        },
                    );
                    return;
                };
                let now = OffsetDateTime::now_utc();
                let restriction = list.enrollment_blocker(now);
                if let Some(reason) = &restriction {
                    ui.colored_label(Color32::LIGHT_RED, reason);
                }
                let enrollment_error = restriction.or_else(|| {
                    if offline || self.token.trim().is_empty() {
                        Some("Connect your account online to accept quests.".into())
                    } else if self.loading
                        || self.enrolling.is_some()
                        || self.resolving_application.is_some()
                    {
                        Some("Wait for the current request to finish.".into())
                    } else {
                        None
                    }
                });
                let query = self.query.trim().to_lowercase();
                let mut filtered: Vec<_> = list
                    .quests
                    .iter()
                    .filter(|quest| {
                        quest.matches(&query)
                            && self.filter.is_none_or(|status| quest.status(now) == status)
                    })
                    .collect();
                match self.sort {
                    Sort::Suggested => filtered.sort_by_key(|quest| match quest.status(now) {
                        Status::InProgress => 0,
                        Status::Available => 1,
                        Status::Completed => 2,
                        Status::Upcoming => 3,
                        Status::Claimed => 4,
                        Status::Expired => 5,
                    }),
                    Sort::EndingSoon => filtered.sort_by_key(|quest| {
                        quest
                            .config
                            .expires_at
                            .as_deref()
                            .and_then(|value| OffsetDateTime::parse(value, &Rfc3339).ok())
                            .map(|date| date.unix_timestamp())
                            .unwrap_or(i64::MAX)
                    }),
                    Sort::Name => filtered.sort_by_cached_key(|quest| quest.name().to_lowercase()),
                }
                if filtered.is_empty() {
                    empty_state(
                        ui,
                        "No quests found",
                        if list.quests.is_empty() {
                            "Discord returned no quests for this account."
                        } else {
                            "Try another search or change your status filter."
                        },
                    );
                    return;
                }
                let artwork = self.artwork.as_mut().unwrap();
                if previous_filter != self.filter || previous_sort != self.sort {
                    self.reset_scroll = true;
                }
                let mut scroll = egui::ScrollArea::vertical()
                    .id_salt("quest_gallery")
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                    .auto_shrink([false, false]);
                if std::mem::take(&mut self.reset_scroll) {
                    scroll = scroll.vertical_scroll_offset(0.0);
                }
                scroll.show(ui, |ui| {
                    let width = ui.available_width();
                    let columns = gallery_columns(width);
                    for row in filtered.chunks(columns) {
                        let (row_rect, _) = ui.allocate_exact_size(
                            egui::vec2(width, CARD_HEIGHT),
                            egui::Sense::hover(),
                        );
                        for (column, quest) in row.iter().enumerate() {
                            let card_rect = gallery_card_rect(
                                row_rect,
                                column,
                                columns,
                                ui.ctx().pixels_per_point(),
                            );
                            let mut card_ui = ui.new_child(
                                egui::UiBuilder::new()
                                    .id_salt(&quest.id)
                                    .max_rect(card_rect)
                                    .layout(egui::Layout::top_down(egui::Align::Min)),
                            );
                            if let Some(card_action) = quest_card(
                                &mut card_ui,
                                quest,
                                artwork,
                                now,
                                card_rect.width(),
                                self.resolving_application.as_deref() == Some(quest.id.as_str()),
                                resolution_enabled,
                                queue.contains_quest(&quest.id),
                                queue.active().is_some_and(|active| {
                                    active
                                        .item
                                        .quest
                                        .as_ref()
                                        .is_some_and(|item| item.id == quest.id)
                                }),
                                self.enrolling.as_deref() == Some(quest.id.as_str()),
                                enrollment_error.as_deref(),
                            ) {
                                action = Some(card_action);
                            }
                        }
                        ui.add_space(GAP - ui.spacing().item_spacing.y);
                    }
                });
            });
        match action {
            Some(CardAction::OpenDiscord) => {
                open_discord_quest_home(ui.ctx());
                None
            }
            Some(CardAction::Run { quest_id, mode }) => {
                self.prepare_quest(ui.ctx(), &quest_id, mode, games, offline)
            }
            Some(CardAction::Accept { quest_id }) => {
                self.accept_quest(ui.ctx(), &quest_id, offline);
                None
            }
            None => None,
        }
    }
}

fn token_input(ui: &mut egui::Ui, token: &mut String, width: f32) -> egui::Response {
    let response = ui.add_sized(
        [width, 32.0],
        egui::TextEdit::singleline(token)
            .id_salt("discord-authorization-token")
            .password(true)
            .char_limit(discord_quest_completer::credentials::MAX_TOKEN_BYTES)
            .hint_text("Discord authorization token"),
    );
    if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), response.id) {
        state.clear_undoer();
        state.store(ui.ctx(), response.id);
    }
    response
}

fn gallery_columns(width: f32) -> usize {
    (((width + GAP) / (288.0 + GAP)).floor() as usize).clamp(1, 3)
}

fn gallery_card_rect(row: Rect, column: usize, columns: usize, pixels_per_point: f32) -> Rect {
    let width = (row.width() - GAP * (columns - 1) as f32) / columns as f32;
    let left = row.left() + column as f32 * (width + GAP);
    pixel_rect(
        Rect::from_min_max(
            egui::pos2(left, row.top()),
            egui::pos2(left + width, row.bottom()),
        ),
        pixels_per_point,
    )
}

fn pixel_rect(rect: Rect, pixels_per_point: f32) -> Rect {
    let snap = |value: f32| (value * pixels_per_point).round() / pixels_per_point;
    Rect::from_min_max(
        egui::pos2(snap(rect.left()), snap(rect.top())),
        egui::pos2(snap(rect.right()), snap(rect.bottom())),
    )
}

fn gallery_style(ui: &mut egui::Ui) {
    let visuals = &mut ui.style_mut().visuals;
    visuals.override_text_color = Some(WHITE);
    visuals.extreme_bg_color = Color32::from_rgb(30, 31, 35);
    visuals.selection.bg_fill = BLURPLE;
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(46, 47, 53);
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(0.5_f32, LINE);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(65, 66, 74);
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(0.5_f32, GRAY);
    visuals.widgets.active.bg_fill = BLURPLE;
    for widget in [
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
    ] {
        widget.corner_radius = 7.into();
    }
    ui.spacing_mut().button_padding = egui::vec2(12.0, 7.0);
    ui.spacing_mut().interact_size.y = 32.0;
    ui.spacing_mut().scroll.floating = false;
}

fn empty_state(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    let height = ui.available_height().max(180.0);
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), height),
        egui::Layout::centered_and_justified(egui::Direction::TopDown),
        |ui| {
            ui.vertical_centered(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(76.0), egui::Sense::hover());
                orb(ui.painter(), rect, true);
                ui.add_space(16.0);
                ui.label(heading(title, 21.0));
                ui.add_space(4.0);
                ui.label(RichText::new(subtitle).color(GRAY));
            });
        },
    );
}

fn preferred_asset<'a>(first: Option<&'a str>, fallback: Option<&'a str>) -> Option<&'a str> {
    first
        .filter(|path| asset_url(path).is_some())
        .or_else(|| fallback.filter(|path| asset_url(path).is_some()))
}

#[allow(clippy::too_many_arguments)]
fn quest_card(
    ui: &mut egui::Ui,
    quest: &Quest,
    artwork: &mut QuestArtwork,
    now: OffsetDateTime,
    width: f32,
    resolving: bool,
    resolution_enabled: bool,
    queued: bool,
    running: bool,
    enrolling: bool,
    enrollment_error: Option<&str>,
) -> Option<CardAction> {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(width, CARD_HEIGHT), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return None;
    }
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 10, CARD);
    let pixels_per_point = ui.ctx().pixels_per_point();
    let at = |x: f32, y: f32, w: f32, h: f32| {
        pixel_rect(
            Rect::from_min_size(rect.min + egui::vec2(x, y), egui::vec2(w, h)),
            pixels_per_point,
        )
    };
    let banner = at(0.0, 0.0, width, 137.0);
    let accent = quest
        .config
        .colors
        .primary
        .as_deref()
        .and_then(|hex| Color32::from_hex(hex).ok())
        .unwrap_or(BLURPLE);
    p.rect_filled(
        banner,
        egui::CornerRadius {
            nw: 10,
            ne: 10,
            sw: 0,
            se: 0,
        },
        accent.gamma_multiply(0.42),
    );
    let hero = preferred_asset(
        quest.config.assets.quest_bar_hero.as_deref(),
        quest.config.assets.hero.as_deref(),
    );
    if let Some(texture) = artwork.texture(hero) {
        paint_image(
            ui,
            &texture,
            banner,
            true,
            egui::CornerRadius {
                nw: 10,
                ne: 10,
                sw: 0,
                se: 0,
            },
        );
    }
    gradient(&p, at(0.0, 42.0, width, 96.0), Color32::TRANSPARENT, CARD);
    let logo = preferred_asset(
        quest.config.assets.logotype_dark.as_deref(),
        quest.config.assets.logotype.as_deref(),
    );
    if let Some(texture) = artwork.texture(logo) {
        paint_image(
            ui,
            &texture,
            at(13.0, 82.0, width * 0.55, 41.0),
            false,
            0.into(),
        );
    } else {
        let title = if quest.config.messages.game_title.is_empty() {
            quest.name()
        } else {
            &quest.config.messages.game_title
        };
        text(
            ui,
            at(13.0, 91.0, width - 58.0, 32.0),
            title,
            22.0,
            WHITE,
            true,
            1,
        );
    }
    let status = quest.status(now);
    if status != Status::Available {
        let color = if matches!(status, Status::Claimed | Status::Completed) {
            MINT
        } else {
            WHITE
        };
        pill(
            ui,
            rect.min + egui::vec2(12.0, 12.0),
            status.label(),
            Color32::from_black_alpha(170),
            color,
        );
    }
    let mut menu_ui = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("card_menu")
            .max_rect(at(width - 38.0, 10.0, 28.0, 26.0))
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    menu_ui.spacing_mut().button_padding = egui::vec2(6.0, 2.0);
    menu_ui.spacing_mut().interact_size.y = 24.0;
    menu_ui.menu_button(RichText::new("•••").color(WHITE), |ui| {
        quest_details(ui, quest, now)
    });
    let publisher = &quest.config.messages.game_publisher;
    publisher_text(
        ui,
        at(13.0, 141.0, width - 110.0, 21.0),
        if publisher.is_empty() {
            &quest.config.application.name
        } else {
            publisher
        },
    );
    if let Some(end) = &quest.config.expires_at {
        let label = OffsetDateTime::parse(end, &Rfc3339)
            .map(|date| format!("Ends {}/{}", date.month() as u8, date.day()))
            .unwrap_or_else(|_| "End date unknown".into());
        right_text(ui, at(width - 86.0, 141.0, 73.0, 21.0), &label, 11.5, GRAY);
    }
    task_badges(ui, quest, at(13.0, 167.0, width - 26.0, 22.0));
    let tile = at(13.0, 202.0, 72.0, 72.0);
    let reward = quest.config.rewards_config.rewards.first();
    let is_orbs = reward.is_some_and(|reward| reward.orb_quantity.is_some());
    let reward_asset = reward
        .and_then(|reward| reward.asset.as_deref())
        .filter(|path| asset_url(path).is_some());
    let tile_asset = preferred_asset(
        reward_asset,
        preferred_asset(
            quest.config.assets.game_tile_dark.as_deref(),
            quest.config.assets.game_tile.as_deref(),
        ),
    );
    if is_orbs {
        orb(
            &p,
            tile,
            reward.and_then(|reward| reward.orb_quantity).unwrap_or(0) >= 500,
        );
    } else if let Some(texture) = artwork.texture(tile_asset) {
        paint_image(ui, &texture, tile, true, 9.into());
    } else {
        orb(&p, tile, false);
    }
    let x = 97.0;
    let text_width = width - x - 13.0;
    text(
        ui,
        at(x, 202.0, text_width, 17.0),
        &format!("{} QUEST", quest.name().to_uppercase()),
        11.0,
        LAVENDER,
        true,
        1,
    );
    let reward_name = reward
        .map(|reward| {
            if !reward.messages.name.is_empty() {
                reward.messages.name.clone()
            } else {
                reward
                    .orb_quantity
                    .map_or("Quest reward".into(), |quantity| format!("{quantity} Orbs"))
            }
        })
        .unwrap_or_else(|| "Quest reward".into());
    text(
        ui,
        at(x, 222.0, text_width, 35.0),
        &format!("Claim {reward_name}"),
        14.5,
        WHITE,
        true,
        2,
    );
    text(
        ui,
        at(x, 261.0, text_width, 33.0),
        &task_description(quest),
        12.0,
        GRAY,
        false,
        2,
    );
    let progress = overall_progress(quest);
    text(
        ui,
        at(13.0, 298.0, width - 64.0, 16.0),
        status.label(),
        10.0,
        if matches!(status, Status::Completed | Status::Claimed) {
            MINT
        } else {
            GRAY
        },
        false,
        1,
    );
    right_text(
        ui,
        at(width - 47.0, 298.0, 34.0, 16.0),
        &format!("{:.0}%", progress * 100.0),
        10.0,
        GRAY,
    );
    p.rect_filled(at(13.0, 316.0, width - 26.0, 3.0), 2, LINE);
    if progress > 0.0 {
        p.rect_filled(at(13.0, 316.0, (width - 26.0) * progress, 3.0), 2, BLURPLE);
    }
    p.line_segment(
        [
            rect.min + egui::vec2(0.0, 327.0),
            rect.min + egui::vec2(width, 327.0),
        ],
        egui::Stroke::new(0.5_f32, LINE),
    );
    let button_width = (width - 36.0) / 2.0;
    let desktop = !quest.desktop_application_ids().is_empty();
    let video = quest.has_video_task();
    let activity_achievement = quest.has_activity_achievement_task();
    let activity_ready =
        activity_achievement && matches!(status, Status::Available | Status::InProgress);
    let video_ready = video && matches!(status, Status::Available | Status::InProgress);
    let readiness = quest.desktop_remaining(now);
    let eligible = desktop && readiness.is_ok() && !queued && resolution_enabled;
    let mut selected = None;
    let cta = quest
        .config
        .cta_config
        .link
        .as_deref()
        .filter(|link| valid_link(link));
    let cta_label = quest
        .config
        .cta_config
        .button_label
        .as_deref()
        .filter(|label| !label.is_empty())
        .unwrap_or("Learn more");
    let left_label = if desktop {
        "+ Queue"
    } else if cta.is_some() {
        cta_label
    } else {
        "Details"
    };
    let mut open_details = false;
    if card_button(
        ui,
        at(13.0, 337.0, button_width, 31.0),
        left_label,
        false,
        !desktop || eligible,
    )
    .clicked()
    {
        if desktop {
            selected = Some(CardAction::Run {
                quest_id: quest.id.clone(),
                mode: LaunchMode::Queue,
            });
        } else if let Some(link) = cta {
            ui.ctx().open_url(egui::OpenUrl::new_tab(link));
        } else {
            open_details = true;
        }
    }
    let accepting_available = status == Status::Available && !video && !activity_achievement;
    let label = if enrolling {
        "Accepting..."
    } else if accepting_available {
        "Accept Quest"
    } else if resolving {
        "Loading app..."
    } else if running {
        "Running..."
    } else if queued {
        "Queued"
    } else if (video || activity_achievement)
        && matches!(status, Status::Completed | Status::Claimed)
    {
        "Completed"
    } else if activity_ready {
        LAUNCH_QUEST_IN_DISCORD
    } else if video_ready {
        WATCH_ON_DISCORD
    } else if desktop && matches!(status, Status::Completed | Status::Claimed) {
        "Completed"
    } else if desktop {
        "Complete the quest"
    } else {
        "View in Discord"
    };
    let button_response = card_button(
        ui,
        at(23.0 + button_width, 337.0, button_width, 31.0),
        label,
        true,
        if accepting_available {
            enrollment_error.is_none()
        } else if video || activity_achievement {
            video_ready || activity_ready
        } else {
            !desktop || eligible
        },
    )
    .on_hover_text(if accepting_available {
        enrollment_error.unwrap_or("Accept this quest on your account, then refresh its status from Discord.").into()
    } else if queued { "This quest is already running or queued.".into() }
        else if activity_ready { "Open Quest Home in the Discord app, then launch this activity there. Falls back to the web if the app is unavailable.".into() }
        else if video_ready {
            if quest.tasks().is_some_and(|config| config.tasks.contains_key("WATCH_VIDEO_ON_MOBILE") && !config.tasks.contains_key("WATCH_VIDEO")) {
                "Open Quest Home in the Discord app. This quest must be watched on Discord mobile.".into()
            } else {
                "Open Quest Home in the Discord app, then start or resume the video there.".into()
            }
        }
        else if (video || activity_achievement) && matches!(status, Status::Completed | Status::Claimed) { "This quest is already complete.".into() }
        else if let Err(error) = &readiness { if desktop { error.to_string() } else { "Open this quest in Discord.".into() } }
        else if desktop && !resolution_enabled { "Connect your account; completion tracking requires an online connection.".into() }
        else { "Start this desktop quest, or append it to the queue. Stops after Discord confirms completion.".into() });
    if button_response.clicked() {
        if accepting_available {
            selected = Some(CardAction::Accept {
                quest_id: quest.id.clone(),
            });
        } else if video_ready || activity_ready {
            selected = Some(CardAction::OpenDiscord);
        } else if desktop {
            selected = Some(CardAction::Run {
                quest_id: quest.id.clone(),
                mode: LaunchMode::Start,
            });
        } else {
            selected = Some(CardAction::OpenDiscord);
        }
    }
    let details_id = ui.make_persistent_id("details");
    if open_details {
        ui.ctx().data_mut(|data| data.insert_temp(details_id, true));
    }
    let mut details_open = ui
        .ctx()
        .data(|data| data.get_temp::<bool>(details_id).unwrap_or(false));
    egui::Window::new(quest.name())
        .id(details_id)
        .open(&mut details_open)
        .resizable(false)
        .show(ui.ctx(), |ui| quest_details(ui, quest, now));
    ui.ctx()
        .data_mut(|data| data.insert_temp(details_id, details_open));
    p.rect_stroke(
        rect,
        10,
        egui::Stroke::new(
            0.8_f32,
            if response.hovered() {
                Color32::from_rgb(78, 80, 91)
            } else {
                LINE
            },
        ),
        egui::StrokeKind::Inside,
    );
    selected
}

fn matching_game<'a>(quest: &Quest, games: &'a [Game]) -> Option<&'a Game> {
    let desktop = quest.tasks()?.tasks.get("PLAY_ON_DESKTOP")?;
    games.iter().find(|game| {
        if desktop.applications.is_empty() {
            game.id == quest.config.application.id
        } else {
            desktop.applications.iter().any(|app| app.id == game.id)
        }
    })
}

pub(super) fn overall_progress(quest: &Quest) -> f32 {
    if quest
        .user_status
        .as_ref()
        .is_some_and(|status| status.completed_at.is_some() || status.claimed_at.is_some())
    {
        return 1.0;
    }
    let Some(tasks) = quest.tasks() else {
        return 0.0;
    };
    if tasks.tasks.is_empty() {
        return 0.0;
    }
    let values = tasks.tasks.iter().map(|(kind, task)| {
        if task.target > 0.0 {
            (quest.progress(kind) / task.target).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    });
    if tasks.join_operator.eq_ignore_ascii_case("or") {
        values.fold(0.0, f32::max)
    } else {
        values.sum::<f32>() / tasks.tasks.len() as f32
    }
}

fn task_badges(ui: &mut egui::Ui, quest: &Quest, row: Rect) {
    for (index, category) in quest.categories().iter().enumerate() {
        let badge = Rect::from_min_size(
            row.min + egui::vec2(index as f32 * 29.0, 0.0),
            egui::vec2(24.0, 22.0),
        );
        let response = ui.interact(
            badge,
            ui.id().with(("task_category", index)),
            egui::Sense::hover(),
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, true, category.label())
        });
        response.on_hover_text(category.label());
        let p = ui.painter_at(row);
        p.rect_filled(badge, 4, Color32::from_rgb(46, 48, 57));
        let c = badge.center();
        let stroke = egui::Stroke::new(1.3_f32, LAVENDER);
        let point = |x, y| c + egui::vec2(x, y);
        let outline = |rect, radius| {
            p.rect_stroke(rect, radius, stroke, egui::StrokeKind::Inside);
        };
        match category {
            TaskCategory::Desktop => {
                outline(Rect::from_min_max(point(-7.0, -6.0), point(7.0, 3.0)), 1);
                p.line_segment([point(0.0, 3.0), point(0.0, 6.0)], stroke);
                p.line_segment([point(-4.0, 6.0), point(4.0, 6.0)], stroke);
            }
            TaskCategory::Mobile => {
                outline(Rect::from_min_max(point(-4.0, -7.0), point(4.0, 7.0)), 2);
                p.line_segment([point(-1.0, 4.0), point(1.0, 4.0)], stroke);
            }
            TaskCategory::Video => {
                p.add(egui::Shape::convex_polygon(
                    vec![point(-4.0, -6.0), point(6.0, 0.0), point(-4.0, 6.0)],
                    LAVENDER,
                    egui::Stroke::NONE,
                ));
            }
            TaskCategory::Console => {
                outline(Rect::from_min_max(point(-8.0, -5.0), point(8.0, 5.0)), 4);
                p.line_segment([point(-6.0, 0.0), point(-2.0, 0.0)], stroke);
                p.line_segment([point(-4.0, -2.0), point(-4.0, 2.0)], stroke);
                p.circle_filled(point(3.0, 1.0), 1.1, LAVENDER);
                p.circle_filled(point(5.0, -1.0), 1.1, LAVENDER);
            }
            TaskCategory::Activity => {
                for (x, y) in [(-6.0, -6.0), (1.0, -6.0), (-6.0, 1.0), (1.0, 1.0)] {
                    outline(Rect::from_min_size(point(x, y), egui::vec2(5.0, 5.0)), 1);
                }
            }
            TaskCategory::Other => {
                for x in [-5.0, 0.0, 5.0] {
                    p.circle_filled(point(x, 0.0), 1.5, LAVENDER);
                }
            }
        }
    }
}

fn task_description(quest: &Quest) -> String {
    let Some(tasks) = quest.tasks() else {
        return "Explore this quest on Discord.".into();
    };
    let preferred = [
        "PLAY_ON_DESKTOP",
        "WATCH_VIDEO",
        "WATCH_VIDEO_ON_MOBILE",
        "STREAM_ON_DESKTOP",
    ]
    .into_iter()
    .find_map(|kind| tasks.tasks.get(kind).map(|task| (kind, task)))
    .or_else(|| {
        tasks
            .tasks
            .iter()
            .next()
            .map(|(kind, task)| (kind.as_str(), task))
    });
    let Some((kind, task)) = preferred else {
        return "Explore this quest on Discord.".into();
    };
    let duration = if task.target >= 60.0 {
        format!("{:.0} min", (task.target / 60.0).ceil())
    } else {
        format!("{:.0}s", task.target)
    };
    match kind {
        "PLAY_ON_DESKTOP" => {
            format!("Play for {duration} with your Discord client open to earn your reward.")
        }
        "WATCH_VIDEO" | "WATCH_VIDEO_ON_MOBILE" => {
            if kind == "WATCH_VIDEO_ON_MOBILE" {
                format!("Watch on Discord mobile for {duration} to earn your reward.")
            } else {
                format!("Watch the video for {duration} to earn your reward.")
            }
        }
        "STREAM_ON_DESKTOP" => format!("Stream for {duration} on Discord to earn your reward."),
        _ => format!("{} to earn your reward.", task_label(kind)),
    }
}

fn quest_details(ui: &mut egui::Ui, quest: &Quest, now: OffsetDateTime) {
    ui.set_max_width(330.0);
    ui.label(RichText::new(quest.name()).strong());
    ui.label(quest.status(now).label());
    ui.label(
        quest
            .categories()
            .iter()
            .map(|category| category.label())
            .collect::<Vec<_>>()
            .join(" / "),
    );
    ui.label(caption(&format!("Quest ID: {}", quest.id)));
    if let Some(end) = &quest.config.expires_at {
        ui.label(format!("Ends: {end}"));
    }
    ui.separator();
    for reward in &quest.config.rewards_config.rewards {
        ui.label(format!("Reward: {}", reward.messages.name));
    }
    if let Some(tasks) = quest.tasks() {
        ui.label(if tasks.join_operator.eq_ignore_ascii_case("or") {
            "Complete any one task"
        } else {
            "Complete all tasks"
        });
        for (kind, task) in &tasks.tasks {
            let current = quest.progress(kind);
            ui.label(format!(
                "{}: {current:.0} / {:.0}",
                task_label(kind),
                task.target
            ));
            ui.add(egui::ProgressBar::new(if task.target > 0.0 {
                (current / task.target).clamp(0.0, 1.0) as f32
            } else {
                0.0
            }));
        }
    }
    ui.separator();
    if let Some(link) = quest
        .config
        .cta_config
        .link
        .as_deref()
        .filter(|link| valid_link(link))
    {
        ui.hyperlink_to(
            quest
                .config
                .cta_config
                .button_label
                .as_deref()
                .unwrap_or("Learn more"),
            link,
        );
    }
    if ui.link("Open Discord").clicked() {
        open_discord_quest_home(ui.ctx());
    }
}

fn valid_link(link: &str) -> bool {
    reqwest::Url::parse(link).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

fn task_label(kind: &str) -> &str {
    match kind {
        "PLAY_ON_DESKTOP" => "Play on desktop",
        "STREAM_ON_DESKTOP" => "Stream on desktop",
        "WATCH_VIDEO" => "Watch video",
        "WATCH_VIDEO_ON_MOBILE" => "Watch video on mobile",
        "PLAY_ON_PLAYSTATION" => "Play on PlayStation",
        "PLAY_ON_XBOX" => "Play on Xbox",
        "PLAY_ACTIVITY" => "Play an activity",
        "ACHIEVEMENT_IN_ACTIVITY" => "Activity achievement",
        other => other,
    }
}

fn publisher_text(ui: &egui::Ui, rect: Rect, publisher: &str) {
    let mut job = egui::text::LayoutJob::default();
    job.append(
        "Promoted by ",
        0.0,
        egui::TextFormat::simple(FontId::proportional(11.5), GRAY),
    );
    job.append(
        publisher,
        0.0,
        egui::TextFormat::simple(FontId::new(11.5, FontFamily::Name("heading".into())), WHITE),
    );
    job.wrap.max_width = rect.width();
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(job);
    ui.painter()
        .with_clip_rect(rect.intersect(ui.clip_rect()))
        .galley(rect.min, galley, WHITE);
}

fn right_text(ui: &egui::Ui, rect: Rect, value: &str, size: f32, color: Color32) {
    let mut job = egui::text::LayoutJob::simple(
        value.into(),
        FontId::proportional(size),
        color,
        rect.width(),
    );
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(job);
    let pos = egui::pos2(rect.right() - galley.size().x, rect.top());
    ui.painter()
        .with_clip_rect(rect.intersect(ui.clip_rect()))
        .galley(pos, galley, color);
}

fn text(
    ui: &egui::Ui,
    rect: Rect,
    value: &str,
    size: f32,
    color: Color32,
    bold: bool,
    rows: usize,
) {
    let font = FontId::new(
        size,
        if bold {
            FontFamily::Name("heading".into())
        } else {
            FontFamily::Proportional
        },
    );
    let mut job = egui::text::LayoutJob::simple(value.into(), font, color, rect.width());
    job.wrap.max_rows = rows;
    job.wrap.break_anywhere = rows == 1;
    let galley = ui.painter().layout_job(job);
    ui.painter()
        .with_clip_rect(rect.intersect(ui.clip_rect()))
        .galley(rect.min, galley, color);
}

fn card_button(
    ui: &mut egui::Ui,
    rect: Rect,
    label: &str,
    primary: bool,
    enabled: bool,
) -> egui::Response {
    let enabled = enabled && ui.is_enabled();
    let response = ui.interact(
        rect,
        ui.id().with(if primary { "primary" } else { "secondary" }),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let fill = match (primary, response.hovered()) {
        (true, false) => BLURPLE,
        (true, true) => Color32::from_rgb(71, 82, 196),
        (false, false) => Color32::from_rgb(49, 50, 56),
        (false, true) => Color32::from_rgb(64, 66, 73),
    };
    ui.painter()
        .rect_filled(rect, 7, if enabled { fill } else { LINE });
    let text_color = if enabled { WHITE } else { GRAY };
    let mut job = egui::text::LayoutJob::simple(
        label.into(),
        FontId::new(
            if matches!(label, "Complete the quest" | LAUNCH_QUEST_IN_DISCORD) {
                11.5
            } else {
                13.0
            },
            FontFamily::Name("heading".into()),
        ),
        text_color,
        rect.width() - 12.0,
    );
    job.wrap.max_rows = if label == LAUNCH_QUEST_IN_DISCORD {
        2
    } else {
        1
    };
    job.wrap.break_anywhere = label != LAUNCH_QUEST_IN_DISCORD;
    let galley = ui.painter().layout_job(job);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, text_color);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    response
        .on_hover_cursor(if enabled {
            egui::CursorIcon::PointingHand
        } else {
            egui::CursorIcon::Default
        })
        .on_hover_text(label)
}

fn pill(ui: &egui::Ui, pos: Pos2, label: &str, fill: Color32, color: Color32) {
    let galley = ui
        .painter()
        .layout_no_wrap(label.into(), FontId::proportional(9.0), color);
    let size = galley.size() + egui::vec2(12.0, 5.0);
    ui.painter()
        .rect_filled(Rect::from_min_size(pos, size), 8, fill);
    ui.painter()
        .galley(pos + egui::vec2(6.0, 2.0), galley, color);
}

fn paint_image(
    ui: &egui::Ui,
    texture: &egui::TextureHandle,
    rect: Rect,
    cover: bool,
    corners: egui::CornerRadius,
) {
    let size = texture.size_vec2();
    if cover {
        let uv = cover_uv(size, rect.size());
        egui::Image::new((texture.id(), rect.size()))
            .uv(uv)
            .corner_radius(corners)
            .paint_at(ui, rect);
    } else {
        let scale = (rect.width() / size.x).min(rect.height() / size.y);
        let fitted = Rect::from_min_size(
            egui::pos2(rect.left(), rect.bottom() - size.y * scale),
            size * scale,
        );
        egui::Image::new((texture.id(), fitted.size()))
            .corner_radius(corners)
            .paint_at(ui, fitted);
    }
}

fn cover_uv(image: Vec2, bounds: Vec2) -> Rect {
    let scale = (bounds.x / image.x).max(bounds.y / image.y);
    Rect::from_center_size(egui::pos2(0.5, 0.5), bounds / (image * scale))
}

fn gradient(p: &egui::Painter, rect: Rect, top: Color32, bottom: Color32) {
    let mut mesh = egui::Mesh::default();
    for (pos, color) in [
        (rect.left_top(), top),
        (rect.right_top(), top),
        (rect.right_bottom(), bottom),
        (rect.left_bottom(), bottom),
    ] {
        mesh.colored_vertex(pos, color);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    p.add(egui::Shape::mesh(mesh));
}

fn orb(p: &egui::Painter, rect: Rect, premium: bool) {
    let base = if premium {
        Color32::from_rgb(64, 16, 105)
    } else {
        Color32::from_rgb(7, 63, 79)
    };
    p.rect_filled(rect, 10, base);
    let c = rect.center();
    let r = rect.width() * 0.31;
    p.circle_filled(
        c,
        r * 1.33,
        Color32::from_rgba_unmultiplied(114, 73, 246, 45),
    );
    p.circle_stroke(
        c,
        r * 1.15,
        egui::Stroke::new(2.0_f32, Color32::from_rgb(127, 121, 255)),
    );
    let vertices = [
        egui::pos2(c.x, c.y - r),
        egui::pos2(c.x + r * 0.48, c.y - r * 0.35),
        egui::pos2(c.x + r, c.y),
        egui::pos2(c.x + r * 0.35, c.y + r * 0.4),
        egui::pos2(c.x, c.y + r),
        egui::pos2(c.x - r * 0.45, c.y + r * 0.4),
        egui::pos2(c.x - r, c.y),
        egui::pos2(c.x - r * 0.35, c.y - r * 0.4),
    ];
    let colors = [
        Color32::from_rgb(204, 213, 255),
        Color32::from_rgb(125, 179, 255),
        Color32::from_rgb(51, 112, 244),
        Color32::from_rgb(83, 96, 216),
    ];
    for i in 0..8 {
        p.add(egui::Shape::convex_polygon(
            vec![c, vertices[i], vertices[(i + 1) % 8]],
            colors[i % 4],
            egui::Stroke::NONE,
        ));
    }
    p.circle_filled(
        rect.min + egui::vec2(rect.width() * 0.19, rect.height() * 0.18),
        2.0,
        WHITE,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enrollment_list(enrolled: bool) -> QuestList {
        quests::parse(&format!(
            r#"{{"quests":[{{"id":"123","config":{{
            "expires_at":"2099-12-01T00:00:00Z",
            "application":{{"id":"456"}},
            "task_config_v2":{{"tasks":{{"PLAY_ON_DESKTOP":{{"target":900}}}}}}
        }},"user_status":{}}}]}}"#,
            if enrolled {
                r#"{"enrolled_at":"2026-11-29T00:00:00Z"}"#
            } else {
                "null"
            }
        ))
        .unwrap()
    }

    #[test]
    fn cards_accept_desktop_but_open_videos_and_activity_achievements_in_discord() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let headings = fonts.families[&FontFamily::Proportional].clone();
        fonts
            .families
            .insert(FontFamily::Name("heading".into()), headings);
        ctx.set_fonts(fonts);
        let mut artwork = QuestArtwork::new(&ctx, true);
        let mut render = |quest: &Quest, enrolling, error, events| {
            let mut selected = None;
            let mut origin = Pos2::ZERO;
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(440.0, 420.0))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        origin = ui.cursor().min;
                        selected = quest_card(
                            ui,
                            quest,
                            &mut artwork,
                            OffsetDateTime::now_utc(),
                            320.0,
                            false,
                            true,
                            false,
                            false,
                            enrolling,
                            error,
                        );
                    });
                },
            );
            (selected, origin)
        };
        let available = enrollment_list(false).quests.remove(0);
        let (_, origin) = render(&available, false, None, vec![]);
        let primary = origin + egui::vec2(236.0, 352.5);
        let click = |pressed| {
            vec![
                egui::Event::PointerMoved(primary),
                egui::Event::PointerButton {
                    pos: primary,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        render(&available, false, None, click(true));
        assert!(matches!(render(&available, false, None, click(false)).0,
            Some(CardAction::Accept { quest_id }) if quest_id == "123"));
        render(&available, true, Some("Wait for acceptance."), click(true));
        assert!(
            render(&available, true, Some("Wait for acceptance."), click(false))
                .0
                .is_none()
        );
        let accepted = enrollment_list(true).quests.remove(0);
        render(&accepted, false, None, vec![]);
        render(&accepted, false, None, click(true));
        assert!(matches!(render(&accepted, false, None, click(false)).0,
            Some(CardAction::Run { quest_id, mode: LaunchMode::Start }) if quest_id == "123"));
        for kind in ["WATCH_VIDEO", "WATCH_VIDEO_ON_MOBILE"] {
            for enrolled in [false, true] {
                let mut video = enrollment_list(enrolled).quests.remove(0);
                let tasks = &mut video.config.task_config_v2.as_mut().unwrap().tasks;
                tasks.clear();
                tasks.insert(
                    kind.into(),
                    quests::Task {
                        target: 30.0,
                        ..Default::default()
                    },
                );
                render(&video, false, Some("Enrollment blocked"), vec![]);
                render(&video, false, Some("Enrollment blocked"), click(true));
                assert!(matches!(
                    render(&video, false, Some("Enrollment blocked"), click(false)).0,
                    Some(CardAction::OpenDiscord)
                ));
            }
        }
        for enrolled in [false, true] {
            let mut activity = enrollment_list(enrolled).quests.remove(0);
            let tasks = &mut activity.config.task_config_v2.as_mut().unwrap().tasks;
            tasks.clear();
            tasks.insert("ACHIEVEMENT_IN_ACTIVITY".into(), quests::Task::default());
            render(&activity, false, Some("Enrollment blocked"), vec![]);
            render(&activity, false, Some("Enrollment blocked"), click(true));
            assert!(matches!(
                render(&activity, false, Some("Enrollment blocked"), click(false)).0,
                Some(CardAction::OpenDiscord)
            ));
            activity.user_status = Some(quests::UserStatus {
                completed_at: Some("date".into()),
                ..Default::default()
            });
            render(&activity, false, None, vec![]);
            render(&activity, false, None, click(true));
            assert!(render(&activity, false, None, click(false)).0.is_none());
        }
    }

    #[test]
    fn video_and_activity_achievement_quests_cannot_start_enrollment_in_the_app() {
        for (kind, label) in [
            ("WATCH_VIDEO", WATCH_ON_DISCORD),
            ("ACHIEVEMENT_IN_ACTIVITY", LAUNCH_QUEST_IN_DISCORD),
        ] {
            let mut list = enrollment_list(false);
            let tasks = &mut list.quests[0].config.task_config_v2.as_mut().unwrap().tasks;
            tasks.clear();
            tasks.insert(kind.into(), quests::Task::default());
            let mut menu = QuestMenu {
                token: Zeroizing::new("test-token".into()),
                list: Some(list),
                ..Default::default()
            };
            menu.accept_quest(&egui::Context::default(), "123", false);
            assert!(menu.enrolling.is_none());
            let error = menu
                .error
                .as_deref()
                .expect("Unsupported task should report how to open Discord");
            assert!(
                error.contains(label),
                "{kind}: expected {label:?} in {error:?}"
            );
        }
    }

    #[test]
    fn enrollment_refreshes_cards_after_server_confirmation_without_starting_a_session() {
        let mut menu = QuestMenu {
            list: Some(enrollment_list(false)),
            enrolling: Some("123".into()),
            ..Default::default()
        };
        menu.tx
            .send((
                menu.generation,
                LoadResult::Enrollment {
                    quest_id: "123".into(),
                    result: Ok(enrollment_list(true)),
                },
            ))
            .unwrap();
        menu.receive();
        assert!(menu.enrolling.is_none());
        assert!(menu.error.is_none());
        assert!(menu.enrollment_notice.is_some());
        assert_eq!(menu.list_revision, 1);
        assert_eq!(
            menu.quest("123").unwrap().status(OffsetDateTime::now_utc()),
            Status::InProgress
        );
        assert!(menu.take_launch().is_none());
        assert!(menu.pending_request.is_none());
    }

    #[test]
    fn enrollment_failures_preserve_cards_and_late_results_cannot_restore_logged_out_accounts() {
        let mut menu = QuestMenu {
            list: Some(enrollment_list(false)),
            enrolling: Some("123".into()),
            ..Default::default()
        };
        menu.tx
            .send((
                menu.generation,
                LoadResult::Enrollment {
                    quest_id: "123".into(),
                    result: Err("Verification failed. Refresh before retrying.".into()),
                },
            ))
            .unwrap();
        menu.receive();
        assert!(menu.error.is_some());
        assert!(menu.enrollment_notice.is_none());
        assert!(menu.enrolling.is_none());
        assert_eq!(
            menu.quest("123").unwrap().status(OffsetDateTime::now_utc()),
            Status::Available
        );
        let old_generation = menu.generation;
        menu.enrolling = Some("123".into());
        menu.logout();
        menu.tx
            .send((
                old_generation,
                LoadResult::Enrollment {
                    quest_id: "123".into(),
                    result: Ok(enrollment_list(true)),
                },
            ))
            .unwrap();
        menu.receive();
        assert!(menu.list.is_none());
        assert!(menu.enrollment_notice.is_none());
        assert!(menu.enrolling.is_none());
        assert_eq!(menu.list_revision, 0);
    }

    #[test]
    fn enrollment_does_not_send_requests_offline_while_busy_or_when_account_is_blocked() {
        let ctx = egui::Context::default();
        let mut menu = QuestMenu {
            token: Zeroizing::new("synthetic-token".into()),
            list: Some(enrollment_list(false)),
            ..Default::default()
        };
        menu.accept_quest(&ctx, "123", true);
        assert!(menu.enrolling.is_none());
        menu.loading = true;
        menu.accept_quest(&ctx, "123", false);
        assert!(menu.enrolling.is_none());
        menu.loading = false;
        menu.enrolling = Some("other-quest".into());
        menu.accept_quest(&ctx, "123", false);
        menu.refresh(&ctx, false);
        assert!(!menu.poll_progress(&ctx, false));
        assert!(!menu.loading);
        assert_eq!(menu.enrolling.as_deref(), Some("other-quest"));
        menu.enrolling = None;
        menu.list.as_mut().unwrap().quest_enrollment_blocked_until =
            Some("2099-12-01T00:00:00Z".into());
        menu.accept_quest(&ctx, "123", false);
        assert!(menu.enrolling.is_none());
        assert!(menu.error.as_deref().unwrap().contains("blocked"));
        assert!(menu.rx.try_recv().is_err());
    }

    #[test]
    fn token_input_discards_undo_history_and_cannot_restore_token_after_logout() {
        let ctx = egui::Context::default();
        let mut menu = QuestMenu::default();
        let render = |menu: &mut QuestMenu, time, events| {
            let mut input_id = None;
            let _ = ctx.run(
                egui::RawInput {
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let response = token_input(ui, &mut menu.token, 320.0);
                        response.request_focus();
                        input_id = Some(response.id);
                    });
                },
            );
            input_id.unwrap()
        };
        render(&mut menu, 0.0, vec![]);
        render(
            &mut menu,
            1.0,
            vec![egui::Event::Paste("synthetic-token-for-ui-test".into())],
        );
        assert_eq!(menu.token.as_str(), "synthetic-token-for-ui-test");
        let input_id = render(&mut menu, 3.0, vec![]);
        let state = egui::TextEdit::load_state(&ctx, input_id).unwrap();
        let undoer = state.undoer();
        assert!(!undoer.has_undo(&(Default::default(), String::new())));
        assert!(!undoer.is_in_flux());
        menu.logout();
        render(
            &mut menu,
            4.0,
            vec![egui::Event::Key {
                key: egui::Key::Z,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers {
                    ctrl: true,
                    command: true,
                    ..Default::default()
                },
            }],
        );
        assert!(menu.token.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn remember_is_opt_in_and_logout_cannot_be_undone_by_a_late_response() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("token.dpapi");
        let mut menu = QuestMenu {
            credential_store: Some(CredentialStore::at_path(path.clone())),
            token: Zeroizing::new("test-login-not-a-real-token".into()),
            ..Default::default()
        };
        menu.tx
            .send((
                menu.generation,
                LoadResult::Quests(Ok(QuestList::default())),
            ))
            .unwrap();
        menu.receive();
        assert!(!path.exists());
        menu.remember_me = true;
        menu.save_after_connect = true;
        menu.tx
            .send((
                menu.generation,
                LoadResult::Quests(Ok(QuestList::default())),
            ))
            .unwrap();
        menu.receive();
        assert!(menu.remembered);
        assert_eq!(
            CredentialStore::at_path(path.clone())
                .load()
                .unwrap()
                .unwrap()
                .as_str(),
            "test-login-not-a-real-token"
        );
        let previous_generation = menu.generation;
        menu.logout();
        assert!(menu.token.is_empty());
        assert!(!menu.remember_me);
        assert!(!path.exists());
        menu.tx
            .send((
                previous_generation,
                LoadResult::Quests(Ok(QuestList::default())),
            ))
            .unwrap();
        menu.receive();
        assert!(!path.exists());
        assert!(menu.list.is_none());
    }

    #[cfg(windows)]
    #[test]
    fn encryption_storage_failure_keeps_login_in_memory_and_reports_failure() {
        let directory = tempfile::tempdir().unwrap();
        let mut menu = QuestMenu {
            credential_store: Some(CredentialStore::at_path(directory.path().to_owned())),
            token: Zeroizing::new("test-login-not-a-real-token".into()),
            remember_me: true,
            save_after_connect: true,
            ..Default::default()
        };
        menu.tx
            .send((
                menu.generation,
                LoadResult::Quests(Ok(QuestList::default())),
            ))
            .unwrap();
        menu.receive();
        assert!(menu.list.is_some());
        assert!(!menu.remembered);
        assert!(menu.credential_error.is_some());
        assert!(!menu.save_after_connect);
    }
    fn request() -> QuestRequest {
        QuestRequest {
            quest: QuestSession {
                id: "quest".into(),
                name: "Firefox quest".into(),
                account_generation: 0,
                remaining: std::time::Duration::from_secs(900),
            },
            mode: LaunchMode::Queue,
        }
    }
    #[test]
    fn changing_or_forgetting_token_discards_inflight_account_data() {
        let mut menu = QuestMenu {
            loading: true,
            token: Zeroizing::new("old-token".into()),
            query: "old search".into(),
            filter: Some(Status::InProgress),
            ..Default::default()
        };
        let old_generation = menu.generation;
        menu.logout();
        assert!(menu.token.is_empty());
        assert!(menu.query.is_empty());
        assert_eq!(menu.filter, None);
        menu.tx
            .send((old_generation, LoadResult::Quests(Ok(QuestList::default()))))
            .unwrap();
        menu.receive();
        assert!(menu.list.is_none());
        assert!(!menu.loading);
        menu.token = Zeroizing::new("new-token".into());
        menu.tx
            .send((
                menu.generation,
                LoadResult::Quests(Ok(QuestList::default())),
            ))
            .unwrap();
        menu.receive();
        assert!(menu.list.is_some());
    }
    #[test]
    fn offline_mode_does_not_start_requests() {
        let mut menu = QuestMenu {
            token: Zeroizing::new("example".into()),
            ..Default::default()
        };
        menu.refresh(&egui::Context::default(), true);
        assert!(!menu.loading);
        menu.resolve_application(
            &egui::Context::default(),
            request(),
            vec!["1491208267928703226".into()],
            true,
        );
        assert!(menu.resolving_application.is_none());
    }

    #[test]
    fn resolved_apps_preserve_quests_and_stale_responses_cannot_open_an_app() {
        let app = database::parse(r#"[{"id":"1491208267928703226","name":"Firefox","executables":[{"os":"win32","name":"firefox.exe"}]}]"#).unwrap().remove(0);
        let mut menu = QuestMenu {
            list: Some(QuestList::default()),
            resolving_application: Some("quest".into()),
            pending_request: Some(request()),
            ..Default::default()
        };
        menu.tx
            .send((menu.generation, LoadResult::Application(Ok(app.clone()))))
            .unwrap();
        menu.receive();
        assert!(menu.list.is_some());
        assert!(menu.resolving_application.is_none());
        let launch = menu.take_launch().unwrap();
        assert_eq!(launch.game.id, app.id);
        assert_eq!(launch.mode, LaunchMode::Queue);
        assert_eq!(launch.quest.remaining.as_secs(), 900);
        assert!(menu.take_launch().is_none());
        assert_eq!(menu.applications().len(), 1);
        menu.tx
            .send((menu.generation, LoadResult::Application(Ok(app.clone()))))
            .unwrap();
        menu.receive();
        assert_eq!(menu.applications().len(), 1);
        let old_generation = menu.generation;
        menu.invalidate();
        menu.tx
            .send((old_generation, LoadResult::Application(Ok(app))))
            .unwrap();
        menu.receive();
        assert!(menu.take_launch().is_none());
    }
    #[test]
    fn cards_fit_responsive_columns_and_crop_without_stretching() {
        assert_eq!(gallery_columns(290.0), 1);
        assert_eq!(gallery_columns(700.0), 2);
        assert_eq!(gallery_columns(1000.0), 3);
        let uv = cover_uv(egui::vec2(800.0, 400.0), egui::vec2(300.0, 100.0));
        assert!((uv.width() - 1.0).abs() < 0.001);
        assert!((uv.height() - 2.0 / 3.0).abs() < 0.001);
        assert!(!valid_link("javascript:alert(1)"));
        assert!(!valid_link("https://user:pass@example.com"));
        assert!(valid_link("https://example.com/game"));
    }
    #[test]
    fn progress_uses_best_alternative_or_all_required_tasks() {
        let mut quest = quests::parse(r#"{"quests":[{"id":"1","config":{"task_config_v2":{"join_operator":"or","tasks":{"WATCH_VIDEO":{"target":40},"WATCH_VIDEO_ON_MOBILE":{"target":40}}}},"user_status":{"progress":{"WATCH_VIDEO":{"value":20}}}}]}"#).unwrap().quests.remove(0);
        assert_eq!(overall_progress(&quest), 0.5);
        quest.config.task_config_v2.as_mut().unwrap().join_operator = "and".into();
        assert_eq!(overall_progress(&quest), 0.25);
        quest.user_status.as_mut().unwrap().claimed_at = Some("date".into());
        assert_eq!(overall_progress(&quest), 1.0);
    }
}
