//! Optional external TailRemote host integration (downloaded on demand, never statically linked).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::paths::AppPaths;
use crate::{Error, Result};

pub const VERSION: &str = "2.1.0";
pub const DEFAULT_PORT: u16 = 7443;
pub const DEFAULT_DIRECT_PORT: u16 = 7444;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TailRemoteStatus {
    pub host_supported: bool,
    pub download_supported: bool,
    pub installed: bool,
    pub managed: bool,
    pub version: Option<String>,
    pub running: bool,
    pub direct_enabled: bool,
    pub url: Option<String>,
    pub direct_url: Option<String>,
    pub direct_urls: Vec<String>,
    pub port: Option<u16>,
    pub needs_permission: bool,
    pub detail: Option<String>,
    pub error: Option<String>,
}

pub fn release_asset() -> Option<(&'static str, &'static str)> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some((
            "TailRemote-2.1.0-windows-x64.zip",
            "67fe36f4b7b845783349549b4cbf426e1db182439bc975a5def16dafd417dab6",
        )),
        ("macos", "aarch64") => Some((
            "TailRemote-2.1.0-arm64.zip",
            "3f8b22affcfd2f000ec3422c2941770bf74dd6f224bb820fd319bad13418ad12",
        )),
        _ => None,
    }
}

pub fn host_supported() -> bool {
    release_asset().is_some()
        || (cfg!(target_os = "linux")
            && cfg!(target_arch = "x86_64")
            && find_system_binary().is_some())
}

fn find_in_dir_recursive(dir: &Path, names: &[&str], depth: usize) -> Option<PathBuf> {
    if depth > 4 || !dir.is_dir() {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            if let Some(file_name) = path.file_name().and_then(|s| s.to_str())
                && names.iter().any(|n| n.eq_ignore_ascii_case(file_name))
            {
                return Some(path);
            }
        } else if path.is_dir() {
            subdirs.push(path);
        }
    }
    for sub in subdirs {
        if let Some(found) = find_in_dir_recursive(&sub, names, depth + 1) {
            return Some(found);
        }
    }
    None
}

fn find_in_path(names: &[&str]) -> Option<PathBuf> {
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn find_system_binary() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(found) = find_in_path(&["tailremote.com", "tailremote.exe", "TailRemote.exe"]) {
            return Some(found);
        }
        if let Some(local_app) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            let dir = local_app.join("Programs").join("TailRemote");
            for name in ["tailremote.com", "TailRemote.exe"] {
                let p = dir.join(name);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        if let Some(pf) = std::env::var_os("ProgramFiles").map(PathBuf::from) {
            let dir = pf.join("TailRemote");
            for name in ["tailremote.com", "TailRemote.exe"] {
                let p = dir.join(name);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(found) = find_in_path(&["tailremote", "TailRemote"]) {
            return Some(found);
        }
        for root in [
            PathBuf::from("/Applications/TailRemote.app/Contents/MacOS/TailRemote"),
            directories::UserDirs::new()
                .map(|u| {
                    u.home_dir()
                        .join("Applications/TailRemote.app/Contents/MacOS/TailRemote")
                })
                .unwrap_or_default(),
        ] {
            if root.is_file() {
                return Some(root);
            }
        }
        None
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        find_in_path(&["tailremote"])
    }
}

pub fn resolve_binary(paths: &AppPaths) -> Option<(PathBuf, bool)> {
    let dir = paths.tailremote_dir();
    #[cfg(windows)]
    let managed = find_in_dir_recursive(
        &dir,
        &["tailremote.com", "TailRemote.exe", "tailremote.exe"],
        0,
    );
    #[cfg(target_os = "macos")]
    let managed = {
        let app_bin = dir.join("TailRemote.app/Contents/MacOS/TailRemote");
        if app_bin.is_file() {
            Some(app_bin)
        } else {
            find_in_dir_recursive(&dir, &["TailRemote", "tailremote"], 0)
        }
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let managed = find_in_dir_recursive(&dir, &["tailremote", "TailRemote"], 0);

    if let Some(bin) = managed {
        return Some((bin, true));
    }
    find_system_binary().map(|bin| (bin, false))
}

pub(crate) fn extract_zip_safely(bytes: &[u8], dest_dir: &Path) -> Result<()> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|_| Error::binary("TailRemote 压缩包格式无效"))?;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|_| Error::binary("读取 TailRemote 压缩包条目失败"))?;
        let Some(rel_path) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            return Err(Error::binary("TailRemote 压缩包包含不安全的路径"));
        };
        let target = dest_dir.join(&rel_path);
        if entry.is_dir() {
            std::fs::create_dir_all(&target).map_err(|e| crate::error::io_context(&target, e))?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| crate::error::io_context(parent, e))?;
        }
        let mut content = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut content)
            .map_err(|_| Error::binary("解压 TailRemote 文件失败"))?;
        crate::util::atomic_write(&target, &content)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_name = target.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let in_macos_bin = target
                .components()
                .any(|c| c.as_os_str() == std::ffi::OsStr::new("MacOS"));
            if in_macos_bin
                || file_name.eq_ignore_ascii_case("tailremote")
                || entry.unix_mode().is_some_and(|m| m & 0o111 != 0)
            {
                let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755));
            }
        }
    }
    Ok(())
}

