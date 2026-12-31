use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::AppHandle;
#[cfg(desktop)]
use tauri::Emitter;
use url::Url;

/// 便携版自有版本号（四段）。Cargo/tauri.conf 仍用 semver 0.9.5，
/// 更新比较以此为准，与 package.json 版本保持一致。
pub const APP_VERSION: &str = "0.9.5.32";

const LATEST_MANIFEST_URL: &str =
  "https://github.com/RayleanB/multi-agent-account-manager/releases/latest/download/latest.json";
const GITHUB_LATEST_API_URL: &str =
  "https://api.github.com/repos/RayleanB/multi-agent-account-manager/releases/latest";
const GITHUB_RELEASES_API_URL: &str =
  "https://api.github.com/repos/RayleanB/multi-agent-account-manager/releases?per_page=100";
const RELEASES_PAGE_URL: &str =
  "https://github.com/RayleanB/multi-agent-account-manager/releases";

static UPDATE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct UpdateLockGuard;

impl UpdateLockGuard {
  fn try_acquire() -> Result<Self, String> {
    if UPDATE_IN_FLIGHT
      .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
      .is_err()
    {
      return Err("已有更新任务正在进行中".to_string());
    }
    Ok(Self)
  }
}

impl Drop for UpdateLockGuard {
  fn drop(&mut self) {
    UPDATE_IN_FLIGHT.store(false, Ordering::SeqCst);
  }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
  pub current_version: String,
  pub latest_version: String,
  pub has_update: bool,
  pub release_notes: String,
  pub pub_date: Option<String>,
  pub download_url: Option<String>,
  pub sha256: Option<String>,
  pub filename: Option<String>,
  pub size: Option<u64>,
  pub release_page_url: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallUpdateRequest {
  pub version: String,
  pub download_url: String,
  pub sha256: Option<String>,
  pub filename: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallUpdateOutcome {
  pub status: String,
  pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgressEvent {
  pub stage: String,
  pub downloaded: u64,
  pub total: Option<u64>,
  pub percent: Option<u8>,
  pub message: String,
}

#[derive(Debug, Deserialize)]
struct LatestManifest {
  version: String,
  #[serde(default)]
  notes: String,
  #[serde(default)]
  pub_date: Option<String>,
  #[serde(default)]
  release_page_url: Option<String>,
  #[serde(default)]
  platforms: HashMap<String, LatestPlatformAsset>,
}

#[derive(Debug, Deserialize)]
struct LatestPlatformAsset {
  url: String,
  #[serde(default)]
  sha256: Option<String>,
  #[serde(default)]
  filename: Option<String>,
  #[serde(default)]
  size: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
  tag_name: String,
  #[serde(default)]
  draft: bool,
  #[serde(default)]
  prerelease: bool,
  #[serde(default)]
  body: Option<String>,
  #[serde(default)]
  published_at: Option<String>,
  #[serde(default)]
  html_url: Option<String>,
  #[serde(default)]
  assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
  name: String,
  browser_download_url: String,
  size: u64,
  #[serde(default)]
  digest: Option<String>,
}

fn clean_version(raw: &str) -> &str {
  let t = raw.trim();
  let t = t
    .strip_prefix("portable-")
    .or_else(|| t.strip_prefix("android-"))
    .unwrap_or(t);
  t.trim_start_matches(['v', 'V'])
}

#[derive(Debug, Eq, PartialEq)]
struct ParsedVersion {
  nums: Vec<u64>,
  is_prerelease: bool,
}

fn parse_version(raw: &str) -> ParsedVersion {
  let no_prefix = clean_version(raw);
  let no_build = no_prefix.split('+').next().unwrap_or(no_prefix);
  let (core, is_prerelease) = match no_build.split_once('-') {
    Some((c, pre)) => (c, !pre.trim().is_empty()),
    None => (no_build, false),
  };
  let nums = core
    .split('.')
    .map(|seg| seg.trim().parse::<u64>().unwrap_or(0))
    .collect();
  ParsedVersion { nums, is_prerelease }
}

fn is_newer_version(current: &str, latest: &str) -> bool {
  let c = parse_version(current);
  let l = parse_version(latest);
  let max_len = c.nums.len().max(l.nums.len());
  for i in 0..max_len {
    let cv = *c.nums.get(i).unwrap_or(&0);
    let lv = *l.nums.get(i).unwrap_or(&0);
    if lv != cv {
      return lv > cv;
    }
  }
  c.is_prerelease && !l.is_prerelease
}

#[cfg(desktop)]
fn is_allowed_github_host(host: &str) -> bool {
  let lower = host.to_ascii_lowercase();
  lower == "github.com"
    || lower.ends_with(".github.com")
    || lower == "githubusercontent.com"
    || lower.ends_with(".githubusercontent.com")
}

/// Only this fork's own GitHub Releases may serve update packages:
///   https://github.com/RayleanB/multi-agent-account-manager/releases/download/<tag>/<asset>
///   https://github.com/RayleanB/multi-agent-account-manager/releases/latest/download/<asset>
/// The URL arrives from the frontend (echoing the check result), so it
/// is re-validated here at install time; a tampered manifest or IPC
/// payload pointing at any other repo/host is rejected. Redirects to
/// *.githubusercontent.com are handled by the HTTP client and checked
/// separately on the final response URL.
fn validate_download_url(raw: &str) -> Result<Url, String> {
  let parsed = Url::parse(raw.trim()).map_err(|_| "无效的更新包下载地址".to_string())?;
  if parsed.scheme() != "https" {
    return Err("仅允许通过 HTTPS 下载更新包".to_string());
  }
  let host = parsed.host_str().ok_or_else(|| "更新地址缺少主机名".to_string())?;
  if !host.eq_ignore_ascii_case("github.com") {
    return Err(format!("不支持的更新源主机: {host}"));
  }
  if parsed.query().is_some() || parsed.fragment().is_some() {
    return Err("更新包下载地址不应带查询参数".to_string());
  }
  let segments: Vec<String> = parsed
    .path_segments()
    .map(|s| s.map(|seg| seg.to_ascii_lowercase()).collect())
    .unwrap_or_default();
  let own_release = segments.len() >= 6
    && segments[0] == "rayleanb"
    && segments[1] == "multi-agent-account-manager"
    && segments[2] == "releases"
    && ((segments[3] == "download" && !segments[4].is_empty() && !segments[5].is_empty())
      || (segments[3] == "latest" && segments[4] == "download" && !segments[5].is_empty()));
  if !own_release {
    return Err("更新包只能来自本仓库 RayleanB/multi-agent-account-manager 的 Releases".to_string());
  }
  Ok(parsed)
}

fn sanitize_filename(raw: Option<&str>, fallback: &str) -> String {
  let base = raw
    .unwrap_or("")
    .rsplit(['/', '\\'])
    .next()
    .unwrap_or("")
    .trim();
  let cleaned: String = base
    .chars()
    .map(|c| {
      if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
        c
      } else {
        '_'
      }
    })
    .collect();
  let trimmed = cleaned.trim_start_matches('.').to_string();
  if trimmed.is_empty() || trimmed == ".." {
    fallback.to_string()
  } else {
    trimmed
  }
}

fn default_filename_for_platform(version: &str, url: &str) -> String {
  let from_url = Url::parse(url)
    .ok()
    .and_then(|u| u.path_segments().and_then(|mut s| s.next_back().map(str::to_string)));
  if let Some(name) = from_url {
    if !name.trim().is_empty() {
      return sanitize_filename(Some(&name), "update.bin");
    }
  }
  let ver = clean_version(version);
  match crate::platform::current_platform_name() {
    "macos" => format!("account-manager-{ver}-macos.app.tar.gz"),
    "windows" => format!("Diehao-Portable-v{ver}-windows-x64.zip"),
    "android" => format!("account-manager-{ver}-android.apk"),
    "ios" => "account-manager-ios-unsigned.ipa".to_string(),
    _ => format!("account-manager-{ver}.bin"),
  }
}

fn select_github_asset<'a>(assets: &'a [GithubAsset], platform: &str) -> Option<&'a GithubAsset> {
  match platform {
    "macos" => assets
      .iter()
      .find(|a| a.name.to_ascii_lowercase().ends_with(".app.tar.gz"))
      .or_else(|| {
        assets
          .iter()
          .find(|a| a.name.to_ascii_lowercase().ends_with(".dmg"))
      }),
    "windows" => assets
      .iter()
      .find(|a| {
        let n = a.name.to_ascii_lowercase();
        n.contains("portable") && n.ends_with(".zip")
      })
      .or_else(|| {
        assets
          .iter()
          .find(|a| a.name.to_ascii_lowercase().ends_with(".zip"))
      }),
    "android" => assets
      .iter()
      .find(|a| a.name.to_ascii_lowercase().ends_with("-release.apk"))
      .or_else(|| {
        assets
          .iter()
          .find(|a| a.name.to_ascii_lowercase().ends_with(".apk"))
      }),
    "ios" => assets
      .iter()
      .find(|a| a.name.to_ascii_lowercase().ends_with("-ios-unsigned.ipa"))
      .or_else(|| {
        assets
          .iter()
          .find(|a| a.name.to_ascii_lowercase().ends_with(".ipa"))
      }),
    _ => None,
  }
}

