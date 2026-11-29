use std::{
    collections::hash_map::RandomState,
    hash::{BuildHasher, Hasher},
    sync::{Arc, Condvar, Mutex, mpsc::Sender},
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use zeroize::Zeroizing;

use crate::{cdp, quests, scheduler::format_duration};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoSettings {
    pub speed_multiplier: f64,
    pub heartbeat_interval_secs: u64,
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self {
            speed_multiplier: 1.0,
            heartbeat_interval_secs: 15,
        }
    }
}

impl VideoSettings {
    pub fn normalized(self) -> Self {
        let speed = if self.speed_multiplier.is_finite() {
            self.speed_multiplier.clamp(0.1, 2.0)
        } else {
            1.0
        };
        let interval = self.heartbeat_interval_secs.clamp(10, 30);
        Self {
            speed_multiplier: (speed * 10.0).round() / 10.0,
            heartbeat_interval_secs: interval,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActivitySettings {
    pub cdp_port: u16,
    pub checkpoint_min_secs: u32,
    pub checkpoint_max_secs: u32,
}

impl Default for ActivitySettings {
    fn default() -> Self {
        Self {
            cdp_port: cdp::DEFAULT_CDP_PORT,
            checkpoint_min_secs: 180,
            checkpoint_max_secs: 300,
        }
    }
}

impl ActivitySettings {
    pub fn normalized(self) -> Self {
        let port = if self.cdp_port == 0 {
            cdp::DEFAULT_CDP_PORT
        } else {
            self.cdp_port
        };
        let min = self.checkpoint_min_secs.clamp(30, 600);
        let max = self.checkpoint_max_secs.clamp(60, 900).max(min);
        Self {
            cdp_port: port,
            checkpoint_min_secs: min,
            checkpoint_max_secs: max,
        }
    }

    pub fn generate_checkpoint_times(self, count: u32) -> Vec<u32> {
        let s = self.normalized();
        let span = u64::from(s.checkpoint_max_secs.saturating_sub(s.checkpoint_min_secs)) + 1;
        (0..count)
            .map(|i| {
                let r = random_u64(i as u64);
                s.checkpoint_min_secs + (r % span) as u32
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveQuestKind {
    Video,
    Activity,
}

#[derive(Clone, Debug)]
pub enum RunnerEvent {
    Progress {
        quest_id: String,
        account_generation: u64,
        progress: f32,
        detail: String,
    },
    Completed {
        quest_id: String,
        account_generation: u64,
    },
    Stopped {
        quest_id: String,
        account_generation: u64,
    },
    Failed {
        quest_id: String,
        account_generation: u64,
        error: String,
    },
}

pub struct VideoJob {
    pub quest_id: String,
    pub quest_name: String,
    pub account_generation: u64,
    pub token: Zeroizing<String>,
    pub target_seconds: u32,
    pub initial_seconds: f64,
    pub settings: VideoSettings,
}

pub struct ActivityJob {
    pub quest_id: String,
    pub quest_name: String,
    pub application_id: String,
    pub account_generation: u64,
    pub token: Zeroizing<String>,
    pub completed_checkpoints: u32,
    pub total_checkpoints: u32,
    pub settings: ActivitySettings,
}

#[derive(Default)]
struct CancelState {
    cancelled: bool,
    save_progress: bool,
}

#[derive(Clone, Default)]
pub struct CancelHandle {
    inner: Arc<(Mutex<CancelState>, Condvar)>,
}

impl CancelHandle {
    pub fn cancel(&self, save_progress: bool) {
        let (lock, condvar) = &*self.inner;
        let mut state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.cancelled = true;
        if save_progress {
            state.save_progress = true;
        }
        condvar.notify_all();
    }

    fn status(&self) -> (bool, bool) {
        let (lock, _) = &*self.inner;
        let state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        (state.cancelled, state.save_progress)
    }

    fn wait_timeout(&self, duration: Duration) -> (bool, bool) {
        let (lock, condvar) = &*self.inner;
        let state = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.cancelled {
            return (true, state.save_progress);
        }
        let (state, _) = condvar
            .wait_timeout_while(state, duration, |s| !s.cancelled)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (state.cancelled, state.save_progress)
    }
}

pub struct RunningQuestHandle {
    pub quest_id: String,
    pub quest_name: String,
    pub kind: ActiveQuestKind,
    pub account_generation: u64,
    cancel: CancelHandle,
    join: Option<JoinHandle<()>>,
}

impl RunningQuestHandle {
    pub fn stop(&mut self, save_progress: bool) {
        self.cancel.cancel(save_progress);
    }

    pub fn is_finished(&self) -> bool {
        self.join.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for RunningQuestHandle {
    fn drop(&mut self) {
        self.cancel.cancel(false);
    }
}

pub fn spawn_video_quest(
    job: VideoJob,
    tx: Sender<RunnerEvent>,
    on_notify: impl Fn() + Send + Sync + 'static,
) -> RunningQuestHandle {
    let cancel = CancelHandle::default();
    let cancel_worker = cancel.clone();
    let quest_id = job.quest_id.clone();
    let quest_name = job.quest_name.clone();
    let account_generation = job.account_generation;

    let join = std::thread::spawn(move || {
        let emit = |event: RunnerEvent| {
            let _ = tx.send(event);
            on_notify();
        };
        let result = run_video_quest_with(
            &job,
            &cancel_worker,
            &emit,
            |timestamp| quests::update_video_progress(&job.token, &job.quest_id, timestamp),
            Duration::from_secs(1),
        );
        if let Err(error) = result {
            emit(RunnerEvent::Failed {
                quest_id: job.quest_id,
                account_generation: job.account_generation,
                error: format!("{error:#}"),
            });
        }
    });

    RunningQuestHandle {
        quest_id,
        quest_name,
        kind: ActiveQuestKind::Video,
        account_generation,
        cancel,
        join: Some(join),
    }
}

pub fn spawn_activity_quest(
    job: ActivityJob,
    tx: Sender<RunnerEvent>,
    on_notify: impl Fn() + Send + Sync + 'static,
) -> RunningQuestHandle {
    let cancel = CancelHandle::default();
    let cancel_worker = cancel.clone();
    let quest_id = job.quest_id.clone();
    let quest_name = job.quest_name.clone();
    let account_generation = job.account_generation;

    let join = std::thread::spawn(move || {
        let emit = |event: RunnerEvent| {
            let _ = tx.send(event);
            on_notify();
        };
        let result = run_activity_quest(&job, &cancel_worker, &emit);
        if let Err(error) = result {
            emit(RunnerEvent::Failed {
                quest_id: job.quest_id,
                account_generation: job.account_generation,
                error: format!("{error:#}"),
            });
        }
    });

    RunningQuestHandle {
        quest_id,
        quest_name,
        kind: ActiveQuestKind::Activity,
        account_generation,
        cancel,
        join: Some(join),
    }
}

fn run_video_quest_with(
    job: &VideoJob,
    cancel: &CancelHandle,
    emit: &impl Fn(RunnerEvent),
    mut submit: impl FnMut(f64) -> Result<bool>,
    tick_duration: Duration,
) -> Result<()> {
    let settings = job.settings.normalized();
    if job.target_seconds == 0 {
        bail!("Video quest target duration must be greater than zero");
    }
    let speed = settings.speed_multiplier;
    let interval = settings.heartbeat_interval_secs;
    let target = f64::from(job.target_seconds);
    let initial_seconds = job.initial_seconds.clamp(0.0, target);
    let mut current_seconds = initial_seconds;

    emit(RunnerEvent::Progress {
        quest_id: job.quest_id.clone(),
        account_generation: job.account_generation,
        progress: (current_seconds / target).clamp(0.0, 1.0) as f32,
        detail: video_detail(current_seconds, job.target_seconds, speed),
    });

    loop {
        let (cancelled, save) = cancel.status();
        if cancelled {
            if save && current_seconds > initial_seconds + 0.5 {
                let _ = submit(current_seconds);
            }
            emit(RunnerEvent::Stopped {
                quest_id: job.quest_id.clone(),
                account_generation: job.account_generation,
            });
            return Ok(());
        }

        let remaining_sim_seconds = (target - current_seconds).max(0.0);
        if remaining_sim_seconds <= 0.0 {
            let _ = submit(target)?;
            emit(RunnerEvent::Progress {
                quest_id: job.quest_id.clone(),
                account_generation: job.account_generation,
                progress: 1.0,
                detail: video_detail(target, job.target_seconds, speed),
            });
            emit(RunnerEvent::Completed {
                quest_id: job.quest_id.clone(),
                account_generation: job.account_generation,
            });
            return Ok(());
        }

        let real_seconds_to_finish = remaining_sim_seconds / speed;
        let wait_secs = (real_seconds_to_finish.ceil() as u64).min(interval).max(1);
        let wait_started = Instant::now();

        for step in 0..wait_secs {
            let (cancelled, save) = cancel.wait_timeout(tick_duration);
            if cancelled {
                if save {
                    let elapsed = wait_started.elapsed().as_secs_f64();
                    let partial = (current_seconds + speed * elapsed).min(target);
                    if partial > initial_seconds + 0.5 {
                        let _ = submit(partial);
                    }
                }
                emit(RunnerEvent::Stopped {
                    quest_id: job.quest_id.clone(),
                    account_generation: job.account_generation,
                });
                return Ok(());
            }
            let preview = (current_seconds + speed * (step + 1) as f64).min(target);
            emit(RunnerEvent::Progress {
                quest_id: job.quest_id.clone(),
                account_generation: job.account_generation,
                progress: (preview / target).clamp(0.0, 0.995) as f32,
                detail: video_detail(preview, job.target_seconds, speed),
            });
        }

        current_seconds = (current_seconds + speed * wait_secs as f64).min(target);
        let timestamp_with_jitter = current_seconds + random_jitter_half_sec();
        let completed = submit(timestamp_with_jitter)?;
        let progress = (current_seconds / target).clamp(0.0, 1.0) as f32;
        emit(RunnerEvent::Progress {
            quest_id: job.quest_id.clone(),
            account_generation: job.account_generation,
            progress,
            detail: video_detail(current_seconds, job.target_seconds, speed),
        });

        if completed || current_seconds >= target {
            if !completed {
                let _ = submit(target);
            }
            emit(RunnerEvent::Progress {
                quest_id: job.quest_id.clone(),
                account_generation: job.account_generation,
                progress: 1.0,
                detail: video_detail(target, job.target_seconds, speed),
            });
            emit(RunnerEvent::Completed {
                quest_id: job.quest_id.clone(),
                account_generation: job.account_generation,
            });
            return Ok(());
        }
    }
}

fn video_detail(current_seconds: f64, target_seconds: u32, speed: f64) -> String {
    let current = format_duration(Duration::from_secs(current_seconds.round() as u64));
    let total = format_duration(Duration::from_secs(u64::from(target_seconds)));
    format!("Watching video · {current} / {total} ({speed:.1}x)")
}

fn run_activity_quest(
    job: &ActivityJob,
    cancel: &CancelHandle,
    emit: &impl Fn(RunnerEvent),
) -> Result<()> {
    let settings = job.settings.normalized();
    let remaining_checkpoints = job
        .total_checkpoints
        .saturating_sub(job.completed_checkpoints);
    if remaining_checkpoints == 0 || job.total_checkpoints == 0 {
        bail!("Activity quest already has all checkpoints submitted");
    }
    let checkpoint_times = settings.generate_checkpoint_times(remaining_checkpoints);
    run_activity_quest_with(
        job,
        &checkpoint_times,
        cancel,
        emit,
        Duration::from_secs(1),
        || {
            let list = quests::fetch(&job.token)?;
            Ok(list
                .quests
                .iter()
                .find(|q| q.id == job.quest_id)
                .and_then(|q| q.user_status.as_ref())
                .is_some_and(|u| u.completed_at.is_some() || u.claimed_at.is_some()))
        },
    )
}

fn run_activity_quest_with(
    job: &ActivityJob,
    checkpoint_times: &[u32],
    cancel: &CancelHandle,
    emit: &impl Fn(RunnerEvent),
    tick_duration: Duration,
    check_server_completed: impl FnMut() -> Result<bool>,
) -> Result<()> {
    let port = job.settings.normalized().cdp_port;
    let app_filter = (!job.application_id.trim().is_empty()).then_some(job.application_id.trim());
    let candidates = cdp::find_activity_iframe_targets_for_application(port, app_filter).context(
        "Couldn't find an open Activity in Discord. Launch the Activity first, then try again.",
    )?;

    let init_js = cdp::js_init_activity_quest(&job.quest_id);
    let mut selected: Option<(String, String)> = None;
    let mut last_error: Option<anyhow::Error> = None;

    for target in candidates {
        let Some(ws_url) = target.web_socket_debugger_url else {
            continue;
        };
        if !cdp::is_loopback_cdp_websocket(port, &ws_url) {
            continue;
        }
        let generation = match cdp::read_document_generation(port, &ws_url, Duration::from_secs(5))
        {
            Ok(value) => value,
            Err(error) => {
                last_error = Some(error.context("Couldn't connect to the Activity in Discord"));
                continue;
            }
        };
        let guarded = cdp::guard_document(&init_js, &generation);
        match cdp::execute_js_on_target(port, &ws_url, &guarded, true, Duration::from_secs(25))
            .context("Couldn't start the Activity quest")
            .and_then(|raw| parse_activity_init_response(&raw))
        {
            Ok(()) => {
                selected = Some((ws_url, generation));
                break;
            }
            Err(error) => {
                last_error = Some(error);
            }
        }
    }

    let (ws_url, generation) = match selected {
        Some(pair) => pair,
        None => {
            return Err(last_error.unwrap_or_else(|| {
                anyhow::anyhow!("Couldn't connect to the open Activity in Discord.")
            }));
        }
    };

    run_activity_quest_loop_after_init(
        job,
        checkpoint_times,
        &generation,
        cancel,
        emit,
        tick_duration,
        |script, await_promise, timeout| {
            let guarded = cdp::guard_document(script, &generation);
            cdp::execute_js_on_target(port, &ws_url, &guarded, await_promise, timeout)
        },
        || cdp::read_document_generation(port, &ws_url, Duration::from_secs(3)),
        check_server_completed,
    )
}

fn parse_activity_init_response(init_raw: &str) -> Result<()> {
    let init_parsed: serde_json::Value = serde_json::from_str(init_raw).unwrap_or_default();
    if init_parsed.get("success") != Some(&serde_json::json!(true)) {
        let error = init_parsed
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or(
                "Couldn't start the Activity quest. Make sure it finished loading in Discord.",
            );
        bail!("{error}");
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn run_activity_quest_loop(
    job: &ActivityJob,
    checkpoint_times: &[u32],
    generation: &str,
    cancel: &CancelHandle,
    emit: &impl Fn(RunnerEvent),
    tick_duration: Duration,
    mut eval_guarded: impl FnMut(&str, bool, Duration) -> Result<String>,
    read_generation: impl FnMut() -> Result<String>,
    check_server_completed: impl FnMut() -> Result<bool>,
) -> Result<()> {
    let init_js = cdp::js_init_activity_quest(&job.quest_id);
    let init_raw = eval_guarded(&init_js, true, Duration::from_secs(25))
        .context("Failed to initialize Activity quest via CDP")?;
    parse_activity_init_response(&init_raw)?;

    run_activity_quest_loop_after_init(
        job,
        checkpoint_times,
        generation,
        cancel,
        emit,
        tick_duration,
        eval_guarded,
        read_generation,
        check_server_completed,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_activity_quest_loop_after_init(
    job: &ActivityJob,
    checkpoint_times: &[u32],
    generation: &str,
    cancel: &CancelHandle,
    emit: &impl Fn(RunnerEvent),
    tick_duration: Duration,
    mut eval_guarded: impl FnMut(&str, bool, Duration) -> Result<String>,
    mut read_generation: impl FnMut() -> Result<String>,
    mut check_server_completed: impl FnMut() -> Result<bool>,
) -> Result<()> {
    let total_checkpoints = job.total_checkpoints;
    let completed_checkpoints = job.completed_checkpoints;

    if checkpoint_times.is_empty() || total_checkpoints == 0 {
        bail!("Activity quest requires at least one checkpoint interval");
    }

    let initial_pct =
        ((completed_checkpoints as f32) / (total_checkpoints as f32)).clamp(0.0, 0.99);
    emit(RunnerEvent::Progress {
        quest_id: job.quest_id.clone(),
        account_generation: job.account_generation,
        progress: initial_pct,
        detail: format!(
            "Connected to Activity · {completed_checkpoints}/{total_checkpoints} steps done"
        ),
    });

    for (index, &checkpoint_secs) in checkpoint_times.iter().enumerate() {
        let checkpoint_num = completed_checkpoints + index as u32 + 1;
        let is_last = checkpoint_num >= total_checkpoints;
        let total_wait = u64::from(checkpoint_secs.max(1));

        for elapsed in 0..total_wait {
            let remaining = total_wait - elapsed;
            emit(RunnerEvent::Progress {
                quest_id: job.quest_id.clone(),
                account_generation: job.account_generation,
                progress: ((completed_checkpoints as f32
                    + index as f32
                    + (elapsed as f32 / total_wait as f32))
                    / total_checkpoints as f32)
                    .clamp(initial_pct, 0.99),
                detail: format!(
                    "Activity step {checkpoint_num}/{total_checkpoints} · {}",
                    format_duration(Duration::from_secs(remaining))
                ),
            });

            let (cancelled, _) = cancel.wait_timeout(tick_duration);
            if cancelled {
                emit(RunnerEvent::Stopped {
                    quest_id: job.quest_id.clone(),
                    account_generation: job.account_generation,
                });
                return Ok(());
            }

            if elapsed > 0 && elapsed % 5 == 0 {
                match read_generation() {
                    Ok(current) if current == generation => {}
                    _ => bail!(
                        "The Activity in Discord was closed or reloaded. Open it again and retry."
                    ),
                }
            }
        }

        let progress_pct =
            ((checkpoint_num as f32) / (total_checkpoints as f32)).clamp(initial_pct, 0.99);
        emit(RunnerEvent::Progress {
            quest_id: job.quest_id.clone(),
            account_generation: job.account_generation,
            progress: progress_pct,
            detail: format!("Updating progress ({checkpoint_num}/{total_checkpoints})..."),
        });

        let dispatch_js = if is_last {
            let completed_payload = serde_json::json!({
                "quest_id": job.quest_id.as_str(),
                "completed": true
            })
            .to_string();
            cdp::js_dispatch_message_event("quest-completed", &completed_payload)
        } else {
            cdp::js_dispatch_message_event("quest-progress", &checkpoint_num.to_string())
        };

        if let Err(error) = eval_guarded(&dispatch_js, false, Duration::from_secs(10))
            && cdp::error_is_target_invalidated(&error)
        {
            bail!(
                "The Activity in Discord was closed or reloaded while updating progress ({checkpoint_num}/{total_checkpoints})."
            );
        }
    }

    emit(RunnerEvent::Progress {
        quest_id: job.quest_id.clone(),
        account_generation: job.account_generation,
        progress: 0.99,
        detail: "Checking completion with Discord...".into(),
    });

    let mut verified_completed = false;
    let verify_js = cdp::js_check_activity_quest_status(&job.quest_id);
    if let Ok(result) = eval_guarded(&verify_js, true, Duration::from_secs(15)) {
        let parsed: serde_json::Value = serde_json::from_str(&result).unwrap_or_default();
        if parsed
            .get("completed")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            verified_completed = true;
        }
    }

    if !verified_completed {
        for attempt in 1..=6 {
            if let Ok(true) = check_server_completed() {
                verified_completed = true;
                break;
            }
            if attempt < 6 {
                let (cancelled, _) = cancel.wait_timeout(tick_duration * 2);
                if cancelled {
                    emit(RunnerEvent::Stopped {
                        quest_id: job.quest_id.clone(),
                        account_generation: job.account_generation,
                    });
                    return Ok(());
                }
            }
        }
    }

    if verified_completed {
        emit(RunnerEvent::Progress {
            quest_id: job.quest_id.clone(),
            account_generation: job.account_generation,
            progress: 1.0,
            detail: "Activity quest completed!".into(),
        });
        emit(RunnerEvent::Completed {
            quest_id: job.quest_id.clone(),
            account_generation: job.account_generation,
        });
        Ok(())
    } else {
        bail!(
            "Activity quest finished locally, but Discord has not confirmed completion yet. Refresh quests or check Discord."
        )
    }
}

fn random_u64(salt: u64) -> u64 {
    let mut hasher = RandomState::new().build_hasher();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    hasher.write_u128(nanos);
    hasher.write_u64(salt);
    hasher.finish()
}

fn random_jitter_half_sec() -> f64 {
    ((random_u64(0x5A17) % 500) as f64) / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_clamp_to_reference_bounds() {
        let video = VideoSettings {
            speed_multiplier: 5.0,
            heartbeat_interval_secs: 2,
        }
        .normalized();
        assert_eq!(video.speed_multiplier, 2.0);
        assert_eq!(video.heartbeat_interval_secs, 10);

        let activity = ActivitySettings {
            cdp_port: 0,
            checkpoint_min_secs: 500,
            checkpoint_max_secs: 100,
        }
        .normalized();
        assert_eq!(activity.cdp_port, cdp::DEFAULT_CDP_PORT);
        assert_eq!(activity.checkpoint_min_secs, 500);
        assert_eq!(activity.checkpoint_max_secs, 500);

        let times = ActivitySettings {
            cdp_port: 9223,
            checkpoint_min_secs: 180,
            checkpoint_max_secs: 300,
        }
        .generate_checkpoint_times(3);
        assert_eq!(times.len(), 3);
        assert!(times.iter().all(|&t| (180..=300).contains(&t)));
    }

    #[test]
    fn video_runner_advances_in_intervals_and_completes_on_server_confirmation() {
        let job = VideoJob {
            quest_id: "123".into(),
            quest_name: "Demo Video".into(),
            account_generation: 2,
            token: Zeroizing::new("synthetic-token".into()),
            target_seconds: 25,
            initial_seconds: 5.0,
            settings: VideoSettings {
                speed_multiplier: 1.0,
                heartbeat_interval_secs: 10,
            },
        };
        let cancel = CancelHandle::default();
        let events = Mutex::new(Vec::new());
        let submitted = Mutex::new(Vec::new());
        run_video_quest_with(
            &job,
            &cancel,
            &|event| events.lock().unwrap().push(event),
            |ts| {
                let rounded = quests::normalize_video_timestamp(ts);
                submitted.lock().unwrap().push(rounded);
                Ok(rounded >= 25)
            },
            Duration::from_millis(1),
        )
        .unwrap();

        let submitted = submitted.into_inner().unwrap();
        assert_eq!(submitted, vec![15, 25]);
        let events = events.into_inner().unwrap();
        assert!(matches!(
            events.last(),
            Some(RunnerEvent::Completed { quest_id, account_generation: 2 }) if quest_id == "123"
        ));
    }

    #[test]
    fn video_runner_force_saves_on_user_stop_but_not_on_logout_cancel() {
        for save_progress in [true, false] {
            let job = VideoJob {
                quest_id: "123".into(),
                quest_name: "Demo Video".into(),
                account_generation: 1,
                token: Zeroizing::new("synthetic-token".into()),
                target_seconds: 60,
                initial_seconds: 0.0,
                settings: VideoSettings {
                    speed_multiplier: 1.0,
                    heartbeat_interval_secs: 10,
                },
            };
            let cancel = CancelHandle::default();
            let cancel_trigger = cancel.clone();
            let submitted = Mutex::new(Vec::new());
            let events = Mutex::new(Vec::new());
            let ticks = std::sync::atomic::AtomicU32::new(0);
            run_video_quest_with(
                &job,
                &cancel,
                &|event| {
                    if matches!(event, RunnerEvent::Progress { .. })
                        && ticks.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1 == 3
                    {
                        cancel_trigger.cancel(save_progress);
                    }
                    events.lock().unwrap().push(event);
                },
                |ts| {
                    submitted.lock().unwrap().push(ts);
                    Ok(false)
                },
                Duration::from_millis(1),
            )
            .unwrap();
            let events = events.into_inner().unwrap();
            assert!(matches!(events.last(), Some(RunnerEvent::Stopped { .. })));
            if !save_progress {
                assert!(submitted.into_inner().unwrap().is_empty());
            }
        }
    }

    #[test]
    fn activity_runner_initializes_dispatches_checkpoints_and_verifies_completion() {
        for verify_via_iframe in [true, false] {
            let job = ActivityJob {
                quest_id: "9001".into(),
                quest_name: "Activity Demo".into(),
                application_id: "777".into(),
                account_generation: 3,
                token: Zeroizing::new("synthetic-token".into()),
                completed_checkpoints: 1,
                total_checkpoints: 3,
                settings: ActivitySettings::default(),
            };
            let cancel = CancelHandle::default();
            let events = Mutex::new(Vec::new());
            let seen = Mutex::new(Vec::<String>::new());
            let mut api_polls = 0u32;

            run_activity_quest_loop(
                &job,
                &[1, 1],
                "12345",
                &cancel,
                &|event| events.lock().unwrap().push(event),
                Duration::from_millis(1),
                |expr, _, _| {
                    if expr.contains("questStartTimer") {
                        seen.lock().unwrap().push("init".into());
                        Ok(r#"{"success":true}"#.into())
                    } else if expr.contains("\"quest-progress\"") {
                        assert!(expr.contains("payload = 2"));
                        seen.lock().unwrap().push("quest-progress".into());
                        Ok(r#"{"success":true}"#.into())
                    } else if expr.contains("\"quest-completed\"") {
                        assert!(expr.contains("9001"));
                        seen.lock().unwrap().push("quest-completed".into());
                        Ok(r#"{"success":true}"#.into())
                    } else if expr.contains("sdk.commands.getQuest()") {
                        seen.lock().unwrap().push("verify".into());
                        if verify_via_iframe {
                            Ok(r#"{"success":true,"completed":true,"completedAt":"2026-11-29T00:00:00Z"}"#.into())
                        } else {
                            Ok(r#"{"success":true,"completed":false,"cannotVerifyCompletion":true}"#.into())
                        }
                    } else {
                        panic!("unexpected expression: {expr}");
                    }
                },
                || Ok("12345".into()),
                || {
                    api_polls += 1;
                    Ok(api_polls >= 2)
                },
            )
            .unwrap();

            assert_eq!(
                *seen.lock().unwrap(),
                vec!["init", "quest-progress", "quest-completed", "verify"]
            );
            assert_eq!(api_polls, if verify_via_iframe { 0 } else { 2 });
            let events = events.into_inner().unwrap();
            assert!(matches!(
                events.last(),
                Some(RunnerEvent::Completed { quest_id, account_generation: 3 }) if quest_id == "9001"
            ));
        }
    }
}