pub(crate) async fn install_with_progress(
    paths: &AppPaths,
    network: &crate::updates::UpdateNetwork,
    cancel: &tokio_util::sync::CancellationToken,
    on_progress: impl FnMut(u64, Option<u64>, Option<u64>),
) -> Result<()> {
    let (asset, expected_sha) =
        release_asset().ok_or_else(|| Error::binary("当前平台暂不提供 TailRemote 官方下载包"))?;
    let url =
        format!("https://github.com/LewisOrton/tailremote/releases/download/v{VERSION}/{asset}");
    let client = network.client(Duration::from_secs(180))?;
    let response = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(Error::binary("下载已取消")),
        resp = client.get(&url).send() => resp?,
    }
    .error_for_status()?;
    let bytes = crate::updates::download_bytes_with_progress(response, cancel, on_progress).await?;
    let actual_sha = hex::encode(Sha256::digest(&bytes));
    if !actual_sha.eq_ignore_ascii_case(expected_sha) {
        return Err(Error::binary("TailRemote 安装包未通过 SHA-256 校验"));
    }

    let install_dir = paths.tailremote_dir();
    if let Some(parent) = install_dir.parent() {
        std::fs::create_dir_all(parent).map_err(|e| crate::error::io_context(parent, e))?;
    }
    let stage_dir =
        install_dir.with_file_name(format!("tailremote.stage-{}", crate::util::now_unix()));
    if stage_dir.exists() {
        let _ = std::fs::remove_dir_all(&stage_dir);
    }
    std::fs::create_dir_all(&stage_dir).map_err(|e| crate::error::io_context(&stage_dir, e))?;
    if let Err(err) = extract_zip_safely(&bytes, &stage_dir) {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(err);
    }
    if install_dir.exists() {
        std::fs::remove_dir_all(&install_dir)
            .map_err(|e| crate::error::io_context(&install_dir, e))?;
    }
    std::fs::rename(&stage_dir, &install_dir)
        .map_err(|e| crate::error::io_context(&install_dir, e))?;
    if resolve_binary(paths).is_none() {
        return Err(Error::binary("解压后未找到 TailRemote 可执行文件"));
    }
    Ok(())
}

pub fn uninstall(paths: &AppPaths) -> Result<()> {
    let _ = stop_host_blocking(paths);
    let dir = paths.tailremote_dir();
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| crate::error::io_context(&dir, e))?;
    }
    Ok(())
}

fn configure_cmd(cmd: &mut Command) {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
}

