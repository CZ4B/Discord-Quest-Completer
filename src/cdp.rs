use std::{
    collections::hash_map::RandomState,
    ffi::OsStr,
    hash::{BuildHasher, Hasher},
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;

pub const DEFAULT_CDP_PORT: u16 = 9223;
pub const CDP_PORT_CANDIDATES: [u16; 10] =
    [9223, 9224, 9225, 9226, 9227, 9228, 9229, 9230, 9231, 9232];
const MAX_HTTP_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_WS_MESSAGE_BYTES: usize = 1024 * 1024;
const WS_MAGIC_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

#[derive(Clone, Debug, Deserialize)]
pub struct CdpTarget {
    #[serde(default)]
    pub id: String,
    #[serde(default, rename = "type")]
    pub target_type: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default, rename = "webSocketDebuggerUrl")]
    pub web_socket_debugger_url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CdpStatus {
    pub available: bool,
    pub connected: bool,
    pub target_title: Option<String>,
    pub error: Option<String>,
}

pub fn error_is_target_invalidated(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|source| source.to_string().contains("cdp_target_invalidated"))
}

pub fn is_loopback_cdp_websocket(port: u16, ws_url: &str) -> bool {
    if port == 0 {
        return false;
    }
    reqwest::Url::parse(ws_url).ok().is_some_and(|url| {
        url.scheme() == "ws"
            && url.port_or_known_default() == Some(port)
            && matches!(
                url.host_str(),
                Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
            )
            && url.username().is_empty()
            && url.password().is_none()
    })
}

pub fn is_discord_target(target: &CdpTarget) -> bool {
    if target.target_type != "page" {
        return false;
    }
    reqwest::Url::parse(&target.url).ok().is_some_and(|url| {
        matches!(url.scheme(), "https" | "http")
            && url.host_str().is_some_and(|host| {
                ["discord.com", "discordapp.com"]
                    .iter()
                    .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
            })
    })
}

fn is_discord_auxiliary_window(target: &CdpTarget) -> bool {
    target.title.eq_ignore_ascii_case("discord overlay")
}

fn activity_target_host(target: &CdpTarget) -> Option<String> {
    reqwest::Url::parse(&target.url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
}

fn activity_target_application_id(target: &CdpTarget) -> Option<String> {
    let host = activity_target_host(target)?;
    host.strip_suffix(".discordsays.com")
        .filter(|prefix| !prefix.is_empty())
        .map(str::to_owned)
}

pub fn is_activity_target(target: &CdpTarget) -> bool {
    let is_activity_host = activity_target_host(target)
        .is_some_and(|host| host == "discordsays.com" || host.ends_with(".discordsays.com"));
    (target.target_type == "iframe" || target.target_type == "page")
        && is_activity_host
        && target.web_socket_debugger_url.is_some()
}

pub fn probe_cdp(port: u16) -> CdpStatus {
    match list_targets(port) {
        Ok(targets) => match select_primary_discord_target(port, &targets) {
            Some(target) => CdpStatus {
                available: true,
                connected: true,
                target_title: (!target.title.trim().is_empty())
                    .then(|| target.title.trim().to_owned()),
                error: None,
            },
            None => CdpStatus {
                available: true,
                connected: false,
                target_title: None,
                error: Some("Discord is still loading. Wait a moment and check again.".into()),
            },
        },
        Err(_) => CdpStatus {
            available: false,
            connected: false,
            target_title: None,
            error: Some("Discord isn't connected yet.".into()),
        },
    }
}

pub fn list_targets(port: u16) -> Result<Vec<CdpTarget>> {
    if port == 0 {
        bail!("CDP port must be greater than zero");
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_millis(800))
        .with_context(|| {
            format!(
                "CDP endpoint unreachable at 127.0.0.1:{port}. Start Discord with --remote-debugging-port={port}."
            )
        })?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let request =
        format!("GET /json HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .with_context(|| format!("Failed to query CDP endpoint at 127.0.0.1:{port}"))?;

    let response = read_http_response(&mut stream, deadline)?;
    parse_targets_http_response(&response)
}

fn read_http_response(stream: &mut TcpStream, deadline: Instant) -> Result<Vec<u8>> {
    let mut response = Vec::new();
    let mut buffer = [0_u8; 4096];
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        if remaining.is_zero() {
            break;
        }
        let _ = stream.set_read_timeout(Some(remaining.max(Duration::from_millis(1))));
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                if response.len().saturating_add(read) > MAX_HTTP_RESPONSE_BYTES {
                    bail!("CDP /json response exceeded 1 MiB");
                }
                response.extend_from_slice(&buffer[..read]);
                if http_response_complete(&response) {
                    break;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                break;
            }
            Err(error) => {
                if http_response_complete(&response) {
                    break;
                }
                return Err(error).context("CDP endpoint connection reset");
            }
        }
    }
    if response.is_empty() {
        bail!("CDP endpoint returned an empty /json response");
    }
    Ok(response)
}

fn http_content_length(head: &str) -> Option<usize> {
    head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse::<usize>().ok())
            .flatten()
    })
}

fn http_response_complete(response: &[u8]) -> bool {
    let Some(header_end) = response.windows(4).position(|window| window == b"\r\n\r\n") else {
        return false;
    };
    let Ok(head) = std::str::from_utf8(&response[..header_end]) else {
        return false;
    };
    http_content_length(head).is_some_and(|length| response.len() >= header_end + 4 + length)
}

fn parse_targets_http_response(response: &[u8]) -> Result<Vec<CdpTarget>> {
    let Some(header_end) = response.windows(4).position(|window| window == b"\r\n\r\n") else {
        bail!("Invalid CDP /json HTTP response");
    };
    let head = std::str::from_utf8(&response[..header_end])
        .context("Invalid UTF-8 in CDP /json headers")?;
    let body = &response[header_end + 4..];
    if let Some(content_length) = http_content_length(head)
        && body.len() < content_length
    {
        bail!("Incomplete CDP /json response");
    }
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .context("Missing HTTP status in CDP /json response")?;
    if !(200..=299).contains(&status) {
        bail!("CDP /json endpoint returned HTTP {status}");
    }
    let slice = match http_content_length(head) {
        Some(len) if len <= body.len() => &body[..len],
        _ => body,
    };
    serde_json::from_slice(slice).context("Invalid JSON from CDP /json endpoint")
}

fn select_primary_discord_target(port: u16, targets: &[CdpTarget]) -> Option<&CdpTarget> {
    let mut candidates: Vec<&CdpTarget> = targets
        .iter()
        .filter(|target| {
            is_discord_target(target)
                && target
                    .web_socket_debugger_url
                    .as_deref()
                    .is_some_and(|url| is_loopback_cdp_websocket(port, url))
        })
        .collect();
    candidates.sort_by_key(|target| (is_discord_auxiliary_window(target), target.id.as_str()));
    candidates.into_iter().next()
}

pub fn find_primary_discord_target(port: u16) -> Result<CdpTarget> {
    let targets = list_targets(port)?;
    select_primary_discord_target(port, &targets)
        .cloned()
        .context("No Discord page target found on CDP port. Make sure Discord is running with CDP enabled.")
}

pub fn find_activity_iframe_target_for_application(
    port: u16,
    application_id: Option<&str>,
) -> Result<CdpTarget> {
    find_activity_iframe_targets_for_application(port, application_id)?
        .into_iter()
        .next()
        .context("No activity iframe target found. Make sure the Activity is launched in Discord.")
}

pub fn find_activity_iframe_targets_for_application(
    port: u16,
    application_id: Option<&str>,
) -> Result<Vec<CdpTarget>> {
    let targets = list_targets(port)?;
    select_activity_iframe_targets(port, &targets, application_id)
}

