use super::{caption, heading};
use discord_quest_completer::{
    cdp::{self, CdpLaunchOutcome, CdpStatus, DiscordChannel, DiscordInstall},
    credentials::CredentialStore,
    database::{self, Game},
    discord_token::{self, DetectedAccount},
    quest_artwork::{QuestArtwork, asset_url},
    quest_runner::{
        self, ActiveQuestKind, ActivityJob, ActivitySettings, RunnerEvent, RunningQuestHandle,
        VideoJob, VideoSettings,
    },
    quests::{self, Quest, QuestList, Status, TaskCategory},
    scheduler::{QuestSession, SessionQueue},
};
use eframe::egui::{self, Color32, FontFamily, FontId, Pos2, Rect, RichText, Vec2};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::Duration,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use zeroize::{Zeroize, Zeroizing};

const CANVAS: Color32 = Color32::from_rgb(15, 18, 28);
const CARD: Color32 = Color32::from_rgb(22, 26, 40);
const LINE: Color32 = Color32::from_rgb(38, 44, 66);
const WHITE: Color32 = Color32::from_rgb(241, 244, 252);
const GRAY: Color32 = Color32::from_rgb(142, 152, 178);
const BLURPLE: Color32 = Color32::from_rgb(88, 101, 242);
const LAVENDER: Color32 = Color32::from_rgb(138, 146, 255);
const MINT: Color32 = Color32::from_rgb(62, 217, 163);
const AMBER: Color32 = Color32::from_rgb(246, 193, 119);
const CORAL: Color32 = Color32::from_rgb(248, 113, 133);
const CARD_HEIGHT: f32 = 380.0;
const GAP: f32 = 22.0;
const DISCORD_QUEST_HOME: &str = "https://discord.com/discovery/quests";
const DISCORD_QUEST_HOME_APP: &str = "discord://-/discovery/quests";

enum LoadResult {
    TokenDiscovery(Result<Vec<DetectedAccount>, String>),
    Quests(Result<QuestList, String>),
    Application(Result<Game, String>),
    Enrollment {
        quest_id: String,
        result: Result<QuestList, String>,
    },
    CdpProbe {
        port: u16,
        status: CdpStatus,
        discord_running: bool,
        auto_launch_if_closed: bool,
    },
    CdpLaunch(Result<CdpLaunchOutcome, String>),
    CdpRestore(Result<Option<DiscordInstall>, String>),
    CdpNavigate(Result<(), String>),
}
type Response = (u64, LoadResult);

struct ImportCancellation(Arc<AtomicBool>);

impl Drop for ImportCancellation {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

enum CardAction {
    RunDesktop { quest_id: String, mode: LaunchMode },
    RunVideo { quest_id: String, mode: LaunchMode },
    OpenActivityDialog { quest_id: String },
    StopRunner,
    Accept { quest_id: String },
    OpenDiscord,
}

struct ActivityDialogState {
    quest_id: String,
    quest_name: String,
    completed_checkpoints: u32,
    total_checkpoints: u32,
    navigating: bool,
    error: Option<String>,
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
    discovery_attempted: bool,
    import_cancel: Option<ImportCancellation>,
    detected_accounts: Vec<DetectedAccount>,
    selected_account: Option<(String, String)>,
    token: Zeroizing<String>,
    credential_store: Option<CredentialStore>,
    remember_me: bool,
    remembered: bool,
    save_after_connect: bool,
    credential_error: Option<String>,
    query: String,
    filter: Option<Status>,
    category_filter: Option<TaskCategory>,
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
    video_settings: VideoSettings,
    activity_settings: ActivitySettings,
    cdp_status: Option<CdpStatus>,
    discord_running: bool,
    cdp_checking: bool,
    cdp_launching: bool,
    cdp_notice: Option<String>,
    cdp_error: Option<String>,
    auto_launch_cdp: bool,
    restore_discord_on_exit: bool,
    launched_cdp_channel: Option<DiscordChannel>,
    cdp_restore_dispatched: bool,
    pending_auto_cdp_launch: bool,
    runner_tx: Sender<RunnerEvent>,
    runner_rx: Receiver<RunnerEvent>,
    active_runner: Option<RunningQuestHandle>,
    runner_progress: f32,
    runner_detail: String,
    video_queue: VecDeque<String>,
    activity_dialog: Option<ActivityDialogState>,
}

impl Default for QuestMenu {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        let (runner_tx, runner_rx) = mpsc::channel();
        Self {
            discovery_attempted: false,
            import_cancel: None,
            detected_accounts: Vec::new(),
            selected_account: None,
            token: Zeroizing::new(String::new()),
            credential_store: None,
            remember_me: false,
            remembered: false,
            save_after_connect: false,
            credential_error: None,
            query: String::new(),
            filter: None,
            category_filter: None,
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
            video_settings: VideoSettings::default(),
            activity_settings: ActivitySettings::default(),
            cdp_status: None,
            discord_running: false,
            cdp_checking: false,
            cdp_launching: false,
            cdp_notice: None,
            cdp_error: None,
            auto_launch_cdp: true,
            restore_discord_on_exit: true,
            launched_cdp_channel: None,
            cdp_restore_dispatched: false,
            pending_auto_cdp_launch: false,
            runner_tx,
            runner_rx,
            active_runner: None,
            runner_progress: 0.0,
            runner_detail: String::new(),
            video_queue: VecDeque::new(),
            activity_dialog: None,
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
        self.discovery_attempted = true;
        if let Some(cancel) = self.import_cancel.take() {
            cancel.0.store(true, Ordering::Relaxed);
        }
        if let Some(mut runner) = self.active_runner.take() {
            runner.stop(false);
        }
        self.runner_progress = 0.0;
        self.runner_detail.clear();
        self.video_queue.clear();
        self.activity_dialog = None;
        self.cdp_checking = false;
        self.cdp_launching = false;
        self.pending_auto_cdp_launch = false;
        self.detected_accounts.clear();
        self.selected_account = None;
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

    pub fn has_active_runner(&self) -> bool {
        self.active_runner.is_some()
    }

    pub fn stop_active_runner(&mut self, save_progress: bool) {
        if let Some(mut runner) = self.active_runner.take() {
            runner.stop(save_progress);
        }
        self.runner_progress = 0.0;
        self.runner_detail.clear();
        self.video_queue.clear();
    }

    pub fn logout(&mut self) {
        self.token.zeroize();
        self.remember_me = false;
        self.query.clear();
        self.filter = None;
        self.category_filter = None;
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
                LoadResult::TokenDiscovery(result) => {
                    self.import_cancel = None;
                    match result {
                        Ok(accounts) => self.detected_accounts = accounts,
                        Err(error) => self.error = Some(error),
                    }
                }
                LoadResult::Quests(result) => {
                    self.loading = false;
                    match result {
                        Ok(list) => {
                            self.detected_accounts.clear();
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
                LoadResult::CdpProbe {
                    port,
                    status,
                    discord_running,
                    auto_launch_if_closed,
                } => {
                    self.cdp_checking = false;
                    self.discord_running = discord_running || status.connected;
                    let connected = status.connected;
                    if connected && port != 0 {
                        self.activity_settings.cdp_port = port;
                    }
                    self.cdp_status = Some(status);
                    if connected {
                        self.cdp_error = None;
                    } else if auto_launch_if_closed
                        && !self.discord_running
                        && !self.cdp_launching
                        && cfg!(windows)
                    {
                        self.pending_auto_cdp_launch = true;
                    }
                }
                LoadResult::CdpLaunch(result) => {
                    self.cdp_launching = false;
                    match result {
                        Ok(CdpLaunchOutcome::AlreadyConnected { port, status }) => {
                            self.discord_running = true;
                            if port != 0 {
                                self.activity_settings.cdp_port = port;
                            }
                            self.cdp_status = Some(status);
                            self.cdp_error = None;
                            self.cdp_notice = Some("Discord is already connected.".into());
                            if let Some(dialog) = &mut self.activity_dialog {
                                dialog.error = None;
                            }
                        }
                        Ok(CdpLaunchOutcome::Launched {
                            port,
                            install,
                            restarted: _,
                            status,
                        }) => {
                            self.discord_running = true;
                            self.activity_settings.cdp_port = port;
                            self.launched_cdp_channel = Some(install.channel);
                            self.cdp_status = Some(status);
                            self.cdp_error = None;
                            self.cdp_notice = Some(format!(
                                "{} is ready for Activity quests.",
                                install.channel.display_name(),
                            ));
                            if let Some(dialog) = &mut self.activity_dialog {
                                dialog.error = None;
                            }
                        }
                        Err(error) => {
                            self.cdp_error = Some(error.clone());
                            self.cdp_notice = None;
                            if let Some(dialog) = &mut self.activity_dialog {
                                dialog.error = Some(error);
                            }
                        }
                    }
                }
                LoadResult::CdpRestore(result) => {
                    self.cdp_launching = false;
                    match result {
                        Ok(Some(install)) => {
                            self.discord_running = true;
                            self.cdp_status = Some(CdpStatus::default());
                            self.cdp_error = None;
                            self.cdp_notice = Some(format!(
                                "{} has been restarted normally.",
                                install.channel.display_name()
                            ));
                        }
                        Ok(None) => {
                            self.cdp_status = Some(CdpStatus::default());
                            self.cdp_error = None;
                            self.cdp_notice = Some("Discord is already in normal mode.".into());
                        }
                        Err(error) => {
                            self.cdp_error = Some(error);
                            self.cdp_notice = None;
                        }
                    }
                }
                LoadResult::CdpNavigate(result) => {
                    if let Some(dialog) = &mut self.activity_dialog {
                        dialog.navigating = false;
                        match result {
                            Ok(()) => dialog.error = None,
                            Err(error) => dialog.error = Some(error),
                        }
                    }
                }
            }
        }
    }

    pub fn poll_runner(&mut self, ctx: &egui::Context, offline: bool, desktop_busy: bool) {
        let mut advance_video_queue = false;
        let mut trigger_refresh = false;
        while let Ok(event) = self.runner_rx.try_recv() {
            match event {
                RunnerEvent::Progress {
                    quest_id,
                    account_generation,
                    progress,
                    detail,
                } => {
                    if account_generation != self.generation {
                        continue;
                    }
                    if self
                        .active_runner
                        .as_ref()
                        .is_some_and(|runner| runner.quest_id == quest_id)
                    {
                        self.runner_progress = progress.clamp(0.0, 1.0);
                        self.runner_detail = detail;
                    }
                }
                RunnerEvent::Completed {
                    quest_id,
                    account_generation,
                } => {
                    if account_generation != self.generation {
                        continue;
                    }
                    if self
                        .active_runner
                        .as_ref()
                        .is_some_and(|runner| runner.quest_id == quest_id)
                    {
                        self.active_runner = None;
                        self.runner_progress = 0.0;
                        self.runner_detail.clear();
                        self.error = None;
                        self.enrollment_notice =
                            Some("Quest completed! Refreshing quest status from Discord.".into());
                        trigger_refresh = true;
                        advance_video_queue = true;
                    }
                }
                RunnerEvent::Stopped {
                    quest_id,
                    account_generation,
                } => {
                    if account_generation != self.generation {
                        continue;
                    }
                    if self
                        .active_runner
                        .as_ref()
                        .is_some_and(|runner| runner.quest_id == quest_id)
                    {
                        self.active_runner = None;
                        self.runner_progress = 0.0;
                        self.runner_detail.clear();
                        trigger_refresh = true;
                    }
                }
                RunnerEvent::Failed {
                    quest_id,
                    account_generation,
                    error,
                } => {
                    if account_generation != self.generation {
                        continue;
                    }
                    if self
                        .active_runner
                        .as_ref()
                        .is_some_and(|runner| runner.quest_id == quest_id)
                    {
                        self.active_runner = None;
                        self.runner_progress = 0.0;
                        self.runner_detail.clear();
                        self.error = Some(error);
                        self.enrollment_notice = None;
                    }
                }
            }
        }
        if self
            .active_runner
            .as_ref()
            .is_some_and(RunningQuestHandle::is_finished)
        {
            self.active_runner = None;
            self.runner_progress = 0.0;
            self.runner_detail.clear();
        }
        if trigger_refresh {
            self.refresh(ctx, offline);
        }
        if advance_video_queue && self.active_runner.is_none() && !desktop_busy && !offline {
            self.start_next_queued_video(ctx, offline, desktop_busy);
        }
        if std::mem::take(&mut self.pending_auto_cdp_launch) {
            self.launch_discord_cdp(ctx, false);
        }
        if self.active_runner.is_some() || self.cdp_launching {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn check_cdp(&mut self, ctx: &egui::Context) {
        self.check_cdp_inner(ctx, false);
    }

    fn check_cdp_inner(&mut self, ctx: &egui::Context, auto_launch_if_closed: bool) {
        if self.cdp_checking || self.cdp_launching {
            return;
        }
        self.cdp_checking = true;
        self.cdp_error = None;
        let preferred_port = Some(self.activity_settings.normalized().cdp_port);
        let generation = self.generation;
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let (port, status) = cdp::probe_cdp_auto(preferred_port);
            let discord_running = status.connected || cdp::is_any_discord_running();
            let _ = tx.send((
                generation,
                LoadResult::CdpProbe {
                    port,
                    status,
                    discord_running,
                    auto_launch_if_closed,
                },
            ));
            ctx.request_repaint();
        });
    }

    fn launch_discord_cdp(&mut self, ctx: &egui::Context, restart_if_running: bool) {
        if self.cdp_launching {
            return;
        }
        self.cdp_launching = true;
        self.cdp_checking = false;
        self.cdp_error = None;
        self.cdp_notice = None;
        if let Some(dialog) = &mut self.activity_dialog {
            dialog.error = None;
        }
        let preferred_port = Some(self.activity_settings.normalized().cdp_port);
        let generation = self.generation;
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = cdp::ensure_discord_cdp_auto(preferred_port, restart_if_running)
                .map_err(|err| format!("{err:#}"));
            let _ = tx.send((generation, LoadResult::CdpLaunch(result)));
            ctx.request_repaint();
        });
    }