fn extract_sha256_digest(raw: Option<&str>) -> Option<String> {
  let clean = raw?.trim();
  if clean.is_empty() {
    return None;
  }
  let hex = clean
    .strip_prefix("sha256:")
    .or_else(|| clean.strip_prefix("SHA256:"))
    .unwrap_or(clean)
    .trim();
  if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
    Some(hex.to_ascii_lowercase())
  } else {
    None
  }
}

fn build_http_client(user_agent: &str, timeout_secs: u64) -> Result<reqwest::Client, String> {
  crate::platform::new_reqwest_client_builder()
    .user_agent(user_agent)
    .connect_timeout(std::time::Duration::from_secs(15))
    .timeout(std::time::Duration::from_secs(timeout_secs))
    .redirect(reqwest::redirect::Policy::limited(10))
    .build()
    .map_err(|e| format!("创建网络客户端失败: {e}"))
}

async fn fetch_text_with_status(
  app: &AppHandle,
  url: &str,
  user_agent: &str,
  accept: Option<&str>,
) -> Result<(u16, String), String> {
  #[cfg(desktop)]
  {
    let _ = app;
    let client = build_http_client(user_agent, 25)?;
    let mut req = client
      .get(url)
      .header("Cache-Control", "no-cache")
      .header("Pragma", "no-cache");
    if let Some(acc) = accept {
      req = req.header("Accept", acc);
    }
    let resp = req
      .send()
      .await
      .map_err(|e| format!("检查更新网络请求失败: {e}"))?;
    if resp.url().scheme() != "https"
      || !resp
        .url()
        .host_str()
        .is_some_and(is_allowed_github_host)
    {
      return Err("更新响应重定向到了非 GitHub 的 HTTPS 地址".to_string());
    }
    let status = resp.status().as_u16();
    let body = resp
      .text()
      .await
      .map_err(|e| format!("读取更新响应内容失败: {e}"))?;
    Ok((status, body))
  }

  #[cfg(mobile)]
  {
    let res = crate::platform::mobile::fetch_text(app, url, user_agent, accept).await?;
    Ok((res.status, res.body))
  }
}

fn manifest_to_update_result(
  _app: &AppHandle,
  current_version: &str,
  platform_key: &str,
  manifest: LatestManifest,
) -> Option<UpdateCheckResult> {
  let latest_version = clean_version(&manifest.version).to_string();
  if latest_version.is_empty() {
    return None;
  }
  let asset = manifest.platforms.get(platform_key);
  let has_update = is_newer_version(current_version, &latest_version);
  Some(UpdateCheckResult {
    current_version: current_version.to_string(),
    latest_version,
    has_update,
    release_notes: manifest.notes,
    pub_date: manifest.pub_date,
    download_url: asset.map(|a| a.url.clone()),
    sha256: asset.and_then(|a| extract_sha256_digest(a.sha256.as_deref())),
    filename: asset.and_then(|a| a.filename.clone()),
    size: asset.and_then(|a| a.size),
    release_page_url: manifest
      .release_page_url
      .unwrap_or_else(|| RELEASES_PAGE_URL.to_string()),
  })
}


