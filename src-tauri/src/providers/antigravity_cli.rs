use super::{
    bailian_cli::{search_paths, trusted},
    FetchError, FetchFuture, Provider,
};
use crate::domain::models::{ProviderDescriptor, QuotaMetric};
use serde_json::Value;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Mutex, OnceLock},
    time::Duration,
};
use tokio::io::AsyncReadExt;

pub struct AntigravityCliProvider;

pub const SOURCE: &str = "cli://antigravity/usage";
const QUERY_ARGS: &[&str] = &["usage", "--json"];
const PROBE_ARGS: &[&str] = &["usage", "--help"];
const MAX_OUTPUT_BYTES: usize = 131_072;

impl Provider for AntigravityCliProvider {
    fn network_kind(&self) -> &'static str {
        "cli_managed"
    }

    fn requires_credential(&self) -> bool {
        false
    }

    fn descriptor(&self) -> ProviderDescriptor {
        stillenough_core::providers::descriptor("antigravity_cli").expect("registered provider")
    }

    fn validate_url(&self, url: &str) -> Result<(), String> {
        if url == SOURCE {
            Ok(())
        } else {
            Err("此产品仅支持已授权的官方 agy CLI 来源".into())
        }
    }

    fn fetch<'a>(&'a self, _: &'a reqwest::Client, url: &'a str, _: &'a str) -> FetchFuture<'a> {
        Box::pin(async move {
            self.validate_url(url)
                .map_err(|_| FetchError::new("unsupported"))?;
            // 优先复用已验证兼容的 agy 路径。
            if let Some(launch) = cached_launch() {
                match query(&launch).await {
                    Ok(metrics) => return Ok(metrics),
                    Err(error)
                        if matches!(
                            error.code,
                            "cli_launch_failed" | "agy_cli_not_found" | "agy_cli_incompatible"
                        ) =>
                    {
                        clear_cached_launch();
                    }
                    Err(error) => return Err(error),
                }
            }
            let candidates = discover()?;
            let (launch, result) = fetch_from_candidates(candidates).await;
            if let Some(valid) = launch {
                store_cached_launch(valid);
            }
            result
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Launch {
    program: PathBuf,
    directory: PathBuf,
}

fn launch_cache() -> &'static Mutex<Option<Launch>> {
    static CACHE: OnceLock<Mutex<Option<Launch>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn cached_launch() -> Option<Launch> {
    let guard = launch_cache().lock().ok()?;
    guard.clone().filter(|launch| launch.program.is_file())
}

fn store_cached_launch(launch: Launch) {
    if let Ok(mut guard) = launch_cache().lock() {
        *guard = Some(launch);
    }
}

fn clear_cached_launch() {
    if let Ok(mut guard) = launch_cache().lock() {
        *guard = None;
    }
}

fn candidate_paths() -> Vec<PathBuf> {
    let mut paths = search_paths();
    // Windows 官方默认安装目录为 %LOCALAPPDATA%\agy\bin，作为 PATH 之外的补充候选。
    #[cfg(windows)]
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        let default_dir = PathBuf::from(local_app_data).join("agy").join("bin");
        if let Some(resolved) = trusted(&default_dir) {
            if !paths.contains(&resolved) {
                paths.push(resolved);
            }
        }
    }
    paths
}

fn binary_names() -> &'static [&'static str] {
    #[cfg(windows)]
    {
        &["agy.exe"]
    }
    #[cfg(not(windows))]
    {
        &["agy"]
    }
}

fn discover_in(paths: &[PathBuf]) -> Result<Vec<Launch>, FetchError> {
    let mut launches = Vec::new();
    for directory in paths {
        for name in binary_names() {
            if let Some(program) = trusted(&directory.join(name)).filter(|p| p.is_file()) {
                let launch = Launch {
                    program,
                    directory: directory.clone(),
                };
                if !launches.contains(&launch) {
                    launches.push(launch);
                }
            }
        }
    }
    if launches.is_empty() {
        Err(FetchError::new("agy_cli_not_found"))
    } else {
        Ok(launches)
    }
}

fn discover() -> Result<Vec<Launch>, FetchError> {
    discover_in(&candidate_paths())
}

fn usage_help_matches(body: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(body) else {
        return false;
    };
    text.contains("usage") && text.contains("--json")
}

async fn probe(launch: &Launch) -> Result<(), FetchError> {
    let body = execute_capture(launch, PROBE_ARGS, Duration::from_secs(3), true)
        .await
        .map_err(|error| match error.code {
            "cli_timeout" => FetchError::new("cli_detection_timeout"),
            "agy_query_failed" | "schema_changed" => FetchError::new("agy_cli_incompatible"),
            _ => error,
        })?;
    if !usage_help_matches(&body) {
        return Err(FetchError::new("agy_cli_incompatible"));
    }
    Ok(())
}

async fn fetch_from_candidates(
    candidates: Vec<Launch>,
) -> (Option<Launch>, Result<Vec<QuotaMetric>, FetchError>) {
    fetch_with_candidates(
        candidates,
        |launch| async move { query(&launch).await },
        |launch| async move { probe(&launch).await },
    )
    .await
}

/// 首次刷新直接执行 `agy usage --json`，避免多余的 `usage --help` 子进程；
/// 仅在查询失败且疑似同名不兼容程序时才回退探测。
async fn fetch_with_candidates<Q, QFut, P, PFut>(
    candidates: Vec<Launch>,
    run_query: Q,
    run_probe: P,
) -> (Option<Launch>, Result<Vec<QuotaMetric>, FetchError>)
where
    Q: Fn(Launch) -> QFut,
    QFut: std::future::Future<Output = Result<Vec<QuotaMetric>, FetchError>>,
    P: Fn(Launch) -> PFut,
    PFut: std::future::Future<Output = Result<(), FetchError>>,
{
    let mut last_error = FetchError::new("agy_cli_not_found");
    for launch in candidates {
        match run_query(launch.clone()).await {
            Ok(metrics) => return (Some(launch), Ok(metrics)),
            Err(error)
                if matches!(
                    error.code,
                    "agy_auth_required" | "rate_limited" | "agy_quota_unavailable" | "cli_timeout"
                ) =>
            {
                return (Some(launch), Err(error));
            }
            Err(error) => {
                // 仅在执行失败或输出结构异常时鉴别该候选是否为不兼容二进制。
                match run_probe(launch.clone()).await {
                    Ok(()) => return (Some(launch), Err(error)),
                    Err(probe_err) => last_error = probe_err,
                }
            }
        }
    }
    (None, Err(last_error))
}

#[cfg(test)]
async fn select_with<F, Fut>(candidates: Vec<Launch>, check: F) -> Result<Launch, FetchError>
where
    F: Fn(Launch) -> Fut,
    Fut: std::future::Future<Output = Result<(), FetchError>>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut error = FetchError::new("agy_cli_not_found");
    for launch in candidates {
        match tokio::time::timeout_at(deadline, check(launch.clone())).await {
            Ok(Ok(())) => return Ok(launch),
            Ok(Err(e)) => error = e,
            Err(_) => return Err(FetchError::new("cli_detection_timeout")),
        }
    }
    Err(error)
}

