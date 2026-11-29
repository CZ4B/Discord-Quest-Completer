use std::{collections::BTreeMap, io::Read, time::Duration};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

pub const QUESTS_URL: &str = "https://discord.com/api/v9/quests/@me";
const QUEST_HOME_REFERER: &str = "https://discord.com/quest-home";
const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Default, Deserialize)]
pub struct QuestList {
    pub quests: Vec<Quest>,
    pub quest_enrollment_blocked_until: Option<String>,
    pub quest_access_suspended_until: Option<String>,
}

#[derive(Deserialize)]
pub struct Quest {
    pub id: String,
    pub config: QuestConfig,
    pub user_status: Option<UserStatus>,
    pub traffic_metadata_sealed: Option<String>,
}

impl QuestList {
    pub fn enrollment_blocker(&self, now: OffsetDateTime) -> Option<String> {
        for (label, until) in [
            (
                "Quest access is suspended",
                &self.quest_access_suspended_until,
            ),
            (
                "Quest enrollment is blocked",
                &self.quest_enrollment_blocked_until,
            ),
        ] {
            if let Some(until) = until {
                match OffsetDateTime::parse(until, &Rfc3339) {
                    Ok(date) if date <= now => continue,
                    Ok(date) => {
                        let offset = UtcOffset::local_offset_at(date).unwrap_or(UtcOffset::UTC);
                        return Some(format!("{label} until {}", readable_deadline(date, offset)));
                    }
                    Err(_) => return Some(format!("{label}. Refresh or open quests in Discord.")),
                }
            }
        }
        None
    }

    pub fn enrollment_target(&self, id: &str, now: OffsetDateTime) -> Result<&Quest> {
        if let Some(reason) = self.enrollment_blocker(now) {
            bail!("{reason}");
        }
        let quest = self.quests.iter().find(|quest| quest.id == id).context(
            "This quest is no longer in the current account's list. Refresh and try again.",
        )?;
        if quest.status(now) != Status::Available {
            bail!("Only available, unaccepted quests can be accepted");
        }
        Ok(quest)
    }
}