// Only the status command needs captured output. Drain both pipes while the
// process is running, and never relay raw CLI data from a failure.
async fn read_status(bin: &Path) -> Result<(bool, String)> {
    let mut cmd = Command::new(bin);
    configure_cmd(&mut cmd);
    cmd.arg("status")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = tokio::time::timeout(
        Duration::from_secs(8),
        tokio::process::Command::from(cmd)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| Error::other("查询 TailRemote 状态超时"))?
    .map_err(|_| Error::other("无法读取 TailRemote 状态"))?;
    let data = if output.stdout.iter().all(u8::is_ascii_whitespace) {
        output.stderr
    } else {
        output.stdout
    };
    let text =
        String::from_utf8(data).map_err(|_| Error::other("TailRemote 返回的状态格式无效"))?;
    Ok((output.status.success(), text))
}

async fn run_cli(bin: &Path, args: &[&str], timeout_secs: u64) -> Result<()> {
    let mut cmd = Command::new(bin);
    configure_cmd(&mut cmd);
    cmd.args(args);
    let status = tokio::time::timeout(
        Duration::from_secs(timeout_secs),
        tokio::process::Command::from(cmd)
            .kill_on_drop(true)
            .status(),
    )
    .await
    .map_err(|_| Error::other("TailRemote 命令执行超时"))?
    .map_err(|_| Error::other("无法执行 TailRemote，请检查组件安装"))?;
    if !status.success() {
        return Err(Error::other("TailRemote 操作失败，请在原生面板中检查状态"));
    }
    Ok(())
}

/// Accept only an unambiguous HTTP(S) origin, not a login or navigation URL.
/// Validate the raw authority first: URL normalization can hide userinfo,
/// backslashes, escaped labels, shorthand IPv4 and dot segments.
pub fn host_origin(raw: &str) -> Option<String> {
    if raw.len() > 320
        || !raw.is_ascii()
        || raw
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return None;
    }
    let (scheme, authority) = raw.strip_suffix('/').unwrap_or(raw).split_once("://")?;
    if !matches!(scheme, "http" | "https")
        || authority.is_empty()
        || authority.ends_with(':')
        || authority.contains(['@', '/', '?', '#', '%', '\\'])
    {
        return None;
    }
    let parsed = url::Url::parse(raw).ok()?;
    let host = parsed.host_str()?;
    let literal = authority.get(..host.len())?;
    if !literal.eq_ignore_ascii_case(host)
        || !matches!(authority.as_bytes().get(host.len()), None | Some(b':'))
        || parsed.port_or_known_default()? == 0
    {
        return None;
    }
    crate::system::terminal::validate_ssh_host(host.trim_matches(['[', ']'])).ok()?;
    Some(parsed.origin().ascii_serialization())
}

/// The clipboard and the displayed site share one allow-listed origin.
pub fn host_address(status: &TailRemoteStatus, mesh_ips: &[String]) -> Option<String> {
    if !status.running {
        return None;
    }
    if let Some(origin) = status.url.as_deref().and_then(host_origin) {
        return Some(origin);
    }
    if !status.direct_enabled {
        return None;
    }
    let mut candidates = status
        .direct_urls
        .iter()
        .chain(status.direct_url.iter())
        .filter_map(|s| host_origin(s));
    let fallback = candidates.clone().next();
    candidates
        .find(|site| {
            let Some(parsed) = url::Url::parse(site).ok() else {
                return false;
            };
            let ip = match parsed.host() {
                Some(url::Host::Ipv4(v4)) => std::net::IpAddr::V4(v4),
                Some(url::Host::Ipv6(v6)) => std::net::IpAddr::V6(v6),
                _ => return false,
            };
            mesh_ips
                .iter()
                .any(|s| s.parse::<std::net::IpAddr>() == Ok(ip))
        })
        .or(fallback)
}

pub fn mask_url_for_display(raw: &str, hide_ips: bool) -> String {
    let Some(site) = host_origin(raw) else {
        return "•••".into();
    };
    if !hide_ips {
        return site;
    }
    let Ok(parsed) = url::Url::parse(&site) else {
        return "•••".into();
    };
    let suffix = parsed
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    format!("{}://•••{suffix}", parsed.scheme())
}