async fn query(launch: &Launch) -> Result<Vec<QuotaMetric>, FetchError> {
    let body = execute_capture(launch, QUERY_ARGS, Duration::from_secs(30), false).await?;
    let now = chrono::Utc::now().to_rfc3339();
    parse(&body, &now)
}

fn classify_error_text(text: &str) -> FetchError {
    let lower = text.to_ascii_lowercase();
    if lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("too many requests")
        || lower.contains("resource_exhausted")
    {
        return FetchError::new("rate_limited");
    }
    if lower.contains("unauthenticated")
        || lower.contains("unauthorized")
        || lower.contains("not logged in")
        || lower.contains("not signed in")
        || lower.contains("sign in")
        || lower.contains("login")
        || lower.contains("auth")
        || lower.contains("401")
        || lower.contains("expired")
    {
        return FetchError::new("agy_auth_required");
    }
    FetchError::new("agy_query_failed")
}

async fn execute_capture(
    launch: &Launch,
    args: &[&str],
    timeout: Duration,
    capture_stderr_into_stdout: bool,
) -> Result<Vec<u8>, FetchError> {
    let mut command = tokio::process::Command::new(&launch.program);
    command
        .args(args)
        .current_dir(std::env::temp_dir())
        .env("CI", "1")
        .env("NO_COLOR", "1")
        .env("TERM", "dumb")
        // 禁用 agy CLI 后台自动更新检查，避免其内部派生未隐藏窗口的更新子进程导致终端闪窗。
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x08000000); // CREATE_NO_WINDOW

    let mut child = command
        .spawn()
        .map_err(|_| FetchError::new("cli_launch_failed"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| FetchError::new("agy_query_failed"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| FetchError::new("agy_query_failed"))?;

    let limit = (MAX_OUTPUT_BYTES + 1) as u64;
    let result = tokio::time::timeout(timeout, async {
        let read_stdout = async {
            let mut body = Vec::new();
            stdout
                .take(limit)
                .read_to_end(&mut body)
                .await
                .map_err(|_| FetchError::new("agy_query_failed"))?;
            if body.len() > MAX_OUTPUT_BYTES {
                return Err(FetchError::new("schema_changed"));
            }
            Ok(body)
        };
        let read_stderr = async {
            let mut body = Vec::new();
            stderr
                .take(limit)
                .read_to_end(&mut body)
                .await
                .map_err(|_| FetchError::new("agy_query_failed"))?;
            if body.len() > MAX_OUTPUT_BYTES {
                return Err(FetchError::new("agy_query_failed"));
            }
            Ok(body)
        };
        let wait = async {
            child
                .wait()
                .await
                .map_err(|_| FetchError::new("agy_query_failed"))
        };
        let (mut stdout_bytes, stderr_bytes, status) =
            tokio::try_join!(read_stdout, read_stderr, wait)?;
        if !status.success() {
            // 仅在内存中分类错误码，绝不透传原始输出文本。
            let combined = format!(
                "{} {}",
                String::from_utf8_lossy(&stdout_bytes),
                String::from_utf8_lossy(&stderr_bytes)
            );
            return Err(classify_error_text(&combined));
        }
        if capture_stderr_into_stdout {
            stdout_bytes.extend_from_slice(&stderr_bytes);
            if stdout_bytes.len() > MAX_OUTPUT_BYTES {
                return Err(FetchError::new("schema_changed"));
            }
        }
        Ok(stdout_bytes)
    })
    .await;

    match result {
        Ok(Ok(body)) => Ok(body),
        Ok(Err(error)) => {
            let _ = child.kill().await;
            Err(error)
        }
        Err(_) => {
            let _ = child.kill().await;
            Err(FetchError::new("cli_timeout"))
        }
    }
}

fn short_group_name(name: &str) -> &str {
    match name.trim() {
        "Gemini Models" => "Gemini",
        "Claude and GPT models" => "Claude / GPT",
        other => other,
    }
}

fn window_label(window: Option<&str>, fallback_name: Option<&str>) -> Option<String> {
    if let Some(raw) = window.map(str::trim).filter(|s| !s.is_empty()) {
        if raw.eq_ignore_ascii_case("weekly") {
            return Some("周额度".into());
        }
        if raw.eq_ignore_ascii_case("monthly") {
            return Some("月额度".into());
        }
        if let Some(hours_str) = raw.strip_suffix('h').or_else(|| raw.strip_suffix('H')) {
            if !hours_str.is_empty() && hours_str.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(hours) = hours_str.parse::<u32>() {
                    if hours > 0 {
                        return Some(format!("{hours}小时额度"));
                    }
                }
            }
        }
        return Some(raw.to_string());
    }
    fallback_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn window_sort_rank(window: Option<&str>) -> u8 {
    match window.map(|w| w.trim().to_ascii_lowercase()).as_deref() {
        Some("5h") => 0,
        Some(w) if w.ends_with('h') => 1,
        Some("weekly") => 2,
        Some("monthly") => 3,
        _ => 4,
    }
}

fn sanitize_metric_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean: String = trimmed
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if clean.trim_matches('_').is_empty() {
        None
    } else {
        Some(format!("agy_{clean}"))
    }
}

