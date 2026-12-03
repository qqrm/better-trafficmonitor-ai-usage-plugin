use crate::UsageCoreMetric;
use crate::history::{Sample, unix_now};
#[cfg(windows)]
use crate::history::{metric_if_recent, normalized_metric};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use std::{env, fs};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

const KIMI_FIVE_HOUR_WINDOW: Duration = Duration::from_secs(5 * 60 * 60);
const KIMI_WEEKLY_WINDOW: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const KIMI_FIVE_HOUR_FRESH_MAX_AGE: Duration = Duration::from_secs(30 * 60);
const KIMI_WEEKLY_FRESH_MAX_AGE: Duration = Duration::from_secs(6 * 60 * 60);
const KIMI_MAX_PERSISTED_HISTORY_POINTS: usize = 1024;
const POLL_INTERVAL: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(300);
const MAX_AUTH_BYTES: u64 = 64 * 1024;
const MAX_CONFIG_BYTES: u64 = 256 * 1024;
const MAX_RESPONSE_BYTES: u64 = 256 * 1024;
const DEFAULT_BASE_URL: &str = "https://api.kimi.com/coding/v1";
const DEFAULT_OAUTH_HOST: &str = "https://auth.kimi.com";

#[derive(Default)]
pub(crate) struct KimiUsage {
    pub(crate) five_hour: UsageCoreMetric,
    pub(crate) seven_day: UsageCoreMetric,
}

#[derive(Clone, Copy)]
struct KimiLimit {
    used: f64,
    reset_at: i64,
}

#[derive(Clone, Copy)]
struct KimiQuota {
    five_hour: Option<KimiLimit>,
    seven_day: Option<KimiLimit>,
}

fn read_bounded(mut reader: impl Read, limit: u64) -> Option<String> {
    let mut text = String::new();
    reader
        .by_ref()
        .take(limit + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= limit).then_some(text)
}

fn parse_access_token(text: &str, now: i64) -> Option<String> {
    let root = serde_json::from_str::<Value>(text).ok()?;
    let token = root.get("access_token")?.as_str()?.trim();
    let expires_at = root.get("expires_at")?.as_i64()?;
    if token.is_empty() || token.contains(['\r', '\n']) || expires_at <= now {
        return None;
    }
    Some(token.to_owned())
}

fn parse_ratio(value: &Value) -> Option<f64> {
    let ratio = match value {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => text.parse::<f64>().ok()?,
        _ => return None,
    };
    if !ratio.is_finite() || !(0.0..=1.0).contains(&ratio) {
        return None;
    }
    Some(ratio * 100.0)
}

fn parse_limit(value: Option<&Value>) -> Option<KimiLimit> {
    let value = value?;
    let used = parse_ratio(value.get("used_ratio")?)?;
    let reset_at = match value.get("reset_time").and_then(Value::as_str) {
        Some(reset_time) if !reset_time.is_empty() => OffsetDateTime::parse(reset_time, &Rfc3339)
            .ok()?
            .unix_timestamp(),
        _ => 0,
    };
    Some(KimiLimit { used, reset_at })
}

fn parse_kimi_quota(data: &str) -> Option<KimiQuota> {
    let root = serde_json::from_str::<Value>(data).ok()?;
    let usages = root.get("usages")?;
    let quota = KimiQuota {
        five_hour: parse_limit(usages.get("limit_5h")),
        seven_day: parse_limit(usages.get("limit_7d")),
    };
    if quota.five_hour.is_none() && quota.seven_day.is_none() {
        return None;
    }
    Some(quota)
}