fn platform_release_tag_prefix(platform: &str) -> Option<&'static str> {
  match platform {
    "android" => Some("android-v"),
    "windows" => Some("portable-v"),
    _ => None,
  }
}

/// Unified releases carry both platforms under one `v<version>` tag
/// (Windows portable ZIP + Android APK in the same Release); the
/// updater picks its own asset by file type. Legacy per-platform
/// tags (portable-v<version> / android-v<version>) stay readable so
/// older published versions still resolve.
fn release_tag_matches_platform(tag: &str, platform: &str) -> bool {
  let Some(prefix) = platform_release_tag_prefix(platform) else {
    return false;
  };
  if tag.starts_with(prefix) {
    return true;
  }
  // Unified tag: v<digits...> (not portable-/android- prefixed).
  let Some(rest) = tag.strip_prefix('v').or_else(|| tag.strip_prefix('V')) else {
    return false;
  };
  rest.chars().next().is_some_and(|c| c.is_ascii_digit())
}

fn github_release_to_update_result(
  current_version: &str,
  platform_key: &str,
  release: &GithubRelease,
) -> UpdateCheckResult {
  let latest_version = clean_version(&release.tag_name).to_string();
  let has_update = is_newer_version(current_version, &latest_version);
  let asset = select_github_asset(&release.assets, platform_key);
  UpdateCheckResult {
    current_version: current_version.to_string(),
    latest_version: if latest_version.is_empty() {
      current_version.to_string()
    } else {
      latest_version
    },
    has_update,
    release_notes: release.body.clone().unwrap_or_default(),
    pub_date: release.published_at.clone(),
    download_url: asset.map(|a| a.browser_download_url.clone()),
    sha256: asset.and_then(|a| extract_sha256_digest(a.digest.as_deref())),
    filename: asset.map(|a| a.name.clone()),
    size: asset.map(|a| a.size),
    release_page_url: release
      .html_url
      .clone()
      .unwrap_or_else(|| RELEASES_PAGE_URL.to_string()),
  }
}

fn select_platform_release<'a>(
  releases: &'a [GithubRelease],
  platform_key: &str,
) -> Option<&'a GithubRelease> {
  platform_release_tag_prefix(platform_key)?;
  releases
    .iter()
    .filter(|release| {
      !release.draft
        && !release.prerelease
        && release_tag_matches_platform(&release.tag_name, platform_key)
        && select_github_asset(&release.assets, platform_key).is_some()
    })
    .max_by(|a, b| {
      let av = parse_version(&a.tag_name);
      let bv = parse_version(&b.tag_name);
      let max_len = av.nums.len().max(bv.nums.len());
      for i in 0..max_len {
        let ord = av
          .nums
          .get(i)
          .copied()
          .unwrap_or(0)
          .cmp(&bv.nums.get(i).copied().unwrap_or(0));
        if ord != std::cmp::Ordering::Equal {
          return ord;
        }
      }
      // A stable tag outranks a prerelease tag with the same core version.
      bv.is_prerelease.cmp(&av.is_prerelease)
    })
}

pub async fn check_for_updates(app: &AppHandle) -> Result<UpdateCheckResult, String> {
  let current_version = APP_VERSION.to_string();
  let platform_key = crate::platform::current_platform_name();
  let user_agent = format!("multi-agent-account-manager/{current_version}");

  // 时间戳参数绕过 GitHub latest 重定向/CDN 缓存，保证每次检查拿到最新 Release。
  let cache_bust = std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map(|d| d.as_secs())
    .unwrap_or(0);

  // Windows portable and Android now publish one unified
  // v<version> Release carrying both the ZIP and the APK (legacy
  // portable-v<version> / android-v<version> tags remain readable),
  // so GitHub's single "latest release" must not drive the check
  // blindly. Query the release list and pick the newest release
  // that actually carries this platform's installable asset,
  // selected by file type.
  if platform_release_tag_prefix(platform_key).is_some() {
    let sep = if GITHUB_RELEASES_API_URL.contains('?') { '&' } else { '?' };
    let api_url = format!("{GITHUB_RELEASES_API_URL}{sep}t={cache_bust}");
    let (status, body) = fetch_text_with_status(
      app,
      &api_url,
      &user_agent,
      Some("application/vnd.github+json"),
    )
    .await?;
    if !(200..=299).contains(&status) {
      return Err(format!("检查更新失败（GitHub API HTTP {status}）"));
    }
    let releases: Vec<GithubRelease> =
      serde_json::from_str(&body).map_err(|e| format!("解析更新信息失败: {e}"))?;
    return Ok(match select_platform_release(&releases, platform_key) {
      Some(release) => {
        github_release_to_update_result(&current_version, platform_key, release)
      }
      None => UpdateCheckResult {
        current_version: current_version.clone(),
        latest_version: current_version,
        has_update: false,
        release_notes: "当前仓库尚未发布本平台的 GitHub Release 版本。".to_string(),
        pub_date: None,
        download_url: None,
        sha256: None,
        filename: None,
        size: None,
        release_page_url: RELEASES_PAGE_URL.to_string(),
      },
    });
  }

  let manifest_url = format!("{LATEST_MANIFEST_URL}?t={cache_bust}");
  if let Ok((200..=299, body)) =
    fetch_text_with_status(app, &manifest_url, &user_agent, Some("application/json")).await
  {
    if let Ok(manifest) = serde_json::from_str::<LatestManifest>(&body) {
      if let Some(res) = manifest_to_update_result(app, &current_version, platform_key, manifest) {
        return Ok(res);
      }
    }
  }

  let api_url = format!("{GITHUB_LATEST_API_URL}?t={cache_bust}");
  let (status, body) = fetch_text_with_status(
    app,
    &api_url,
    &user_agent,
    Some("application/vnd.github+json"),
  )
  .await?;

  if status == 404 {
    return Ok(UpdateCheckResult {
      current_version: current_version.clone(),
      latest_version: current_version,
      has_update: false,
      release_notes: "当前仓库尚未发布任何 GitHub Release 版本。".to_string(),
      pub_date: None,
      download_url: None,
      sha256: None,
      filename: None,
      size: None,
      release_page_url: RELEASES_PAGE_URL.to_string(),
    });
  }

  if !(200..=299).contains(&status) {
    return Err(format!("检查更新失败（GitHub API HTTP {status}）"));
  }

  let release: GithubRelease =
    serde_json::from_str(&body).map_err(|e| format!("解析更新信息失败: {e}"))?;
  Ok(github_release_to_update_result(
    &current_version,
    platform_key,
    &release,
  ))
}