fn extract_http_url(raw: &str) -> Option<String> {
    let token = raw
        .split_whitespace()
        .find(|token| token.starts_with("https://") || token.starts_with("http://"))?
        .trim_end_matches([',', ';', ')']);
    // Status may include a direct-access token. Rebuild from the authority only.
    let (scheme, rest) = token.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    host_origin(&format!("{scheme}://{authority}"))
}

fn extract_paren_port(raw: &str) -> Option<u16> {
    let after = raw.to_ascii_lowercase().split("port ").nth(1)?.to_owned();
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<u16>().ok().filter(|&p| p >= 1024)
}

fn push_direct_url(status: &mut TailRemoteStatus, url: String) {
    status.direct_enabled = true;
    if status.port.is_none()
        && let Ok(parsed) = url::Url::parse(&url)
        && let Some(port) = parsed.port()
    {
        status.port = Some(port);
    }
    if status.direct_url.is_none() {
        status.direct_url = Some(url.clone());
    }
    if !status.direct_urls.contains(&url) {
        status.direct_urls.push(url);
    }
}

pub fn parse_status_output(text: &str, managed: bool) -> TailRemoteStatus {
    let mut status = TailRemoteStatus {
        host_supported: host_supported(),
        download_supported: release_asset().is_some(),
        installed: true,
        managed,
        version: managed.then(|| VERSION.to_owned()),
        ..Default::default()
    };
    let mut saw_explicit_state = false;
    let mut action_required = false;
    let mut in_action_section = false;
    let mut in_direct_section = false;
    let mut has_action = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            in_action_section = false;
            in_direct_section = false;
            continue;
        }
        if in_action_section && let Some(item) = trimmed.strip_prefix("- ") {
            has_action |= !item.trim().is_empty();
            continue;
        }
        if in_direct_section && let Some(item) = trimmed.strip_prefix("- ") {
            if let Some(url) = extract_http_url(item) {
                push_direct_url(&mut status, url);
            }
            continue;
        }
        let Some((key, val)) = trimmed.split_once(':') else {
            continue;
        };
        let key_lc = key.trim().to_ascii_lowercase();
        let val = val.trim();
        in_action_section = key_lc == "action required";
        in_direct_section = matches!(key_lc.as_str(), "direct" | "direct url" | "direct_url");
        match key_lc.as_str() {
            "version" => {
                let version = val.strip_prefix('v').unwrap_or(val);
                if version.split('.').count() == 3
                    && version.split('.').all(|s| {
                        !s.is_empty() && s.len() <= 3 && s.bytes().all(|b| b.is_ascii_digit())
                    })
                {
                    status.version = Some(version.to_owned());
                }
            }
            "state" | "status" => {
                saw_explicit_state = true;
                let v = val.to_ascii_lowercase();
                if v.contains("not running")
                    || v.contains("stopped")
                    || v.contains("inactive")
                    || v.contains("down")
                {
                    status.running = false;
                } else if v.contains("running")
                    || v.contains("listening")
                    || v.contains("ready")
                    || v.contains("active")
                    || v == "up"
                    || v.contains("action required")
                {
                    status.running = true;
                    if v.contains("action required") {
                        action_required = true;
                    }
                }
            }
            "url" => {
                if let Some(url) = extract_http_url(val) {
                    if let Ok(parsed) = url::Url::parse(&url)
                        && let Some(port) = parsed.port()
                    {
                        status.port = Some(port);
                    }
                    status.url = Some(url);
                }
            }
            "direct" | "direct url" | "direct_url" => {
                let v = val.to_ascii_lowercase();
                if v.starts_with("enabled") {
                    status.direct_enabled = true;
                    if status.port.is_none()
                        && let Some(port) = extract_paren_port(val)
                    {
                        status.port = Some(port);
                    }
                }
                if let Some(url) = extract_http_url(val) {
                    push_direct_url(&mut status, url);
                }
            }
            "permissions" => {
                let v = val.to_ascii_lowercase();
                if v.contains("denied") || v.contains("required") || v.contains("missing") {
                    status.needs_permission = true;
                }
            }
            "lasterror" | "last_error" | "error" => {
                let v = val.to_ascii_lowercase();
                if !val.is_empty() && v != "none" && v != "-" {
                    status.error = Some("TailRemote 报告异常，请在原生面板中检查状态".into());
                }
            }
            _ => {}
        }
    }
    if !saw_explicit_state && (status.url.is_some() || status.direct_url.is_some()) {
        status.running = true;
    }
    if status.running && status.port.is_none() && !action_required {
        status.port = Some(if status.direct_enabled && status.url.is_none() {
            DEFAULT_DIRECT_PORT
        } else {
            DEFAULT_PORT
        });
    }
    if status.running
        && status.error.is_none()
        && status.url.is_none()
        && status.direct_url.is_none()
        && has_action
    {
        status.error = Some("请打开 TailRemote 原生面板完成设置".into());
    }
    status
}