    fn restore_discord_normal_now(&mut self, ctx: &egui::Context) {
        if self.cdp_launching {
            return;
        }
        self.cdp_launching = true;
        self.cdp_checking = false;
        self.cdp_error = None;
        self.cdp_notice = None;
        let port = self.activity_settings.normalized().cdp_port;
        let channel = self.launched_cdp_channel;
        let generation = self.generation;
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result =
                cdp::restore_discord_normal_mode(port, channel).map_err(|err| format!("{err:#}"));
            let _ = tx.send((generation, LoadResult::CdpRestore(result)));
            ctx.request_repaint();
        });
    }

    pub fn trigger_cdp_restore_on_exit(&mut self) {
        if self.cdp_restore_dispatched {
            return;
        }
        self.cdp_restore_dispatched = true;
        if cfg!(windows) && self.restore_discord_on_exit {
            let port = self.activity_settings.normalized().cdp_port;
            let _ = cdp::spawn_restore_discord_normal_helper(port, self.launched_cdp_channel);
        }
    }

    fn navigate_activity_in_discord(&mut self, ctx: &egui::Context, quest_id: &str) {
        let cdp_connected = self.cdp_status.as_ref().is_some_and(|s| s.connected);
        if !cdp_connected {
            open_discord_quest_home(ctx);
            return;
        }
        if let Some(dialog) = &mut self.activity_dialog {
            if dialog.navigating {
                return;
            }
            dialog.navigating = true;
            dialog.error = None;
        }
        let port = self.activity_settings.normalized().cdp_port;
        let path = format!("/quest-home#{quest_id}");
        let generation = self.generation;
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = cdp::navigate_discord_spa(port, &path).map_err(|_| {
                "Couldn't open the quest page automatically. Open Discord and go to Quest Home manually."
                    .to_owned()
            });
            let _ = tx.send((generation, LoadResult::CdpNavigate(result)));
            ctx.request_repaint();
        });
    }

    fn start_video_quest(
        &mut self,
        ctx: &egui::Context,
        quest_id: &str,
        mode: LaunchMode,
        offline: bool,
        desktop_busy: bool,
    ) {
        if offline || self.token.trim().is_empty() {
            self.error = Some("Connect your Discord account online to run video quests.".into());
            return;
        }
        if desktop_busy && mode == LaunchMode::Start {
            self.error =
                Some("Stop the active desktop session before starting a video quest.".into());
            return;
        }
        let Some(quest) = self.quest(quest_id) else {
            return;
        };
        let plan = match quest.video_progress_plan(OffsetDateTime::now_utc()) {
            Ok(plan) => plan,
            Err(error) => {
                self.error = Some(error.to_string());
                return;
            }
        };
        let quest_name = quest.name().to_owned();
        if self
            .active_runner
            .as_ref()
            .is_some_and(|r| r.quest_id == quest_id)
            || self.video_queue.iter().any(|id| id == quest_id)
        {
            self.error = Some("This video quest is already running or queued.".into());
            return;
        }
        if mode == LaunchMode::Queue || self.active_runner.is_some() {
            self.video_queue.push_back(quest_id.to_owned());
            self.error = None;
            self.enrollment_notice = Some(format!("Added \"{quest_name}\" to the video queue."));
            return;
        }

        self.video_settings = self.video_settings.normalized();
        let initial_pct = (plan.current_seconds / f64::from(plan.target_seconds)).clamp(0.0, 1.0);
        self.runner_progress = initial_pct as f32;
        self.runner_detail = format!("Starting video quest \"{quest_name}\"...");
        self.error = None;
        self.enrollment_notice = None;
        let ctx_notify = ctx.clone();
        let handle = quest_runner::spawn_video_quest(
            VideoJob {
                quest_id: quest_id.to_owned(),
                quest_name,
                account_generation: self.generation,
                token: self.token.clone(),
                target_seconds: plan.target_seconds,
                initial_seconds: plan.current_seconds,
                settings: self.video_settings,
            },
            self.runner_tx.clone(),
            move || ctx_notify.request_repaint(),
        );
        self.active_runner = Some(handle);
    }

    fn start_next_queued_video(&mut self, ctx: &egui::Context, offline: bool, desktop_busy: bool) {
        while let Some(next_id) = self.video_queue.pop_front() {
            let valid = self
                .quest(&next_id)
                .is_some_and(|q| q.video_progress_plan(OffsetDateTime::now_utc()).is_ok());
            if valid {
                self.start_video_quest(ctx, &next_id, LaunchMode::Start, offline, desktop_busy);
                return;
            }
        }
    }

    fn open_activity_dialog(
        &mut self,
        ctx: &egui::Context,
        quest_id: &str,
        offline: bool,
        desktop_busy: bool,
    ) {
        if offline || self.token.trim().is_empty() {
            self.error = Some("Connect your Discord account online to run activity quests.".into());
            return;
        }
        if desktop_busy {
            self.error =
                Some("Stop the active desktop session before starting an activity quest.".into());
            return;
        }
        if self.active_runner.is_some() {
            self.error = Some("Stop the active quest before starting an activity quest.".into());
            return;
        }
        let Some(quest) = self.quest(quest_id) else {
            return;
        };
        let plan = match quest.activity_achievement_plan(OffsetDateTime::now_utc()) {
            Ok(plan) => plan,
            Err(error) => {
                self.error = Some(error.to_string());
                return;
            }
        };
        let quest_id_owned = quest.id.clone();
        let quest_name = quest.name().to_owned();
        self.error = None;
        self.activity_dialog = Some(ActivityDialogState {
            quest_id: quest_id_owned,
            quest_name,
            completed_checkpoints: plan.completed_checkpoints,
            total_checkpoints: plan.total_checkpoints,
            navigating: false,
            error: None,
        });
        self.check_cdp_inner(ctx, self.auto_launch_cdp);
    }

    fn start_activity_quest(
        &mut self,
        ctx: &egui::Context,
        quest_id: &str,
        offline: bool,
        desktop_busy: bool,
    ) {
        if offline || self.token.trim().is_empty() {
            self.error = Some("Connect your Discord account online to run activity quests.".into());
            return;
        }
        if desktop_busy || self.active_runner.is_some() {
            self.error = Some("Stop the active session before starting an activity quest.".into());
            return;
        }
        if !self
            .cdp_status
            .as_ref()
            .is_some_and(|status| status.connected)
        {
            if let Some(dialog) = &mut self.activity_dialog {
                dialog.error = Some(
                    "Discord isn't connected yet. Click Restart Discord or Open Discord above, then try again."
                        .into(),
                );
            }
            return;
        }
        let Some(quest) = self.quest(quest_id) else {
            self.activity_dialog = None;
            return;
        };
        let plan = match quest.activity_achievement_plan(OffsetDateTime::now_utc()) {
            Ok(plan) => plan,
            Err(error) => {
                self.error = Some(error.to_string());
                self.activity_dialog = None;
                return;
            }
        };
        let quest_name = quest.name().to_owned();
        self.activity_settings = self.activity_settings.normalized();
        self.activity_dialog = None;
        self.runner_progress =
            (plan.completed_checkpoints as f32 / plan.total_checkpoints as f32).clamp(0.0, 0.99);
        self.runner_detail = "Connecting to the Activity in Discord...".into();
        self.error = None;
        self.enrollment_notice = None;
        let ctx_notify = ctx.clone();
        let handle = quest_runner::spawn_activity_quest(
            ActivityJob {
                quest_id: quest_id.to_owned(),
                quest_name,
                application_id: plan.application_id,
                account_generation: self.generation,
                token: self.token.clone(),
                completed_checkpoints: plan.completed_checkpoints,
                total_checkpoints: plan.total_checkpoints,
                settings: self.activity_settings,
            },
            self.runner_tx.clone(),
            move || ctx_notify.request_repaint(),
        );
        self.active_runner = Some(handle);
    }

    fn refresh(&mut self, ctx: &egui::Context, offline: bool) {
        if offline
            || self.import_cancel.is_some()
            || self.loading
            || self.enrolling.is_some()
            || self.token.trim().is_empty()
        {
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

    fn should_discover(&self, offline: bool) -> bool {
        cfg!(windows)
            && !offline
            && !self.discovery_attempted
            && self.token.is_empty()
            && self.list.is_none()
            && !self.loading
            && self.import_cancel.is_none()
    }

    fn extract_token(&mut self, ctx: &egui::Context, offline: bool) {
        if offline || !cfg!(windows) || self.loading || self.import_cancel.is_some() {
            return;
        }
        self.invalidate();
        let cancel = Arc::new(AtomicBool::new(false));
        self.import_cancel = Some(ImportCancellation(cancel.clone()));
        let generation = self.generation;
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = discord_token::discover_all(&cancel).map_err(|error| error.to_string());
            if !cancel.load(Ordering::Relaxed) {
                let _ = tx.send((generation, LoadResult::TokenDiscovery(result)));
                ctx.request_repaint();
            }
        });
    }

    fn select_detected_account(&mut self, index: usize) {
        if index >= self.detected_accounts.len() {
            return;
        }
        let token = self.detected_accounts[index].token.clone();
        let identity = (
            self.detected_accounts[index].id.clone(),
            self.detected_accounts[index].username.clone(),
        );
        let accounts = std::mem::take(&mut self.detected_accounts);
        self.invalidate();
        self.detected_accounts = accounts;
        self.selected_account = Some(identity);
        self.forget_saved_login();
        self.token = token;
    }

    fn manual_token_changed(&mut self) {
        let accounts = std::mem::take(&mut self.detected_accounts);
        self.invalidate();
        self.detected_accounts = accounts;
        self.forget_saved_login();
    }

    fn connection_form(&mut self, ui: &mut egui::Ui, offline: bool) {
        if self.should_discover(offline) {
            self.extract_token(ui.ctx(), offline);
        }
        ui.add_space(12.0);
        ui.label(heading("Choose your account", 28.0));
        ui.label(
            RichText::new("Your quests, progress, and rewards. All in one place.")
                .size(14.0)
                .color(GRAY),
        );
        ui.add_space(22.0);
        if ui.available_width() >= 760.0 {
            let width = ui.available_width();
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2((width - 20.0) * 0.56, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| self.account_panel(ui, offline),
                );
                ui.add_space(10.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| self.login_panel(ui, offline),
                );
            });
        } else {
            self.account_panel(ui, offline);
            ui.add_space(16.0);
            self.login_panel(ui, offline);
        }
    }

    fn account_panel(&mut self, ui: &mut egui::Ui, offline: bool) {
        egui::Frame::new()
            .fill(CARD)
            .stroke(egui::Stroke::new(1.0_f32, LINE))
            .corner_radius(16)
            .inner_margin(20)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(heading("Detected accounts", 17.0));
                    ui.label(
                        RichText::new(format!("{}", self.detected_accounts.len()))
                            .size(12.0)
                            .color(LAVENDER),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                !offline
                                    && cfg!(windows)
                                    && !self.loading
                                    && self.import_cancel.is_none(),
                                egui::Button::new(RichText::new("Refresh").color(LAVENDER))
                                    .frame(false),
                            )
                            .clicked()
                        {
                            self.extract_token(ui.ctx(), offline);
                        }
                    });
                });
                ui.label(
                    RichText::new("From your installed Discord clients")
                        .size(12.0)
                        .color(GRAY),
                );
                ui.add_space(14.0);
                if self.import_cancel.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new("Looking for your accounts...").color(GRAY));
                        if ui.small_button("Cancel").clicked() {
                            self.invalidate();
                        }
                    });
                }
                let mut selected = None;
                for (index, account) in self.detected_accounts.iter().enumerate() {
                    let active = self
                        .selected_account
                        .as_ref()
                        .is_some_and(|(id, _)| id == &account.id);
                    if account_choice(ui, account, active, !self.loading).clicked() {
                        selected = Some(index);
                    }
                    ui.add_space(4.0);
                }
                if let Some(index) = selected {
                    self.select_detected_account(index);
                }
                if self.detected_accounts.is_empty() && self.import_cancel.is_none() {
                    ui.add_space(20.0);
                    ui.label(heading(
                        if offline {
                            "You're offline"
                        } else {
                            "No accounts to show yet"
                        },
                        17.0,
                    ));
                    ui.label(
                        RichText::new(if offline {
                            "Account discovery is paused in offline mode."
                        } else {
                            "Open Discord and sign in, then refresh this list."
                        })
                        .size(13.0)
                        .color(GRAY),
                    );
                    ui.add_space(20.0);
                }
                ui.add_space(8.0);
                ui.label(
                    RichText::new("Missing an account? Switch to it in Discord and refresh.")
                        .size(11.0)
                        .color(GRAY),
                );
            });
    }

    fn login_panel(&mut self, ui: &mut egui::Ui, offline: bool) {
        egui::Frame::new()
            .fill(CARD)
            .stroke(egui::Stroke::new(1.0_f32, LINE))
            .corner_radius(16)
            .inner_margin(20)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(heading("Ready when you are", 17.0));
                ui.add_space(8.0);
                if let Some((_, name)) = &self.selected_account {
                    ui.add(
                        egui::Label::new(RichText::new(name).size(20.0).strong().color(WHITE))
                            .truncate(),
                    );
                    ui.label(
                        RichText::new("Selected Discord account")
                            .size(12.0)
                            .color(GRAY),
                    );
                } else {
                    ui.label(
                        RichText::new("Select an account from the list to continue.")
                            .size(13.0)
                            .color(GRAY),
                    );
                }
                ui.add_space(18.0);
                let changed = ui
                    .add_enabled(
                        self.credential_store.is_some(),
                        egui::Checkbox::new(&mut self.remember_me, "Remember me"),
                    )
                    .changed();
                ui.label(
                    RichText::new("Stay connected on this device.")
                        .size(11.0)
                        .color(GRAY),
                );
                if changed {
                    if self.remember_me {
                        self.save_after_connect = self.loading;
                    } else {
                        self.forget_saved_login();
                    }
                }
                ui.add_space(14.0);
                if connect_button(
                    ui,
                    if self.loading {
                        "Connecting..."
                    } else {
                        "Connect to Discord"
                    },
                    !offline
                        && self.import_cancel.is_none()
                        && !self.loading
                        && !self.token.trim().is_empty(),
                )
                .clicked()
                {
                    self.save_after_connect = self.remember_me;
                    self.refresh(ui.ctx(), offline);
                }
                if self.loading {
                    ui.spinner();
                }
                ui.add_space(18.0);
                ui.separator();
                ui.add_space(10.0);
                egui::CollapsingHeader::new(RichText::new("Use a token instead").color(GRAY))
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Discord authorization token")
                                .size(12.0)
                                .color(GRAY),
                        );
                        let width = ui.available_width();
                        if token_input(ui, &mut self.token, width).changed() {
                            self.manual_token_changed();
                        }
                        ui.label(
                            RichText::new("Paste a token, then use Connect above.")
                                .size(11.0)
                                .color(GRAY),
                        );
                    });
                if self.remembered && ui.small_button("Forget saved login").clicked() {
                    self.logout();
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
        let previous_category_filter = self.category_filter;
        let previous_sort = self.sort;
        egui::Frame::new()
            .fill(CANVAS)
            .stroke(egui::Stroke::new(1.0_f32, LINE))
            .corner_radius(14)
            .inner_margin(18)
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
                                    egui::Button::new(RichText::new("Logout").color(CORAL))
                                        .fill(Color32::from_rgb(48, 28, 38))
                                        .stroke(egui::Stroke::new(
                                            1.0_f32,
                                            Color32::from_rgb(96, 48, 64),
                                        )),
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
                        let mut trigger_cdp_check = false;
                        let mut trigger_cdp_launch = false;
                        let mut trigger_cdp_restore = false;
                        ui.menu_button("Settings", |ui| {
                            ui.set_min_width(316.0);
                            ui.spacing_mut().slider_width = 210.0;
                            ui.label(
                                RichText::new("VIDEO QUESTS")
                                    .size(10.0)
                                    .extra_letter_spacing(0.8)
                                    .color(GRAY),
                            );
                            ui.add_space(4.0);
                            setting_value_header(
                                ui,
                                "Playback speed",
                                &format!("{:.1}x", self.video_settings.speed_multiplier),
                            );
                            ui.add(
                                egui::Slider::new(
                                    &mut self.video_settings.speed_multiplier,
                                    0.1..=2.0,
                                )
                                .step_by(0.1)
                                .fixed_decimals(1)
                                .suffix("x"),
                            );
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                for preset in [0.5_f64, 1.0, 1.5, 2.0] {
                                    let active =
                                        (self.video_settings.speed_multiplier - preset).abs()
                                            < 0.05;
                                    if setting_preset_chip(ui, &format!("{preset:.1}x"), active)
                                        .clicked()
                                    {
                                        self.video_settings.speed_multiplier = preset;
                                    }
                                }
                            });
                            ui.add_space(8.0);
                            setting_value_header(
                                ui,
                                "Update interval",
                                &format!("{}s", self.video_settings.heartbeat_interval_secs),
                            );
                            ui.add(
                                egui::Slider::new(
                                    &mut self.video_settings.heartbeat_interval_secs,
                                    10..=30,
                                )
                                .step_by(1.0)
                                .suffix(" s"),
                            );
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                for preset in [10_u64, 15, 20, 30] {
                                    let active =
                                        self.video_settings.heartbeat_interval_secs == preset;
                                    if setting_preset_chip(ui, &format!("{preset}s"), active)
                                        .clicked()
                                    {
                                        self.video_settings.heartbeat_interval_secs = preset;
                                    }
                                }
                            });
                            self.video_settings = self.video_settings.normalized();

                            ui.add_space(8.0);
                            ui.separator();
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("ACTIVITY QUESTS")
                                    .size(10.0)
                                    .extra_letter_spacing(0.8)
                                    .color(GRAY),
                            );
                            ui.add_space(4.0);
                            let cdp_connected =
                                self.cdp_status.as_ref().is_some_and(|s| s.connected);
                            egui::Frame::new()
                                .fill(Color32::from_rgb(16, 19, 30))
                                .stroke(egui::Stroke::new(1.0_f32, LINE))
                                .corner_radius(10)
                                .inner_margin(10)
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    if self.cdp_launching {
                                        ui.horizontal(|ui| {
                                            ui.spinner();
                                            ui.label(
                                                RichText::new("Connecting to Discord...")
                                                    .size(11.5)
                                                    .color(LAVENDER),
                                            );
                                        });
                                    } else if let Some(error) = &self.cdp_error {
                                        ui.colored_label(Color32::LIGHT_RED, error);
                                    } else {
                                        match &self.cdp_status {
                                            Some(status) if status.connected => {
                                                let title = status
                                                    .target_title
                                                    .as_deref()
                                                    .map(str::trim)
                                                    .filter(|title| !title.is_empty())
                                                    .unwrap_or("Discord");
                                                ui.horizontal(|ui| {
                                                    let (dot, _) = ui.allocate_exact_size(
                                                        egui::vec2(8.0, 8.0),
                                                        egui::Sense::hover(),
                                                    );
                                                    ui.painter().circle_filled(
                                                        dot.center(),
                                                        4.0,
                                                        MINT,
                                                    );
                                                    ui.colored_label(
                                                        MINT,
                                                        format!("Connected to {title}"),
                                                    );
                                                });
                                            }
                                            Some(status) => {
                                                ui.colored_label(
                                                    AMBER,
                                                    status
                                                        .error
                                                        .as_deref()
                                                        .unwrap_or("Discord isn't connected yet."),
                                                );
                                            }
                                            None if self.cdp_checking => {
                                                ui.horizontal(|ui| {
                                                    ui.spinner();
                                                    ui.label(
                                                        RichText::new("Checking Discord...")
                                                            .color(GRAY),
                                                    );
                                                });
                                            }
                                            None => {
                                                ui.label(
                                                    RichText::new(
                                                        "Open or restart Discord to connect.",
                                                    )
                                                    .size(11.5)
                                                    .color(GRAY),
                                                );
                                            }
                                        }
                                    }
                                    if let Some(notice) = &self.cdp_notice {
                                        ui.label(RichText::new(notice).size(11.0).color(MINT));
                                    }
                                    ui.add_space(6.0);
                                    if cfg!(windows) {
                                        let launch_label = if self.cdp_launching {
                                            "Working..."
                                        } else if cdp_connected || self.discord_running {
                                            "Restart Discord"
                                        } else {
                                            "Open Discord"
                                        };
                                        ui.horizontal(|ui| {
                                            if ui
                                                .add_enabled(
                                                    !self.cdp_checking && !self.cdp_launching,
                                                    egui::Button::new("Check").small(),
                                                )
                                                .clicked()
                                            {
                                                trigger_cdp_check = true;
                                            }
                                            if ui
                                                .add_enabled(
                                                    !self.cdp_launching,
                                                    egui::Button::new(launch_label).small(),
                                                )
                                                .on_hover_text(
                                                    "Reopen Discord so Activity quests can be detected automatically.",
                                                )
                                                .clicked()
                                            {
                                                trigger_cdp_launch = true;
                                            }
                                            if cdp_connected
                                                && ui
                                                    .add_enabled(
                                                        !self.cdp_launching,
                                                        egui::Button::new("Reset").small(),
                                                    )
                                                    .on_hover_text(
                                                        "Restart Discord in its normal mode.",
                                                    )
                                                    .clicked()
                                            {
                                                trigger_cdp_restore = true;
                                            }
                                        });
                                        ui.add_space(4.0);
                                        ui.checkbox(
                                            &mut self.auto_launch_cdp,
                                            "Auto-open Discord if closed",
                                        );
                                        ui.checkbox(
                                            &mut self.restore_discord_on_exit,
                                            "Restore normal Discord on exit",
                                        );
                                    } else if ui
                                        .add_enabled(
                                            !self.cdp_checking && !self.cdp_launching,
                                            egui::Button::new("Check Discord").small(),
                                        )
                                        .clicked()
                                    {
                                        trigger_cdp_check = true;
                                    }
                                });
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("Wait between steps")
                                    .size(12.0)
                                    .color(WHITE),
                            );
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                for (label, min_s, max_s) in [
                                    ("Quick (1–2m)", 60_u32, 120_u32),
                                    ("Balanced (3–5m)", 180, 300),
                                    ("Relaxed (5–8m)", 300, 480),
                                ] {
                                    let active = self.activity_settings.checkpoint_min_secs
                                        == min_s
                                        && self.activity_settings.checkpoint_max_secs == max_s;
                                    if setting_preset_chip(ui, label, active).clicked() {
                                        self.activity_settings.checkpoint_min_secs = min_s;
                                        self.activity_settings.checkpoint_max_secs = max_s;
                                    }
                                }
                            });
                            ui.add_space(6.0);
                            let prev_min = self.activity_settings.checkpoint_min_secs;
                            let prev_max = self.activity_settings.checkpoint_max_secs;
                            setting_value_header(
                                ui,
                                "Min wait",
                                &format_wait_label(self.activity_settings.checkpoint_min_secs),
                            );
                            ui.add(
                                egui::Slider::new(
                                    &mut self.activity_settings.checkpoint_min_secs,
                                    30..=600,
                                )
                                .step_by(10.0)
                                .suffix(" s"),
                            );
                            if self.activity_settings.checkpoint_min_secs != prev_min
                                && self.activity_settings.checkpoint_min_secs
                                    > self.activity_settings.checkpoint_max_secs
                            {
                                self.activity_settings.checkpoint_max_secs =
                                    self.activity_settings.checkpoint_min_secs.max(60);
                            }
                            ui.add_space(4.0);
                            setting_value_header(
                                ui,
                                "Max wait",
                                &format_wait_label(self.activity_settings.checkpoint_max_secs),
                            );
                            ui.add(
                                egui::Slider::new(
                                    &mut self.activity_settings.checkpoint_max_secs,
                                    60..=900,
                                )
                                .step_by(10.0)
                                .suffix(" s"),
                            );
                            if self.activity_settings.checkpoint_max_secs != prev_max
                                && self.activity_settings.checkpoint_max_secs
                                    < self.activity_settings.checkpoint_min_secs
                            {
                                self.activity_settings.checkpoint_min_secs =
                                    self.activity_settings.checkpoint_max_secs.min(600);
                            }
                            self.activity_settings = self.activity_settings.normalized();

                            let default_video = VideoSettings::default();
                            let default_activity = ActivitySettings::default();
                            let modified = (self.video_settings.speed_multiplier
                                - default_video.speed_multiplier)
                                .abs()
                                > 0.01
                                || self.video_settings.heartbeat_interval_secs
                                    != default_video.heartbeat_interval_secs
                                || self.activity_settings.checkpoint_min_secs
                                    != default_activity.checkpoint_min_secs
                                || self.activity_settings.checkpoint_max_secs
                                    != default_activity.checkpoint_max_secs
                                || !self.auto_launch_cdp
                                || !self.restore_discord_on_exit;
                            if modified {
                                ui.add_space(6.0);
                                ui.separator();
                                ui.add_space(4.0);
                                if setting_preset_chip(ui, "Reset to recommended defaults", false)
                                    .clicked()
                                {
                                    let current_port = self.activity_settings.cdp_port;
                                    self.video_settings = default_video;
                                    self.activity_settings = ActivitySettings {
                                        cdp_port: current_port,
                                        ..default_activity
                                    };
                                    self.auto_launch_cdp = true;
                                    self.restore_discord_on_exit = true;
                                }
                            }
                        });
                        if trigger_cdp_check {
                            self.check_cdp(ui.ctx());
                        }
                        if trigger_cdp_launch {
                            self.launch_discord_cdp(ui.ctx(), true);
                        }
                        if trigger_cdp_restore {
                            self.restore_discord_normal_now(ui.ctx());
                        }
                        let now_toolbar = OffsetDateTime::now_utc();
                        let active_filter_count = usize::from(self.filter.is_some())
                            + usize::from(self.category_filter.is_some());
                        let filter_button_label = if active_filter_count > 0 {
                            RichText::new(format!("Filters · {active_filter_count}"))
                                .strong()
                                .color(LAVENDER)
                        } else {
                            RichText::new("Filters").color(WHITE)
                        };
                        ui.menu_button(filter_button_label, |ui| {
                            ui.set_min_width(232.0);
                            ui.label(
                                RichText::new("QUEST TYPE")
                                    .size(10.0)
                                    .extra_letter_spacing(0.8)
                                    .color(GRAY),
                            );
                            ui.add_space(4.0);
                            let total_for_type = self
                                .list
                                .as_ref()
                                .map(|list| {
                                    list.quests
                                        .iter()
                                        .filter(|q| {
                                            self.filter.is_none_or(|s| q.status(now_toolbar) == s)
                                        })
                                        .count()
                                })
                                .unwrap_or(0);
                            if filter_menu_row(
                                ui,
                                "All types",
                                None,
                                total_for_type,
                                self.category_filter.is_none(),
                            )
                            .clicked()
                            {
                                self.category_filter = None;
                            }
                            for category in [
                                TaskCategory::Desktop,
                                TaskCategory::Video,
                                TaskCategory::Activity,
                                TaskCategory::Mobile,
                                TaskCategory::Console,
                                TaskCategory::Other,
                            ] {
                                let count = self
                                    .list
                                    .as_ref()
                                    .map(|list| {
                                        list.quests
                                            .iter()
                                            .filter(|q| {
                                                self.filter
                                                    .is_none_or(|s| q.status(now_toolbar) == s)
                                                    && q.categories().contains(&category)
                                            })
                                            .count()
                                    })
                                    .unwrap_or(0);
                                if count == 0 && self.category_filter != Some(category) {
                                    continue;
                                }
                                if filter_menu_row(
                                    ui,
                                    category.label(),
                                    Some(LAVENDER),
                                    count,
                                    self.category_filter == Some(category),
                                )
                                .clicked()
                                {
                                    self.category_filter = Some(category);
                                }
                            }
                            ui.add_space(6.0);
                            ui.separator();
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("QUEST STATUS")
                                    .size(10.0)
                                    .extra_letter_spacing(0.8)
                                    .color(GRAY),
                            );
                            ui.add_space(4.0);
                            let total_for_status = self
                                .list
                                .as_ref()
                                .map(|list| {
                                    list.quests
                                        .iter()
                                        .filter(|q| {
                                            self.category_filter
                                                .is_none_or(|c| q.categories().contains(&c))
                                        })
                                        .count()
                                })
                                .unwrap_or(0);
                            if filter_menu_row(
                                ui,
                                "All quests",
                                None,
                                total_for_status,
                                self.filter.is_none(),
                            )
                            .clicked()
                            {
                                self.filter = None;
                            }
                            for status in [
                                Status::Available,
                                Status::InProgress,
                                Status::Completed,
                                Status::Claimed,
                                Status::Expired,
                                Status::Upcoming,
                            ] {
                                let count = self
                                    .list
                                    .as_ref()
                                    .map(|list| {
                                        list.quests
                                            .iter()
                                            .filter(|q| {
                                                q.status(now_toolbar) == status
                                                    && self
                                                        .category_filter
                                                        .is_none_or(|c| q.categories().contains(&c))
                                            })
                                            .count()
                                    })
                                    .unwrap_or(0);
                                if filter_menu_row(
                                    ui,
                                    status.label(),
                                    Some(status_dot_color(status)),
                                    count,
                                    self.filter == Some(status),
                                )
                                .clicked()
                                {
                                    self.filter = Some(status);
                                }
                            }
                            if active_filter_count > 0 {
                                ui.add_space(6.0);
                                ui.separator();
                                ui.add_space(4.0);
                                if ui
                                    .add_sized(
                                        [ui.available_width(), 28.0],
                                        egui::Button::new(
                                            RichText::new("Reset all filters").color(CORAL),
                                        )
                                        .fill(Color32::from_rgb(46, 28, 38)),
                                    )
                                    .clicked()
                                {
                                    self.filter = None;
                                    self.category_filter = None;
                                    ui.close();
                                }
                            }
                        });
                        egui::ComboBox::from_id_salt("quest_sort")
                            .width(120.0)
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
                    let now_bar = OffsetDateTime::now_utc();
                    ui.horizontal(|ui| {
                        let query_width = (ui.available_width() * 0.40).clamp(220.0, 340.0);
                        let search = ui.add_sized(
                            [query_width, 34.0],
                            egui::TextEdit::singleline(&mut self.query)
                                .hint_text("Search quests, games, or types...")
                                .margin(egui::vec2(12.0, 8.0)),
                        );
                        if search.changed() {
                            self.reset_scroll = true;
                        }
                        if ui.input(|input| input.key_pressed(egui::Key::Escape))
                            && search.has_focus()
                        {
                            self.query.clear();
                            self.reset_scroll = true;
                        }
                        if !self.query.is_empty()
                            && ui
                                .add_sized([28.0, 28.0], egui::Button::new("×").small())
                                .on_hover_text("Clear search")
                                .clicked()
                        {
                            self.query.clear();
                            self.reset_scroll = true;
                        }
                        if let Some(category) = self.category_filter
                            && active_filter_chip(ui, category.label(), LAVENDER).clicked()
                        {
                            self.category_filter = None;
                        }
                        if (self.filter.is_some() || self.category_filter.is_some())
                            && ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Reset").size(11.5).color(GRAY),
                                    )
                                    .frame(false),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                        {
                            self.filter = None;
                            self.category_filter = None;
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
                    ui.add_space(10.0);
                    let (total_count, status_counts) = if let Some(list) = &self.list {
                        let matching_cat = |q: &&Quest| {
                            self.category_filter
                                .is_none_or(|c| q.categories().contains(&c))
                        };
                        let total = list.quests.iter().filter(matching_cat).count();
                        let counts = [
                            Status::Available,
                            Status::InProgress,
                            Status::Completed,
                            Status::Claimed,
                            Status::Upcoming,
                            Status::Expired,
                        ]
                        .map(|status| {
                            (
                                status,
                                list.quests
                                    .iter()
                                    .filter(|q| matching_cat(q) && q.status(now_bar) == status)
                                    .count(),
                            )
                        });
                        (total, counts)
                    } else {
                        (
                            0,
                            [
                                (Status::Available, 0),
                                (Status::InProgress, 0),
                                (Status::Completed, 0),
                                (Status::Claimed, 0),
                                (Status::Upcoming, 0),
                                (Status::Expired, 0),
                            ],
                        )
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(7.0, 6.0);
                        if filter_chip(ui, "All", None, total_count, self.filter.is_none())
                            .clicked()
                        {
                            self.filter = None;
                        }
                        for (status, count) in status_counts {
                            let always_show = matches!(
                                status,
                                Status::Available
                                    | Status::InProgress
                                    | Status::Completed
                                    | Status::Claimed
                            );
                            if !always_show && count == 0 && self.filter != Some(status) {
                                continue;
                            }
                            if filter_chip(
                                ui,
                                status.label(),
                                Some(status_dot_color(status)),
                                count,
                                self.filter == Some(status),
                            )
                            .clicked()
                            {
                                self.filter = if self.filter == Some(status) {
                                    None
                                } else {
                                    Some(status)
                                };
                            }
                        }
                    });
                }
                if self.list.is_none() {
                    ui.add_space(12.0);
                    egui::ScrollArea::vertical()
                        .id_salt("discord-login-scroll")
                        .max_height((ui.available_height() - 70.0).max(120.0))
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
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
                if self.active_runner.is_some() || !self.video_queue.is_empty() {
                    ui.add_space(8.0);
                    self.active_runner_bar(ui);
                }
                ui.add_space(18.0);
                let Some(list) = &self.list else {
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
                            && self
                                .category_filter
                                .is_none_or(|category| quest.categories().contains(&category))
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
                let active_runner_id = self
                    .active_runner
                    .as_ref()
                    .map(|runner| runner.quest_id.as_str());
                let desktop_busy = !queue.is_idle();
                let runner_busy = self.active_runner.is_some();
                let runner_progress = self.runner_progress;
                let artwork = self.artwork.as_mut().unwrap();
                if previous_filter != self.filter
                    || previous_category_filter != self.category_filter
                    || previous_sort != self.sort
                {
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
                            let running_runner = active_runner_id == Some(quest.id.as_str());
                            let video_queued = self.video_queue.iter().any(|id| id == &quest.id);
                            if let Some(card_action) = quest_card(
                                &mut card_ui,
                                quest,
                                artwork,
                                now,
                                card_rect.width(),
                                CardState {
                                    resolving: self.resolving_application.as_deref()
                                        == Some(quest.id.as_str()),
                                    resolution_enabled,
                                    queued: queue.contains_quest(&quest.id) || video_queued,
                                    running_desktop: queue.active().is_some_and(|active| {
                                        active
                                            .item
                                            .quest
                                            .as_ref()
                                            .is_some_and(|item| item.id == quest.id)
                                    }),
                                    running_runner,
                                    runner_progress: running_runner.then_some(runner_progress),
                                    desktop_busy,
                                    runner_busy,
                                    enrolling: self.enrolling.as_deref() == Some(quest.id.as_str()),
                                    enrollment_error: enrollment_error.as_deref(),
                                },
                            ) {
                                action = Some(card_action);
                            }
                        }
                        ui.add_space(GAP - ui.spacing().item_spacing.y);
                    }
                });
            });
        self.activity_launch_dialog(ui.ctx(), offline, !queue.is_idle());
        let desktop_busy = !queue.is_idle();
        match action {
            Some(CardAction::OpenDiscord) => {
                open_discord_quest_home(ui.ctx());
                None
            }
            Some(CardAction::RunDesktop { quest_id, mode }) => {
                if self.active_runner.is_some() {
                    self.error = Some(
                        "Stop the active video or activity quest before starting a desktop quest."
                            .into(),
                    );
                    None
                } else {
                    self.prepare_quest(ui.ctx(), &quest_id, mode, games, offline)
                }
            }
            Some(CardAction::RunVideo { quest_id, mode }) => {
                self.start_video_quest(ui.ctx(), &quest_id, mode, offline, desktop_busy);
                None
            }
            Some(CardAction::OpenActivityDialog { quest_id }) => {
                self.open_activity_dialog(ui.ctx(), &quest_id, offline, desktop_busy);
                None
            }
            Some(CardAction::StopRunner) => {
                self.stop_active_runner(true);
                None
            }
            Some(CardAction::Accept { quest_id }) => {
                self.accept_quest(ui.ctx(), &quest_id, offline);
                None
            }
            None => None,
        }
    }

    fn active_runner_bar(&mut self, ui: &mut egui::Ui) {
        let mut stop_clicked = false;
        let mut clear_queue = false;
        egui::Frame::new()
            .fill(Color32::from_rgb(20, 28, 42))
            .stroke(egui::Stroke::new(1.0_f32, Color32::from_rgb(66, 86, 178)))
            .corner_radius(12)
            .inner_margin(14)
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                if let Some(runner) = &self.active_runner {
                    let kind_label = match runner.kind {
                        ActiveQuestKind::Video => "VIDEO QUEST",
                        ActiveQuestKind::Activity => "ACTIVITY QUEST",
                    };
                    ui.horizontal(|ui| {
                        let (dot_rect, _) =
                            ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                        ui.painter().circle_filled(dot_rect.center(), 4.0, MINT);
                        egui::Frame::new()
                            .fill(Color32::from_rgb(34, 42, 74))
                            .corner_radius(6)
                            .inner_margin(egui::Margin::symmetric(7, 2))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(kind_label)
                                        .size(10.0)
                                        .strong()
                                        .color(LAVENDER),
                                );
                            });
                        ui.label(heading(&runner.quest_name, 14.0));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(RichText::new("Stop").strong().color(CORAL))
                                        .fill(Color32::from_rgb(56, 30, 40))
                                        .stroke(egui::Stroke::new(
                                            1.0_f32,
                                            Color32::from_rgb(108, 52, 68),
                                        ))
                                        .corner_radius(8)
                                        .small(),
                                )
                                .clicked()
                            {
                                stop_clicked = true;
                            }
                            egui::Frame::new()
                                .fill(Color32::from_rgb(20, 50, 42))
                                .corner_radius(6)
                                .inner_margin(egui::Margin::symmetric(8, 2))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{:.0}%",
                                            self.runner_progress * 100.0
                                        ))
                                        .monospace()
                                        .strong()
                                        .size(12.0)
                                        .color(MINT),
                                    );
                                });
                        });
                    });
                    ui.add_space(4.0);
                    ui.add(
                        egui::ProgressBar::new(self.runner_progress)
                            .desired_width(ui.available_width())
                            .desired_height(6.0)
                            .corner_radius(3)
                            .fill(MINT),
                    );
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&self.runner_detail).size(11.0).color(GRAY));
                        if !self.video_queue.is_empty() {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.small_button("Clear video queue").clicked() {
                                        clear_queue = true;
                                    }
                                    ui.label(
                                        RichText::new(format!(
                                            "{} video quest{} queued",
                                            self.video_queue.len(),
                                            if self.video_queue.len() == 1 { "" } else { "s" }
                                        ))
                                        .size(11.0)
                                        .color(LAVENDER),
                                    );
                                },
                            );
                        }
                    });
                } else if !self.video_queue.is_empty() {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} video quest{} queued",
                                self.video_queue.len(),
                                if self.video_queue.len() == 1 { "" } else { "s" }
                            ))
                            .color(WHITE),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Clear").clicked() {
                                clear_queue = true;
                            }
                        });
                    });
                }
            });
        if clear_queue {
            self.video_queue.clear();
        }
        if stop_clicked {
            self.stop_active_runner(true);
        }
    }

    fn activity_launch_dialog(&mut self, ctx: &egui::Context, offline: bool, desktop_busy: bool) {
        let Some(dialog) = self.activity_dialog.as_ref() else {
            return;
        };
        let quest_id = dialog.quest_id.clone();
        let quest_name = dialog.quest_name.clone();
        let completed_checkpoints = dialog.completed_checkpoints;
        let total_checkpoints = dialog.total_checkpoints;
        let navigating = dialog.navigating;
        let dialog_error = dialog.error.clone();

        let mut open = true;
        let mut should_check_cdp = false;
        let mut should_launch_cdp = false;
        let mut should_navigate = false;
        let mut should_start = false;
        let mut should_cancel = false;

        let cdp_connected = self.cdp_status.as_ref().is_some_and(|s| s.connected);
        let settings = self.activity_settings.normalized();

        let screen = ctx.content_rect();
        ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::new("activity_dialog_scrim"),
        ))
        .rect_filled(screen, 0.0, Color32::from_black_alpha(110));

        egui::Window::new(format!("Launch Activity Quest — {quest_name}"))
            .id(egui::Id::new("activity_launch_dialog"))
            .order(egui::Order::Foreground)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .default_width(476.0)
            .show(ctx, |ui| {
                ui.set_max_width(476.0);
                ui.label(
                    RichText::new(
                        "Follow these steps to open the Activity in Discord and complete the quest automatically.",
                    )
                    .color(GRAY),
                );
                ui.add_space(10.0);
                egui::Frame::new()
                    .fill(Color32::from_rgb(16, 19, 30))
                    .stroke(egui::Stroke::new(
                        1.0_f32,
                        if cdp_connected {
                            Color32::from_rgb(46, 152, 118)
                        } else {
                            Color32::from_rgb(166, 128, 72)
                        },
                    ))
                    .corner_radius(11)
                    .inner_margin(12)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (dot_rect, _) =
                                ui.allocate_exact_size(egui::vec2(9.0, 9.0), egui::Sense::hover());
                            ui.painter().circle_filled(
                                dot_rect.center(),
                                4.5,
                                if cdp_connected { MINT } else { AMBER },
                            );
                            ui.label(heading("Discord connection", 13.5));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add_enabled(
                                            !self.cdp_checking && !self.cdp_launching,
                                            egui::Button::new("Check again").small(),
                                        )
                                        .clicked()
                                    {
                                        should_check_cdp = true;
                                    }
                                    if self.cdp_checking || self.cdp_launching {
                                        ui.spinner();
                                    }
                                },
                            );
                        });
                        ui.add_space(4.0);
                        if self.cdp_launching {
                            ui.colored_label(
                                LAVENDER,
                                "Opening Discord and waiting for it to get ready...",
                            );
                        } else if cdp_connected {
                            let title = self
                                .cdp_status
                                .as_ref()
                                .and_then(|s| s.target_title.as_deref())
                                .map(str::trim)
                                .filter(|title| !title.is_empty())
                                .unwrap_or("Discord");
                            ui.colored_label(MINT, format!("Connected to {title}"));
                            if let Some(notice) = &self.cdp_notice {
                                ui.label(RichText::new(notice).size(11.0).color(GRAY));
                            }
                        } else {
                            let msg = if self.discord_running {
                                "Discord needs a quick restart to detect Activity quests."
                            } else {
                                self.cdp_status
                                    .as_ref()
                                    .and_then(|s| s.error.as_deref())
                                    .unwrap_or("Discord isn't connected yet.")
                            };
                            ui.colored_label(AMBER, msg);
                            if cfg!(windows) {
                                ui.add_space(6.0);
                                let button_label = if self.discord_running {
                                    "Restart Discord"
                                } else {
                                    "Open Discord"
                                };
                                ui.horizontal(|ui| {
                                    if ui
                                        .add_enabled(
                                            !self.cdp_launching,
                                            egui::Button::new(
                                                RichText::new(button_label)
                                                    .strong()
                                                    .color(Color32::WHITE),
                                            )
                                            .fill(BLURPLE)
                                            .small(),
                                        )
                                        .clicked()
                                    {
                                        should_launch_cdp = true;
                                    }
                                    if self.discord_running {
                                        ui.label(
                                            RichText::new("Closes and reopens Discord automatically")
                                                .size(11.0)
                                                .color(GRAY),
                                        );
                                    }
                                });
                            } else {
                                ui.label(
                                    RichText::new("Open Discord and try checking again.")
                                        .size(11.0)
                                        .color(GRAY),
                                );
                            }
                        }
                    });
                ui.add_space(12.0);
                for (step, text) in [
                    ("1", "Open the quest page in Discord."),
                    ("2", "Click \"Launch Quest\" in Discord to open the Activity."),
                    ("3", "Accept any permission popups inside Discord."),
                    ("4", "Return here and click \"Start Quest\" to begin."),
                ] {
                    ui.horizontal(|ui| {
                        let (badge, _) =
                            ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::hover());
                        ui.painter().circle_filled(
                            badge.center(),
                            10.0,
                            Color32::from_rgb(38, 44, 78),
                        );
                        ui.painter().circle_stroke(
                            badge.center(),
                            10.0,
                            egui::Stroke::new(1.0_f32, Color32::from_rgb(82, 92, 180)),
                        );
                        ui.painter().text(
                            badge.center(),
                            egui::Align2::CENTER_CENTER,
                            step,
                            FontId::new(11.0, FontFamily::Name("heading".into())),
                            LAVENDER,
                        );
                        ui.label(RichText::new(text).color(WHITE));
                    });
                    ui.add_space(2.0);
                }
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!(
                        "Progress: {completed_checkpoints} / {total_checkpoints} steps · Wait: {}–{}s per step",
                        settings.checkpoint_min_secs, settings.checkpoint_max_secs
                    ))
                    .size(11.0)
                    .color(GRAY),
                );
                if let Some(error) = &dialog_error {
                    ui.add_space(6.0);
                    ui.colored_label(Color32::LIGHT_RED, error);
                }
                ui.add_space(12.0);
                ui.separator();
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            !navigating,
                            egui::Button::new(if navigating {
                                "Opening Discord..."
                            } else {
                                "Open Quest in Discord"
                            }),
                        )
                        .clicked()
                    {
                        should_navigate = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                !offline
                                    && cdp_connected
                                    && !desktop_busy
                                    && self.active_runner.is_none(),
                                egui::Button::new(
                                    RichText::new("Start Quest").strong().color(Color32::WHITE),
                                )
                                .fill(BLURPLE),
                            )
                            .on_hover_text(if !cdp_connected {
                                "Connect to Discord first."
                            } else if desktop_busy {
                                "Stop the active desktop session first."
                            } else {
                                "Start completing the open Activity quest automatically."
                            })
                            .clicked()
                        {
                            should_start = true;
                        }
                        if ui.button("Cancel").clicked() {
                            should_cancel = true;
                        }
                    });
                });
            });

        if !open || should_cancel {
            self.activity_dialog = None;
            return;
        }
        if should_check_cdp {
            self.check_cdp(ctx);
        }
        if should_launch_cdp {
            self.launch_discord_cdp(ctx, true);
        }
        if should_navigate {
            self.navigate_activity_in_discord(ctx, &quest_id);
        }
        if should_start {
            self.start_activity_quest(ctx, &quest_id, offline, desktop_busy);
        }
    }
}