#[cfg(desktop)]
fn emit_progress(
  app: &AppHandle,
  stage: &str,
  downloaded: u64,
  total: Option<u64>,
  percent: Option<u8>,
  message: &str,
) {
  let _ = app.emit(
    "update-progress",
    UpdateProgressEvent {
      stage: stage.to_string(),
      downloaded,
      total,
      percent,
      message: message.to_string(),
    },
  );
}

#[cfg(desktop)]
async fn download_to_updates_cache(
  app: &AppHandle,
  url: &str,
  expected_sha256: Option<&str>,
  filename: &str,
  user_agent: &str,
) -> Result<(std::path::PathBuf, u64), String> {
  use sha2::{Digest, Sha256};
  use std::io::Write;
  use tauri::Manager;

  let cache_root = app
    .path()
    .app_cache_dir()
    .map_err(|e| format!("获取缓存目录失败: {e}"))?;
  let updates_dir = cache_root.join("updates");
  std::fs::create_dir_all(&updates_dir).map_err(|e| format!("创建更新目录失败: {e}"))?;

  let dest_path = updates_dir.join(filename);
  // No digest, no download: previously a missing digest silently
  // skipped verification and the unverified ZIP was installed. The
  // caller resolves the .sha256.txt fallback before calling; if it
  // still has nothing, refuse here as a second line of defence.
  let expected_hex = extract_sha256_digest(expected_sha256)
    .ok_or_else(|| "缺少 SHA-256 校验值，已拒绝下载更新包".to_string())?;

  if dest_path.is_file() {
    if let Ok(actual) = compute_file_sha256_hex(&dest_path) {
      if actual == expected_hex {
        let len = std::fs::metadata(&dest_path).map(|m| m.len()).unwrap_or(0);
        return Ok((dest_path, len));
      }
    }
  }

  let part_path = updates_dir.join(format!("{filename}.part"));
  let _ = std::fs::remove_file(&part_path);

  emit_progress(app, "downloading", 0, None, Some(0), "正在连接下载服务器...");

  let client = build_http_client(user_agent, 600)?;
  let mut resp = client
    .get(url)
    .send()
    .await
    .map_err(|e| format!("下载更新包失败: {e}"))?;

  if resp.url().scheme() != "https"
    || !resp
      .url()
      .host_str()
      .is_some_and(is_allowed_github_host)
  {
    return Err("下载响应重定向到了非 GitHub 的 HTTPS 地址".to_string());
  }
  if !resp.status().is_success() {
    return Err(format!("下载更新包失败（HTTP {}）", resp.status().as_u16()));
  }

  let total = resp.content_length().filter(|&n| n > 0);
  let mut file =
    std::fs::File::create(&part_path).map_err(|e| format!("创建临时更新文件失败: {e}"))?;
  let mut hasher = Sha256::new();
  let mut downloaded: u64 = 0;
  let mut last_emit = std::time::Instant::now();
  let mut last_percent: Option<u8> = None;

  while let Some(chunk) = resp
    .chunk()
    .await
    .map_err(|e| {
      let _ = std::fs::remove_file(&part_path);
      format!("读取下载数据失败: {e}")
    })?
  {
    file.write_all(&chunk).map_err(|e| {
      let _ = std::fs::remove_file(&part_path);
      format!("写入临时更新文件失败: {e}")
    })?;
    hasher.update(&chunk);
    downloaded = downloaded.saturating_add(chunk.len() as u64);

    let pct = total.map(|t| ((downloaded.saturating_mul(100)) / t).min(100) as u8);
    if last_emit.elapsed() >= std::time::Duration::from_millis(150) || (pct.is_some() && pct != last_percent) {
      last_emit = std::time::Instant::now();
      last_percent = pct;
      emit_progress(app, "downloading", downloaded, total, pct, "正在下载更新包...");
    }
  }

  file.flush().map_err(|e| format!("刷新缓存失败: {e}"))?;
  drop(file);

  emit_progress(
    app,
    "verifying",
    downloaded,
    total.or(Some(downloaded)),
    Some(100),
    "正在校验更新包完整性...",
  );

  let actual_hex = format!("{:x}", hasher.finalize());
  if actual_hex != expected_hex {
    let _ = std::fs::remove_file(&part_path);
    return Err("更新包 SHA-256 校验失败，请重试".to_string());
  }

  if dest_path.exists() {
    let _ = std::fs::remove_file(&dest_path);
  }
  std::fs::rename(&part_path, &dest_path).map_err(|e| {
    let _ = std::fs::remove_file(&part_path);
    format!("保存更新包失败: {e}")
  })?;

  if let Ok(entries) = std::fs::read_dir(&updates_dir) {
    for entry in entries.flatten() {
      let p = entry.path();
      if p != dest_path {
        if p.is_dir() {
          let _ = std::fs::remove_dir_all(&p);
        } else {
          let _ = std::fs::remove_file(&p);
        }
      }
    }
  }

  Ok((dest_path, downloaded))
}

#[cfg(desktop)]
fn compute_file_sha256_hex(path: &std::path::Path) -> Result<String, std::io::Error> {
  use sha2::{Digest, Sha256};
  use std::io::Read;

  let mut file = std::fs::File::open(path)?;
  let mut hasher = Sha256::new();
  let mut buf = [0u8; 16 * 1024];
  loop {
    let n = file.read(&mut buf)?;
    if n == 0 {
      break;
    }
    hasher.update(&buf[..n]);
  }
  Ok(format!("{:x}", hasher.finalize()))
}