#[cfg(test)]
fn select_activity_iframe_target(
    port: u16,
    targets: &[CdpTarget],
    application_id: Option<&str>,
) -> Result<CdpTarget> {
    select_activity_iframe_targets(port, targets, application_id)?
        .into_iter()
        .next()
        .context("No activity iframe target found. Make sure the Activity is launched in Discord.")
}

fn select_activity_iframe_targets(
    port: u16,
    targets: &[CdpTarget],
    application_id: Option<&str>,
) -> Result<Vec<CdpTarget>> {
    let activity_targets: Vec<CdpTarget> = targets
        .iter()
        .filter(|target| {
            is_activity_target(target)
                && target
                    .web_socket_debugger_url
                    .as_deref()
                    .is_some_and(|url| is_loopback_cdp_websocket(port, url))
        })
        .cloned()
        .collect();

    if activity_targets.is_empty() {
        bail!("No open Activity found in Discord. Click \"Launch Quest\" in Discord first.");
    }

    let requested_app_id = application_id
        .map(str::trim)
        .filter(|value| !value.is_empty());

    let mut ordered: Vec<CdpTarget> = if let Some(app_id) = requested_app_id {
        let matching: Vec<CdpTarget> = activity_targets
            .into_iter()
            .filter(|target| activity_target_application_id(target).as_deref() == Some(app_id))
            .collect();
        if matching.is_empty() {
            bail!(
                "The open Activity in Discord doesn't match this quest. Launch the matching Activity and try again."
            );
        }
        matching
    } else {
        activity_targets
    };

    ordered.sort_by_key(|target| if target.target_type == "iframe" { 0 } else { 1 });
    Ok(ordered)
}

pub fn guard_document(js_code: &str, generation: &str) -> String {
    format!(
        "(() => {{ if (String(performance.timeOrigin) !== {}) throw new Error('cdp_target_invalidated'); return ({}); }})()",
        serde_json::to_string(generation).expect("string generation"),
        js_code.trim().trim_end_matches(';')
    )
}

pub fn read_document_generation(port: u16, ws_url: &str, timeout: Duration) -> Result<String> {
    execute_js_on_target(
        port,
        ws_url,
        "String(performance.timeOrigin)",
        false,
        timeout,
    )
}

pub fn execute_js_on_target(
    port: u16,
    ws_url: &str,
    js_code: &str,
    await_promise: bool,
    timeout: Duration,
) -> Result<String> {
    let request = serde_json::json!({
        "id": 1,
        "method": "Runtime.evaluate",
        "params": {
            "expression": js_code,
            "returnByValue": true,
            "awaitPromise": await_promise
        }
    });
    let response = cdp_exchange(port, ws_url, &request, timeout)?;
    if let Some(error) = response.get("error") {
        let code = error.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
        let message = error
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("Unknown CDP error");
        bail!("CDP error (code {code}): {message}");
    }
    if let Some(exception) = response
        .get("result")
        .and_then(|result| result.get("exceptionDetails"))
    {
        let description = exception
            .pointer("/exception/description")
            .and_then(serde_json::Value::as_str)
            .or_else(|| exception.get("text").and_then(serde_json::Value::as_str))
            .unwrap_or("JavaScript exception");
        if description.contains("cdp_target_invalidated") {
            bail!("cdp_target_invalidated: target document changed");
        }
        bail!("CDP JavaScript error: {description}");
    }
    let value = response
        .pointer("/result/result/value")
        .context("CDP Runtime.evaluate returned no value")?;
    match value {
        serde_json::Value::String(text) => Ok(text.clone()),
        other => Ok(other.to_string()),
    }
}

pub fn navigate_discord_spa(port: u16, target_path: &str) -> Result<()> {
    let target = find_primary_discord_target(port)?;
    let ws_url = target
        .web_socket_debugger_url
        .as_deref()
        .context("Discord target has no WebSocket URL")?;
    let js = js_navigate_spa(target_path);
    let raw = execute_js_on_target(port, ws_url, &js, true, Duration::from_secs(15))?;
    let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
    if parsed.get("success").and_then(serde_json::Value::as_bool) != Some(true) {
        let error = parsed
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Unknown navigation error");
        bail!("Discord SPA navigation failed: {error}");
    }
    let _ = cdp_exchange(
        port,
        ws_url,
        &serde_json::json!({ "id": 1, "method": "Page.bringToFront", "params": {} }),
        Duration::from_secs(5),
    );
    Ok(())
}

pub fn js_dispatch_message_event(event_type: &str, payload_json: &str) -> String {
    let safe_type = serde_json::to_string(event_type).unwrap_or_else(|_| "\"\"".to_string());
    let safe_payload = if payload_json.is_empty() {
        "null".to_string()
    } else {
        payload_json.to_string()
    };

    format!(
        r#"JSON.stringify((function() {{ try {{ var payload = {safe_payload}; var evt = new MessageEvent("message", {{ data: {{ type: {safe_type}, payload: payload }}, origin: window.location.origin }}); window.dispatchEvent(evt); return {{ success: true, dispatched: {safe_type}, payload: payload }}; }} catch(e) {{ return {{ success: false, error: String(e) }}; }} }})())"#
    )
}

const JS_ACTIVITY_HELPERS: &str = r#"
    const DQH_SDK_WAIT_TIMEOUT_MS = 2000;
    const DQH_SDK_READY_TIMEOUT_MS = 5000;
    const DQH_COMMAND_TIMEOUT_MS = 5000;
    const DQH_QUEST_START_TIMER_TIMEOUT_MS = 10000;

    function withTimeout(promise, timeoutMs, label) {
        return new Promise((resolve, reject) => {
            const timer = setTimeout(() => {
                reject(new Error(label + " timed out after " + timeoutMs + "ms"));
            }, timeoutMs);
            Promise.resolve(promise).then(
                value => {
                    clearTimeout(timer);
                    resolve(value);
                },
                error => {
                    clearTimeout(timer);
                    reject(error);
                }
            );
        });
    }

    function sanitizeScalar(value) {
        return String(value).replace(/\b\d{17,19}\b/g, "[ID]");
    }

    function describeError(error) {
        if (error && typeof error === "object") {
            const details = {};
            for (const key of ["name", "message", "code", "type", "status", "statusCode", "reason"]) {
                if (error[key] !== undefined) {
                    details[key] = typeof error[key] === "string" ? sanitizeScalar(error[key]) : error[key];
                }
            }
            const keys = Object.keys(details);
            if (keys.length > 0) {
                return JSON.stringify(details);
            }
        }
        return sanitizeScalar(error);
    }

    function commandNames(sdk) {
        try {
            return Object.keys(sdk?.commands || {})
                .filter(key => typeof sdk.commands[key] === "function")
                .sort();
        } catch (_) {
            return [];
        }
    }

    function isKnownBenignQuestStartTimerError(value) {
        return !!value
            && typeof value === "object"
            && value.code === 4002
            && String(value.message || "").includes("Quest not found");
    }

    function isAuthOrScopeError(value) {
        return !!value
            && typeof value === "object"
            && (
                value.code === 4006
                || String(value.message || "")
                    .toLowerCase()
                    .includes("not authenticated or invalid scope")
            );
    }
"#;