fn readable_deadline(date: OffsetDateTime, offset: UtcOffset) -> String {
    let date = date.to_offset(offset);
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][date.month() as usize - 1];
    let seconds = offset.whole_seconds();
    let zone = if seconds == 0 {
        "UTC".into()
    } else {
        let absolute = seconds.unsigned_abs();
        format!(
            "UTC{}{:02}:{:02}",
            if seconds < 0 { '-' } else { '+' },
            absolute / 3600,
            (absolute % 3600) / 60
        )
    };
    format!(
        "{} {month} {}, {:02}:{:02}:{:02} ({zone})",
        date.day(),
        date.year(),
        date.hour(),
        date.minute(),
        date.second()
    )
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct QuestConfig {
    pub assets: Assets,
    pub colors: Colors,
    pub cta_config: CtaConfig,
    pub application: Application,
    pub messages: Messages,
    pub starts_at: Option<String>,
    pub expires_at: Option<String>,
    pub task_config_v2: Option<TaskConfig>,
    pub task_config: Option<TaskConfig>,
    pub rewards_config: RewardsConfig,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Application {
    pub id: String,
    pub name: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Messages {
    pub quest_name: String,
    pub game_title: String,
    pub game_publisher: String,
    pub name: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct TaskConfig {
    pub tasks: BTreeMap<String, Task>,
    pub join_operator: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Task {
    pub target: f64,
    pub applications: Vec<Application>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct RewardsConfig {
    pub rewards: Vec<Reward>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Reward {
    pub asset: Option<String>,
    pub messages: Messages,
    pub orb_quantity: Option<u64>,
    pub premium_orb_quantity: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Assets {
    pub hero: Option<String>,
    pub quest_bar_hero: Option<String>,
    pub game_tile: Option<String>,
    pub game_tile_dark: Option<String>,
    pub logotype: Option<String>,
    pub logotype_dark: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Colors {
    pub primary: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct CtaConfig {
    pub link: Option<String>,
    pub button_label: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct UserStatus {
    pub user_id: String,
    pub enrolled_at: Option<String>,
    pub completed_at: Option<String>,
    pub claimed_at: Option<String>,
    pub progress: BTreeMap<String, Progress>,
    pub stream_progress_seconds: f64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Progress {
    pub value: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Available,
    InProgress,
    Completed,
    Claimed,
    Expired,
    Upcoming,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Available => "Available",
            Self::InProgress => "In progress",
            Self::Completed => "Completed / unclaimed",
            Self::Claimed => "Claimed",
            Self::Expired => "Expired",
            Self::Upcoming => "Upcoming",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskCategory {
    Desktop,
    Mobile,
    Video,
    Console,
    Activity,
    Other,
}

impl TaskCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop",
            Self::Mobile => "Mobile",
            Self::Video => "Video",
            Self::Console => "Console",
            Self::Activity => "Activity",
            Self::Other => "Other",
        }
    }
}

impl Quest {
    pub fn categories(&self) -> Vec<TaskCategory> {
        use TaskCategory::*;
        let mut categories = Vec::new();
        let mut add = |category| {
            if !categories.contains(&category) {
                categories.push(category);
            }
        };
        if let Some(config) = self.tasks() {
            for kind in config.tasks.keys() {
                match kind.as_str() {
                    "PLAY_ON_DESKTOP" | "STREAM_ON_DESKTOP" | "PLAY_ON_DESKTOP_V2" => add(Desktop),
                    "WATCH_VIDEO" => {
                        add(Desktop);
                        add(Video);
                    }
                    "WATCH_VIDEO_ON_MOBILE" => {
                        add(Mobile);
                        add(Video);
                    }
                    "PLAY_ACTIVITY" | "ACHIEVEMENT_IN_ACTIVITY" => add(Activity),
                    "PLAY_ON_XBOX" | "PLAY_ON_PLAYSTATION" => add(Console),
                    kind if kind.contains("MOBILE")
                        || kind.ends_with("ANDROID")
                        || kind.ends_with("IOS") =>
                    {
                        add(Mobile)
                    }
                    _ => add(Other),
                }
            }
        }
        if categories.is_empty() {
            categories.push(Other);
        }
        categories.sort_by_key(|category| match category {
            Desktop => 0,
            Mobile => 1,
            Video => 2,
            Console => 3,
            Activity => 4,
            Other => 5,
        });
        categories
    }

    pub fn name(&self) -> &str {
        [
            &self.config.messages.quest_name,
            &self.config.messages.game_title,
            &self.config.application.name,
            &self.id,
        ]
        .into_iter()
        .find(|name| !name.trim().is_empty())
        .unwrap_or(&self.id)
    }

    pub fn tasks(&self) -> Option<&TaskConfig> {
        self.config
            .task_config_v2
            .as_ref()
            .or(self.config.task_config.as_ref())
    }

    pub fn has_activity_achievement_task(&self) -> bool {
        self.tasks()
            .is_some_and(|config| config.tasks.contains_key("ACHIEVEMENT_IN_ACTIVITY"))
    }

    pub fn has_video_task(&self) -> bool {
        self.video_task().is_some()
    }

    pub fn video_task(&self) -> Option<(&str, &Task)> {
        let tasks = &self.tasks()?.tasks;
        tasks
            .get("WATCH_VIDEO")
            .map(|task| ("WATCH_VIDEO", task))
            .or_else(|| {
                tasks
                    .iter()
                    .find(|(kind, _)| kind.starts_with("WATCH_VIDEO_"))
                    .map(|(kind, task)| (kind.as_str(), task))
            })
    }

    pub fn video_progress_plan(&self, now: OffsetDateTime) -> Result<VideoTaskPlan> {
        match self.status(now) {
            Status::Available => bail!("Accept this quest first using Accept Quest"),
            Status::Expired => bail!("This quest has expired"),
            Status::Upcoming => bail!("This quest has not started yet"),
            Status::Completed | Status::Claimed => bail!("This quest is already complete"),
            Status::InProgress => {}
        }
        if self.tasks().is_some_and(|config| {
            config.join_operator.eq_ignore_ascii_case("and") && config.tasks.len() > 1
        }) {
            bail!("This quest requires additional tasks beyond watching the video");
        }
        let (task_key, task) = self
            .video_task()
            .context("this quest does not contain a video task")?;
        if !task.target.is_finite() || task.target <= 0.0 || task.target > 86400.0 {
            bail!("video quest duration must be between 1 second and 24 hours");
        }
        let target_seconds = task.target.ceil() as u32;
        let current_seconds = self
            .progress(task_key)
            .max(
                self.user_status
                    .as_ref()
                    .and_then(|user| {
                        user.progress
                            .iter()
                            .filter(|(kind, _)| {
                                kind.as_str() == "WATCH_VIDEO" || kind.starts_with("WATCH_VIDEO_")
                            })
                            .map(|(_, progress)| progress.value)
                            .fold(None, |best: Option<f64>, val| {
                                Some(best.map_or(val, |prev| prev.max(val)))
                            })
                    })
                    .unwrap_or(0.0),
            )
            .clamp(0.0, target_seconds as f64);
        Ok(VideoTaskPlan {
            task_key: task_key.to_owned(),
            target_seconds,
            current_seconds,
        })
    }

    pub fn activity_achievement_plan(&self, now: OffsetDateTime) -> Result<ActivityTaskPlan> {
        match self.status(now) {
            Status::Available => bail!("Accept this quest first using Accept Quest"),
            Status::Expired => bail!("This quest has expired"),
            Status::Upcoming => bail!("This quest has not started yet"),
            Status::Completed | Status::Claimed => bail!("This quest is already complete"),
            Status::InProgress => {}
        }
        if self.tasks().is_some_and(|config| {
            config.join_operator.eq_ignore_ascii_case("and") && config.tasks.len() > 1
        }) {
            bail!("This quest requires additional tasks beyond the activity achievement");
        }
        let task = self
            .tasks()
            .and_then(|config| config.tasks.get("ACHIEVEMENT_IN_ACTIVITY"))
            .context("this quest does not contain an ACHIEVEMENT_IN_ACTIVITY task")?;
        let total_checkpoints = if task.target.is_finite() && task.target >= 1.0 {
            task.target.round().min(100.0) as u32
        } else {
            3
        };
        let current_value = self
            .user_status
            .as_ref()
            .and_then(|user| {
                user.progress
                    .get("ACHIEVEMENT_IN_ACTIVITY")
                    .or_else(|| user.progress.values().next())
                    .map(|progress| progress.value)
            })
            .unwrap_or(0.0);
        let completed_checkpoints = (current_value.max(0.0).floor() as u32).min(total_checkpoints);
        if completed_checkpoints >= total_checkpoints {
            bail!(
                "Activity quest already has all checkpoints submitted. Refresh quests or claim the reward in Discord."
            );
        }
        let application_id = task
            .applications
            .first()
            .map(|app| app.id.trim().to_owned())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| self.config.application.id.trim().to_owned());
        Ok(ActivityTaskPlan {
            application_id,
            completed_checkpoints,
            total_checkpoints,
        })
    }

    pub fn desktop_application_ids(&self) -> Vec<String> {
        let Some(task) = self
            .tasks()
            .and_then(|config| config.tasks.get("PLAY_ON_DESKTOP"))
        else {
            return Vec::new();
        };
        if task.applications.is_empty() {
            return vec![self.config.application.id.clone()];
        }
        let mut ids = Vec::new();
        for application in &task.applications {
            if !ids.contains(&application.id) {
                ids.push(application.id.clone());
            }
        }
        ids
    }

    pub fn status(&self, now: OffsetDateTime) -> Status {
        if let Some(user) = &self.user_status {
            if user.claimed_at.is_some() {
                return Status::Claimed;
            }
            if user.completed_at.is_some() {
                return Status::Completed;
            }
        }
        let parsed = |value: &Option<String>| {
            value
                .as_deref()
                .and_then(|value| OffsetDateTime::parse(value, &Rfc3339).ok())
        };
        if parsed(&self.config.expires_at).is_some_and(|end| end <= now) {
            return Status::Expired;
        }
        if parsed(&self.config.starts_at).is_some_and(|start| start > now) {
            return Status::Upcoming;
        }
        if self
            .user_status
            .as_ref()
            .is_some_and(|user| user.enrolled_at.is_some())
        {
            Status::InProgress
        } else {
            Status::Available
        }
    }

    pub fn desktop_remaining(&self, now: OffsetDateTime) -> Result<Duration> {
        match self.status(now) {
            Status::Available => bail!("Accept this quest first using Accept Quest"),
            Status::Expired => bail!("This quest has expired"),
            Status::Upcoming => bail!("This quest has not started yet"),
            Status::Completed | Status::Claimed => bail!("This quest is already complete"),
            Status::InProgress => {}
        }
        if self.tasks().is_some_and(|config| {
            config.join_operator.eq_ignore_ascii_case("and") && config.tasks.len() > 1
        }) {
            bail!("This quest requires additional tasks beyond the desktop session");
        }
        let task = self
            .tasks()
            .and_then(|config| config.tasks.get("PLAY_ON_DESKTOP"))
            .context("this quest does not support desktop sessions")?;
        if !task.target.is_finite() || task.target <= 0.0 || task.target > 86400.0 {
            bail!("quest duration must be between 1 second and 24 hours");
        }
        let seconds = (task.target - self.progress("PLAY_ON_DESKTOP"))
            .ceil()
            .max(1.0) as u64;
        Ok(Duration::from_secs(seconds))
    }

    pub fn progress(&self, task: &str) -> f64 {
        self.user_status.as_ref().map_or(0.0, |user| {
            user.progress
                .get(task)
                .map_or_else(
                    || {
                        if task == "STREAM_ON_DESKTOP" {
                            user.stream_progress_seconds
                        } else {
                            0.0
                        }
                    },
                    |progress| progress.value,
                )
                .max(0.0)
        })
    }

    pub fn matches(&self, query: &str) -> bool {
        self.name().to_lowercase().contains(query)
            || self
                .config
                .messages
                .game_title
                .to_lowercase()
                .contains(query)
            || self.config.application.name.to_lowercase().contains(query)
            || self.id.contains(query)
            || self
                .categories()
                .iter()
                .any(|category| category.label().to_lowercase().contains(query))
            || self.tasks().is_some_and(|config| {
                config
                    .tasks
                    .keys()
                    .any(|kind| kind.to_lowercase().contains(query))
            })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct VideoTaskPlan {
    pub task_key: String,
    pub target_seconds: u32,
    pub current_seconds: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityTaskPlan {
    pub application_id: String,
    pub completed_checkpoints: u32,
    pub total_checkpoints: u32,
}

pub fn parse(body: &str) -> Result<QuestList> {
    serde_json::from_str(body).context("Discord returned an invalid quest response")
}

pub(crate) fn authorization(token: &str) -> Result<reqwest::header::HeaderValue> {
    let token = token.trim();
    if token.is_empty() {
        bail!("Enter your Discord authorization token first");
    }
    let mut value = reqwest::header::HeaderValue::from_str(token)
        .map_err(|_| anyhow::anyhow!("Authorization token contains invalid characters"))?;
    value.set_sensitive(true);
    Ok(value)
}

fn check_status(status: reqwest::StatusCode) -> Result<()> {
    match status.as_u16() {
        200 => Ok(()),
        401 => bail!("Discord rejected this token (401). Check the token and try again."),
        403 => bail!("Discord denied access to quests for this account (403)."),
        429 => bail!("Discord rate limit reached (429). Wait before refreshing again."),
        code => bail!("Could not load quests: Discord returned HTTP {code}"),
    }
}

pub(crate) fn authenticated_client(timeout: Duration) -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .user_agent(format!("DiscordQuestCompleter/{}", crate::VERSION))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(8))
        .timeout(timeout)
        .build()?)
}

pub fn fetch(token: &str) -> Result<QuestList> {
    let authorization = authorization(token)?;
    let client = authenticated_client(Duration::from_secs(30))?;
    let response = client
        .get(QUESTS_URL)
        .header(reqwest::header::AUTHORIZATION, authorization)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(
            "X-Super-Properties",
            crate::discord_client::quest_properties(),
        )
        .header(reqwest::header::REFERER, QUEST_HOME_REFERER)
        .send()
        .context("Could not connect to Discord")?;
    check_status(response.status())?;
    let mut body = String::new();
    response
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_string(&mut body)
        .context("Could not read the quest response")?;
    if body.len() as u64 > MAX_RESPONSE_BYTES {
        bail!("Quest response exceeds 8 MiB");
    }
    parse(&body)
}

#[derive(Serialize)]
struct EnrollmentBody<'a> {
    location: u8,
    is_targeted: bool,
    metadata_sealed: Option<&'a str>,
    traffic_metadata_sealed: Option<&'a str>,
}

fn validate_quest_id(quest_id: &str) -> Result<()> {
    if quest_id.is_empty()
        || quest_id.len() > 20
        || !quest_id.bytes().all(|byte| byte.is_ascii_digit())
        || !quest_id.parse::<u64>().is_ok_and(|id| id > 0)
    {
        bail!("Invalid quest ID");
    }
    Ok(())
}

fn enrollment_request(
    token: &str,
    quest_id: &str,
    traffic_metadata_sealed: Option<&str>,
) -> Result<reqwest::blocking::RequestBuilder> {
    validate_quest_id(quest_id)?;
    let body = serde_json::to_vec(&EnrollmentBody {
        location: 11,
        is_targeted: false,
        metadata_sealed: None,
        traffic_metadata_sealed,
    })?;
    Ok(authenticated_client(Duration::from_secs(30))?
        .post(format!(
            "https://discord.com/api/v9/quests/{quest_id}/enroll"
        ))
        .header(reqwest::header::AUTHORIZATION, authorization(token)?)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            "X-Super-Properties",
            crate::discord_client::quest_properties(),
        )
        .header(reqwest::header::ORIGIN, "https://discord.com")
        .header(reqwest::header::REFERER, QUEST_HOME_REFERER)
        .body(body))
}

pub fn normalize_video_timestamp(timestamp: f64) -> u64 {
    if !timestamp.is_finite() || timestamp <= 0.0 {
        return 0;
    }
    timestamp.round() as u64
}

#[derive(Serialize)]
struct VideoProgressBody {
    timestamp: u64,
}

fn video_progress_request(
    token: &str,
    quest_id: &str,
    timestamp: f64,
) -> Result<reqwest::blocking::RequestBuilder> {
    validate_quest_id(quest_id)?;
    let body = serde_json::to_vec(&VideoProgressBody {
        timestamp: normalize_video_timestamp(timestamp),
    })?;
    Ok(authenticated_client(Duration::from_secs(20))?
        .post(format!(
            "https://discord.com/api/v9/quests/{quest_id}/video-progress"
        ))
        .header(reqwest::header::AUTHORIZATION, authorization(token)?)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            "X-Super-Properties",
            crate::discord_client::quest_properties(),
        )
        .header(reqwest::header::ORIGIN, "https://discord.com")
        .header(reqwest::header::REFERER, QUEST_HOME_REFERER)
        .body(body))
}

fn check_video_progress_error(status: reqwest::StatusCode, body: &str) -> Result<()> {
    if status.is_success() {
        return Ok(());
    }
    let details: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    if details
        .get("captcha_key")
        .is_some_and(|value| !value.is_null())
        || details
            .get("captcha_sitekey")
            .is_some_and(|value| !value.is_null())
    {
        bail!("Discord requires verification. Open this quest in Discord to continue.");
    }
    match status.as_u16() {
        401 => bail!("Discord rejected this token (401). Log out and reconnect."),
        403 => bail!("Discord denied video progress update (403). Check quest status in Discord."),
        404 => bail!("This quest is no longer available (404). Refresh the quest list."),
        429 => {
            if let Some(seconds) = details
                .get("retry_after")
                .and_then(|value| value.as_f64())
                .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
            {
                bail!(
                    "Discord rate limit reached (429). Wait at least {:.0} seconds before trying again.",
                    seconds.ceil()
                );
            }
            bail!("Discord rate limit reached (429). Wait before trying again.");
        }
        code => bail!("Could not update video progress (HTTP {code})."),
    }
}

pub fn update_video_progress(token: &str, quest_id: &str, timestamp: f64) -> Result<bool> {
    let response = video_progress_request(token, quest_id, timestamp)?
        .send()
        .context("Could not send video progress to Discord")?;
    let status = response.status();
    let mut body = String::new();
    response
        .take(64 * 1024)
        .read_to_string(&mut body)
        .context("Could not read Discord's video progress response")?;
    check_video_progress_error(status, &body)?;
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    Ok(parsed
        .get("completed_at")
        .is_some_and(|value| !value.is_null()))
}

fn check_enrollment_error(status: reqwest::StatusCode, body: &str) -> Result<()> {
    if status.is_success() {
        return Ok(());
    }
    let details: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    if details
        .get("captcha_key")
        .is_some_and(|value| !value.is_null())
        || details
            .get("captcha_sitekey")
            .is_some_and(|value| !value.is_null())
    {
        bail!("Discord requires verification. Open this quest in Discord to continue.");
    }
    match status.as_u16() {
        401 => bail!("Discord rejected this token (401). Log out and reconnect."),
        403 => bail!(
            "Discord denied quest enrollment (403). Check eligibility or restrictions in Discord."
        ),
        404 => bail!("This quest is no longer available (404). Refresh the quest list."),
        429 => {
            if let Some(seconds) = details
                .get("retry_after")
                .and_then(|value| value.as_f64())
                .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
            {
                bail!(
                    "Discord rate limit reached (429). Wait at least {:.0} seconds before trying again.",
                    seconds.ceil()
                );
            }
            bail!("Discord rate limit reached (429). Wait before trying again.");
        }
        code => {
            bail!("Could not confirm quest acceptance (HTTP {code}). Refresh before trying again.")
        }
    }
}

fn confirm_enrollment(list: &QuestList, quest_id: &str) -> Result<()> {
    let confirmed = list
        .quests
        .iter()
        .find(|quest| quest.id == quest_id)
        .and_then(|quest| quest.user_status.as_ref())
        .is_some_and(|user| {
            user.enrolled_at.is_some() || user.completed_at.is_some() || user.claimed_at.is_some()
        });
    if !confirmed {
        bail!("Discord has not confirmed acceptance yet. Refresh before trying again.");
    }
    Ok(())
}

pub fn enroll(
    token: &str,
    quest_id: &str,
    traffic_metadata_sealed: Option<&str>,
) -> Result<QuestList> {
    let response = enrollment_request(token, quest_id, traffic_metadata_sealed)?
        .send()
        .context("Could not confirm quest acceptance. Refresh before trying again")?;
    if !response.status().is_success() {
        let status = response.status();
        let mut body = String::new();
        response
            .take(64 * 1024)
            .read_to_string(&mut body)
            .context("Could not read Discord's enrollment response. Refresh before trying again")?;
        check_enrollment_error(status, &body)?;
    }
    let list = fetch(token)
        .context("Acceptance was sent, but verification failed. Refresh before trying again")?;
    confirm_enrollment(&list, quest_id)?;
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restriction_deadlines_use_readable_dates_and_explicit_timezones() {
        let date = OffsetDateTime::parse("2026-11-29T18:04:59.651419+00:00", &Rfc3339).unwrap();
        assert_eq!(
            readable_deadline(date, UtcOffset::from_hms(7, 0, 0).unwrap()),
            "30 Nov 2026, 01:04:59 (UTC+07:00)"
        );
        assert_eq!(
            readable_deadline(date, UtcOffset::UTC),
            "29 Nov 2026, 18:04:59 (UTC)"
        );
        assert_eq!(
            readable_deadline(date, UtcOffset::from_hms(-3, -30, 0).unwrap()),
            "29 Nov 2026, 14:34:59 (UTC-03:30)"
        );
    }

    #[test]
    fn enrollment_requires_an_available_quest_and_an_unrestricted_account() {
        let now = OffsetDateTime::parse("2026-11-28T12:00:00Z", &Rfc3339).unwrap();
        let mut list = QuestList {
            quests: vec![sample()],
            ..Default::default()
        };
        assert!(list.enrollment_target("123", now).is_ok());
        assert!(list.enrollment_target("unknown", now).is_err());
        assert!(
            list.enrollment_target("123", now + time::Duration::days(40))
                .is_err()
        );
        assert!(
            list.enrollment_target("123", now - time::Duration::days(40))
                .is_err()
        );
        list.quest_enrollment_blocked_until = Some("2026-11-29T12:00:00Z".into());
        assert!(list.enrollment_target("123", now).is_err());
        list.quest_enrollment_blocked_until = Some("2026-11-27T12:00:00Z".into());
        assert!(list.enrollment_target("123", now).is_ok());
        list.quest_access_suspended_until = Some("invalid-restriction-timestamp".into());
        assert!(list.enrollment_target("123", now).is_err());
        list.quest_access_suspended_until = Some("2026-11-29T12:00:00Z".into());
        assert!(list.enrollment_target("123", now).is_err());
        list.quest_access_suspended_until = None;
        list.quests[0].user_status = Some(UserStatus {
            enrolled_at: Some("date".into()),
            ..Default::default()
        });
        assert!(list.enrollment_target("123", now).is_err());
    }

    #[test]
    fn enrollment_request_preserves_server_metadata_and_rejects_path_injection() {
        let metadata = "sealed/server+attribution=\"unchanged\"";
        let mut quest = sample();
        quest.traffic_metadata_sealed = Some(metadata.into());
        let request = enrollment_request(
            "synthetic-token",
            &quest.id,
            quest.traffic_metadata_sealed.as_deref(),
        )
        .unwrap()
        .build()
        .unwrap();
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(
            request.url().as_str(),
            "https://discord.com/api/v9/quests/123/enroll"
        );
        assert!(request.headers()[reqwest::header::AUTHORIZATION].is_sensitive());
        assert!(request.headers().contains_key("X-Super-Properties"));
        assert_eq!(
            request.headers()[reqwest::header::ORIGIN],
            "https://discord.com"
        );
        assert_eq!(
            request.headers()[reqwest::header::REFERER],
            QUEST_HOME_REFERER
        );
        assert!(!format!("{request:?}").contains("synthetic-token"));
        let body: serde_json::Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(
            body,
            serde_json::json!({
                "location": 11, "is_targeted": false, "metadata_sealed": null,
                "traffic_metadata_sealed": metadata,
            })
        );
        let request = enrollment_request("synthetic-token", "123", None)
            .unwrap()
            .build()
            .unwrap();
        let body: serde_json::Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert!(body["traffic_metadata_sealed"].is_null());
        for id in [
            "",
            "0",
            "../@me",
            "123?token=private",
            "1/enroll",
            "18446744073709551616",
        ] {
            assert!(enrollment_request("synthetic-token", id, None).is_err());
        }
        let parsed = parse(
            r#"{"quests":[{"id":"123","config":{},"traffic_metadata_sealed":"server-value"}]}"#,
        )
        .unwrap();
        assert_eq!(
            parsed.quests[0].traffic_metadata_sealed.as_deref(),
            Some("server-value")
        );
    }

    #[test]
    fn enrollment_errors_report_limits_and_verification_without_echoing_response_secrets() {
        for code in [301, 400, 401, 403, 404, 429, 500] {
            let error = check_enrollment_error(
                reqwest::StatusCode::from_u16(code).unwrap(),
                r#"{"message":"private-response-value","token":"private-token"}"#,
            )
            .unwrap_err();
            let message = error.to_string();
            assert!(!message.contains("private-response-value"));
            assert!(!message.contains("private-token"));
        }
        let error = check_enrollment_error(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"captcha_key":["required"],"captcha_sitekey":"private-challenge"}"#,
        )
        .unwrap_err();
        assert!(error.to_string().contains("verification"));
        assert!(!error.to_string().contains("private-challenge"));
        let error = check_enrollment_error(
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            r#"{"retry_after":12.4}"#,
        )
        .unwrap_err();
        assert!(error.to_string().contains("13 seconds"));
        assert!(check_enrollment_error(reqwest::StatusCode::OK, "{}").is_ok());
    }

    #[test]
    fn enrollment_is_confirmed_only_for_the_matching_server_user_status() {
        let mut list = QuestList {
            quests: vec![sample()],
            ..Default::default()
        };
        assert!(confirm_enrollment(&list, "123").is_err());
        list.quests[0].user_status = Some(UserStatus::default());
        assert!(confirm_enrollment(&list, "123").is_err());
        list.quests[0].user_status.as_mut().unwrap().enrolled_at = Some("date".into());
        assert!(confirm_enrollment(&list, "123").is_ok());
        assert!(confirm_enrollment(&list, "other-quest").is_err());
    }

    #[test]
    fn desktop_sessions_require_enrollment_and_use_server_progress() {
        let now = OffsetDateTime::parse("2026-11-28T12:00:00Z", &Rfc3339).unwrap();
        let mut quest = sample();
        assert!(quest.desktop_remaining(now).is_err());
        quest.user_status = Some(UserStatus {
            enrolled_at: Some("date".into()),
            ..Default::default()
        });
        assert_eq!(quest.desktop_remaining(now).unwrap().as_secs(), 900);
        quest
            .user_status
            .as_mut()
            .unwrap()
            .progress
            .insert("PLAY_ON_DESKTOP".into(), Progress { value: 450.5 });
        assert_eq!(quest.desktop_remaining(now).unwrap().as_secs(), 450);
        quest
            .user_status
            .as_mut()
            .unwrap()
            .progress
            .get_mut("PLAY_ON_DESKTOP")
            .unwrap()
            .value = 900.0;
        assert_eq!(quest.status(now), Status::InProgress);
        assert_eq!(quest.desktop_remaining(now).unwrap().as_secs(), 1);
        quest.user_status.as_mut().unwrap().completed_at = Some("date".into());
        assert!(quest.desktop_remaining(now).is_err());
    }

    #[test]
    fn categories_cover_all_alternatives_without_requiring_enrollment() {
        use TaskCategory::*;
        let mut quest = sample();
        let config = quest.config.task_config_v2.as_mut().unwrap();
        config.tasks.clear();
        config
            .tasks
            .insert("WATCH_VIDEO_ON_MOBILE".into(), Task::default());
        assert_eq!(quest.categories(), [Mobile, Video]);
        assert!(quest.matches("mobile"));
        assert!(quest.matches("video"));
        let config = quest.config.task_config_v2.as_mut().unwrap();
        for kind in [
            "WATCH_VIDEO",
            "PLAY_ON_DESKTOP",
            "PLAY_ON_XBOX",
            "PLAY_ON_PLAYSTATION",
            "ACHIEVEMENT_IN_ACTIVITY",
            "FUTURE_TASK",
        ] {
            config.tasks.insert(kind.into(), Task::default());
        }
        assert_eq!(
            quest.categories(),
            [Desktop, Mobile, Video, Console, Activity, Other]
        );
        assert!(quest.user_status.is_none());
        quest.config.task_config_v2 = None;
        assert_eq!(quest.categories(), [Other]);
    }

    #[test]
    fn desktop_apps_respect_task_ids_and_do_not_use_video_application_ids() {
        let mut quest = sample();
        assert_eq!(quest.desktop_application_ids(), ["456"]);
        let task = quest
            .config
            .task_config_v2
            .as_mut()
            .unwrap()
            .tasks
            .get_mut("PLAY_ON_DESKTOP")
            .unwrap();
        task.applications = vec![
            Application {
                id: "1491208267928703226".into(),
                ..Default::default()
            },
            Application {
                id: "789".into(),
                ..Default::default()
            },
            Application {
                id: "1491208267928703226".into(),
                ..Default::default()
            },
        ];
        assert_eq!(
            quest.desktop_application_ids(),
            ["1491208267928703226", "789"]
        );
        let config = quest.config.task_config_v2.as_mut().unwrap();
        config.tasks.clear();
        config.tasks.insert("WATCH_VIDEO".into(), Task::default());
        assert!(quest.desktop_application_ids().is_empty());
        assert!(quest.has_video_task());
    }

    fn sample() -> Quest {
        serde_json::from_str(
            r#"{
            "id":"123", "config":{
                "messages":{"quest_name":"Test Quest","game_title":"Test Game"},
                "application":{"id":"456","name":"Game"},
                "starts_at":"2026-11-01T00:00:00Z",
                "expires_at":"2026-12-01T00:00:00Z",
                "task_config_v2":{"tasks":{"PLAY_ON_DESKTOP":{"target":900}},"join_operator":"or"},
                "rewards_config":{"rewards":[{"messages":{"name":"700 Orbs"},"orb_quantity":700}]}
            }, "user_status":null
        }"#,
        )
        .unwrap()
    }

    #[test]
    fn parses_nullable_status_unknown_fields_and_legacy_tasks() {
        let list = parse(r#"{"quests":[{"id":"1","config":{"task_config":{"tasks":{"WATCH_VIDEO":{"target":40}}}},"user_status":null}],"excluded_quests":[{"id":"2"}],"unknown":true}"#).unwrap();
        assert_eq!(list.quests.len(), 1);
        assert_eq!(
            list.quests[0].tasks().unwrap().tasks["WATCH_VIDEO"].target,
            40.0
        );
        assert_eq!(list.quests[0].name(), "1");
        assert!(parse(r#"{"quests":[]}"#).unwrap().quests.is_empty());
        assert!(parse("{}").is_err());
        assert!(parse("not json").is_err());
    }

    #[test]
    fn status_respects_dates_and_completion_before_expiry() {
        let mut quest = sample();
        let now = OffsetDateTime::parse("2026-11-28T12:00:00Z", &Rfc3339).unwrap();
        assert_eq!(quest.status(now), Status::Available);
        assert_eq!(
            quest.status(now - time::Duration::days(40)),
            Status::Upcoming
        );
        assert_eq!(
            quest.status(now + time::Duration::days(10)),
            Status::Expired
        );
        quest.user_status = Some(UserStatus {
            enrolled_at: Some("date".into()),
            ..Default::default()
        });
        assert_eq!(quest.status(now), Status::InProgress);
        quest.user_status.as_mut().unwrap().completed_at = Some("date".into());
        assert_eq!(
            quest.status(now + time::Duration::days(10)),
            Status::Completed
        );
        quest.user_status.as_mut().unwrap().claimed_at = Some("date".into());
        assert_eq!(quest.status(now), Status::Claimed);
    }

    #[test]
    fn reads_per_task_progress_and_rewards() {
        let mut quest = sample();
        quest.user_status = Some(serde_json::from_str(r#"{"enrolled_at":"date","progress":{"PLAY_ON_DESKTOP":{"value":450}},"stream_progress_seconds":30}"#).unwrap());
        assert_eq!(quest.progress("PLAY_ON_DESKTOP"), 450.0);
        assert_eq!(quest.progress("WATCH_VIDEO"), 0.0);
        assert_eq!(quest.progress("STREAM_ON_DESKTOP"), 30.0);
        assert_eq!(
            quest.config.rewards_config.rewards[0].orb_quantity,
            Some(700)
        );
        assert!(quest.matches("test game"));
    }

    #[test]
    fn validates_authorization_and_handles_api_errors() {
        assert!(authorization("").is_err());
        let invalid = "private-test-token\r\ninjected-header";
        let error = authorization(invalid).unwrap_err();
        assert!(!format!("{error:#}").contains("private-test-token"));
        let header = authorization("  example-token  ").unwrap();
        assert_eq!(header, "example-token");
        assert!(header.is_sensitive());
        assert!(!format!("{header:?}").contains("example-token"));
        for code in [401, 403, 429, 500, 302] {
            assert!(check_status(reqwest::StatusCode::from_u16(code).unwrap()).is_err());
        }
        assert!(check_status(reqwest::StatusCode::OK).is_ok());
    }

    #[test]
    fn authenticated_requests_reject_http_before_connecting() {
        let error = authenticated_client(Duration::from_secs(1))
            .unwrap()
            .get("http://127.0.0.1:9/")
            .header(
                reqwest::header::AUTHORIZATION,
                authorization("synthetic-test-token").unwrap(),
            )
            .send()
            .unwrap_err();
        assert!(error.is_builder());
        assert!(!format!("{error:?}").contains("synthetic-test-token"));
    }

    #[test]
    fn video_timestamp_normalization_and_request_shape_match_reference() {
        assert_eq!(normalize_video_timestamp(12.49), 12);
        assert_eq!(normalize_video_timestamp(12.5), 13);
        assert_eq!(normalize_video_timestamp(-1.0), 0);
        assert_eq!(normalize_video_timestamp(f64::NAN), 0);
        assert_eq!(normalize_video_timestamp(f64::INFINITY), 0);

        let request = video_progress_request("synthetic-token", "123456", 42.7)
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(
            request.url().as_str(),
            "https://discord.com/api/v9/quests/123456/video-progress"
        );
        assert!(request.headers()[reqwest::header::AUTHORIZATION].is_sensitive());
        assert_eq!(
            request.headers()[reqwest::header::REFERER],
            QUEST_HOME_REFERER
        );
        assert!(request.headers().contains_key("X-Super-Properties"));
        assert!(!format!("{request:?}").contains("synthetic-token"));
        let body: serde_json::Value =
            serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(body, serde_json::json!({ "timestamp": 43 }));
        assert!(video_progress_request("synthetic-token", "../123", 10.0).is_err());

        let rate_err = check_video_progress_error(
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            r#"{"retry_after": 4.2}"#,
        )
        .unwrap_err();
        assert!(rate_err.to_string().contains("5 seconds"));
        assert!(check_video_progress_error(reqwest::StatusCode::OK, "{}").is_ok());
    }

    #[test]
    fn video_and_activity_plans_require_enrollment_and_track_existing_progress() {
        let now = OffsetDateTime::parse("2026-11-28T12:00:00Z", &Rfc3339).unwrap();
        let mut video = sample();
        let tasks = &mut video.config.task_config_v2.as_mut().unwrap().tasks;
        tasks.clear();
        tasks.insert(
            "WATCH_VIDEO_ON_MOBILE".into(),
            Task {
                target: 60.0,
                ..Default::default()
            },
        );
        assert!(video.video_progress_plan(now).is_err());
        video.user_status = Some(UserStatus {
            enrolled_at: Some("date".into()),
            progress: BTreeMap::from([("WATCH_VIDEO_ON_MOBILE".into(), Progress { value: 15.0 })]),
            ..Default::default()
        });
        let plan = video.video_progress_plan(now).unwrap();
        assert_eq!(plan.task_key, "WATCH_VIDEO_ON_MOBILE");
        assert_eq!(plan.target_seconds, 60);
        assert_eq!(plan.current_seconds, 15.0);

        let mut activity = sample();
        let tasks = &mut activity.config.task_config_v2.as_mut().unwrap().tasks;
        tasks.clear();
        tasks.insert(
            "ACHIEVEMENT_IN_ACTIVITY".into(),
            Task {
                target: 3.0,
                ..Default::default()
            },
        );
        assert!(activity.activity_achievement_plan(now).is_err());
        activity.user_status = Some(UserStatus {
            enrolled_at: Some("date".into()),
            progress: BTreeMap::from([("ACHIEVEMENT_IN_ACTIVITY".into(), Progress { value: 1.0 })]),
            ..Default::default()
        });
        let act_plan = activity.activity_achievement_plan(now).unwrap();
        assert_eq!(act_plan.application_id, "456");
        assert_eq!(act_plan.completed_checkpoints, 1);
        assert_eq!(act_plan.total_checkpoints, 3);

        activity
            .user_status
            .as_mut()
            .unwrap()
            .progress
            .get_mut("ACHIEVEMENT_IN_ACTIVITY")
            .unwrap()
            .value = 3.0;
        assert!(activity.activity_achievement_plan(now).is_err());
    }
}