#[cfg(target_os = "macos")]
fn find_current_app_bundle() -> Option<std::path::PathBuf> {
  let exe = std::env::current_exe().ok()?;
  let mut cur = exe.as_path();
  while let Some(parent) = cur.parent() {
    if parent
      .extension()
      .and_then(|s| s.to_str())
      .map(|ext| ext.eq_ignore_ascii_case("app"))
      .unwrap_or(false)
    {
      return Some(parent.to_path_buf());
    }
    cur = parent;
  }
  None
}

#[cfg(target_os = "macos")]
fn has_write_permission(dir: &std::path::Path) -> bool {
  let probe = dir.join(format!(".maam-write-probe-{}", std::process::id()));
  match std::fs::OpenOptions::new()
    .write(true)
    .create_new(true)
    .open(&probe)
  {
    Ok(_) => {
      let _ = std::fs::remove_file(&probe);
      true
    }
    Err(_) => false,
  }
}

#[cfg(target_os = "macos")]
async fn install_macos_update(
  app: &AppHandle,
  dest_path: &std::path::Path,
  downloaded: u64,
) -> Result<InstallUpdateOutcome, String> {
  let lower_name = dest_path
    .file_name()
    .and_then(|n| n.to_str())
    .unwrap_or("")
    .to_ascii_lowercase();

  if lower_name.ends_with(".dmg") {
    open::that_detached(dest_path).map_err(|e| format!("打开 DMG 安装包失败: {e}"))?;
    let msg = "已打开 DMG 镜像，请将应用拖入 Applications 完成覆盖安装";
    emit_progress(app, "ready", downloaded, Some(downloaded), Some(100), msg);
    return Ok(InstallUpdateOutcome {
      status: "installer_launched".to_string(),
      message: msg.to_string(),
    });
  }

  emit_progress(
    app,
    "installing",
    downloaded,
    Some(downloaded),
    Some(100),
    "正在解压新版本应用...",
  );

  let parent_dir = dest_path
    .parent()
    .ok_or_else(|| "更新包路径异常".to_string())?
    .to_path_buf();
  let extract_dir = parent_dir.join(format!(
    "extract-{}",
    std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .map(|d| d.as_secs())
      .unwrap_or(0)
  ));
  let archive_path = dest_path.to_path_buf();
  let extract_dir_for_task = extract_dir.clone();

  let extracted_app = tokio::task::spawn_blocking(move || -> Result<std::path::PathBuf, String> {
    if extract_dir_for_task.exists() {
      let _ = std::fs::remove_dir_all(&extract_dir_for_task);
    }
    std::fs::create_dir_all(&extract_dir_for_task)
      .map_err(|e| format!("创建解压目录失败: {e}"))?;

    let status = std::process::Command::new("/usr/bin/tar")
      .arg("-xzf")
      .arg(&archive_path)
      .arg("-C")
      .arg(&extract_dir_for_task)
      .status()
      .map_err(|e| format!("调用 tar 解压失败: {e}"))?;

    if !status.success() {
      return Err("解压更新压缩包失败".to_string());
    }

    let mut found_app = None;
    for entry in std::fs::read_dir(&extract_dir_for_task)
      .map_err(|e| format!("扫描解压目录失败: {e}"))?
      .flatten()
    {
      let p = entry.path();
      if p.is_dir()
        && p
          .extension()
          .and_then(|s| s.to_str())
          .map(|ext| ext.eq_ignore_ascii_case("app"))
          .unwrap_or(false)
      {
        found_app = Some(p);
        break;
      }
    }

    let app_bundle = found_app.ok_or_else(|| "更新包中未找到 .app 应用目录".to_string())?;
    let _ = std::process::Command::new("/usr/bin/xattr")
      .args(["-dr", "com.apple.quarantine"])
      .arg(&app_bundle)
      .status();
    Ok(app_bundle)
  })
  .await
  .map_err(|e| format!("解压任务中断: {e}"))??;

  let Some(current_app) = find_current_app_bundle() else {
    open::that_detached(&extract_dir).map_err(|e| format!("打开新版本目录失败: {e}"))?;
    let msg = "当前处于开发运行模式，已解压新版本到目录，请手动替换";
    emit_progress(app, "ready", downloaded, Some(downloaded), Some(100), msg);
    return Ok(InstallUpdateOutcome {
      status: "installer_launched".to_string(),
      message: msg.to_string(),
    });
  };

  let app_parent = current_app
    .parent()
    .ok_or_else(|| "无法定位当前应用所在目录".to_string())?;
  if !has_write_permission(app_parent) {
    open::that_detached(&extract_dir).map_err(|e| format!("打开新版本目录失败: {e}"))?;
    let msg = "当前应用目录无写入权限，已打开新版本所在目录，请手动拖入替换";
    emit_progress(app, "ready", downloaded, Some(downloaded), Some(100), msg);
    return Ok(InstallUpdateOutcome {
      status: "installer_launched".to_string(),
      message: msg.to_string(),
    });
  }

  let swap_script = r#"pid="$1"
src_app="$2"
dst_app="$3"
extract_dir="$4"
i=0
while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 100 ]; do
  sleep 0.1
  i=$((i + 1))
done
backup="${dst_app}.maam-backup.$$"
rm -rf "$backup" 2>/dev/null || true
if [ -e "$dst_app" ]; then
  mv "$dst_app" "$backup" || exit 1
fi
if mv "$src_app" "$dst_app"; then
  rm -rf "$backup" "$extract_dir" 2>/dev/null || true
  /usr/bin/xattr -dr com.apple.quarantine "$dst_app" 2>/dev/null || true
  /usr/bin/open -n "$dst_app"
else
  if [ -e "$backup" ] && [ ! -e "$dst_app" ]; then
    mv "$backup" "$dst_app" 2>/dev/null || true
  fi
  exit 1