fn connect_button(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    let size = egui::vec2(ui.available_width(), 42.0);
    ui.allocate_ui_with_layout(
        size,
        egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
        |ui| {
            ui.add_enabled(
                enabled,
                egui::Button::new(RichText::new(label).strong().color(Color32::WHITE))
                    .fill(BLURPLE)
                    .min_size(size),
            )
        },
    )
    .inner
}

fn token_input(ui: &mut egui::Ui, token: &mut String, width: f32) -> egui::Response {
    let response = ui.add_sized(
        [width, 32.0],
        egui::TextEdit::singleline(token)
            .id_salt("discord-authorization-token")
            .password(true)
            .vertical_align(egui::Align::Center)
            .margin(egui::Margin::symmetric(10, 0))
            .char_limit(discord_quest_completer::credentials::MAX_TOKEN_BYTES)
            .hint_text("Discord authorization token"),
    );
    if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), response.id) {
        state.clear_undoer();
        state.store(ui.ctx(), response.id);
    }
    response
}

fn account_choice(
    ui: &mut egui::Ui,
    account: &DetectedAccount,
    selected: bool,
    enabled: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 68.0),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let p = ui.painter();
    let fill = if selected {
        Color32::from_rgb(42, 44, 77)
    } else if response.hovered() {
        Color32::from_rgb(38, 42, 55)
    } else {
        Color32::from_rgb(23, 26, 34)
    };
    p.rect_filled(rect, 12, fill);
    p.rect_stroke(
        rect,
        12,
        egui::Stroke::new(1.0_f32, if selected { LAVENDER } else { LINE }),
        egui::StrokeKind::Inside,
    );
    let center = egui::pos2(rect.left() + 31.0, rect.center().y);
    p.circle_filled(center, 19.0, Color32::from_rgb(61, 61, 105));
    let initial = account
        .username
        .chars()
        .next()
        .unwrap_or('?')
        .to_uppercase()
        .to_string();
    p.text(
        center,
        egui::Align2::CENTER_CENTER,
        initial,
        FontId::proportional(18.0),
        WHITE,
    );
    let text = p.with_clip_rect(Rect::from_min_max(
        egui::pos2(rect.left() + 62.0, rect.top()),
        egui::pos2(rect.right() - 38.0, rect.bottom()),
    ));
    text.text(
        egui::pos2(rect.left() + 62.0, rect.top() + 14.0),
        egui::Align2::LEFT_TOP,
        &account.username,
        FontId::proportional(14.0),
        WHITE,
    );
    text.text(
        egui::pos2(rect.left() + 62.0, rect.top() + 37.0),
        egui::Align2::LEFT_TOP,
        &account.id,
        FontId::proportional(11.0),
        GRAY,
    );
    p.circle_stroke(
        egui::pos2(rect.right() - 22.0, rect.center().y),
        8.0,
        egui::Stroke::new(1.5_f32, if selected { LAVENDER } else { GRAY }),
    );
    if selected {
        p.circle_filled(
            egui::pos2(rect.right() - 22.0, rect.center().y),
            4.0,
            LAVENDER,
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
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
    visuals.extreme_bg_color = Color32::from_rgb(12, 14, 22);
    visuals.selection.bg_fill = BLURPLE;
    let inactive_fill = Color32::from_rgb(26, 30, 46);
    let hovered_fill = Color32::from_rgb(37, 42, 64);
    let open_fill = Color32::from_rgb(36, 42, 72);
    visuals.widgets.noninteractive.bg_fill = CARD;
    visuals.widgets.noninteractive.weak_bg_fill = CARD;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, LINE);
    visuals.widgets.inactive.bg_fill = inactive_fill;
    visuals.widgets.inactive.weak_bg_fill = inactive_fill;
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, LINE);
    visuals.widgets.hovered.bg_fill = hovered_fill;
    visuals.widgets.hovered.weak_bg_fill = hovered_fill;
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, LAVENDER);
    visuals.widgets.active.bg_fill = BLURPLE;
    visuals.widgets.active.weak_bg_fill = BLURPLE;
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, LAVENDER);
    visuals.widgets.open.bg_fill = open_fill;
    visuals.widgets.open.weak_bg_fill = open_fill;
    visuals.widgets.open.bg_stroke = egui::Stroke::new(1.0_f32, BLURPLE);
    for widget in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widget.corner_radius = 9.into();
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

