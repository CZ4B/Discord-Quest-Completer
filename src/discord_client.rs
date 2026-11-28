//! Public stable-release metadata for quest catalog compatibility. No account
//! token or user session properties are accepted by this module.
use std::{
    io::Read,
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Serialize;

const APP_URL: &str = "https://discord.com/app";
const INSTALLER_METADATA_URL: &str = "https://discord.com/api/downloads/distributions/app/installers/latest?arch=x64&channel=stable&platform=win";
const REFRESH_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const RETRY_INTERVAL: Duration = Duration::from_secs(15 * 60);
const MAX_HTML_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Serialize)]
struct ClientProperties {
    os: &'static str,
    browser: &'static str,
    release_channel: &'static str,
    client_version: String,
    client_build_number: u32,
}

impl ClientProperties {
    fn stable(version: String, build: u32) -> Self {
        Self {
            os: "Windows",
            browser: "Discord Client",
            release_channel: "stable",
            client_version: version,
            client_build_number: build,
        }
    }

    fn encoded(&self) -> String {
        STANDARD.encode(serde_json::to_vec(self).expect("scalar client properties"))
    }
}

struct CachedProperties {
    header: String,
    checked_at: Instant,
    interval: Duration,
}

static CACHE: Mutex<Option<CachedProperties>> = Mutex::new(None);

pub(crate) fn quest_properties() -> String {
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cached_properties(&mut cache, latest_properties)
}

fn cached_properties(
    cache: &mut Option<CachedProperties>,
    refresh: impl FnOnce() -> Result<ClientProperties>,
) -> String {
    if let Some(cached) = cache.as_ref()
        && cached.checked_at.elapsed() < cached.interval
    {
        return cached.header.clone();
    }
    let (header, interval) = match refresh() {
        Ok(properties) => (properties.encoded(), REFRESH_INTERVAL),
        Err(_) => {
            let header = cache
                .as_ref()
                .map(|previous| previous.header.clone())
                .unwrap_or_else(|| ClientProperties::stable("1.0.9270".into(), 681709).encoded());
            (header, RETRY_INTERVAL)
        }
    };
    *cache = Some(CachedProperties {
        header: header.clone(),
        checked_at: Instant::now(),
        interval,
    });
    header
}

fn html_property(html: &str, key: &str) -> Option<serde_json::Value> {
    let marker = format!("\"{key}\"");
    let (_, remaining) = html.split_once(&marker)?;
    let remaining = remaining.trim_start().strip_prefix(':')?.trim_start();
    serde_json::Deserializer::from_str(remaining)
        .into_iter()
        .next()?
        .ok()
}

fn parse_build(html: &str) -> Result<u32> {
    if html_property(html, "RELEASE_CHANNEL")
        .and_then(|v| v.as_str().map(str::to_owned))
        .as_deref()
        != Some("stable")
    {
        bail!("Discord metadata is not from the stable release channel");
    }
    let build = match html_property(html, "BUILD_NUMBER") {
        Some(serde_json::Value::String(value)) => value.parse::<u32>().ok(),
        Some(serde_json::Value::Number(value)) => {
            value.as_u64().and_then(|v| u32::try_from(v).ok())
        }
        _ => None,
    }
    .filter(|build| *build > 0)
    .context("Discord stable build number is missing or invalid")?;
    Ok(build)
}

fn parse_desktop_version(location: &str) -> Result<String> {
    let url = reqwest::Url::parse(location)?;
    if url.scheme() != "https"
        || url.host_str() != Some("stable.dl2.discordapp.net")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!("Unexpected Discord stable installer location");
    }
    let version = url
        .path()
        .strip_prefix("/distro/app/stable/win/x64/")
        .and_then(|path| path.strip_suffix("/DiscordSetup.exe"))
        .context("Discord Windows x64 version is missing")?;
    let parsed = semver::Version::parse(version)?;
    if !parsed.pre.is_empty() || !parsed.build.is_empty() || parsed.major == 0 {
        bail!("Invalid Discord stable desktop version");
    }
    Ok(parsed.to_string())
}