fi"#;

  std::process::Command::new("/bin/sh")
    .arg("-c")
    .arg(swap_script)
    .arg("_")
    .arg(std::process::id().to_string())
    .arg(&extracted_app)
    .arg(&current_app)
    .arg(&extract_dir)
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null())
    .spawn()
    .map_err(|e| format!("启动覆盖更新进程失败: {e}"))?;

  let msg = "更新已就绪，正在重启应用...";
  emit_progress(app, "ready", downloaded, Some(downloaded), Some(100), msg);

  let app_clone = app.clone();
  tauri::async_runtime::spawn(async move {
    tokio::time::sleep(std::time::Duration::from_millis(350)).await;
    app_clone.exit(0);
  });

  Ok(InstallUpdateOutcome {
    status: "restarting".to_string(),
    message: msg.to_string(),
  })
}

#[cfg(windows)]
async fn install_windows_update(
  app: &AppHandle,
  dest_path: &std::path::Path,
  downloaded: u64,
) -> Result<InstallUpdateOutcome, String> {
  let lower_name = dest_path
    .file_name()
    .and_then(|n| n.to_str())
    .unwrap_or("")
    .to_ascii_lowercase();
  if !lower_name.ends_with(".zip") {
    return Err("不支持的 Windows 更新包格式（应为便携 ZIP）".to_string());
  }

  emit_progress(
    app,
    "installing",
    downloaded,
    Some(downloaded),
    Some(100),
    "正在解压便携更新包...",
  );

  // 解压到更新缓存目录下的 extract 子目录，定位新版 exe 与 sing-box.exe。
  let extract_dir = dest_path
    .parent()
    .map(|d| d.join("extract"))
    .ok_or_else(|| "更新包路径无效".to_string())?;
  let zip_path = dest_path.to_path_buf();
  let extract_dir_task = extract_dir.clone();
  let (new_exe, new_singbox) = tokio::task::spawn_blocking(move || {
    if extract_dir_task.exists() {
      let _ = std::fs::remove_dir_all(&extract_dir_task);
    }
    std::fs::create_dir_all(&extract_dir_task)
      .map_err(|e| format!("创建解压目录失败: {e}"))?;
    let file = std::fs::File::open(&zip_path).map_err(|e| format!("打开更新包失败: {e}"))?;
    let mut archive =
      zip::ZipArchive::new(file).map_err(|e| format!("解析更新包失败: {e}"))?;
    archive
      .extract(&extract_dir_task)
      .map_err(|e| format!("解压更新包失败: {e}"))?;
    fn find_file(dir: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
      let direct = dir.join(name);
      if direct.is_file() {
        return Some(direct);
      }
      let entries = std::fs::read_dir(dir).ok()?;
      for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
          if let Some(found) = find_file(&path, name) {
            return Some(found);
          }
        }
      }
      None
    }
    let exe = find_file(&extract_dir_task, "multi-agent-account-manager.exe")
      .ok_or_else(|| "更新包中未找到 multi-agent-account-manager.exe".to_string())?;
    let singbox = find_file(&extract_dir_task, "sing-box.exe");
    Ok::<_, String>((exe, singbox))
  })
  .await
  .map_err(|e| format!("解压任务失败: {e}"))??;

  let current_exe =
    std::env::current_exe().map_err(|e| format!("获取当前程序路径失败: {e}"))?;
  let install_dir = current_exe
    .parent()
    .ok_or_else(|| "当前程序目录无效".to_string())?
    .to_path_buf();

  // Write the PowerShell helper: wait for this process to exit,
  // swap exe + sing-box.exe (data dir untouched), restart.
  //
  // Paths are passed as command-line parameters, NOT interpolated
  // into the script text. The old version embedded them in a UTF-8
  // (no BOM) .ps1, which Windows PowerShell 5.1 decodes as the ANSI
  // code page (GBK on zh-CN), so any Chinese character in the
  // install/cache path turned into mojibake and the copy failed.
  // Command-line arguments travel as Unicode, and the script body
  // below is pure ASCII; a UTF-8 BOM is still written as a belt-and-
  // braces measure for PS 5.1.
  //
  // Failure handling: the old exe is renamed to .bak before the new
  // one is copied in. Any failure after that restores the .bak and
  // restarts the old version, and every step is logged to
  // apply-update.log next to the exe -- previously a failed copy
  // (ErrorActionPreference=Stop) just left the app gone, silently.
  // The .bak files are kept after a successful update (cleaned up
  // at the start of the next one) so a new build that crashes on
  // launch can still be rolled back by hand.
  let pid = std::process::id();
  let log_path = install_dir.join("apply-update.log");
  let script = r#"param(
  [int]$TargetPid,
  [string]$NewExe,
  [string]$CurExe,
  [string]$InstallDir,
  [string]$NewSingbox = '',
  [string]$LogPath = ''
)
$ErrorActionPreference = 'Stop'
function Write-Log([string]$Message) {
  if (-not $LogPath) { return }
  try {
    $line = (Get-Date -Format 'yyyy-MM-dd HH:mm:ss') + ' ' + $Message
    Add-Content -LiteralPath $LogPath -Value $line -Encoding UTF8
  } catch {}
}
$bakExe = "$CurExe.bak"
$singboxDst = Join-Path $InstallDir 'sing-box.exe'
$bakSingbox = "$singboxDst.bak"
$touched = $false
try {
  Write-Log "apply-update start pid=$TargetPid new=$NewExe cur=$CurExe"
  try { Wait-Process -Id $TargetPid -Timeout 120 -ErrorAction SilentlyContinue } catch {}
  if (Get-Process -Id $TargetPid -ErrorAction SilentlyContinue) {
    # Old instance never exited; do not touch any file and do not
    # start a second instance. The running app stays as-is.
    Write-Log 'old process still running after 120s, aborting update'
    exit 1
  }
  Start-Sleep -Milliseconds 500
  if (Test-Path -LiteralPath $bakExe) { Remove-Item -LiteralPath $bakExe -Force }
  $touched = $true
  if (Test-Path -LiteralPath $CurExe) {
    Move-Item -LiteralPath $CurExe -Destination $bakExe -Force
    Write-Log 'old exe renamed to .bak'
  }
  Copy-Item -LiteralPath $NewExe -Destination $CurExe -Force
  Write-Log 'new exe copied'
  if ($NewSingbox -and (Test-Path -LiteralPath $NewSingbox)) {
    try {
      if (Test-Path -LiteralPath $bakSingbox) { Remove-Item -LiteralPath $bakSingbox -Force }
      if (Test-Path -LiteralPath $singboxDst) {
        Move-Item -LiteralPath $singboxDst -Destination $bakSingbox -Force
      }
      Copy-Item -LiteralPath $NewSingbox -Destination $singboxDst -Force
      Write-Log 'sing-box updated'
    } catch {
      # sing-box may still be running/locked; keeping the old one is
      # non-fatal, the proxy pool just uses the previous build.
      Write-Log ('sing-box update failed (non-fatal): ' + $_.Exception.Message)
      if ((Test-Path -LiteralPath $bakSingbox) -and -not (Test-Path -LiteralPath $singboxDst)) {
        try {
          Move-Item -LiteralPath $bakSingbox -Destination $singboxDst -Force
          Write-Log 'old sing-box restored from .bak'
        } catch {
          Write-Log ('sing-box restore failed: ' + $_.Exception.Message)
        }
      }
    }
  }
  Write-Log 'starting updated app'
  Start-Process -FilePath $CurExe -WorkingDirectory $InstallDir
  Write-Log 'apply-update done'
} catch {
  Write-Log ('apply-update FAILED: ' + $_.Exception.Message)
  if ($touched) {
    try {
      if (Test-Path -LiteralPath $bakExe) {
        if (Test-Path -LiteralPath $CurExe) { Remove-Item -LiteralPath $CurExe -Force }
        Move-Item -LiteralPath $bakExe -Destination $CurExe -Force
        Write-Log 'old exe restored from .bak'
      }
    } catch {
      Write-Log ('exe restore failed: ' + $_.Exception.Message)
    }
    try {
      if (Test-Path -LiteralPath $CurExe) {
        Start-Process -FilePath $CurExe -WorkingDirectory $InstallDir
        Write-Log 'restarted rolled-back app'
      }
    } catch {
      Write-Log ('restart after rollback failed: ' + $_.Exception.Message)
    }
  }
}
"#;
  debug_assert!(script.is_ascii());
  let script_path = extract_dir.join("apply-update.ps1");
  let mut script_bytes = vec![0xEF, 0xBB, 0xBF];
  script_bytes.extend_from_slice(script.as_bytes());
  std::fs::write(&script_path, script_bytes)
    .map_err(|e| format!("写入更新助手脚本失败: {e}"))?;

  std::process::Command::new("powershell.exe")
    .args([
      "-NoProfile",
      "-ExecutionPolicy",
      "Bypass",
      "-WindowStyle",
      "Hidden",
      "-File",
    ])
    .arg(&script_path)
    .arg("-TargetPid")
    .arg(pid.to_string())
    .arg("-NewExe")
    .arg(&new_exe)
    .arg("-CurExe")
    .arg(&current_exe)
    .arg("-InstallDir")
    .arg(&install_dir)
    .arg("-NewSingbox")
    .arg(
      new_singbox
        .as_deref()
        .unwrap_or_else(|| std::path::Path::new("")),
    )
    .arg("-LogPath")
    .arg(&log_path)
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null())
    .spawn()
    .map_err(|e| format!("启动更新助手失败: {e}"))?;

  let msg = "更新已就绪，正在重启应用（data 数据目录保留不动）...";
  emit_progress(app, "ready", downloaded, Some(downloaded), Some(100), msg);

  let app_clone = app.clone();
  tauri::async_runtime::spawn(async move {
    tokio::time::sleep(std::time::Duration::from_millis(350)).await;
    app_clone.exit(0);
  });

  Ok(InstallUpdateOutcome {
    status: "restarting".to_string(),
    message: msg.to_string(),
  })
}