struct CardState<'a> {
    resolving: bool,
    resolution_enabled: bool,
    queued: bool,
    running_desktop: bool,
    running_runner: bool,
    runner_progress: Option<f32>,
    desktop_busy: bool,
    runner_busy: bool,
    enrolling: bool,
    enrollment_error: Option<&'a str>,
}

fn quest_card(
    ui: &mut egui::Ui,
    quest: &Quest,
    artwork: &mut QuestArtwork,
    now: OffsetDateTime,
    width: f32,
    state: CardState<'_>,
) -> Option<CardAction> {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(width, CARD_HEIGHT), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return None;
    }
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 14, CARD);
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
            nw: 14,
            ne: 14,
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
                nw: 14,
                ne: 14,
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
    let progress = state
        .runner_progress
        .unwrap_or_else(|| overall_progress(quest));
    text(
        ui,
        at(13.0, 298.0, width - 64.0, 16.0),
        if state.running_runner {
            "Running"
        } else {
            status.label()
        },
        10.0,
        if state.running_runner || matches!(status, Status::Completed | Status::Claimed) {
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
    p.rect_filled(at(13.0, 315.0, width - 26.0, 5.0), 3, LINE);
    if progress > 0.0 {
        p.rect_filled(
            at(13.0, 315.0, (width - 26.0) * progress, 5.0),
            3,
            if state.running_runner || matches!(status, Status::Completed | Status::Claimed) {
                MINT
            } else {
                BLURPLE
            },
        );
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
    let video = !desktop && quest.has_video_task();
    let activity_achievement = !desktop && !video && quest.has_activity_achievement_task();
    let desktop_readiness = quest.desktop_remaining(now);
    let video_readiness = quest.video_progress_plan(now);
    let activity_readiness = quest.activity_achievement_plan(now);
    let desktop_eligible = desktop
        && desktop_readiness.is_ok()
        && !state.queued
        && !state.runner_busy
        && state.resolution_enabled;
    let video_eligible = video
        && video_readiness.is_ok()
        && !state.queued
        && !state.running_runner
        && state.resolution_enabled;
    let activity_eligible = activity_achievement
        && activity_readiness.is_ok()
        && !state.running_runner
        && !state.runner_busy
        && !state.desktop_busy
        && state.resolution_enabled;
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
    let queueable = desktop || video;
    let left_label = if queueable {
        "+ Queue"
    } else if cta.is_some() {
        cta_label
    } else {
        "Details"
    };
    let left_enabled = if desktop {
        desktop_eligible
    } else if video {
        video_eligible
    } else {
        true
    };
    let mut open_details = false;
    if card_button(
        ui,
        at(13.0, 337.0, button_width, 31.0),
        left_label,
        false,
        left_enabled,
    )
    .clicked()
    {
        if desktop {
            selected = Some(CardAction::RunDesktop {
                quest_id: quest.id.clone(),
                mode: LaunchMode::Queue,
            });
        } else if video {
            selected = Some(CardAction::RunVideo {
                quest_id: quest.id.clone(),
                mode: LaunchMode::Queue,
            });
        } else if let Some(link) = cta {
            ui.ctx().open_url(egui::OpenUrl::new_tab(link));
        } else {
            open_details = true;
        }
    }
    let supported = desktop || video || activity_achievement;
    let accepting_available = status == Status::Available && supported;
    let label = if state.enrolling {
        "Accepting..."
    } else if accepting_available {
        "Accept Quest"
    } else if state.resolving {
        "Loading app..."
    } else if state.running_runner {
        "Stop"
    } else if state.running_desktop {
        "Running..."
    } else if state.queued {
        "Queued"
    } else if supported && matches!(status, Status::Completed | Status::Claimed) {
        "Completed"
    } else if supported {
        "Complete the quest"
    } else {
        "View in Discord"
    };
    let primary_enabled = if state.enrolling || state.resolving || state.running_desktop {
        false
    } else if accepting_available {
        state.enrollment_error.is_none()
    } else if state.running_runner {
        true
    } else if state.queued {
        false
    } else if desktop {
        desktop_eligible
    } else if video {
        video_eligible && (!state.desktop_busy || state.runner_busy)
    } else if activity_achievement {
        activity_eligible
    } else {
        true
    };
    let hover = if accepting_available {
        state
            .enrollment_error
            .unwrap_or("Accept this quest on your account, then refresh its status from Discord.")
            .to_owned()
    } else if state.running_runner {
        "Stop this running quest.".into()
    } else if state.queued || state.running_desktop {
        "This quest is already running or queued.".into()
    } else if supported && matches!(status, Status::Completed | Status::Claimed) {
        "This quest is already complete.".into()
    } else if desktop {
        if let Err(error) = &desktop_readiness {
            error.to_string()
        } else if state.runner_busy {
            "Stop the active video or activity quest first.".into()
        } else if !state.resolution_enabled {
            "Connect your account; completion tracking requires an online connection.".into()
        } else {
            "Start this desktop quest, or append it to the queue. Stops after Discord confirms completion.".into()
        }
    } else if video {
        if let Err(error) = &video_readiness {
            error.to_string()
        } else if state.desktop_busy && !state.runner_busy {
            "Stop the active desktop session before starting a video quest.".into()
        } else if !state.resolution_enabled {
            "Connect your account online to run video quests.".into()
        } else {
            "Complete this video quest automatically in the background.".into()
        }
    } else if activity_achievement {
        if let Err(error) = &activity_readiness {
            error.to_string()
        } else if state.desktop_busy || state.runner_busy {
            "Stop the active quest session before starting an activity quest.".into()
        } else if !state.resolution_enabled {
            "Connect your account online to run activity quests.".into()
        } else {
            "Open the setup guide to run and complete this Activity quest.".into()
        }
    } else {
        "Open this quest in Discord.".into()
    };
    let button_response = card_button(
        ui,
        at(23.0 + button_width, 337.0, button_width, 31.0),
        label,
        true,
        primary_enabled,
    )
    .on_hover_text(hover);
    if button_response.clicked() {
        if accepting_available {
            selected = Some(CardAction::Accept {
                quest_id: quest.id.clone(),
            });
        } else if state.running_runner {
            selected = Some(CardAction::StopRunner);
        } else if desktop {
            selected = Some(CardAction::RunDesktop {
                quest_id: quest.id.clone(),
                mode: LaunchMode::Start,
            });
        } else if video {
            selected = Some(CardAction::RunVideo {
                quest_id: quest.id.clone(),
                mode: LaunchMode::Start,
            });
        } else if activity_achievement {
            selected = Some(CardAction::OpenActivityDialog {
                quest_id: quest.id.clone(),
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
        14,
        egui::Stroke::new(
            1.0_f32,
            if state.running_runner || state.running_desktop {
                MINT
            } else if response.hovered() {
                Color32::from_rgb(88, 100, 165)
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
        p.rect_filled(badge, 6, Color32::from_rgb(31, 36, 56));
        p.rect_stroke(
            badge,
            6,
            egui::Stroke::new(0.8_f32, LINE),
            egui::StrokeKind::Inside,
        );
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
    let is_stop = primary && label == "Stop";
    let is_completed = primary && label == "Completed";
    let (fill, stroke, text_color) = if !enabled {
        if is_completed {
            (
                Color32::from_rgb(20, 48, 40),
                Color32::from_rgb(42, 118, 92),
                MINT,
            )
        } else {
            (Color32::from_rgb(30, 34, 50), LINE, GRAY)
        }
    } else if is_stop {
        let bg = if response.hovered() {
            Color32::from_rgb(78, 36, 48)
        } else {
            Color32::from_rgb(56, 30, 40)
        };
        (bg, Color32::from_rgb(138, 60, 80), CORAL)
    } else if primary {
        let bg = if response.hovered() {
            Color32::from_rgb(102, 114, 248)
        } else {
            BLURPLE
        };
        (bg, Color32::from_rgb(122, 134, 255), Color32::WHITE)
    } else {
        let bg = if response.hovered() {
            Color32::from_rgb(42, 47, 70)
        } else {
            Color32::from_rgb(31, 36, 54)
        };
        let border = if response.hovered() { LAVENDER } else { LINE };
        (bg, border, WHITE)
    };
    ui.painter().rect_filled(rect, 9, fill);
    ui.painter().rect_stroke(
        rect,
        9,
        egui::Stroke::new(1.0_f32, stroke),
        egui::StrokeKind::Inside,
    );
    let mut job = egui::text::LayoutJob::simple(
        label.into(),
        FontId::new(
            if label == "Complete the quest" {
                11.5
            } else {
                13.0
            },
            FontFamily::Name("heading".into()),
        ),
        text_color,
        rect.width() - 12.0,
    );
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(job);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, text_color);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    response.on_hover_cursor(if enabled {
        egui::CursorIcon::PointingHand
    } else {
        egui::CursorIcon::Default
    })
}

fn pill(ui: &egui::Ui, pos: Pos2, label: &str, fill: Color32, color: Color32) {
    let galley = ui.painter().layout_no_wrap(
        label.into(),
        FontId::new(9.5, FontFamily::Name("heading".into())),
        color,
    );
    let size = galley.size() + egui::vec2(22.0, 8.0);
    let rect = Rect::from_min_size(pos, size);
    ui.painter().rect_filled(rect, 10, fill);
    ui.painter().rect_stroke(
        rect,
        10,
        egui::Stroke::new(1.0_f32, Color32::from_white_alpha(28)),
        egui::StrokeKind::Inside,
    );
    ui.painter()
        .circle_filled(egui::pos2(rect.left() + 9.0, rect.center().y), 2.5, color);
    ui.painter().galley(
        egui::pos2(rect.left() + 16.0, rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
}

fn status_dot_color(status: Status) -> Color32 {
    match status {
        Status::Available => BLURPLE,
        Status::InProgress => AMBER,
        Status::Completed | Status::Claimed => MINT,
        Status::Upcoming => LAVENDER,
        Status::Expired => GRAY,
    }
}

fn filter_chip(
    ui: &mut egui::Ui,
    label: &str,
    dot: Option<Color32>,
    count: usize,
    selected: bool,
) -> egui::Response {
    let label_galley = ui.painter().layout_no_wrap(
        label.into(),
        FontId::new(
            12.0,
            if selected {
                FontFamily::Name("heading".into())
            } else {
                FontFamily::Proportional
            },
        ),
        if selected { WHITE } else { GRAY },
    );
    let count_text = count.to_string();
    let count_galley = ui.painter().layout_no_wrap(
        count_text,
        FontId::proportional(10.5),
        if selected { WHITE } else { GRAY },
    );
    let dot_space = if dot.is_some() { 13.0 } else { 0.0 };
    let badge_w = (count_galley.size().x + 10.0).max(20.0);
    let width = 12.0 + dot_space + label_galley.size().x + 8.0 + badge_w + 8.0;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 28.0), egui::Sense::click());
    let hovered = response.hovered();
    let fill = if selected {
        Color32::from_rgb(44, 52, 98)
    } else if hovered {
        Color32::from_rgb(31, 36, 56)
    } else {
        Color32::from_rgb(22, 26, 40)
    };
    let border = if selected {
        BLURPLE
    } else if hovered {
        Color32::from_rgb(66, 74, 112)
    } else {
        LINE
    };
    let p = ui.painter();
    p.rect_filled(rect, 14.0, fill);
    p.rect_stroke(
        rect,
        14.0,
        egui::Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );
    let mut x = rect.left() + 12.0;
    if let Some(dot_color) = dot {
        p.circle_filled(egui::pos2(x + 3.0, rect.center().y), 3.0, dot_color);
        x += dot_space;
    }
    let text_color = if selected || hovered { WHITE } else { GRAY };
    p.galley(
        egui::pos2(x, rect.center().y - label_galley.size().y / 2.0),
        label_galley,
        text_color,
    );
    let badge_rect = Rect::from_center_size(
        egui::pos2(rect.right() - 8.0 - badge_w / 2.0, rect.center().y),
        egui::vec2(badge_w, 18.0),
    );
    p.rect_filled(
        badge_rect,
        9.0,
        if selected {
            Color32::from_rgb(72, 83, 194)
        } else {
            Color32::from_rgb(30, 35, 54)
        },
    );
    p.galley(
        badge_rect.center() - count_galley.size() / 2.0,
        count_galley,
        if selected { WHITE } else { GRAY },
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn active_filter_chip(ui: &mut egui::Ui, label: &str, accent: Color32) -> egui::Response {
    let text = format!("{label}  ×");
    let galley = ui.painter().layout_no_wrap(
        text,
        FontId::new(11.5, FontFamily::Name("heading".into())),
        WHITE,
    );
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(galley.size().x + 20.0, 28.0),
        egui::Sense::click(),
    );
    let fill = if response.hovered() {
        Color32::from_rgb(56, 64, 118)
    } else {
        Color32::from_rgb(42, 48, 92)
    };
    ui.painter().rect_filled(rect, 14.0, fill);
    ui.painter().rect_stroke(
        rect,
        14.0,
        egui::Stroke::new(1.0_f32, accent),
        egui::StrokeKind::Inside,
    );
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, WHITE);
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Remove filter")
}

fn filter_menu_row(
    ui: &mut egui::Ui,
    label: &str,
    dot: Option<Color32>,
    count: usize,
    selected: bool,
) -> egui::Response {
    let width = ui.available_width().max(210.0);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 28.0), egui::Sense::click());
    let hovered = response.hovered();
    if selected {
        ui.painter()
            .rect_filled(rect, 8.0, Color32::from_rgb(42, 49, 92));
        ui.painter().rect_stroke(
            rect,
            8.0,
            egui::Stroke::new(1.0_f32, Color32::from_rgb(84, 96, 212)),
            egui::StrokeKind::Inside,
        );
    } else if hovered {
        ui.painter()
            .rect_filled(rect, 8.0, Color32::from_rgb(33, 38, 58));
    }
    let mut x = rect.left() + 10.0;
    if let Some(dot_color) = dot {
        ui.painter()
            .circle_filled(egui::pos2(x + 3.5, rect.center().y), 3.5, dot_color);
        x += 14.0;
    }
    let text_color = if selected || hovered { WHITE } else { GRAY };
    ui.painter().text(
        egui::pos2(x, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        FontId::new(
            12.5,
            if selected {
                FontFamily::Name("heading".into())
            } else {
                FontFamily::Proportional
            },
        ),
        text_color,
    );
    let count_text = count.to_string();
    let count_galley = ui.painter().layout_no_wrap(
        count_text,
        FontId::proportional(10.5),
        if selected { WHITE } else { GRAY },
    );
    let badge_w = (count_galley.size().x + 10.0).max(20.0);
    let badge_rect = Rect::from_center_size(
        egui::pos2(rect.right() - 8.0 - badge_w / 2.0, rect.center().y),
        egui::vec2(badge_w, 18.0),
    );
    ui.painter().rect_filled(
        badge_rect,
        9.0,
        if selected {
            Color32::from_rgb(72, 83, 194)
        } else {
            Color32::from_rgb(26, 30, 46)
        },
    );
    ui.painter().galley(
        badge_rect.center() - count_galley.size() / 2.0,
        count_galley,
        if selected { WHITE } else { GRAY },
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn format_wait_label(secs: u32) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs.is_multiple_of(60) {
        format!("{}m ({secs}s)", secs / 60)
    } else {
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

fn setting_value_header(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.0).color(WHITE));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            egui::Frame::new()
                .fill(Color32::from_rgb(31, 36, 56))
                .stroke(egui::Stroke::new(1.0_f32, LINE))
                .corner_radius(6)
                .inner_margin(egui::Margin::symmetric(7, 2))
                .show(ui, |ui| {
                    ui.label(RichText::new(value).monospace().size(11.0).color(LAVENDER));
                });
        });
    });
}

fn setting_preset_chip(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        label.into(),
        FontId::new(
            11.0,
            if selected {
                FontFamily::Name("heading".into())
            } else {
                FontFamily::Proportional
            },
        ),
        if selected { WHITE } else { GRAY },
    );
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(galley.size().x + 16.0, 24.0),
        egui::Sense::click(),
    );
    let hovered = response.hovered();
    let fill = if selected {
        Color32::from_rgb(46, 54, 102)
    } else if hovered {
        Color32::from_rgb(34, 40, 62)
    } else {
        Color32::from_rgb(22, 26, 40)
    };
    let border = if selected {
        BLURPLE
    } else if hovered {
        Color32::from_rgb(72, 80, 122)
    } else {
        LINE
    };
    ui.painter().rect_filled(rect, 12.0, fill);
    ui.painter().rect_stroke(
        rect,
        12.0,
        egui::Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );
    ui.painter().galley(
        rect.center() - galley.size() / 2.0,
        galley,
        if selected || hovered { WHITE } else { GRAY },
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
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

    fn detected_account() -> DetectedAccount {
        DetectedAccount {
            id: "123".into(),
            username: "fixture_account".into(),
            token: Zeroizing::new("synthetic-imported-token".into()),
        }
    }

    #[test]
    fn offline_discovery_is_blocked_and_account_selection_does_not_connect_or_save() {
        let ctx = egui::Context::default();
        let mut menu = QuestMenu::default();
        menu.extract_token(&ctx, true);
        assert!(menu.import_cancel.is_none());
        assert!(menu.token.is_empty());
        menu.tx
            .send((
                menu.generation,
                LoadResult::TokenDiscovery(Ok(vec![detected_account()])),
            ))
            .unwrap();
        menu.receive();
        assert!(menu.token.is_empty());
        assert_eq!(menu.detected_accounts.len(), 1);
        menu.select_detected_account(0);
        assert_eq!(menu.token.as_str(), "synthetic-imported-token");
        assert!(!menu.loading);
        assert!(!menu.remember_me);
        assert!(!menu.save_after_connect);
        assert!(!menu.remembered);
        assert!(menu.list.is_none());
        assert_eq!(menu.detected_accounts.len(), 1);
        assert_eq!(menu.selected_account.as_ref().unwrap().0, "123");
    }

    #[test]
    fn automatic_discovery_runs_once_and_respects_manual_login_logout_and_cancellation() {
        let mut menu = QuestMenu::default();
        assert!(!menu.should_discover(true));
        assert_eq!(menu.should_discover(false), cfg!(windows));
        menu.token = Zeroizing::new("manual-fixture-token".into());
        assert!(!menu.should_discover(false));
        menu.token.clear();
        menu.loading = true;
        assert!(!menu.should_discover(false));
        menu.loading = false;
        menu.invalidate();
        assert!(!menu.should_discover(false));
        menu.logout();
        assert!(!menu.should_discover(false));
    }

    #[test]
    fn manual_token_edits_keep_discovered_accounts_but_invalidate_selection_and_late_login() {
        let mut menu = QuestMenu {
            detected_accounts: vec![detected_account(), detected_account()],
            ..Default::default()
        };
        menu.select_detected_account(0);
        let old_generation = menu.generation;
        menu.token.clear();
        menu.manual_token_changed();
        assert_eq!(menu.detected_accounts.len(), 2);
        assert!(menu.selected_account.is_none());
        assert!(menu.token.is_empty());
        menu.tx
            .send((old_generation, LoadResult::Quests(Ok(QuestList::default()))))
            .unwrap();
        menu.receive();
        assert!(menu.list.is_none());
        menu.select_detected_account(1);
        assert_eq!(menu.token.as_str(), "synthetic-imported-token");
        menu.logout();
        assert!(menu.detected_accounts.is_empty());
    }

    #[test]
    fn connect_label_and_token_hint_are_vertically_centered() {
        fn text_center(shapes: &[egui::epaint::ClippedShape], label: &str) -> Pos2 {
            fn find(shape: &egui::epaint::Shape, label: &str) -> Option<Pos2> {
                match shape {
                    egui::epaint::Shape::Text(text) if text.galley.job.text == label => {
                        Some(text.pos + text.galley.rect.center().to_vec2())
                    }
                    egui::epaint::Shape::Vec(items) => {
                        items.iter().find_map(|item| find(item, label))
                    }
                    _ => None,
                }
            }
            shapes
                .iter()
                .find_map(|shape| find(&shape.shape, label))
                .expect("visible label")
        }
        for enabled in [false, true] {
            let ctx = egui::Context::default();
            let mut button_rect = Rect::NOTHING;
            let mut input_rect = Rect::NOTHING;
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    button_rect = connect_button(ui, "Connect to Discord", enabled).rect;
                    input_rect = token_input(ui, &mut String::new(), 320.0).rect;
                });
            });
            let button_center = text_center(&output.shapes, "Connect to Discord");
            assert!(
                button_center.distance(button_rect.center()) < 1.5,
                "button label is off center"
            );
            let hint_center = text_center(&output.shapes, "Discord authorization token");
            assert!(
                (hint_center.y - input_rect.center().y).abs() < 1.5,
                "input hint is off center"
            );
        }
    }

    #[test]
    fn login_with_three_accounts_fits_wide_and_stacked_layouts() {
        for width in [600.0, 800.0, 1024.0] {
            let ctx = egui::Context::default();
            let mut fonts = egui::FontDefinitions::default();
            fonts.families.insert(
                FontFamily::Name("heading".into()),
                fonts.families[&FontFamily::Proportional].clone(),
            );
            ctx.set_fonts(fonts);
            let mut menu = QuestMenu {
                detected_accounts: (0..3)
                    .map(|index| {
                        let mut account = detected_account();
                        account.id = format!("12345678901234567{index}");
                        account.username = format!("fixture_account_{index}");
                        account
                    })
                    .collect(),
                ..Default::default()
            };
            menu.select_detected_account(1);
            for _ in 0..2 {
                let _ = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            Pos2::ZERO,
                            egui::vec2(width, 800.0),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            let used = ui.scope(|ui| menu.connection_form(ui, true)).response.rect;
                            assert!(
                                used.right() <= width + 1.0,
                                "login overflow at width {width}: {:?}",
                                used
                            );
                            if width >= 800.0 {
                                assert!(
                                    used.bottom() < 500.0,
                                    "wide login should show all three accounts without scrolling: width={width}, rect={used:?}"
                                );
                            }
                        });
                    },
                );
            }
            assert_eq!(menu.detected_accounts.len(), 3);
            assert_eq!(
                menu.selected_account.as_ref().unwrap().0,
                "123456789012345671"
            );
        }
    }

    #[test]
    fn logout_edits_and_drop_cancel_import_and_reject_late_account_results() {
        for logout in [false, true] {
            let mut menu = QuestMenu::default();
            let cancel = Arc::new(AtomicBool::new(false));
            menu.import_cancel = Some(ImportCancellation(cancel.clone()));
            let generation = menu.generation;
            if logout {
                menu.logout();
            } else {
                menu.invalidate();
            }
            assert!(cancel.load(Ordering::Relaxed));
            menu.tx
                .send((
                    generation,
                    LoadResult::TokenDiscovery(Ok(vec![detected_account()])),
                ))
                .unwrap();
            menu.receive();
            assert!(menu.detected_accounts.is_empty());
            assert!(menu.token.is_empty());
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let menu = QuestMenu {
            import_cancel: Some(ImportCancellation(cancel.clone())),
            ..Default::default()
        };
        drop(menu);
        assert!(cancel.load(Ordering::Relaxed));
    }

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
    fn cards_accept_and_launch_desktop_video_and_activity_achievement_quests() {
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
                            CardState {
                                resolving: false,
                                resolution_enabled: true,
                                queued: false,
                                running_desktop: false,
                                running_runner: false,
                                runner_progress: None,
                                desktop_busy: false,
                                runner_busy: false,
                                enrolling,
                                enrollment_error: error,
                            },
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
            Some(CardAction::RunDesktop { quest_id, mode: LaunchMode::Start }) if quest_id == "123"));
        for kind in ["WATCH_VIDEO", "WATCH_VIDEO_ON_MOBILE"] {
            let mut video = enrollment_list(false).quests.remove(0);
            let tasks = &mut video.config.task_config_v2.as_mut().unwrap().tasks;
            tasks.clear();
            tasks.insert(
                kind.into(),
                quests::Task {
                    target: 30.0,
                    ..Default::default()
                },
            );
            render(&video, false, None, vec![]);
            render(&video, false, None, click(true));
            assert!(matches!(
                render(&video, false, None, click(false)).0,
                Some(CardAction::Accept { quest_id }) if quest_id == "123"
            ));
            video.user_status = Some(quests::UserStatus {
                enrolled_at: Some("2026-11-29T00:00:00Z".into()),
                ..Default::default()
            });
            render(&video, false, None, vec![]);
            render(&video, false, None, click(true));
            assert!(matches!(
                render(&video, false, None, click(false)).0,
                Some(CardAction::RunVideo { quest_id, mode: LaunchMode::Start }) if quest_id == "123"
            ));
        }
        let mut activity = enrollment_list(false).quests.remove(0);
        let tasks = &mut activity.config.task_config_v2.as_mut().unwrap().tasks;
        tasks.clear();
        tasks.insert(
            "ACHIEVEMENT_IN_ACTIVITY".into(),
            quests::Task {
                target: 3.0,
                ..Default::default()
            },
        );
        render(&activity, false, None, vec![]);
        render(&activity, false, None, click(true));
        assert!(matches!(
            render(&activity, false, None, click(false)).0,
            Some(CardAction::Accept { quest_id }) if quest_id == "123"
        ));
        activity.user_status = Some(quests::UserStatus {
            enrolled_at: Some("2026-11-29T00:00:00Z".into()),
            ..Default::default()
        });
        render(&activity, false, None, vec![]);
        render(&activity, false, None, click(true));
        assert!(matches!(
            render(&activity, false, None, click(false)).0,
            Some(CardAction::OpenActivityDialog { quest_id }) if quest_id == "123"
        ));
        activity.user_status = Some(quests::UserStatus {
            completed_at: Some("date".into()),
            ..Default::default()
        });
        render(&activity, false, None, vec![]);
        render(&activity, false, None, click(true));
        assert!(render(&activity, false, None, click(false)).0.is_none());
    }

    #[test]
    fn video_queue_and_activity_dialog_validate_state_and_offline_mode() {
        let ctx = egui::Context::default();
        let mut list = enrollment_list(true);
        let tasks = &mut list.quests[0].config.task_config_v2.as_mut().unwrap().tasks;
        tasks.clear();
        tasks.insert(
            "WATCH_VIDEO".into(),
            quests::Task {
                target: 60.0,
                ..Default::default()
            },
        );
        let mut menu = QuestMenu {
            token: Zeroizing::new("test-token".into()),
            list: Some(list),
            ..Default::default()
        };
        menu.start_video_quest(&ctx, "123", LaunchMode::Queue, true, false);
        assert!(menu.video_queue.is_empty());
        menu.start_video_quest(&ctx, "123", LaunchMode::Queue, false, false);
        assert_eq!(menu.video_queue.len(), 1);
        menu.start_video_quest(&ctx, "123", LaunchMode::Queue, false, false);
        assert_eq!(menu.video_queue.len(), 1);

        let mut act_list = enrollment_list(true);
        let tasks = &mut act_list.quests[0]
            .config
            .task_config_v2
            .as_mut()
            .unwrap()
            .tasks;
        tasks.clear();
        tasks.insert(
            "ACHIEVEMENT_IN_ACTIVITY".into(),
            quests::Task {
                target: 3.0,
                ..Default::default()
            },
        );
        let mut act_menu = QuestMenu {
            token: Zeroizing::new("test-token".into()),
            list: Some(act_list),
            ..Default::default()
        };
        act_menu.open_activity_dialog(&ctx, "123", false, true);
        assert!(act_menu.activity_dialog.is_none());
        act_menu.open_activity_dialog(&ctx, "123", false, false);
        let dialog = act_menu.activity_dialog.as_ref().unwrap();
        assert_eq!(dialog.quest_id, "123");
        assert_eq!(dialog.completed_checkpoints, 0);
        assert_eq!(dialog.total_checkpoints, 3);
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