fn parse_reset_time(value: Option<&Value>) -> Result<Option<String>, FetchError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let text = value
        .as_str()
        .ok_or_else(|| FetchError::new("schema_changed"))?
        .trim();
    if text.is_empty() {
        return Ok(None);
    }
    let parsed = chrono::DateTime::parse_from_rfc3339(text)
        .map_err(|_| FetchError::new("schema_changed"))?;
    Ok(Some(parsed.to_rfc3339()))
}

pub fn parse(body: &[u8], now: &str) -> Result<Vec<QuotaMetric>, FetchError> {
    let root: Value =
        serde_json::from_slice(body).map_err(|_| FetchError::new("schema_changed"))?;
    let Some(object) = root.as_object() else {
        return Err(FetchError::new("schema_changed"));
    };

    let status = object
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| FetchError::new("schema_changed"))?;
    if status != "SUCCESS" {
        let hint = format!(
            "{} {} {}",
            status,
            object.get("error").and_then(Value::as_str).unwrap_or(""),
            object.get("response").and_then(Value::as_str).unwrap_or("")
        );
        return Err(classify_error_text(&hint));
    }

    let command = object
        .get("command")
        .and_then(Value::as_object)
        .ok_or_else(|| FetchError::new("schema_changed"))?;
    if command.get("name").and_then(Value::as_str) != Some("usage") {
        return Err(FetchError::new("schema_changed"));
    }

    let groups = command
        .get("data")
        .and_then(|d| d.get("groups"))
        .and_then(Value::as_array)
        .ok_or_else(|| FetchError::new("schema_changed"))?;

    let mut metrics = Vec::new();
    let mut seen_ids = HashSet::new();

    for group in groups {
        let group_name = group
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| FetchError::new("schema_changed"))?;
        let buckets = group
            .get("buckets")
            .and_then(Value::as_array)
            .ok_or_else(|| FetchError::new("schema_changed"))?;

        let mut group_metrics: Vec<(u8, usize, QuotaMetric)> = Vec::new();
        for (idx, bucket) in buckets.iter().enumerate() {
            let bucket_obj = bucket
                .as_object()
                .ok_or_else(|| FetchError::new("schema_changed"))?;
            let raw_id = bucket_obj
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| FetchError::new("schema_changed"))?;
            let metric_id =
                sanitize_metric_id(raw_id).ok_or_else(|| FetchError::new("schema_changed"))?;
            if !seen_ids.insert(metric_id.clone()) {
                return Err(FetchError::new("schema_changed"));
            }

            let fraction = bucket_obj
                .get("remaining_fraction")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
                .ok_or_else(|| FetchError::new("schema_changed"))?;
            let percent = fraction * 100.0;
            let resets_at = parse_reset_time(bucket_obj.get("reset_time"))?;

            let window_str = bucket_obj.get("window").and_then(Value::as_str);
            let bucket_name = bucket_obj.get("name").and_then(Value::as_str);
            let suffix = window_label(window_str, bucket_name)
                .ok_or_else(|| FetchError::new("schema_changed"))?;
            let label = format!("{} · {}", short_group_name(group_name), suffix);

            group_metrics.push((
                window_sort_rank(window_str),
                idx,
                QuotaMetric {
                    metric_id,
                    label,
                    kind: "quota".into(),
                    unit: "percent".into(),
                    remaining: Some(format!("{percent:.1}%")),
                    limit: None,
                    remaining_percent: Some(percent),
                    resets_at,
                    source: "client_endpoint".into(),
                    observed_at: now.into(),
                    stale_after_seconds: 1200,
                },
            ));
        }

        // 每个模型分组内将短周期窗口（如 5h）排在周窗口之前，便于总览与浮窗阅读。
        group_metrics.sort_by_key(|(rank, idx, _)| (*rank, *idx));
        metrics.extend(group_metrics.into_iter().map(|(_, _, m)| m));
    }

    if metrics.is_empty() {
        return Err(FetchError::new("agy_quota_unavailable"));
    }

    Ok(metrics)
}