/// Resolve the expected SHA-256 for a desktop update package.
///
/// The GitHub API normally supplies the asset digest, but older
/// releases (or a manifest without the field) may not. In that case
/// fall back to the `<asset>.sha256.txt` sidecar this fork's portable
/// workflow publishes next to the ZIP, fetched from the same
/// validated own-repo URL. If neither source yields a digest, return
/// an error instead of installing an unverified package.
#[cfg(desktop)]
async fn resolve_expected_sha256(
  app: &AppHandle,
  validated_url: &Url,
  provided: Option<&str>,
  user_agent: &str,
) -> Result<String, String> {
  if let Some(hex) = extract_sha256_digest(provided) {
    return Ok(hex);
  }
  let mut sidecar = validated_url.clone();
  sidecar.set_path(&format!("{}.sha256.txt", validated_url.path()));
  let (status, body) =
    fetch_text_with_status(app, sidecar.as_str(), user_agent, Some("text/plain"))
      .await
      .map_err(|e| format!("更新包缺少 SHA-256 校验值，且读取 .sha256.txt 失败: {e}"))?;
  if !(200..=299).contains(&status) {
    return Err(format!(
      "更新包缺少 SHA-256 校验值，且 .sha256.txt 不存在（HTTP {status}），已拒绝安装未校验的更新包"
    ));
  }
  // Sidecar format written by the workflow: "<hex>  <filename>".
  body
    .split_whitespace()
    .next()
    .and_then(|token| extract_sha256_digest(Some(token)))
    .ok_or_else(|| "更新包的 .sha256.txt 内容无效，已拒绝安装未校验的更新包".to_string())
}