pub fn js_init_activity_quest(quest_id: &str) -> String {
    let safe_quest_id = serde_json::to_string(quest_id).unwrap_or_else(|_| "\"\"".to_string());
    r#"
(async () => {
    const questId = __DQH_QUEST_ID__;
    const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
__DQH_ACTIVITY_HELPERS__

    async function waitForSdk() {
        const startedAt = Date.now();
        let lastState = "window.discordSDK missing";

        for (let attempt = 0; attempt < 3 && Date.now() - startedAt < DQH_SDK_WAIT_TIMEOUT_MS; attempt++) {
            const sdk = window.discordSDK;
            if (sdk && sdk.commands) {
                const commands = commandNames(sdk);
                if (typeof sdk.commands.questStartTimer === "function") {
                    return { sdk, commands, waitedMs: Date.now() - startedAt };
                }
                lastState = "questStartTimer missing; commands=[" + commands.join(", ") + "]";
            } else if (sdk) {
                lastState = "window.discordSDK present but commands missing";
            }
            if (attempt < 2) {
                const remainingMs = DQH_SDK_WAIT_TIMEOUT_MS - (Date.now() - startedAt);
                if (remainingMs <= 0) break;
                await sleep(Math.min(900, remainingMs));
            }
        }

        throw new Error("cdp_capability_missing: operation=activity, missing=discordSDK.commands.questStartTimer; " + lastState);
    }

    async function probeAuthAndQuestContext(sdk) {
        let setActivityOk = false;
        let setActivityError = null;
        if (typeof sdk.commands.setActivity === "function") {
            try {
                await withTimeout(sdk.commands.setActivity({
                    activity: {
                        state: "Playing",
                        details: "Completing Quest"
                    }
                }), DQH_COMMAND_TIMEOUT_MS, "setActivity");
                setActivityOk = true;
            } catch (e) {
                setActivityError = describeError(e);
            }
        }

        let questInfoBefore = null;
        let getQuestOk = false;
        let getQuestBeforeError = null;
        if (typeof sdk.commands.getQuest === "function") {
            try {
                questInfoBefore = await withTimeout(sdk.commands.getQuest(), DQH_COMMAND_TIMEOUT_MS, "getQuest before start");
                getQuestOk = true;
            } catch (e) {
                getQuestBeforeError = describeError(e);
            }
        }
        const questInfoBeforeMatches = String(questInfoBefore?.quest_id || "") === String(questId);

        let enrollmentStatusBefore = null;
        let enrollmentOk = false;
        let enrollmentStatusBeforeError = null;
        if (typeof sdk.commands.getQuestEnrollmentStatus === "function") {
            try {
                enrollmentStatusBefore = await withTimeout(
                    sdk.commands.getQuestEnrollmentStatus({ quest_id: questId }),
                    DQH_COMMAND_TIMEOUT_MS,
                    "getQuestEnrollmentStatus before start"
                );
                enrollmentOk = true;
            } catch (e) {
                enrollmentStatusBeforeError = describeError(e);
            }
        }
        const enrollmentStatusBeforeEnrolled =
            String(enrollmentStatusBefore?.quest_id || "") === String(questId)
            && enrollmentStatusBefore?.is_enrolled === true;

        return {
            sdkAuthenticated: setActivityOk || getQuestOk || enrollmentOk,
            hasCurrentQuestContext: questInfoBeforeMatches || enrollmentStatusBeforeEnrolled,
            setActivityError,
            getQuestBeforeError,
            enrollmentStatusBeforeError
        };
    }

    try {
        let sdkState;
        try {
            sdkState = await waitForSdk();
        } catch (e) {
            return JSON.stringify({ success: false, error: describeError(e) });
        }

        const sdk = sdkState.sdk;
        const commands = sdkState.commands;

        if (typeof sdk.ready === "function") {
            try {
                await withTimeout(sdk.ready(), DQH_SDK_READY_TIMEOUT_MS, "discordSDK.ready");
            } catch (e) {
                return JSON.stringify({
                    success: false,
                    error: "discordSDK.ready failed: " + describeError(e),
                    commands
                });
            }
        }

        const MAX_AUTH_ATTEMPTS = 4;
        for (let attempt = 0; attempt < MAX_AUTH_ATTEMPTS; attempt++) {
            const context = await probeAuthAndQuestContext(sdk);
            let startTimerResult = null;
            let startTimerErrObj = null;
            try {
                startTimerResult = await withTimeout(
                    sdk.commands.questStartTimer({ quest_id: questId }),
                    DQH_QUEST_START_TIMER_TIMEOUT_MS,
                    "questStartTimer"
                );
            } catch (e) {
                startTimerErrObj = e;
            }

            if (startTimerErrObj === null && !(startTimerResult && typeof startTimerResult === "object" && startTimerResult.success === false)) {
                return JSON.stringify({
                    success: true,
                    startTimerIgnored: false
                });
            }

            const errObj = startTimerErrObj !== null ? startTimerErrObj : startTimerResult;
            const errText = describeError(errObj);

            if (isKnownBenignQuestStartTimerError(errObj) && context.hasCurrentQuestContext) {
                return JSON.stringify({
                    success: true,
                    startTimerIgnored: true,
                    startTimerError: errText
                });
            }

            if (isAuthOrScopeError(errObj)) {
                if (context.sdkAuthenticated) {
                    return JSON.stringify({
                        success: true,
                        startTimerIgnored: true,
                        startTimerError: errText
                    });
                }
                if (attempt + 1 < MAX_AUTH_ATTEMPTS) {
                    await sleep(1500);
                    continue;
                }
                return JSON.stringify({
                    success: false,
                    authRequired: true,
                    error: "Please accept the permission prompt inside the Discord Activity and wait for it to finish loading, then click Start Quest again.",
                    rawError: errText,
                    setActivityError: context.setActivityError,
                    getQuestBeforeError: context.getQuestBeforeError,
                    enrollmentStatusBeforeError: context.enrollmentStatusBeforeError,
                    commands
                });
            }

            const prefix = startTimerErrObj !== null
                ? "questStartTimer failed: "
                : "questStartTimer returned failure: ";
            return JSON.stringify({
                success: false,
                error: prefix + errText,
                commands
            });
        }

        return JSON.stringify({
            success: false,
            error: "questStartTimer failed after retries",
            commands
        });
    } catch (e) {
        return JSON.stringify({ success: false, error: describeError(e) });
    }
})()
"#
    .replace("__DQH_QUEST_ID__", &safe_quest_id)
    .replace("__DQH_ACTIVITY_HELPERS__", JS_ACTIVITY_HELPERS)
}

pub fn js_check_activity_quest_status(quest_id: &str) -> String {
    let safe_quest_id = serde_json::to_string(quest_id).unwrap_or_else(|_| "\"\"".to_string());
    r#"
(async () => {
    const questId = __DQH_QUEST_ID__;
__DQH_ACTIVITY_HELPERS__

    try {
        const sdk = window.discordSDK;
        if (!sdk || !sdk.commands) {
            return JSON.stringify({ success: false, error: "Discord SDK not found" });
        }

        let quest = null;
        let questIdMatches = false;
        if (typeof sdk.commands.getQuest === "function") {
            try {
                quest = await withTimeout(sdk.commands.getQuest(), DQH_COMMAND_TIMEOUT_MS, "getQuest");
                questIdMatches = String(quest?.quest_id || "") === String(questId);
                if (questIdMatches) {
                    return JSON.stringify({
                        success: true,
                        completedAt: quest.completed_at,
                        completed: !!quest.completed_at,
                        questIdMatches
                    });
                }
            } catch (_) {}
        }

        if (typeof sdk.commands.getQuestEnrollmentStatus === "function") {
            const enrollmentStatus = await withTimeout(
                sdk.commands.getQuestEnrollmentStatus({ quest_id: questId }),
                DQH_COMMAND_TIMEOUT_MS,
                "getQuestEnrollmentStatus"
            );
            const enrollmentQuestIdMatches = String(enrollmentStatus?.quest_id || "") === String(questId);
            if (!enrollmentQuestIdMatches) {
                return JSON.stringify({
                    success: false,
                    error: "Activity quest enrollment verification mismatch",
                    completed: false
                });
            }
            return JSON.stringify({
                success: true,
                completed: false,
                cannotVerifyCompletion: true,
                enrolled: enrollmentStatus?.is_enrolled === true
            });
        }

        if (quest) {
            return JSON.stringify({
                success: true,
                completed: false,
                cannotVerifyCompletion: true
            });
        }

        return JSON.stringify({
            success: false,
            error: "No SDK command available to verify activity quest completion"
        });
    } catch (e) {
        return JSON.stringify({ success: false, error: describeError(e) });
    }
})()
"#
    .replace("__DQH_QUEST_ID__", &safe_quest_id)
    .replace("__DQH_ACTIVITY_HELPERS__", JS_ACTIVITY_HELPERS)
}