pub async fn query_status(paths: &AppPaths) -> TailRemoteStatus {
    let base = TailRemoteStatus {
        host_supported: host_supported(),
        download_supported: release_asset().is_some(),
        ..Default::default()
    };
    let Some((bin, managed)) = resolve_binary(paths) else {
        return base;
    };
    match read_status(&bin).await {
        Ok((ok, output)) => {
            let trimmed = output.trim();
            if ok
                || trimmed.lines().any(|l| {
                    let lc = l.trim_start().to_ascii_lowercase();
                    lc.starts_with("status:") || lc.starts_with("state:")
                })
            {
                parse_status_output(trimmed, managed)
            } else {
                TailRemoteStatus {
                    installed: true,
                    managed,
                    version: managed.then(|| VERSION.to_owned()),
                    error: Some("无法读取 TailRemote 状态，请打开原生面板检查".into()),
                    ..base
                }
            }
        }
        Err(_) => TailRemoteStatus {
            installed: true,
            managed,
            version: managed.then(|| VERSION.to_owned()),
            error: Some("无法查询 TailRemote 状态，请检查组件安装".into()),
            ..base
        },
    }
}

pub async fn start_host(paths: &AppPaths) -> Result<TailRemoteStatus> {
    let (bin, _) =
        resolve_binary(paths).ok_or_else(|| Error::binary("尚未安装 TailRemote 组件"))?;
    #[cfg(all(unix, not(target_os = "macos")))]
    let args: &[&str] = &["up"];
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let args: &[&str] = &["start", "--headless"];
    run_cli(&bin, args, 15).await?;
    tokio::time::sleep(Duration::from_millis(250)).await;
    // A missing URL is not consent to enable a LAN/VPN listener.
    Ok(query_status(paths).await)
}

pub async fn stop_host(paths: &AppPaths) -> Result<TailRemoteStatus> {
    let (bin, _) =
        resolve_binary(paths).ok_or_else(|| Error::binary("尚未安装 TailRemote 组件"))?;
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = Command::new("systemctl")
            .args(["--user", "stop", "tailremote-host.service"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    run_cli(&bin, &["stop"], 10).await?;
    Ok(query_status(paths).await)
}

fn stop_host_blocking(paths: &AppPaths) -> Result<()> {
    let Some((bin, _)) = resolve_binary(paths) else {
        return Ok(());
    };
    let mut cmd = Command::new(&bin);
    cmd.arg("stop");
    configure_cmd(&mut cmd);
    let _ = cmd.status();
    Ok(())
}

pub fn open_panel(paths: &AppPaths) -> Result<()> {
    let (bin, _) =
        resolve_binary(paths).ok_or_else(|| Error::binary("尚未安装 TailRemote 组件"))?;
    // Request the native UI only. Process creation cannot prove the panel
    // opened or that an existing headless host exposes token management.
    let panel_error = || Error::other("无法打开面板，请直接在 TailRemote 应用中管理主机");
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let bundle = bin
            .ancestors()
            .find(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("app")))
            .ok_or_else(panel_error)?;
        let mut cmd = Command::new("/usr/bin/open");
        cmd.arg("-a").arg(bundle);
        cmd
    };
    #[cfg(windows)]
    let mut cmd = {
        let exe = bin.with_file_name("TailRemote.exe");
        if !exe.is_file() {
            return Err(panel_error());
        }
        Command::new(exe)
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut cmd = Command::new(bin);
        cmd.arg("panel");
        cmd
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|_| panel_error())
}