#[allow(dead_code)]
fn _assert_path_is_used(_: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synthetic_fixture_with_group_window_ordering_and_optional_resets() {
        let fixture = include_bytes!("../../../fixtures/providers/antigravity-cli.json");
        let metrics = parse(fixture, "2026-12-09T15:25:00Z").unwrap();
        assert_eq!(metrics.len(), 4);

        // Gemini 分组：5h 在前，weekly 在后
        assert_eq!(metrics[0].metric_id, "agy_gemini-5h");
        assert_eq!(metrics[0].label, "Gemini · 5小时额度");
        assert_eq!(metrics[0].remaining_percent, Some(97.5));
        assert_eq!(metrics[0].remaining.as_deref(), Some("97.5%"));
        assert_eq!(
            metrics[0].resets_at.as_deref(),
            Some("2026-12-09T19:55:56+00:00")
        );
        assert_eq!(metrics[0].source, "client_endpoint");

        assert_eq!(metrics[1].metric_id, "agy_gemini-weekly");
        assert_eq!(metrics[1].label, "Gemini · 周额度");
        assert_eq!(metrics[1].remaining_percent, Some(87.5));
        assert_eq!(
            metrics[1].resets_at.as_deref(),
            Some("2026-12-14T07:20:21+00:00")
        );

        // Claude / GPT 分组：100% 未使用时没有 reset_time，不能推测重置时间
        assert_eq!(metrics[2].metric_id, "agy_3p-5h");
        assert_eq!(metrics[2].label, "Claude / GPT · 5小时额度");
        assert_eq!(metrics[2].remaining_percent, Some(100.0));
        assert_eq!(metrics[2].resets_at, None);

        assert_eq!(metrics[3].metric_id, "agy_3p-weekly");
        assert_eq!(metrics[3].label, "Claude / GPT · 周额度");
        assert_eq!(metrics[3].remaining_percent, Some(100.0));
        assert_eq!(metrics[3].resets_at, None);
    }

    #[test]
    fn preserves_zero_exhausted_and_unknown_group_or_window_names() {
        let body = br#"{
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [{
                        "name": "Future Models",
                        "buckets": [{
                            "id": "future-12h",
                            "name": "12 Hour Limit",
                            "window": "12h",
                            "remaining_fraction": 0,
                            "reset_time": ""
                        }]
                    }]
                }
            }
        }"#;
        let metrics = parse(body, "2026-12-09T15:25:00Z").unwrap();
        assert_eq!(metrics.len(), 1);
        assert_eq!(metrics[0].metric_id, "agy_future-12h");
        assert_eq!(metrics[0].label, "Future Models · 12小时额度");
        assert_eq!(metrics[0].remaining_percent, Some(0.0));
        assert_eq!(metrics[0].resets_at, None);
    }

    #[test]
    fn rejects_invalid_fractions_bad_reset_time_empty_groups_and_duplicate_ids() {
        let empty_groups =
            br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[]}}}"#;
        assert_eq!(
            parse(empty_groups, "now").unwrap_err().code,
            "agy_quota_unavailable"
        );

        let bad_cases = [
            // 缺失 remaining_fraction
            br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"G","buckets":[{"id":"a","window":"5h"}]}]}}}"#.as_slice(),
            // 超过 1.0
            br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"G","buckets":[{"id":"a","window":"5h","remaining_fraction":1.2}]}]}}}"#.as_slice(),
            // 负数
            br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"G","buckets":[{"id":"a","window":"5h","remaining_fraction":-0.1}]}]}}}"#.as_slice(),
            // 非法 reset_time
            br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"G","buckets":[{"id":"a","window":"5h","remaining_fraction":0.5,"reset_time":"not-a-date"}]}]}}}"#.as_slice(),
            // 重复 id
            br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"G","buckets":[{"id":"a","window":"5h","remaining_fraction":0.5},{"id":"a","window":"weekly","remaining_fraction":0.8}]}]}}}"#.as_slice(),
            // 非 usage 命令
            br#"{"status":"SUCCESS","command":{"name":"models","data":{"groups":[]}}}"#.as_slice(),
        ];
        for case in bad_cases {
            assert_eq!(parse(case, "now").unwrap_err().code, "schema_changed");
        }
    }

    #[test]
    fn classifies_non_success_statuses_without_leaking_raw_messages() {
        let auth = br#"{"status":"ERROR","response":"Unauthenticated: please sign in first"}"#;
        assert_eq!(parse(auth, "now").unwrap_err().code, "agy_auth_required");

        let rate = br#"{"status":"ERROR","response":"HTTP 429 Too Many Requests"}"#;
        assert_eq!(parse(rate, "now").unwrap_err().code, "rate_limited");

        let other = br#"{"status":"ERROR","response":"unexpected backend failure"}"#;
        assert_eq!(parse(other, "now").unwrap_err().code, "agy_query_failed");
    }

    #[test]
    fn discovers_binary_and_matches_usage_help() {
        let root = std::env::temp_dir().join(format!("apm-agy-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let bin_name = binary_names()[0];
        let bin = root.join(bin_name);
        std::fs::write(&bin, "synthetic").unwrap();

        let paths = [trusted(&root).unwrap()];
        let found = discover_in(&paths).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].program, trusted(&bin).unwrap());

        std::fs::remove_file(&bin).unwrap();
        assert_eq!(discover_in(&paths).unwrap_err().code, "agy_cli_not_found");
        std::fs::remove_dir(&root).unwrap();

        assert!(usage_help_matches(
            b"Usage: agy.exe usage [flags]\n  --json  Shorthand for --output-format json\n"
        ));
        assert!(!usage_help_matches(b"some other tool --help"));
    }

    #[tokio::test]
    async fn select_skips_incompatible_candidate() {
        let a = Launch {
            program: PathBuf::from("a"),
            directory: PathBuf::from("."),
        };
        let b = Launch {
            program: PathBuf::from("b"),
            directory: PathBuf::from("."),
        };
        let selected = select_with(vec![a.clone(), b.clone()], |launch| async move {
            if launch.program == Path::new("a") {
                Err(FetchError::new("agy_cli_incompatible"))
            } else {
                Ok(())
            }
        })
        .await
        .unwrap();
        assert_eq!(selected, b);
    }

    #[tokio::test]
    async fn fetch_with_candidates_skips_probe_on_direct_query_success_and_falls_back_on_error() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let a = Launch {
            program: PathBuf::from("a"),
            directory: PathBuf::from("."),
        };
        let b = Launch {
            program: PathBuf::from("b"),
            directory: PathBuf::from("."),
        };

        // 正常首次查询：直接走 query，不触发额外 probe 子进程
        let probe_calls = Arc::new(AtomicUsize::new(0));
        let probe_calls_clone = Arc::clone(&probe_calls);
        let (cached, result) = fetch_with_candidates(
            vec![a.clone()],
            |_| async move { Ok(vec![]) },
            move |_| {
                let calls = Arc::clone(&probe_calls_clone);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
        )
        .await;
        assert_eq!(cached, Some(a.clone()));
        assert!(result.is_ok());
        assert_eq!(probe_calls.load(Ordering::SeqCst), 0);

        // 首个候选不兼容时：回退 probe 鉴别并切换到下一个候选
        let (cached, result) = fetch_with_candidates(
            vec![a.clone(), b.clone()],
            |launch| async move {
                if launch.program == Path::new("a") {
                    Err(FetchError::new("agy_query_failed"))
                } else {
                    Ok(vec![])
                }
            },
            |launch| async move {
                if launch.program == Path::new("a") {
                    Err(FetchError::new("agy_cli_incompatible"))
                } else {
                    Ok(())
                }
            },
        )
        .await;
        assert_eq!(cached, Some(b));
        assert!(result.is_ok());
    }

    #[tokio::test]
    #[ignore = "需要本机已安装并登录官方 agy CLI，仅用于手工只读验证"]
    async fn live_agy_cli_read_only_query() {
        let provider = AntigravityCliProvider;
        let client = reqwest::Client::new();
        let metrics = provider
            .fetch(&client, SOURCE, "")
            .await
            .expect("live agy usage query should succeed");
        assert!(!metrics.is_empty());
        for metric in &metrics {
            assert!(metric.remaining_percent.is_some());
        }
    }
}