fn js_navigate_spa(target_path: &str) -> String {
    let safe_path = serde_json::to_string(target_path).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"
(async () => {{
    try {{
        const targetPath = {safe_path};
        const currentFull = () => window.location.pathname + window.location.search + window.location.hash;
        const currentBase = () => window.location.pathname + window.location.search;
        const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

        if (currentFull() === targetPath) {{
            return JSON.stringify({{ success: true, method: "already-there" }});
        }}

        const targetBase = targetPath.split('#')[0];
        const needsReroute = currentBase() === targetBase && targetPath.includes('#');

        let wpRequire = null;
        try {{
            if (typeof webpackChunkdiscord_app !== "undefined") {{
                wpRequire = webpackChunkdiscord_app.push([[Symbol()], {{}}, r => r]);
                webpackChunkdiscord_app.pop();
            }}
        }} catch (_) {{}}

        function findRouter() {{
            if (!wpRequire || !wpRequire.c) return null;
            const seen = new Set();
            const inspect = value => {{
                if (!value || (typeof value !== "object" && typeof value !== "function") || seen.has(value)) return null;
                seen.add(value);
                if (typeof value.transitionTo === "function" && (
                    typeof value.replaceWith === "function"
                    || typeof value.navigate === "function"
                    || typeof value.back === "function"
                )) return value;
                if (value.router && typeof value.router.transitionTo === "function") return value.router;
                return null;
            }};
            for (const m of Object.values(wpRequire.c)) {{
                try {{
                    const exp = m?.exports;
                    if (!exp) continue;
                    const direct = inspect(exp);
                    if (direct) return direct;
                    for (const key of Object.keys(exp)) {{
                        try {{
                            const result = inspect(exp[key]);
                            if (result) return result;
                        }} catch (_) {{}}
                    }}
                }} catch (_) {{}}
            }}
            return null;
        }}

        async function navigateWithRouter(router, path) {{
            const methods = ["transitionTo", "replaceWith", "navigate"];
            for (const method of methods) {{
                if (typeof router[method] === "function") {{
                    try {{
                        await Promise.resolve(router[method](path));
                        await sleep(500);
                        if (currentFull() === path) return true;
                    }} catch (_) {{}}
                }}
            }}
            return false;
        }}

        const router = findRouter();
        if (needsReroute && router) {{
            await navigateWithRouter(router, "/channels/@me");
            await sleep(300);
            if (await navigateWithRouter(router, targetPath)) {{
                return JSON.stringify({{ success: true, method: "router.reroute" }});
            }}
        }}
        if (router && await navigateWithRouter(router, targetPath)) {{
            return JSON.stringify({{ success: true, method: "router.direct" }});
        }}

        history.pushState(history.state, "", targetPath);
        window.dispatchEvent(new PopStateEvent("popstate", {{ state: history.state }}));
        window.dispatchEvent(new Event("locationchange"));
        document.dispatchEvent(new Event("locationchange"));
        await sleep(500);
        return JSON.stringify({{ success: true, method: "history.pushState" }});
    }} catch (e) {{
        return JSON.stringify({{ success: false, error: String(e) }});
    }}
}})()
"#
    )
}

fn cdp_exchange(
    port: u16,
    ws_url: &str,
    request: &serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value> {
    if !is_loopback_cdp_websocket(port, ws_url) {
        bail!("Refusing non-loopback CDP WebSocket URL");
    }
    let url = reqwest::Url::parse(ws_url).context("Invalid CDP WebSocket URL")?;
    let mut path = url.path().to_owned();
    if path.is_empty() {
        path.push('/');
    }
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }

    let deadline = Instant::now() + timeout;
    let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let mut stream = TcpStream::connect_timeout(&address, timeout.min(Duration::from_secs(3)))
        .map_err(|error| anyhow::anyhow!("cdp_target_invalidated: failed to connect ({error})"))?;
    let _ = stream.set_nodelay(true);

    let key = STANDARD.encode(random_bytes_16());
    let upgrade = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    apply_deadline(&stream, deadline)?;
    stream
        .write_all(upgrade.as_bytes())
        .map_err(ws_io_to_invalidated)?;

    let leftover = read_ws_handshake(&mut stream, &key, deadline)?;
    let mut reader = BufferedStream {
        stream: &mut stream,
        buffer: leftover,
        pos: 0,
    };

    let payload = serde_json::to_vec(request)?;
    apply_deadline(reader.stream, deadline)?;
    write_ws_frame(reader.stream, 0x1, &payload)?;

    let expected_id = request.get("id").cloned();
    let result = loop {
        match read_ws_message(&mut reader, deadline)? {
            WsMessage::Text(text) => {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&text)
                    && (expected_id.is_none() || json.get("id") == expected_id.as_ref())
                {
                    break Ok(json);
                }
            }
            WsMessage::Ping(ping_payload) => {
                apply_deadline(reader.stream, deadline)?;
                write_ws_frame(reader.stream, 0xA, &ping_payload)?;
            }
            WsMessage::Close => {
                break Err(anyhow::anyhow!(
                    "cdp_target_invalidated: target closed during evaluation"
                ));
            }
        }
    };

    let _ = write_ws_frame(reader.stream, 0x8, &[]);
    result
}

trait DeadlineIo: Read + Write {
    fn set_deadline(&mut self, deadline: Instant) -> Result<()>;
}

impl DeadlineIo for TcpStream {
    fn set_deadline(&mut self, deadline: Instant) -> Result<()> {
        apply_deadline(self, deadline)
    }
}

struct BufferedStream<'a, S: DeadlineIo> {
    stream: &'a mut S,
    buffer: Vec<u8>,
    pos: usize,
}

impl<S: DeadlineIo> BufferedStream<'_, S> {
    fn read_exact_with_deadline(&mut self, mut out: &mut [u8], deadline: Instant) -> Result<()> {
        while !out.is_empty() {
            if self.pos < self.buffer.len() {
                let take = (self.buffer.len() - self.pos).min(out.len());
                out[..take].copy_from_slice(&self.buffer[self.pos..self.pos + take]);
                self.pos += take;
                out = &mut out[take..];
                continue;
            }
            self.stream.set_deadline(deadline)?;
            match self.stream.read(out) {
                Ok(0) => bail!("cdp_target_invalidated: WebSocket stream ended"),
                Ok(n) => out = &mut out[n..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(ws_io_to_invalidated(error)),
            }
        }
        Ok(())
    }
}

fn apply_deadline(stream: &TcpStream, deadline: Instant) -> Result<()> {
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .context("CDP WebSocket request timed out")?;
    let _ = stream.set_read_timeout(Some(remaining));
    let _ = stream.set_write_timeout(Some(remaining));
    Ok(())
}

fn ws_io_to_invalidated(error: io::Error) -> anyhow::Error {
    if matches!(
        error.kind(),
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
    ) {
        anyhow::anyhow!("cdp_target_invalidated: WebSocket disconnected ({error})")
    } else {
        anyhow::anyhow!("CDP WebSocket I/O error: {error}")
    }
}