pub async fn download_and_install_update(
  app: &AppHandle,
  req: InstallUpdateRequest,
) -> Result<InstallUpdateOutcome, String> {
  let validated_url = validate_download_url(&req.download_url)?;
  let _guard = UpdateLockGuard::try_acquire()?;
  let current_version = APP_VERSION.to_string();
  let user_agent = format!("multi-agent-account-manager/{current_version}");
  let fallback_name = default_filename_for_platform(&req.version, validated_url.as_str());
  let filename = sanitize_filename(req.filename.as_deref(), &fallback_name);

  #[cfg(target_os = "android")]
  {
    let sha = extract_sha256_digest(req.sha256.as_deref());
    let res = crate::platform::mobile::download_and_install_apk(
      app,
      validated_url.as_str(),
      sha.as_deref(),
      &filename,
      &user_agent,
    )
    .await?;
    Ok(InstallUpdateOutcome {
      status: res.status,
      message: res.message,
    })
  }

  #[cfg(target_os = "ios")]
  {
    let _ = (filename, user_agent);
    crate::platform::mobile::open_external_url(app, validated_url.as_str()).await?;
    Ok(InstallUpdateOutcome {
      status: "installer_launched".to_string(),
      message: "已在 Safari 打开新版 IPA 下载地址，下载后请通过自签工具覆盖安装".to_string(),
    })
  }

  #[cfg(desktop)]
  {
    let expected_sha256 =
      match resolve_expected_sha256(app, &validated_url, req.sha256.as_deref(), &user_agent)
        .await
      {
        Ok(hex) => hex,
        Err(err) => {
          emit_progress(app, "error", 0, None, None, &err);
          return Err(err);
        }
      };
    let (dest_path, downloaded) = match download_to_updates_cache(
      app,
      validated_url.as_str(),
      Some(&expected_sha256),
      &filename,
      &user_agent,
    )
    .await
    {
      Ok(pair) => pair,
      Err(err) => {
        emit_progress(app, "error", 0, None, None, &err);
        return Err(err);
      }
    };

    #[cfg(target_os = "macos")]
    {
      match install_macos_update(app, &dest_path, downloaded).await {
        Ok(outcome) => Ok(outcome),
        Err(err) => {
          emit_progress(app, "error", downloaded, Some(downloaded), None, &err);
          Err(err)
        }
      }
    }

    #[cfg(windows)]
    {
      match install_windows_update(app, &dest_path, downloaded).await {
        Ok(outcome) => Ok(outcome),
        Err(err) => {
          emit_progress(app, "error", downloaded, Some(downloaded), None, &err);
          Err(err)
        }
      }
    }

    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
      open::that_detached(&dest_path).map_err(|e| format!("打开更新文件失败: {e}"))?;
      let msg = "已下载更新包并打开文件";
      emit_progress(app, "ready", downloaded, Some(downloaded), Some(100), msg);
      Ok(InstallUpdateOutcome {
        status: "installer_launched".to_string(),
        message: msg.to_string(),
      })
    }
  }
}

pub async fn open_external_url(app: &AppHandle, raw_url: &str) -> Result<(), String> {
  let parsed = Url::parse(raw_url.trim()).map_err(|_| "无效的链接地址".to_string())?;
  if parsed.scheme() != "https" {
    return Err("仅支持打开 HTTPS 链接".to_string());
  }

  #[cfg(desktop)]
  {
    let _ = app;
    crate::platform::open_external_browser(parsed.as_str())
  }

  #[cfg(mobile)]
  {
    crate::platform::mobile::open_external_url(app, parsed.as_str()).await
  }
}


#[cfg(test)]
mod tests {
  use super::*;

  fn release(tag: &str, asset: &str) -> GithubRelease {
    GithubRelease {
      tag_name: tag.to_string(),
      draft: false,
      prerelease: false,
      body: None,
      published_at: None,
      html_url: None,
      assets: vec![GithubAsset {
        name: asset.to_string(),
        browser_download_url: format!(
          "https://github.com/RayleanB/multi-agent-account-manager/releases/download/{tag}/{asset}"
        ),
        size: 1,
        digest: None,
      }],
    }
  }

  #[test]
  fn platform_tags_clean_to_version() {
    assert_eq!(clean_version("android-v0.9.5.23"), "0.9.5.23");
    assert_eq!(clean_version("portable-v0.9.5.23"), "0.9.5.23");
    assert!(is_newer_version("0.9.5.21", "android-v0.9.5.23"));
  }

  fn unified_release(tag: &str) -> GithubRelease {
    let mut r = release(tag, "Diehao-Portable-v0.9.5.23-windows-x64.zip");
    r.assets.push(GithubAsset {
      name: "Diehao-v0.9.5.23-android-arm64.apk".to_string(),
      browser_download_url: format!(
        "https://github.com/RayleanB/multi-agent-account-manager/releases/download/{tag}/Diehao-v0.9.5.23-android-arm64.apk"
      ),
      size: 1,
      digest: None,
    });
    r
  }

  #[test]
  fn unified_release_serves_both_platforms_by_asset_type() {
    let releases = vec![
      release("portable-v0.9.5.23", "Diehao-Portable-v0.9.5.23-windows-x64.zip"),
      release("android-v0.9.5.23", "Diehao-v0.9.5.23-android-arm64.apk"),
      unified_release("v0.9.5.23"),
    ];
    let win = select_platform_release(&releases, "windows").unwrap();
    assert_eq!(win.tag_name, "v0.9.5.23");
    let win_result = github_release_to_update_result("0.9.5.23", "windows", win);
    assert!(win_result.has_update);
    assert!(win_result.download_url.unwrap().ends_with(".zip"));
    let and = select_platform_release(&releases, "android").unwrap();
    assert_eq!(and.tag_name, "v0.9.5.23");
    let and_result = github_release_to_update_result("0.9.5.23", "android", and);
    assert!(and_result.has_update);
    assert!(and_result.download_url.unwrap().ends_with(".apk"));
    assert_eq!(clean_version("v0.9.5.23"), "0.9.5.23");
  }

  #[test]
  fn android_ignores_newer_portable_release() {
    let releases = vec![
      release("portable-v0.9.5.99", "Diehao-Portable-v0.9.5.99-windows-x64.zip"),
      release("android-v0.9.5.21", "Diehao-v0.9.5.21-android-arm64.apk"),
      release("android-v0.9.5.23", "Diehao-v0.9.5.23-android-arm64.apk"),
    ];
    let selected = select_platform_release(&releases, "android").unwrap();
    assert_eq!(selected.tag_name, "android-v0.9.5.23");
    let result = github_release_to_update_result("0.9.5.21", "android", selected);
    assert!(result.has_update);
    assert!(result.download_url.unwrap().ends_with(".apk"));
  }
}