fn kimi_home() -> Option<PathBuf> {
    env::var_os("KIMI_CODE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".kimi-code")))
}

#[derive(Default)]
struct ProviderSettings {
    base_url: Option<String>,
    oauth_host: Option<String>,
    credential_key: Option<String>,
}

fn parse_provider_settings(data: &str) -> Option<ProviderSettings> {
    let root = data.parse::<toml::Value>().ok()?;
    let provider = root.get("providers")?.get("managed:kimi-code")?;
    Some(ProviderSettings {
        base_url: provider
            .get("base_url")
            .and_then(toml::Value::as_str)
            .map(str::to_owned),
        oauth_host: provider
            .get("oauth")
            .and_then(|oauth| oauth.get("oauth_host"))
            .and_then(toml::Value::as_str)
            .map(str::to_owned),
        credential_key: provider
            .get("oauth")
            .and_then(|oauth| oauth.get("key"))
            .and_then(toml::Value::as_str)
            .map(str::to_owned),
    })
}

fn normalized_host(value: &str) -> &str {
    value.trim().trim_end_matches('/')
}

fn derived_credential_key(base_url: &str, oauth_host: &str) -> Option<String> {
    let base_url = normalized_host(base_url);
    let oauth_host = normalized_host(oauth_host);
    if base_url == DEFAULT_BASE_URL && oauth_host == DEFAULT_OAUTH_HOST {
        return Some("kimi-code".to_owned());
    }
    let input = format!(
        "{{\"oauthHost\":{},\"baseUrl\":{}}}",
        serde_json::to_string(oauth_host).ok()?,
        serde_json::to_string(base_url).ok()?
    );
    let hash = Sha256::digest(input.as_bytes());
    Some(format!(
        "kimi-code-env-{}",
        hash[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ))
}

fn normalize_credential_key(value: &str) -> Option<String> {
    let key = value.strip_prefix("oauth/").unwrap_or(value);
    if key.is_empty()
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return None;
    }
    Some(key.to_owned())
}

fn resolve_provider_settings(
    configured: ProviderSettings,
    env_base_url: Option<String>,
    env_oauth_host: Option<String>,
) -> Option<(String, String)> {
    let environment_override = env_base_url.is_some() || env_oauth_host.is_some();
    let base_url = env_base_url
        .or(configured.base_url)
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_owned());
    let base_url = normalized_host(&base_url).to_owned();
    let credential_key = if environment_override {
        derived_credential_key(
            &base_url,
            env_oauth_host.as_deref().unwrap_or(DEFAULT_OAUTH_HOST),
        )?
    } else if let Some(key) = configured.credential_key {
        normalize_credential_key(&key)?
    } else {
        derived_credential_key(
            &base_url,
            configured
                .oauth_host
                .as_deref()
                .unwrap_or(DEFAULT_OAUTH_HOST),
        )?
    };
    Some((base_url, credential_key))
}

fn usage_url_from_base(base_url: &str) -> Option<String> {
    let base_url = normalized_host(base_url);
    if !base_url.starts_with("https://") || base_url.contains(['\r', '\n']) {
        return None;
    }
    Some(format!("{base_url}/usages"))
}

fn kimi_runtime_settings() -> Option<(String, PathBuf)> {
    let home = kimi_home()?;
    let configured = File::open(home.join("config.toml"))
        .ok()
        .and_then(|file| read_bounded(file, MAX_CONFIG_BYTES))
        .and_then(|text| parse_provider_settings(&text))
        .unwrap_or_default();
    let (base_url, credential_key) = resolve_provider_settings(
        configured,
        env::var("KIMI_CODE_BASE_URL").ok(),
        env::var("KIMI_CODE_OAUTH_HOST")
            .ok()
            .or_else(|| env::var("KIMI_OAUTH_HOST").ok()),
    )?;
    let url = usage_url_from_base(&base_url)?;
    let auth_path = home
        .join("credentials")
        .join(format!("{credential_key}.json"));
    Some((url, auth_path))
}

fn new_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(4))
        .timeout_connect(Duration::from_secs(2))
        .redirects(0)
        .user_agent("better-trafficmonitor-ai-usage")
        .build()
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PollError {
    Auth,
    Http(u16),
    Transport,
    Payload,
}

fn fetch_quota(agent: &ureq::Agent, url: &str, token: &str) -> Result<KimiQuota, PollError> {
    let response = agent
        .get(url)
        .set("Authorization", &format!("Bearer {token}"))
        .set("Accept", "application/json")
        .call()
        .map_err(|error| match error {
            ureq::Error::Status(status, _) => PollError::Http(status),
            ureq::Error::Transport(_) => PollError::Transport,
        })?;
    if response.status() != 200 {
        return Err(PollError::Http(response.status()));
    }
    let body =
        read_bounded(response.into_reader(), MAX_RESPONSE_BYTES).ok_or(PollError::Payload)?;
    parse_kimi_quota(&body).ok_or(PollError::Payload)
}

#[derive(Default)]
struct PollState {
    next_poll: Option<Instant>,
    failures: u32,
}

impl PollState {
    fn due(&self, now: Instant) -> bool {
        self.next_poll.is_none_or(|next| now >= next)
    }

    fn record(&mut self, result: Result<(), PollError>, now: Instant) {
        let delay = match result {
            Ok(()) => {
                self.failures = 0;
                POLL_INTERVAL
            }
            Err(error) => {
                self.failures = self.failures.saturating_add(1);
                if matches!(error, PollError::Http(401 | 403 | 429)) {
                    MAX_BACKOFF
                } else {
                    Duration::from_secs(
                        (60 * (1_u64 << self.failures.min(3))).min(MAX_BACKOFF.as_secs()),
                    )
                }
            }
        };
        self.next_poll = Some(now + delay);
    }
}