fn read_ws_handshake<S: DeadlineIo>(
    stream: &mut S,
    key: &str,
    deadline: Instant,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 1024];
    let header_end = loop {
        stream.set_deadline(deadline)?;
        let read = match stream.read(&mut chunk) {
            Ok(0) => bail!("cdp_target_invalidated: WebSocket closed during handshake"),
            Ok(n) => n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(ws_io_to_invalidated(error)),
        };
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(pos) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break pos;
        }
        if bytes.len() > 16 * 1024 {
            bail!("CDP WebSocket handshake response exceeded 16 KiB");
        }
    };

    let head = std::str::from_utf8(&bytes[..header_end])
        .context("Invalid UTF-8 in WebSocket handshake")?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .context("Missing HTTP status in WebSocket handshake")?;
    if status != 101 {
        bail!("cdp_target_invalidated: WebSocket upgrade rejected with HTTP {status}");
    }
    let expected_accept = ws_accept_key(key);
    let accept_ok = head.lines().skip(1).any(|line| {
        let Some((name, value)) = line.split_once(':') else {
            return false;
        };
        name.eq_ignore_ascii_case("sec-websocket-accept") && value.trim() == expected_accept
    });
    if !accept_ok {
        bail!("Invalid Sec-WebSocket-Accept header in CDP WebSocket handshake");
    }

    Ok(bytes[header_end + 4..].to_vec())
}

enum WsMessage {
    Text(String),
    Ping(Vec<u8>),
    Close,
}

fn read_ws_message<S: DeadlineIo>(
    reader: &mut BufferedStream<'_, S>,
    deadline: Instant,
) -> Result<WsMessage> {
    let mut message_bytes = Vec::new();
    let mut message_opcode: Option<u8> = None;

    loop {
        let mut header = [0_u8; 2];
        reader.read_exact_with_deadline(&mut header, deadline)?;
        let fin = (header[0] & 0x80) != 0;
        let opcode = header[0] & 0x0F;
        let masked = (header[1] & 0x80) != 0;
        let mut len = (header[1] & 0x7F) as u64;
        if len == 126 {
            let mut ext = [0_u8; 2];
            reader.read_exact_with_deadline(&mut ext, deadline)?;
            len = u16::from_be_bytes(ext) as u64;
        } else if len == 127 {
            let mut ext = [0_u8; 8];
            reader.read_exact_with_deadline(&mut ext, deadline)?;
            len = u64::from_be_bytes(ext);
        }
        if len > MAX_WS_MESSAGE_BYTES as u64
            || message_bytes.len().saturating_add(len as usize) > MAX_WS_MESSAGE_BYTES
        {
            bail!("CDP WebSocket message exceeded 1 MiB limit");
        }
        let mask_key = if masked {
            let mut mask = [0_u8; 4];
            reader.read_exact_with_deadline(&mut mask, deadline)?;
            Some(mask)
        } else {
            None
        };
        let mut payload = vec![0_u8; len as usize];
        if !payload.is_empty() {
            reader.read_exact_with_deadline(&mut payload, deadline)?;
        }
        if let Some(mask) = mask_key {
            for (index, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[index & 3];
            }
        }

        match opcode {
            0x8 => return Ok(WsMessage::Close),
            0x9 => return Ok(WsMessage::Ping(payload)),
            0xA => continue,
            0x1 | 0x2 => {
                message_opcode = Some(opcode);
                message_bytes.extend_from_slice(&payload);
                if fin {
                    if message_opcode == Some(0x1) {
                        let text = String::from_utf8(message_bytes)
                            .context("CDP WebSocket text frame was not valid UTF-8")?;
                        return Ok(WsMessage::Text(text));
                    }
                    message_bytes.clear();
                    message_opcode = None;
                }
            }
            0x0 => {
                message_bytes.extend_from_slice(&payload);
                if fin {
                    if message_opcode == Some(0x1) {
                        let text = String::from_utf8(message_bytes)
                            .context("CDP WebSocket fragmented frame was not valid UTF-8")?;
                        return Ok(WsMessage::Text(text));
                    }
                    message_bytes.clear();
                    message_opcode = None;
                }
            }
            _ => bail!("Unsupported CDP WebSocket opcode 0x{opcode:x}"),
        }
    }
}

fn write_ws_frame<W: Write>(stream: &mut W, opcode: u8, payload: &[u8]) -> Result<()> {
    let mut frame = Vec::with_capacity(14 + payload.len());
    frame.push(0x80 | (opcode & 0x0F));
    if payload.len() <= 125 {
        frame.push(0x80 | payload.len() as u8);
    } else if payload.len() <= u16::MAX as usize {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    let mask = random_bytes_4();
    frame.extend_from_slice(&mask);
    for (index, byte) in payload.iter().enumerate() {
        frame.push(byte ^ mask[index & 3]);
    }
    stream.write_all(&frame).map_err(ws_io_to_invalidated)?;
    Ok(())
}

fn random_u64() -> u64 {
    let mut hasher = RandomState::new().build_hasher();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    hasher.write_u128(nanos);
    hasher.finish()
}

fn random_bytes_16() -> [u8; 16] {
    let a = random_u64().to_le_bytes();
    let b = random_u64().to_le_bytes();
    let mut out = [0_u8; 16];
    out[..8].copy_from_slice(&a);
    out[8..].copy_from_slice(&b);
    out
}

fn random_bytes_4() -> [u8; 4] {
    let a = random_u64().to_le_bytes();
    [a[0], a[1], a[2], a[3]]
}

fn ws_accept_key(client_key: &str) -> String {
    let mut combined = String::with_capacity(client_key.len() + WS_MAGIC_GUID.len());
    combined.push_str(client_key);
    combined.push_str(WS_MAGIC_GUID);
    STANDARD.encode(sha1(combined.as_bytes()))
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x67452301;
    let mut h1: u32 = 0xEFCDAB89;
    let mut h2: u32 = 0x98BADCFE;
    let mut h3: u32 = 0x10325476;
    let mut h4: u32 = 0xC3D2E1F0;

    let bit_len = (data.len() as u64) * 8;
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0_u32; 80];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999_u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1_u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC_u32),
                _ => (b ^ c ^ d, 0xCA62C1D6_u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0_u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

const CDP_SHUTDOWN_GRACE: Duration = Duration::from_millis(2500);
const CDP_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
const CDP_READINESS_BASE_TIMEOUT: Duration = Duration::from_secs(20);
const CDP_POLL_INTERVAL: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscordChannel {
    Stable,
    Ptb,
    Canary,
}

impl DiscordChannel {
    pub const ALL: [Self; 3] = [Self::Stable, Self::Ptb, Self::Canary];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Ptb => "ptb",
            Self::Canary => "canary",
        }
    }

    pub fn from_str_lossy(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "stable" | "discord" => Some(Self::Stable),
            "ptb" | "discordptb" => Some(Self::Ptb),
            "canary" | "discordcanary" => Some(Self::Canary),
            _ => None,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Stable => "Discord",
            Self::Ptb => "Discord PTB",
            Self::Canary => "Discord Canary",
        }
    }

    pub fn folder_name(self) -> &'static str {
        match self {
            Self::Stable => "Discord",
            Self::Ptb => "DiscordPTB",
            Self::Canary => "DiscordCanary",
        }
    }

    pub fn executable_name(self) -> &'static str {
        match self {
            Self::Stable => "Discord.exe",
            Self::Ptb => "DiscordPTB.exe",
            Self::Canary => "DiscordCanary.exe",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscordInstall {
    pub channel: DiscordChannel,
    pub executable_path: PathBuf,
    pub working_dir: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CdpLaunchOutcome {
    AlreadyConnected {
        port: u16,
        status: CdpStatus,
    },
    Launched {
        port: u16,
        install: DiscordInstall,
        restarted: bool,
        status: CdpStatus,
    },
}

fn candidate_ports(preferred_port: Option<u16>) -> Vec<u16> {
    let mut ports = Vec::with_capacity(CDP_PORT_CANDIDATES.len() + 1);
    if let Some(port) = preferred_port.filter(|&port| port != 0) {
        ports.push(port);
    }
    for port in CDP_PORT_CANDIDATES {
        if !ports.contains(&port) {
            ports.push(port);
        }
    }
    ports
}

fn is_loopback_port_free(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)).is_ok()
}