fn latest_properties() -> Result<ClientProperties> {
    let client = reqwest::blocking::Client::builder()
        .user_agent(format!("DiscordQuestCompleter/{}", crate::VERSION))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(5))
        .build()?;
    let installer = client.get(INSTALLER_METADATA_URL).send()?;
    if !matches!(installer.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
        bail!("Discord did not return a stable installer redirect");
    }
    let version = parse_desktop_version(
        installer
            .headers()
            .get(reqwest::header::LOCATION)
            .context("Missing installer redirect")?
            .to_str()?,
    )?;
    let response = client.get(APP_URL).send()?.error_for_status()?;
    let mut html = String::new();
    response
        .take(MAX_HTML_BYTES + 1)
        .read_to_string(&mut html)?;
    if html.len() as u64 > MAX_HTML_BYTES {
        bail!("Discord app metadata exceeds 2 MiB");
    }
    Ok(ClientProperties::stable(version, parse_build(&html)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_limits_checks_and_keeps_complete_last_good_values_on_failure() {
        let mut cache = None;
        let fallback = cached_properties(&mut cache, || bail!("offline"));
        assert_eq!(cache.as_ref().unwrap().interval, RETRY_INTERVAL);
        assert_eq!(
            cached_properties(&mut cache, || panic!("must use cached value")),
            fallback
        );
        cache.as_mut().unwrap().interval = Duration::ZERO;
        let first = cached_properties(&mut cache, || {
            Ok(ClientProperties::stable("1.0.9271".into(), 700001))
        });
        assert_ne!(first, fallback);
        assert_eq!(cache.as_ref().unwrap().interval, REFRESH_INTERVAL);
        assert_eq!(
            cached_properties(&mut cache, || panic!("must use cached value")),
            first
        );
        cache.as_mut().unwrap().interval = Duration::ZERO;
        assert_eq!(
            cached_properties(&mut cache, || bail!("metadata unavailable")),
            first
        );
        assert_eq!(cache.as_ref().unwrap().interval, RETRY_INTERVAL);
        cache.as_mut().unwrap().interval = Duration::ZERO;
        let next = cached_properties(&mut cache, || {
            Ok(ClientProperties::stable("1.0.9272".into(), 700002))
        });
        assert_ne!(first, next);
    }

    #[test]
    #[ignore = "reads official public Discord metadata; requires network"]
    fn live_stable_metadata() {
        let properties = latest_properties().unwrap();
        println!(
            "Discord stable: {}, build {}",
            properties.client_version, properties.client_build_number
        );
        assert!(properties.client_build_number > 0);
    }

    #[test]
    fn reads_stable_metadata_without_executing_scripts() {
        assert_eq!(parse_build(r#"<script>window.GLOBAL_ENV={"BUILD_NUMBER":"681709","RELEASE_CHANNEL":"stable"};</script>"#).unwrap(), 681709);
        assert_eq!(
            parse_build(r#"{"BUILD_NUMBER": 700001, "RELEASE_CHANNEL": "stable"}"#).unwrap(),
            700001
        );
        for invalid in [
            r#"{"BUILD_NUMBER":"oops","RELEASE_CHANNEL":"stable"}"#,
            r#"{"BUILD_NUMBER":0,"RELEASE_CHANNEL":"stable"}"#,
            r#"{"BUILD_NUMBER":681709,"RELEASE_CHANNEL":"canary"}"#,
            "missing metadata",
        ] {
            assert!(parse_build(invalid).is_err());
        }
    }

    #[test]
    fn desktop_metadata_requires_official_stable_x64_installer() {
        let root = "https://stable.dl2.discordapp.net/distro/app/stable/win/x64/";
        assert_eq!(
            parse_desktop_version(&format!("{root}1.0.9270/DiscordSetup.exe")).unwrap(),
            "1.0.9270"
        );
        for invalid in [
            format!("{root}1.0.9270-beta/DiscordSetup.exe"),
            format!("{root}0.0.311/DiscordSetup.exe"),
            format!("{root}1.0.9270/Other.exe"),
            "https://example.com/distro/app/stable/win/x64/1.0.9270/DiscordSetup.exe".into(),
            "https://stable.dl2.discordapp.net/distro/app/stable/win/x86/1.0.9059/DiscordSetup.exe"
                .into(),
        ] {
            assert!(parse_desktop_version(&invalid).is_err());
        }
    }

    #[test]
    fn encoded_properties_contain_only_release_compatibility_fields() {
        let header = ClientProperties::stable("1.0.9271".into(), 700001).encoded();
        let json: serde_json::Value =
            serde_json::from_slice(&STANDARD.decode(header).unwrap()).unwrap();
        assert_eq!(json.as_object().unwrap().len(), 5);
        assert_eq!(json["client_version"], "1.0.9271");
        assert_eq!(json["client_build_number"], 700001);
        assert!(json.get("client_heartbeat_session_id").is_none());
    }
}