#[cfg(windows)]
fn read_access_token(path: &Path, now: i64) -> Option<String> {
    File::open(path)
        .ok()
        .and_then(|file| read_bounded(file, MAX_AUTH_BYTES))
        .and_then(|text| parse_access_token(&text, now))
}

#[cfg(windows)]
fn fetch_kimi_live_quota(now: i64) -> Option<KimiQuota> {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    static STATE: OnceLock<Mutex<PollState>> = OnceLock::new();
    let mut state = STATE
        .get_or_init(|| Mutex::new(PollState::default()))
        .lock()
        .ok()?;
    if !state.due(Instant::now()) {
        return None;
    }
    let result = match kimi_runtime_settings() {
        Some((url, path)) => match read_access_token(&path, now) {
            Some(token) => fetch_quota(AGENT.get_or_init(new_agent), &url, &token),
            None => Err(PollError::Auth),
        },
        None => Err(PollError::Auth),
    };
    let quota = result.as_ref().ok().copied();
    state.record(result.map(|_| ()), Instant::now());
    quota
}

fn parse_persisted_samples(value: Option<&Value>) -> Vec<Sample> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|sample| {
            Some(Sample {
                timestamp: sample.get("timestamp")?.as_i64()?,
                used: sample.get("used")?.as_f64()?,
                reset_at: sample.get("reset_at").and_then(Value::as_i64).unwrap_or(0),
            })
        })
        .collect()
}

fn parse_persisted_history(data: &str) -> (Vec<Sample>, Vec<Sample>) {
    let Ok(root) = serde_json::from_str::<Value>(data) else {
        return (Vec::new(), Vec::new());
    };
    (
        parse_persisted_samples(root.get("five_hour")),
        parse_persisted_samples(root.get("seven_day")),
    )
}

fn persisted_samples_json(samples: &[Sample]) -> Value {
    Value::Array(
        samples
            .iter()
            .map(|sample| {
                serde_json::json!({
                    "timestamp": sample.timestamp,
                    "used": sample.used,
                    "reset_at": sample.reset_at,
                })
            })
            .collect(),
    )
}

fn persisted_history_json(five_hour: &[Sample], seven_day: &[Sample]) -> String {
    serde_json::json!({
        "version": 1,
        "five_hour": persisted_samples_json(five_hour),
        "seven_day": persisted_samples_json(seven_day),
    })
    .to_string()
}

fn merge_samples(
    persisted: Vec<Sample>,
    computed: Vec<Sample>,
    window: Duration,
    max_points: usize,
) -> Vec<Sample> {
    let Some(newest) = computed.last().map(|sample| sample.timestamp) else {
        return Vec::new();
    };
    let oldest = newest.saturating_sub(window.as_secs() as i64);
    let mut merged: std::collections::BTreeMap<i64, Sample> = persisted
        .into_iter()
        .filter(|sample| sample.timestamp > oldest && sample.timestamp <= newest)
        .map(|sample| (sample.timestamp, sample))
        .collect();
    for sample in computed {
        merged.insert(sample.timestamp, sample);
    }
    let mut samples: Vec<Sample> = merged.into_values().collect();
    if samples.len() > max_points {
        let last_index = samples.len() - 1;
        samples = (0..max_points)
            .map(|index| samples[index * last_index / (max_points - 1)])
            .collect();
    }
    samples
}

#[cfg(windows)]
fn persisted_history_path() -> Option<PathBuf> {
    Some(
        PathBuf::from(env::var_os("LOCALAPPDATA")?)
            .join("BetterTrafficMonitorAiUsage")
            .join("kimi-history.json"),
    )
}

#[cfg(windows)]
fn load_persisted_history() -> (Vec<Sample>, Vec<Sample>) {
    persisted_history_path()
        .and_then(|path| fs::read_to_string(path).ok())
        .map(|data| parse_persisted_history(&data))
        .unwrap_or_default()
}

#[cfg(windows)]
fn save_persisted_history(five_hour: &[Sample], seven_day: &[Sample]) {
    let Some(path) = persisted_history_path() else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let temporary = path.with_extension("json.tmp");
    if fs::write(&temporary, persisted_history_json(five_hour, seven_day)).is_err() {
        return;
    }
    if fs::rename(&temporary, &path).is_err() {
        let _ = fs::remove_file(&path);
        let _ = fs::rename(temporary, path);
    }
}