fn select_available_port_with(
    preferred_port: Option<u16>,
    mut is_free: impl FnMut(u16) -> bool,
    mut allocate_ephemeral: impl FnMut() -> Result<u16>,
) -> Result<u16> {
    for port in candidate_ports(preferred_port) {
        if is_free(port) {
            return Ok(port);
        }
    }
    allocate_ephemeral()
}

pub fn pick_available_cdp_port(preferred_port: Option<u16>) -> Result<u16> {
    select_available_port_with(preferred_port, is_loopback_port_free, || {
        let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            .context("Could not allocate a free local port for Discord")?;
        Ok(listener
            .local_addr()
            .context("Could not read allocated local port")?
            .port())
    })
}

pub fn probe_cdp_auto(preferred_port: Option<u16>) -> (u16, CdpStatus) {
    let candidates = candidate_ports(preferred_port);
    let mut fallback_port = candidates[0];
    let mut fallback_status: Option<CdpStatus> = None;

    for port in candidates {
        if is_loopback_port_free(port) {
            continue;
        }
        let status = probe_cdp(port);
        if status.connected {
            return (port, status);
        }
        if status.available && fallback_status.is_none() {
            fallback_port = port;
            fallback_status = Some(status);
        }
    }

    (
        fallback_port,
        fallback_status.unwrap_or(CdpStatus {
            available: false,
            connected: false,
            target_title: None,
            error: Some("Discord isn't connected yet.".into()),
        }),
    )
}

pub fn build_cdp_launch_args(port: u16) -> Vec<String> {
    vec![format!("--remote-debugging-port={port}")]
}

pub fn discover_discord_installs() -> Vec<DiscordInstall> {
    let Some(local_appdata) = std::env::var_os("LOCALAPPDATA") else {
        return Vec::new();
    };
    discover_discord_installs_in(Path::new(&local_appdata))
}

pub fn discover_discord_installs_in(base: &Path) -> Vec<DiscordInstall> {
    let mut installs = Vec::new();
    for channel in DiscordChannel::ALL {
        let channel_path = base.join(channel.folder_name());
        if let Ok(Some(executable_path)) =
            find_channel_executable(&channel_path, channel.executable_name())
        {
            let working_dir = executable_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or(channel_path);
            installs.push(DiscordInstall {
                channel,
                executable_path,
                working_dir,
            });
        }
    }
    installs
}