pub async fn wake_peer(paths: &AppPaths, target: &str) -> Result<()> {
    let trimmed = target.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.len() > 253
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
    {
        return Err(Error::config("唤醒目标格式无效"));
    }
    let (bin, _) =
        resolve_binary(paths).ok_or_else(|| Error::binary("请先安装 TailRemote 组件再执行唤醒"))?;
    run_cli(&bin, &["wake", trimmed], 12).await
}

pub fn build_peer_url(
    custom_url: &str,
    host: &str,
    discovered_port: Option<u16>,
    direct: bool,
) -> Result<String> {
    if !custom_url.is_empty() {
        return host_origin(custom_url).ok_or_else(|| {
            Error::config("请仅填写 HTTP 或 HTTPS 站点和端口，不含登录信息、路径或参数")
        });
    }
    let inner_host = host.trim().trim_start_matches('[').trim_end_matches(']');
    let validated = crate::system::terminal::validate_ssh_host(inner_host)?;
    let bracketed = if validated
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_ipv6())
    {
        format!("[{validated}]")
    } else {
        validated
    };
    let (scheme, default_port) = if direct {
        ("http", DEFAULT_DIRECT_PORT)
    } else {
        ("https", DEFAULT_PORT)
    };
    let port = discovered_port.unwrap_or(default_port);
    if port < 1024 {
        return Err(Error::config("远程桌面发现端口无效"));
    }
    host_origin(&format!("{scheme}://{bracketed}:{port}"))
        .ok_or_else(|| Error::config("无法确认远程桌面目标地址"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn parses_tailremote_status_output() {
        let output = "\
State: Running
Version: 2.0.0
URL: https://demo-host.example.ts.net:7443
Direct: http://192.0.2.10:7444/?token=fixture-only
Displays: 1
Permissions: Screen Recording granted
LastError: none
";
        let status = parse_status_output(output, true);
        assert!(status.installed && status.managed && status.running);
        assert_eq!(status.version.as_deref(), Some("2.0.0"));
        assert_eq!(status.port, Some(7443));
        assert_eq!(
            status.url.as_deref(),
            Some("https://demo-host.example.ts.net:7443")
        );
        assert_eq!(status.direct_url.as_deref(), Some("http://192.0.2.10:7444"));
        assert!(!status.needs_permission);
        assert!(status.error.is_none());

        let stopped = parse_status_output(
            "State: Stopped\nPermissions: Screen Recording required\n",
            false,
        );
        assert!(!stopped.running);
        assert!(stopped.needs_permission);

        let win_stopped = parse_status_output(
            "Status:   Not running\nPeers:    unavailable (Install Tailscale for Windows)\n\nAction required:\n  - TailRemote is not running. Run `tailremote start`.\n",
            true,
        );
        assert!(win_stopped.installed && !win_stopped.running);
        assert!(win_stopped.error.is_none());

        let win_action = parse_status_output(
            "Device:   demo-host\nVersion:  2.0.0\nStatus:   Action required\nURL:      (unavailable)\nDirect:   disabled\n\nAction required:\n  - Install Tailscale for Windows\n",
            true,
        );
        assert!(win_action.running);
        assert_eq!(win_action.port, None);
        assert!(win_action.error.is_some());

        let win_direct = parse_status_output(
            "Device:   demo-host\nVersion:  2.1.0\nStatus:   Ready\nURL:      (unavailable)\nDirect:   enabled (port 7444)\n  - http://192.0.2.10:7444/?token=fixture-a\n  - http://10.126.126.2:7444/?token=fixture-b\nDisplays:\n  - DISPLAY1\nSessions: none\nPeers:    unavailable (Install Tailscale for Windows)\n",
            true,
        );
        assert!(win_direct.running);
        assert!(win_direct.direct_enabled);
        assert_eq!(win_direct.version.as_deref(), Some("2.1.0"));
        assert_eq!(win_direct.port, Some(7444));
        assert_eq!(
            win_direct.direct_url.as_deref(),
            Some("http://192.0.2.10:7444")
        );
        assert_eq!(win_direct.direct_urls.len(), 2);
        assert!(win_direct.error.is_none());
    }

    #[test]
    fn builds_and_validates_peer_urls() {
        assert_eq!(
            build_peer_url("", "dev.example.ts.net", None, false).unwrap(),
            "https://dev.example.ts.net:7443"
        );
        assert_eq!(
            build_peer_url("", "10.126.126.5", None, true).unwrap(),
            "http://10.126.126.5:7444"
        );
        assert_eq!(
            build_peer_url("", "[fd7a:115c:a1e0::5]", Some(8443), false).unwrap(),
            "https://[fd7a:115c:a1e0::5]:8443"
        );
        assert_eq!(
            build_peer_url("https://demo.example/", "", None, false).unwrap(),
            "https://demo.example"
        );
        assert!(build_peer_url("", "demo.example", Some(80), false).is_err());
        for url in [
            "http://demo.example:7444/?token=fixture",
            "http://demo.example:7444/#fixture",
            "https://user:fixture@demo.example",
            "https://@demo.example",
            "https://demo.example/a/..",
            "https://demo.example/%2e",
            "https://demo.example/fixture",
            "https://demo.example:0",
            "https://demo.example\\fixture",
            "https://0x7f000001",
            "https://127.1",
            "https://demo.example\n",
            "http://%64emo.example/",
        ] {
            assert!(build_peer_url(url, "", None, false).is_err());
        }
        assert!(build_peer_url("file:///etc/passwd", "100.64.0.12", None, false).is_err());
        assert!(build_peer_url("javascript:alert(1)", "100.64.0.12", None, true).is_err());
    }

    #[test]
    fn cli_text_never_reaches_serialized_status_or_debug_output() {
        let status = parse_status_output(
            concat!(
                "State: running fixture-marker\nVersion: 2.1.0 fixture-marker\n",
                "URL: https://demo.example:7443/fixture-marker?key=fixture-marker\n",
                "Direct: enabled (port 7444)\n  - http://[2001:db8::1]:7444/#fixture-marker\n",
                "  - http://fixture-marker@demo.example:7444\n",
                "Sessions: fixture-marker\nDisplays: fixture-marker\nLastError: fixture-marker\n",
                "Action required:\n  - fixture-marker\n"
            ),
            false,
        );
        assert_eq!(status.url.as_deref(), Some("https://demo.example:7443"));
        assert_eq!(status.direct_urls, ["http://[2001:db8::1]:7444"]);
        assert!(status.version.is_none() && status.detail.is_none() && status.error.is_some());
        assert!(
            !serde_json::to_string(&status)
                .unwrap()
                .contains("fixture-marker")
        );
        assert!(!format!("{status:?}").contains("fixture-marker"));
        let action = parse_status_output(
            "State: Action required\nAction required:\n  - fixture-marker",
            false,
        );
        assert!(action.error.is_some());
        assert!(!format!("{action:?}").contains("fixture-marker"));
    }

    #[test]
    fn extract_zip_rejects_path_traversal() {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("../evil.exe", options).unwrap();
            zip.write_all(b"nope").unwrap();
            zip.finish().unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        assert!(extract_zip_safely(cursor.get_ref(), dir.path()).is_err());
    }
}