#[cfg(windows)]
fn recent_metric(
    samples: Vec<Sample>,
    window: Duration,
    now: i64,
    max_age: Duration,
) -> UsageCoreMetric {
    let metric = metric_if_recent(normalized_metric(samples, window), now, max_age);
    if metric.available != 0
        && metric.reset_at_unix_seconds > 0
        && metric.reset_at_unix_seconds <= now
    {
        return UsageCoreMetric::default();
    }
    metric
}

pub(crate) fn load_kimi() -> KimiUsage {
    #[cfg(windows)]
    {
        let now = unix_now();
        let (mut five_hour, mut seven_day) = load_persisted_history();
        if let Some(quota) = fetch_kimi_live_quota(now) {
            if let Some(limit) = quota.five_hour {
                five_hour = merge_samples(
                    five_hour,
                    vec![Sample {
                        timestamp: now,
                        used: limit.used,
                        reset_at: limit.reset_at,
                    }],
                    KIMI_FIVE_HOUR_WINDOW,
                    KIMI_MAX_PERSISTED_HISTORY_POINTS,
                );
            }
            if let Some(limit) = quota.seven_day {
                seven_day = merge_samples(
                    seven_day,
                    vec![Sample {
                        timestamp: now,
                        used: limit.used,
                        reset_at: limit.reset_at,
                    }],
                    KIMI_WEEKLY_WINDOW,
                    KIMI_MAX_PERSISTED_HISTORY_POINTS,
                );
            }
            save_persisted_history(&five_hour, &seven_day);
        }
        KimiUsage {
            five_hour: recent_metric(
                five_hour,
                KIMI_FIVE_HOUR_WINDOW,
                now,
                KIMI_FIVE_HOUR_FRESH_MAX_AGE,
            ),
            seven_day: recent_metric(
                seven_day,
                KIMI_WEEKLY_WINDOW,
                now,
                KIMI_WEEKLY_FRESH_MAX_AGE,
            ),
        }
    }
    #[cfg(not(windows))]
    KimiUsage::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_response_maps_both_windows_and_string_values() {
        let data = r#"{"usages":{
            "limit_5h":{"used_ratio":0.125,"reset_time":"2026-12-03T18:30:00+03:00"},
            "limit_7d":{"used_ratio":"0.25","reset_time":"2026-12-07T00:00:00Z"}
        }}"#;
        let quota = parse_kimi_quota(data).expect("quota");
        let five_hour = quota.five_hour.expect("five hour");
        assert_eq!(five_hour.used, 12.5);
        assert_eq!(five_hour.reset_at, 1_796_311_800);
        let seven_day = quota.seven_day.expect("seven day");
        assert_eq!(seven_day.used, 25.0);
        assert_eq!(seven_day.reset_at, 1_796_601_600);
    }

    #[test]
    fn quota_response_allows_missing_weekly_window() {
        let quota =
            parse_kimi_quota(r#"{"usages":{"limit_5h":{"used_ratio":0.4,"reset_time":null}}}"#)
                .expect("quota");
        assert_eq!(quota.five_hour.expect("five hour").used, 40.0);
        assert!(quota.seven_day.is_none());
    }

    #[test]
    fn invalid_payloads_and_ratios_are_rejected() {
        for input in [
            "not json",
            "{}",
            r#"{"usages":{}}"#,
            r#"{"usages":{"limit_5h":{"used_ratio":-0.1}}}"#,
            r#"{"usages":{"limit_5h":{"used_ratio":1.1}}}"#,
            r#"{"usages":{"limit_5h":{"used_ratio":0.2,"reset_time":"not-a-date"}}}"#,
        ] {
            assert!(parse_kimi_quota(input).is_none(), "accepted {input}");
        }
    }

    #[test]
    fn auth_rejects_missing_expired_or_header_unsafe_tokens() {
        assert_eq!(
            parse_access_token(r#"{"access_token":"test-token","expires_at":2000}"#, 1000)
                .as_deref(),
            Some("test-token")
        );
        for input in [
            "{}",
            r#"{"access_token":"","expires_at":2000}"#,
            r#"{"access_token":"token","expires_at":1000}"#,
            r#"{"access_token":"token","expires_at":999}"#,
            r#"{"access_token":"token\r\nx: y","expires_at":2000}"#,
        ] {
            assert!(parse_access_token(input, 1000).is_none());
        }
    }

    #[test]
    fn provider_config_selects_regional_url_and_explicit_credential() {
        let configured = parse_provider_settings(
            r#"[providers."managed:kimi-code"]
            base_url = "https://api.kimi.ai/coding/v1"
            [providers."managed:kimi-code".oauth]
            key = "oauth/kimi-code-env-0e4f99c69cc27850"
            oauth_host = "https://auth.kimi.ai"
            "#,
        )
        .expect("provider config");
        assert_eq!(
            resolve_provider_settings(configured, None, None),
            Some((
                "https://api.kimi.ai/coding/v1".to_owned(),
                "kimi-code-env-0e4f99c69cc27850".to_owned()
            ))
        );
    }

    #[test]
    fn derived_credential_matches_the_official_client() {
        assert_eq!(
            derived_credential_key("https://api.kimi.ai/coding/v1", "https://auth.kimi.ai")
                .as_deref(),
            Some("kimi-code-env-0e4f99c69cc27850")
        );
        assert_eq!(
            derived_credential_key(DEFAULT_BASE_URL, DEFAULT_OAUTH_HOST).as_deref(),
            Some("kimi-code")
        );
        assert!(normalize_credential_key("../secret").is_none());
        assert!(normalize_credential_key("oauth/kimi-code").is_some());
    }

    #[test]
    fn usage_url_requires_https_and_appends_usages_once() {
        assert_eq!(
            usage_url_from_base("https://api.kimi.com/coding/v1/").as_deref(),
            Some("https://api.kimi.com/coding/v1/usages")
        );
        assert!(usage_url_from_base("http://example.com").is_none());
        assert!(usage_url_from_base("https://example.com\r\nx: y").is_none());
    }

    #[test]
    fn bounded_reads_reject_oversized_input() {
        assert_eq!(read_bounded("test".as_bytes(), 4).as_deref(), Some("test"));
        assert!(read_bounded("test!".as_bytes(), 4).is_none());
    }

    #[test]
    fn persisted_history_round_trips() {
        let json = persisted_history_json(
            &[Sample {
                timestamp: 123,
                used: 18.0,
                reset_at: 456,
            }],
            &[Sample {
                timestamp: 789,
                used: 24.0,
                reset_at: 999,
            }],
        );
        let (five_hour, seven_day) = parse_persisted_history(&json);
        assert_eq!(five_hour.len(), 1);
        assert_eq!(five_hour[0].used, 18.0);
        assert_eq!(five_hour[0].reset_at, 456);
        assert_eq!(seven_day.len(), 1);
        assert_eq!(seven_day[0].used, 24.0);
        assert_eq!(seven_day[0].reset_at, 999);
    }

    #[cfg(windows)]
    #[test]
    fn elapsed_reset_hides_an_otherwise_recent_metric() {
        let samples = vec![Sample {
            timestamp: 1000,
            used: 20.0,
            reset_at: 900,
        }];
        assert_eq!(
            recent_metric(
                samples,
                KIMI_FIVE_HOUR_WINDOW,
                1000,
                KIMI_FIVE_HOUR_FRESH_MAX_AGE
            )
            .available,
            0
        );
    }

    #[test]
    fn polling_backs_off_after_errors() {
        let start = Instant::now();
        let mut state = PollState::default();
        assert!(state.due(start));
        state.record(Ok(()), start);
        assert!(!state.due(start + Duration::from_secs(59)));
        assert!(state.due(start + POLL_INTERVAL));
        state.record(Err(PollError::Http(429)), start + POLL_INTERVAL);
        assert!(!state.due(start + Duration::from_secs(359)));
        assert!(state.due(start + Duration::from_secs(360)));
        state.record(Err(PollError::Transport), start + Duration::from_secs(360));
        assert!(state.due(start + Duration::from_secs(600)));
        state.record(Ok(()), start + Duration::from_secs(600));
        assert_eq!(state.failures, 0);
    }

    #[test]
    fn http_fixture_checks_headers_payload_and_refuses_redirects() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        for status in [200, 302, 401, 429] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/usages", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    request.push_str(&line);
                }
                let request = request.to_lowercase();
                assert!(request.starts_with("get /usages "));
                assert!(request.contains("authorization: bearer test-token"));
                let body = r#"{"usages":{"limit_5h":{"used_ratio":0.07,"reset_time":"2026-12-03T18:30:00Z"}}}"#;
                write!(stream, "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nLocation: http://127.0.0.1:1/leak\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            });
            let result = fetch_quota(&new_agent(), &url, "test-token");
            if status == 200 {
                assert!((result.unwrap().five_hour.unwrap().used - 7.0).abs() < 1e-9);
            } else {
                assert!(matches!(result, Err(PollError::Http(code)) if code == status));
            }
            server.join().unwrap();
        }
    }
}