fn find_channel_executable(channel_path: &Path, executable: &str) -> io::Result<Option<PathBuf>> {
    let entries = match std::fs::read_dir(channel_path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut app_dirs = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && entry
                .file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .starts_with("app-")
        {
            app_dirs.push(entry);
        }
    }
    app_dirs.sort_by(|left, right| {
        parse_app_version(&right.file_name())
            .cmp(&parse_app_version(&left.file_name()))
            .then_with(|| right.file_name().cmp(&left.file_name()))
    });

    for path in app_dirs
        .into_iter()
        .map(|entry| entry.path().join(executable))
        .chain(std::iter::once(channel_path.join(executable)))
    {
        match std::fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() => return Ok(Some(path)),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

fn parse_app_version(name: &OsStr) -> Vec<u32> {
    let name = name.to_string_lossy();
    name.get(..4)
        .filter(|prefix| prefix.eq_ignore_ascii_case("app-"))
        .map(|_| &name[4..])
        .unwrap_or_default()
        .split('.')
        .filter_map(|part| part.parse().ok())
        .collect()
}

pub fn select_preferred_install(
    installs: &[DiscordInstall],
    running_channels: &[DiscordChannel],
) -> Option<DiscordInstall> {
    for &channel in running_channels {
        if let Some(install) = installs.iter().find(|install| install.channel == channel) {
            return Some(install.clone());
        }
    }
    DiscordChannel::ALL
        .iter()
        .find_map(|&channel| installs.iter().find(|install| install.channel == channel))
        .cloned()
}

fn parse_running_discord_channels(tasklist_csv: &str) -> Vec<DiscordChannel> {
    let lower = tasklist_csv.to_ascii_lowercase();
    DiscordChannel::ALL
        .into_iter()
        .filter(|channel| {
            let quoted = format!("\"{}\"", channel.executable_name().to_ascii_lowercase());
            lower
                .lines()
                .any(|line| line.trim_start().starts_with(&quoted))
        })
        .collect()
}

#[cfg(windows)]
fn no_window_command(program: &str) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = Command::new(program);
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

#[cfg(windows)]
pub fn running_discord_channels() -> Result<Vec<DiscordChannel>> {
    let output = no_window_command("tasklist")
        .args(["/FO", "CSV", "/NH"])
        .output()
        .context("Failed to inspect running Discord processes via tasklist")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("tasklist failed: {}", stderr.trim());
    }
    Ok(parse_running_discord_channels(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

#[cfg(not(windows))]
pub fn running_discord_channels() -> Result<Vec<DiscordChannel>> {
    Ok(Vec::new())
}

pub fn is_any_discord_running() -> bool {
    running_discord_channels().is_ok_and(|channels| !channels.is_empty())
}

#[cfg(windows)]
fn terminate_discord_channel(channel: DiscordChannel) -> Result<()> {
    let exe = channel.executable_name();
    let _ = no_window_command("taskkill")
        .args(["/IM", exe, "/T"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let grace_deadline = Instant::now() + CDP_SHUTDOWN_GRACE;
    while Instant::now() < grace_deadline {
        if !running_discord_channels()?.contains(&channel) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(150));
    }

    let _ = no_window_command("taskkill")
        .args(["/IM", exe, "/F", "/T"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    let timeout_deadline = Instant::now() + CDP_SHUTDOWN_TIMEOUT;
    while Instant::now() < timeout_deadline {
        if !running_discord_channels()?.contains(&channel) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    bail!(
        "{} did not finish closing within {}s. Close Discord manually and try again.",
        channel.display_name(),
        CDP_SHUTDOWN_TIMEOUT.as_secs()
    );
}

#[cfg(not(windows))]
fn terminate_discord_channel(_channel: DiscordChannel) -> Result<()> {
    bail!("Automatic Discord CDP restart is only supported on Windows.")
}

fn spawn_discord_with_cdp(install: &DiscordInstall, port: u16) -> Result<u32> {
    let mut command = Command::new(&install.executable_path);
    command
        .current_dir(&install.working_dir)
        .args(build_cdp_launch_args(port))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = command.spawn().with_context(|| {
        format!(
            "Failed to launch {} at {}",
            install.channel.display_name(),
            install.executable_path.display()
        )
    })?;
    Ok(child.id())
}

fn wait_for_cdp_ready_with<F, S>(
    port: u16,
    base_timeout: Duration,
    poll_interval: Duration,
    mut probe: F,
    mut sleep: S,
) -> Result<CdpStatus>
where
    F: FnMut(u16) -> CdpStatus,
    S: FnMut(Duration),
{
    let started = Instant::now();
    let extended_timeout = base_timeout.saturating_add(base_timeout);
    let mut saw_cdp_server = false;
    loop {
        let status = probe(port);
        if status.connected {
            return Ok(status);
        }
        if status.available {
            saw_cdp_server = true;
        }
        let timeout = if saw_cdp_server {
            extended_timeout
        } else {
            base_timeout
        };
        if started.elapsed() >= timeout {
            bail!("Discord took too long to connect. Please try again.");
        }
        sleep(poll_interval);
    }
}

pub fn ensure_discord_cdp_auto(
    preferred_port: Option<u16>,
    restart_if_running: bool,
) -> Result<CdpLaunchOutcome> {
    let (active_port, current) = probe_cdp_auto(preferred_port);
    if current.connected {
        return Ok(CdpLaunchOutcome::AlreadyConnected {
            port: active_port,
            status: current,
        });
    }
    if !cfg!(windows) {
        bail!("Automatic Discord launch is only supported on Windows.");
    }

    let installs = discover_discord_installs();
    let running = running_discord_channels()?;
    let install = select_preferred_install(&installs, &running)
        .ok_or_else(|| anyhow::anyhow!("Couldn't find Discord installed on this PC."))?;

    let mut restarted = false;
    if running.contains(&install.channel) {
        if !restart_if_running {
            bail!(
                "{} is already open. Click Restart Discord to connect.",
                install.channel.display_name()
            );
        }
        terminate_discord_channel(install.channel)?;
        restarted = true;
    }

    let port = pick_available_cdp_port(preferred_port)?;
    spawn_discord_with_cdp(&install, port)?;
    let status = wait_for_cdp_ready_with(
        port,
        CDP_READINESS_BASE_TIMEOUT,
        CDP_POLL_INTERVAL,
        probe_cdp,
        std::thread::sleep,
    )?;

    Ok(CdpLaunchOutcome::Launched {
        port,
        install,
        restarted,
        status,
    })
}

pub fn close_browser_via_cdp(port: u16) -> bool {
    let Ok(target) = find_primary_discord_target(port) else {
        return false;
    };
    let Some(ws_url) = target.web_socket_debugger_url.as_deref() else {
        return false;
    };
    let request = serde_json::json!({
        "id": 1,
        "method": "Browser.close",
        "params": {}
    });
    match cdp_exchange(port, ws_url, &request, Duration::from_secs(2)) {
        Ok(reply) => reply.get("error").is_none(),
        Err(error) => {
            let text = format!("{error:#}");
            text.contains("closed")
                || text.contains("eof")
                || text.contains("EOF")
                || text.contains("reset")
                || text.contains("aborted")
                || text.contains("timed out")
        }
    }
}

pub fn select_install_for_restore(
    installs: &[DiscordInstall],
    running_channels: &[DiscordChannel],
    preferred_channel: Option<DiscordChannel>,
) -> Option<DiscordInstall> {
    if let Some(channel) = preferred_channel
        && let Some(install) = installs.iter().find(|install| install.channel == channel)
        && (running_channels.is_empty() || running_channels.contains(&channel))
    {
        return Some(install.clone());
    }
    select_preferred_install(installs, running_channels)
}

fn spawn_discord_normal(install: &DiscordInstall) -> Result<u32> {
    let mut command = Command::new(&install.executable_path);
    command
        .current_dir(&install.working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    let child = command.spawn().with_context(|| {
        format!(
            "Failed to launch {} in normal mode at {}",
            install.channel.display_name(),
            install.executable_path.display()
        )
    })?;
    Ok(child.id())
}

pub fn restore_discord_normal_mode(
    port: u16,
    preferred_channel: Option<DiscordChannel>,
) -> Result<Option<DiscordInstall>> {
    if !cfg!(windows) {
        return Ok(None);
    }
    let preferred = (port != 0).then_some(port);
    let (active_port, status) = probe_cdp_auto(preferred);
    if !status.connected {
        return Ok(None);
    }

    let installs = discover_discord_installs();
    let running = running_discord_channels()?;
    let Some(install) = select_install_for_restore(&installs, &running, preferred_channel) else {
        bail!("Couldn't find Discord installed on this PC.");
    };

    if close_browser_via_cdp(active_port) {
        let deadline = Instant::now() + CDP_SHUTDOWN_GRACE;
        while Instant::now() < deadline {
            let still_running = running_discord_channels()
                .map(|channels| channels.contains(&install.channel))
                .unwrap_or(false);
            if !still_running && !probe_cdp(active_port).available {
                break;
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }

    let still_running = running_discord_channels()
        .map(|channels| channels.contains(&install.channel))
        .unwrap_or(false);
    if still_running || probe_cdp(active_port).available {
        terminate_discord_channel(install.channel)?;
    }

    spawn_discord_normal(&install)?;
    Ok(Some(install))
}

pub fn build_restore_helper_args(
    port: u16,
    preferred_channel: Option<DiscordChannel>,
) -> Vec<String> {
    let mut args = vec!["--restore-discord-normal".to_owned(), port.to_string()];
    if let Some(channel) = preferred_channel {
        args.push("--channel".to_owned());
        args.push(channel.as_str().to_owned());
    }
    args
}

pub fn spawn_restore_discord_normal_helper(
    port: u16,
    preferred_channel: Option<DiscordChannel>,
) -> Result<()> {
    if port == 0 || !cfg!(windows) {
        return Ok(());
    }
    let exe = std::env::current_exe().context("Could not locate current executable")?;
    let mut command = Command::new(exe);
    command
        .args(build_restore_helper_args(port, preferred_channel))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    command
        .spawn()
        .context("Failed to start Discord normal-mode restore helper")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn rfc6455_websocket_accept_matches_standard_vector() {
        assert_eq!(
            ws_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn loopback_websocket_and_target_classification_reject_untrusted_hosts() {
        assert!(is_loopback_cdp_websocket(
            9223,
            "ws://127.0.0.1:9223/devtools/page/1"
        ));
        assert!(is_loopback_cdp_websocket(
            9223,
            "ws://localhost:9223/devtools/page/1"
        ));
        for bad in [
            "ws://example.com:9223/devtools/page/1",
            "ws://127.0.0.1:9999/devtools/page/1",
            "wss://127.0.0.1:9223/devtools/page/1",
            "ws://user:pass@127.0.0.1:9223/devtools/page/1",
        ] {
            assert!(!is_loopback_cdp_websocket(9223, bad), "should reject {bad}");
        }

        let activity = CdpTarget {
            id: "act1".into(),
            target_type: "iframe".into(),
            title: "Activity".into(),
            url: "https://1234567890.discordsays.com/index.html".into(),
            web_socket_debugger_url: Some("ws://127.0.0.1:9223/devtools/page/act1".into()),
        };
        assert!(is_activity_target(&activity));
        assert_eq!(
            activity_target_application_id(&activity).as_deref(),
            Some("1234567890")
        );

        let fake_activity = CdpTarget {
            url: "https://discordsays.com.evil.test/index.html".into(),
            ..activity.clone()
        };
        assert!(!is_activity_target(&fake_activity));
    }

    #[test]
    fn activity_scripts_match_reference_sdk_and_event_contracts() {
        let init = js_init_activity_quest("151912345678908740");
        assert!(init.contains("sdk.commands.questStartTimer({ quest_id: questId })"));
        assert!(init.contains("isKnownBenignQuestStartTimerError"));
        assert!(init.contains("isAuthOrScopeError"));
        assert!(init.contains("context.sdkAuthenticated"));
        assert!(init.contains("getQuestEnrollmentStatus"));

        let progress = js_dispatch_message_event("quest-progress", "1");
        assert!(progress.contains("new MessageEvent(\"message\""));
        assert!(progress.contains("\"quest-progress\""));

        let completed = js_dispatch_message_event(
            "quest-completed",
            r#"{"quest_id":"151912345678908740","completed":true}"#,
        );
        assert!(completed.contains("\"quest-completed\""));
        assert!(completed.contains("151912345678908740"));

        let status = js_check_activity_quest_status("151912345678908740");
        assert!(status.contains("sdk.commands.getQuest()"));
        assert!(status.contains("getQuestEnrollmentStatus"));
    }

    struct MemoryStream {
        read: Cursor<Vec<u8>>,
        written: Vec<u8>,
    }

    impl Read for MemoryStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.read.read(buf)
        }
    }

    impl Write for MemoryStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl DeadlineIo for MemoryStream {
        fn set_deadline(&mut self, _deadline: Instant) -> Result<()> {
            Ok(())
        }
    }

    fn server_ws_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::new();
        frame.push((if fin { 0x80 } else { 0x00 }) | (opcode & 0x0F));
        if payload.len() <= 125 {
            frame.push(payload.len() as u8);
        } else {
            frame.push(126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(payload);
        frame
    }

    #[test]
    fn cdp_http_parsing_activity_selection_and_rfc6455_framing_work_end_to_end() {
        let port = 9223;
        let body = serde_json::json!([
            {
                "id": "main",
                "type": "page",
                "title": "Discord",
                "url": "https://discord.com/channels/@me",
                "webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/devtools/page/main")
            },
            {
                "id": "act-page",
                "type": "page",
                "title": "Activity page",
                "url": "https://999888.discordsays.com/outer",
                "webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/devtools/page/act-page")
            },
            {
                "id": "act-iframe",
                "type": "iframe",
                "title": "Activity iframe",
                "url": "https://999888.discordsays.com/inner",
                "webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/devtools/page/act-iframe")
            }
        ])
        .to_string();
        let http_reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let targets = parse_targets_http_response(http_reply.as_bytes()).unwrap();
        let primary = select_primary_discord_target(port, &targets).unwrap();
        assert_eq!(primary.id, "main");
        let activity = select_activity_iframe_target(port, &targets, Some("999888")).unwrap();
        assert_eq!(activity.id, "act-iframe");
        assert!(select_activity_iframe_target(port, &targets, Some("111")).is_err());

        let key = "dGhlIHNhbXBsZSBub25jZQ==";
        let accept = ws_accept_key(key);
        let mut wire = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        )
        .into_bytes();
        wire.extend(server_ws_frame(true, 0x9, b"ping"));
        wire.extend(server_ws_frame(false, 0x1, b"{\"id\":1,"));
        wire.extend(server_ws_frame(
            true,
            0x0,
            b"\"result\":{\"value\":\"ok\"}}",
        ));
        wire.extend(server_ws_frame(true, 0x8, &[]));

        let mut stream = MemoryStream {
            read: Cursor::new(wire),
            written: Vec::new(),
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        let leftover = read_ws_handshake(&mut stream, key, deadline).unwrap();
        let mut reader = BufferedStream {
            stream: &mut stream,
            buffer: leftover,
            pos: 0,
        };
        assert!(matches!(
            read_ws_message(&mut reader, deadline).unwrap(),
            WsMessage::Ping(ref payload) if payload == b"ping"
        ));
        assert!(matches!(
            read_ws_message(&mut reader, deadline).unwrap(),
            WsMessage::Text(ref text) if text == r#"{"id":1,"result":{"value":"ok"}}"#
        ));
        assert!(matches!(
            read_ws_message(&mut reader, deadline).unwrap(),
            WsMessage::Close
        ));

        let mut out = Vec::new();
        write_ws_frame(&mut out, 0x1, b"hello").unwrap();
        assert_eq!(out[0], 0x81);
        assert_eq!(out[1], 0x80 | 5);
        let mask = &out[2..6];
        let unmasked: Vec<u8> = out[6..]
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ mask[i & 3])
            .collect();
        assert_eq!(unmasked, b"hello");
    }

    #[test]
    fn discord_discovery_picks_highest_version_and_prefers_running_channel() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();

        let old_stable = base.join("Discord/app-1.0.9999/Discord.exe");
        let new_stable = base.join("Discord/app-1.0.10000/Discord.exe");
        let ptb = base.join("DiscordPTB/App-1.0.200/DiscordPTB.exe");
        std::fs::create_dir_all(old_stable.parent().unwrap()).unwrap();
        std::fs::create_dir_all(new_stable.parent().unwrap()).unwrap();
        std::fs::create_dir_all(ptb.parent().unwrap()).unwrap();
        std::fs::write(&old_stable, []).unwrap();
        std::fs::write(&new_stable, []).unwrap();
        std::fs::write(&ptb, []).unwrap();

        let installs = discover_discord_installs_in(base);
        assert_eq!(installs.len(), 2);
        assert_eq!(installs[0].channel, DiscordChannel::Stable);
        assert_eq!(installs[0].executable_path, new_stable);
        assert_eq!(installs[1].channel, DiscordChannel::Ptb);
        assert_eq!(installs[1].executable_path, ptb);

        assert_eq!(
            select_preferred_install(&installs, &[]).unwrap().channel,
            DiscordChannel::Stable
        );
        assert_eq!(
            select_preferred_install(&installs, &[DiscordChannel::Ptb])
                .unwrap()
                .channel,
            DiscordChannel::Ptb
        );
        assert_eq!(
            build_cdp_launch_args(9223),
            vec!["--remote-debugging-port=9223".to_string()]
        );
    }

    #[test]
    fn tasklist_parsing_and_readiness_polling_handle_handoff() {
        let csv = concat!(
            "\"svchost.exe\",\"100\",\"Services\",\"0\",\"10,000 K\"\r\n",
            "\"DiscordPTB.exe\",\"4242\",\"Console\",\"1\",\"120,000 K\"\r\n",
            "\"NotDiscord.exe\",\"9999\",\"Console\",\"1\",\"5,000 K\"\r\n",
        );
        assert_eq!(
            parse_running_discord_channels(csv),
            vec![DiscordChannel::Ptb]
        );

        let mut step = 0usize;
        let status = wait_for_cdp_ready_with(
            9223,
            Duration::from_secs(1),
            Duration::from_millis(1),
            |_| {
                step += 1;
                match step {
                    1 => CdpStatus::default(),
                    2 => CdpStatus {
                        available: true,
                        connected: false,
                        target_title: None,
                        error: Some("loading".into()),
                    },
                    _ => CdpStatus {
                        available: true,
                        connected: true,
                        target_title: Some("Discord".into()),
                        error: None,
                    },
                }
            },
            |_| {},
        )
        .unwrap();
        assert!(status.connected);
        assert_eq!(status.target_title.as_deref(), Some("Discord"));
        assert_eq!(step, 3);
    }

    #[test]
    fn restore_helper_args_and_channel_selection_preserve_target_channel() {
        for channel in DiscordChannel::ALL {
            assert_eq!(
                DiscordChannel::from_str_lossy(channel.as_str()),
                Some(channel)
            );
        }
        assert_eq!(DiscordChannel::from_str_lossy("unknown"), None);
        assert_eq!(
            build_restore_helper_args(9223, None),
            vec!["--restore-discord-normal", "9223"]
        );
        assert_eq!(
            build_restore_helper_args(9223, Some(DiscordChannel::Canary)),
            vec!["--restore-discord-normal", "9223", "--channel", "canary"]
        );

        let stable = DiscordInstall {
            channel: DiscordChannel::Stable,
            executable_path: PathBuf::from(r"C:\Discord\Discord.exe"),
            working_dir: PathBuf::from(r"C:\Discord"),
        };
        let canary = DiscordInstall {
            channel: DiscordChannel::Canary,
            executable_path: PathBuf::from(r"C:\DiscordCanary\DiscordCanary.exe"),
            working_dir: PathBuf::from(r"C:\DiscordCanary"),
        };
        let installs = vec![stable, canary];

        assert_eq!(
            select_install_for_restore(
                &installs,
                &[DiscordChannel::Canary],
                Some(DiscordChannel::Canary),
            )
            .unwrap()
            .channel,
            DiscordChannel::Canary
        );
        assert_eq!(
            select_install_for_restore(
                &installs,
                &[DiscordChannel::Stable],
                Some(DiscordChannel::Canary),
            )
            .unwrap()
            .channel,
            DiscordChannel::Stable
        );
    }

    #[test]
    fn automatic_port_selection_skips_occupied_ports_and_falls_back_to_ephemeral() {
        assert_eq!(candidate_ports(Some(9225))[..4], [9225, 9223, 9224, 9226]);
        assert_eq!(candidate_ports(None), CDP_PORT_CANDIDATES);

        let chosen = select_available_port_with(
            Some(9223),
            |port| port != 9223 && port != 9224,
            || Ok(41234),
        )
        .unwrap();
        assert_eq!(chosen, 9225);

        let fallback = select_available_port_with(None, |_| false, || Ok(45678)).unwrap();
        assert_eq!(fallback, 45678);
    }
}
