//! Windows first-run setup wizard.
//!
//! The wizard only runs on Windows. It collects the minimum configuration,
//! writes `config.json`, optionally installs the service from a stable copy of
//! the executable, waits for `/healthz`, then shows the address and the
//! one-time setup token.

#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::cmp::Ordering;
use std::io::{self, IsTerminal, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::platform;
use crate::service;

const DEFAULT_PORT: u16 = 8080;
const DEFAULT_LISTEN: &str = "0.0.0.0";
const DEFAULT_DATA_DIR: &str = r"C:\ProgramData\FileHub";
const INSTALL_DIR: &str = r"C:\Program Files\FileHub";
const TOKEN_FILE: &str = "setup-token.txt";
const FIREWALL_RULE: &str = "FileHub";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpgradeOutcome {
    Upgraded,
    UpToDate,
    Declined,
    Failed,
}

pub enum Outcome {
    /// Nothing left for the caller to start.
    Exit,
    /// Run the server in the foreground with this config file.
    Foreground(PathBuf),
}

#[derive(Debug, Serialize, Deserialize)]
struct ElevationRequest {
    config_path: PathBuf,
    data_dir: PathBuf,
    listen: String,
    /// Upgrade an existing install: keep the current config, back up the
    /// binary and database, and roll back if the new build does not start.
    #[serde(default)]
    upgrade: bool,
}

/// Run the wizard, or the elevated installation phase when `elevated` points
/// at a request file written by the unelevated wizard.
pub fn run_wizard(yes: bool, force: bool, elevated: Option<&Path>) -> anyhow::Result<Outcome> {
    if let Some(request) = elevated {
        run_elevated(request)?;
        return Ok(Outcome::Exit);
    }
    if !yes && !io::stdin().is_terminal() {
        bail!("setup wizard needs an interactive console; use --yes for defaults");
    }

    if open_existing_if_running(yes, force) {
        return Ok(Outcome::Exit);
    }

    println!("FileHub 首次启动向导");
    println!();

    let existing_config = platform::default_config_path();

    if existing_config.exists() {
        println!("检测到已有配置：{}", existing_config.display());
        if !yes {
            println!("  1) 使用现有配置启动（默认）");
            println!("  2) 重新配置（不会删除已有数据库）");
            let choice = prompt("选择 [1]: ")?;
            if choice != "2" {
                return use_existing(&existing_config);
            }
        } else {
            return use_existing(&existing_config);
        }
    }

    let default_data =
        existing_data_dir(&existing_config).unwrap_or_else(|| PathBuf::from(DEFAULT_DATA_DIR));
    let defaults = if yes {
        WizardAnswers {
            port: DEFAULT_PORT,
            address: DEFAULT_LISTEN.to_owned(),
            data_dir: default_data,
            install_service: true,
        }
    } else {
        ask_questions(default_data)?
    };

    let ip: IpAddr = defaults
        .address
        .parse()
        .with_context(|| format!("无效的监听地址：{}", defaults.address))?;
    let listen = SocketAddr::new(ip, defaults.port);
    if !listen.ip().is_loopback() {
        println!(
            "提示：当前使用明文 HTTP 监听 {listen}，局域网内登录密码和会话 Cookie 不会被加密。"
        );
        println!(
            "局域网可信环境可以直接使用；不可信网络请使用 HTTPS 反向代理，并开启 security.cookie_secure。"
        );
    }
    if is_filehub(listen) {
        let url = local_url(listen);
        println!("端口 {} 上已经有 FileHub：{url}", defaults.port);
        open_browser(&url);
        return Ok(Outcome::Exit);
    }
    if !port_available(listen) {
        bail!(
            "端口 {} 已被其他程序占用，请换一个端口后重试",
            defaults.port
        );
    }

    if !defaults.install_service {
        std::fs::create_dir_all(&defaults.data_dir)
            .with_context(|| format!("无法创建数据目录 {}", defaults.data_dir.display()))?;
        std::fs::create_dir_all(defaults.data_dir.join("users")).context("无法创建用户目录")?;
        std::fs::create_dir_all(defaults.data_dir.join("cache")).context("无法创建缓存目录")?;
        let config_path = defaults.data_dir.join("config.json");
        write_config(&config_path, &defaults.data_dir, listen)?;
        println!();
        println!("配置已写入：{}", config_path.display());
        println!("前台模式：关闭这个窗口会停止 FileHub。");
        return Ok(Outcome::Foreground(config_path));
    }

    let config_path = defaults.data_dir.join("config.json");
    println!();
    println!("即将安装 Windows 服务，可能会请求管理员权限...");
    let request = ElevationRequest {
        config_path,
        data_dir: defaults.data_dir.clone(),
        listen: listen.to_string(),
        upgrade: false,
    };
    run_install_request(&request)?;
    Ok(Outcome::Exit)
}

fn run_install_request(request: &ElevationRequest) -> anyhow::Result<()> {
    let request_path =
        std::env::temp_dir().join(format!("filehub-setup-{}.json", std::process::id()));
    std::fs::write(&request_path, serde_json::to_vec_pretty(request)?)
        .with_context(|| format!("无法写入临时配置 {}", request_path.display()))?;
    let result = if is_elevated() {
        run_elevated(&request_path)
    } else {
        elevate(&request_path)
    };
    let _ = std::fs::remove_file(&request_path);
    result
}

struct WizardAnswers {
    port: u16,
    address: String,
    data_dir: PathBuf,
    install_service: bool,
}

fn ask_questions(default_data: PathBuf) -> anyhow::Result<WizardAnswers> {
    let port = ask_port(DEFAULT_PORT)?;
    let address = ask_address(DEFAULT_LISTEN)?;
    let data_dir = ask_data_dir(&default_data)?;
    let install_service = ask_yes_no("安装为 Windows 服务", true)?;
    Ok(WizardAnswers {
        port,
        address,
        data_dir,
        install_service,
    })
}

fn ask_port(default: u16) -> anyhow::Result<u16> {
    loop {
        let value = prompt(&format!("端口 [{default}]: "))?;
        if value.is_empty() {
            return Ok(default);
        }
        match value.parse::<u16>() {
            Ok(port) if port > 0 => return Ok(port),
            _ => println!("端口必须是 1-65535 的数字。"),
        }
    }
}

fn ask_address(default: &str) -> anyhow::Result<String> {
    loop {
        let value = prompt(&format!(
            "监听地址（0.0.0.0 允许局域网访问，127.0.0.1 仅本机）[{default}]: "
        ))?;
        let value = if value.is_empty() {
            default.to_owned()
        } else {
            value
        };
        match value.parse::<IpAddr>() {
            Ok(_) => return Ok(value),
            Err(_) => println!("请输入有效的 IP 地址，例如 0.0.0.0 或 127.0.0.1。"),
        }
    }
}

fn ask_data_dir(default: &Path) -> anyhow::Result<PathBuf> {
    loop {
        let value = prompt(&format!("数据目录 [{}]: ", default.display()))?;
        let path = if value.is_empty() {
            default.to_path_buf()
        } else {
            PathBuf::from(value)
        };
        if !path.is_absolute() {
            println!("请输入绝对路径。");
            continue;
        }
        return Ok(path);
    }
}

fn ask_yes_no(label: &str, default: bool) -> anyhow::Result<bool> {
    let suffix = if default { "[Y/n]" } else { "[y/N]" };
    loop {
        let value = prompt(&format!("{label} {suffix}: "))?;
        if value.is_empty() {
            return Ok(default);
        }
        match value.to_ascii_lowercase().as_str() {
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => println!("请输入 y 或 n。"),
        }
    }
}

fn prompt(label: &str) -> anyhow::Result<String> {
    print!("{label}");
    io::stdout().flush().context("无法刷新提示符")?;
    let mut line = String::new();
    io::stdin().read_line(&mut line).context("无法读取输入")?;
    Ok(line.trim().to_owned())
}

fn use_existing(config_path: &Path) -> anyhow::Result<Outcome> {
    if service::query()?.is_some() {
        service::start_existing().context("无法启动已有 FileHub 服务")?;
        let listen = existing_listen(config_path).unwrap_or(default_listen());
        let url = local_url(listen);
        println!("FileHub 服务已启动：{url}");
        open_browser(&url);
        return Ok(Outcome::Exit);
    }
    Ok(Outcome::Foreground(config_path.to_path_buf()))
}

fn run_elevated(request_path: &Path) -> anyhow::Result<()> {
    let raw = std::fs::read(request_path)
        .with_context(|| format!("无法读取安装请求 {}", request_path.display()))?;
    let request: ElevationRequest = serde_json::from_slice(&raw).context("安装请求格式无效")?;
    let listen: SocketAddr = request.listen.parse().context("监听地址无效")?;

    std::fs::create_dir_all(&request.data_dir)
        .with_context(|| format!("无法创建数据目录 {}", request.data_dir.display()))?;
    std::fs::create_dir_all(request.data_dir.join("users")).context("无法创建用户目录")?;
    std::fs::create_dir_all(request.data_dir.join("cache")).context("无法创建缓存目录")?;

    if request.upgrade {
        // Never rewrite the config here: it may carry custom paths and
        // settings far beyond what the wizard collects.
        upgrade_install(&request)?;
    } else {
        write_config(&request.config_path, &request.data_dir, listen)?;
        let executable = install_executable(&Path::new(INSTALL_DIR).join("filehub.exe"))?;
        service::install_at(&executable, Some(&request.config_path), true, false)
            .context("安装 FileHub 服务失败")?;
        if listen.ip().is_unspecified() {
            add_firewall_rule(listen.port());
        }
        wait_for_health(listen, env!("CARGO_PKG_VERSION"))?;
    }
    let url = local_url(listen);
    println!();
    println!("FileHub 已启动");
    println!("地址：{url}");

    let token_path = request.data_dir.join(TOKEN_FILE);
    match read_setup_token(&token_path) {
        Some(token) => {
            if copy_to_clipboard(&token) {
                println!("setup token 已复制到剪贴板");
            } else {
                println!("setup token：{token}");
            }
        }
        None => {
            println!("没有待完成的首次设置（已完成初始化，或 token 文件不可读）");
        }
    }

    if request.upgrade {
        return Ok(());
    }
    open_browser(&url);
    println!();
    println!("30 秒后自动关闭，按回车立即关闭...");
    countdown(Duration::from_secs(30));
    Ok(())
}

fn install_executable(target: &Path) -> anyhow::Result<PathBuf> {
    let current = std::env::current_exe().context("无法定位 FileHub 可执行文件")?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("无法创建安装目录 {}", parent.display()))?;
    }
    if !platform::paths_equal(&current, target) {
        std::fs::copy(&current, target)
            .with_context(|| format!("无法复制 {} 到 {}", current.display(), target.display()))?;
    }
    Ok(target.to_path_buf())
}

fn write_config(config_path: &Path, data_dir: &Path, listen: SocketAddr) -> anyhow::Result<()> {
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("无法创建配置目录 {}", parent.display()))?;
    }
    let value = serde_json::json!({
        "listen": listen.to_string(),
        "db_path": data_dir.join("filehub.db").to_string_lossy(),
        "users_root": data_dir.join("users").to_string_lossy(),
        "cache_dir": data_dir.join("cache").to_string_lossy(),
    });
    std::fs::write(config_path, serde_json::to_vec_pretty(&value)?)
        .with_context(|| format!("无法写入配置 {}", config_path.display()))?;
    Ok(())
}

fn read_setup_token(path: &Path) -> Option<String> {
    let token = std::fs::read_to_string(path).ok()?;
    let token = token.trim();
    (!token.is_empty()).then(|| token.to_owned())
}

fn copy_to_clipboard(text: &str) -> bool {
    let Ok(mut child) = Command::new("clip").stdin(Stdio::piped()).spawn() else {
        return false;
    };
    if let Some(stdin) = child.stdin.as_mut()
        && stdin.write_all(text.as_bytes()).is_err()
    {
        return false;
    }
    child.wait().map(|status| status.success()).unwrap_or(false)
}

fn countdown(total: Duration) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = io::stdin().read_line(&mut line);
        let _ = tx.send(());
    });

    let seconds = total.as_secs();
    for remaining in (1..=seconds).rev() {
        print!("\r{remaining} 秒后自动关闭，按回车立即关闭... ");
        let _ = io::stdout().flush();
        if rx.recv_timeout(Duration::from_secs(1)).is_ok() {
            break;
        }
    }
    println!();
}

fn elevate(request_path: &Path) -> anyhow::Result<()> {
    let exe = std::env::current_exe().context("无法定位 FileHub 可执行文件")?;
    let quoted_request = format!("\"{}\"", request_path.display());
    let script = format!(
        "Start-Process -FilePath '{}' -ArgumentList @('setup','--elevated','{}') -Verb RunAs -Wait",
        ps_escape(&exe.to_string_lossy()),
        ps_escape(&quoted_request),
    );
    let mut utf16 = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(utf16);
    let status = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
        .status()
        .context("无法启动管理员权限请求")?;
    if !status.success() {
        bail!("管理员权限请求被取消，服务未安装");
    }
    Ok(())
}

fn ps_escape(value: &str) -> String {
    value.replace('\'', "''")
}

fn is_elevated() -> bool {
    Command::new("net")
        .arg("session")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn service_install() -> Option<service::ServiceInstall> {
    match service::install_info() {
        Ok(info) => info,
        Err(error) => {
            log_setup(&format!("service config query failed: {error:#}"));
            None
        }
    }
}

/// If the installed service or another FileHub instance already serves the
/// configured address, offer an upgrade when the binary is newer, then open it.
pub fn open_existing_if_running(yes: bool, force: bool) -> bool {
    let install = service_install();
    let config_path = install
        .as_ref()
        .and_then(|item| item.config_path.clone())
        .unwrap_or_else(platform::default_config_path);
    let listen = existing_listen(&config_path).unwrap_or_else(default_listen);
    let service_installed = install.is_some() || matches!(service::query(), Ok(Some(_)));
    let health_online = is_filehub(listen);
    if !service_installed && !health_online {
        return false;
    }
    log_setup(&format!(
        "detected service={service_installed} health={health_online} config={} listen={listen}",
        config_path.display()
    ));

    if service_installed {
        let outcome = maybe_upgrade(yes, force, install.as_ref(), &config_path, listen);
        if outcome == UpgradeOutcome::Failed {
            pause();
            return true;
        }
        // Declining an upgrade must not leave a stopped service behind and
        // then open a browser that cannot connect.
        if !is_filehub(listen) {
            if let Err(error) = service::start_existing() {
                eprintln!("启动 FileHub 服务失败：{error:#}");
                log_setup(&format!("start after decline failed: {error:#}"));
                pause();
                return true;
            }
            let _ = wait_for_health_any(listen);
        }
        let url = local_url(listen);
        println!("FileHub 已经在运行：{url}");
        open_browser(&url);
        return true;
    }

    // A foreground instance is not a service. It owns the port, so installing
    // or restarting a service would only produce a false healthy response from
    // the old process.
    if let Some(version) = running_version(listen)
        && matches!(
            crate::updates::compare_versions(env!("CARGO_PKG_VERSION"), &version),
            Some(Ordering::Greater)
        )
    {
        eprintln!(
            "检测到前台运行的 FileHub {version}，当前程序是 {}。",
            env!("CARGO_PKG_VERSION")
        );
        eprintln!(
            "前台实例占用了 {listen}，无法原地升级。请先关闭它，再运行 setup 安装/升级服务。"
        );
        log_setup("foreground instance blocks upgrade");
        pause();
        return true;
    }
    let url = local_url(listen);
    println!("FileHub 已经在运行：{url}");
    open_browser(&url);
    true
}

fn installed_version(executable: &Path) -> Option<String> {
    let output = Command::new(executable).arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.split_whitespace().last().map(str::to_owned)
}

fn maybe_upgrade(
    yes: bool,
    force: bool,
    install: Option<&service::ServiceInstall>,
    config_path: &Path,
    listen: SocketAddr,
) -> UpgradeOutcome {
    let current = env!("CARGO_PKG_VERSION");
    let target = install
        .map(|item| item.executable.clone())
        .unwrap_or_else(|| Path::new(INSTALL_DIR).join("filehub.exe"));
    let installed = installed_version(&target);
    let running = running_version(listen);
    println!(
        "当前程序 {current}；安装文件 {}；运行中 {}。",
        installed.as_deref().unwrap_or("未知"),
        running.as_deref().unwrap_or("未知")
    );
    log_setup(&format!(
        "version check current={current} installed={} running={} target={}",
        installed.as_deref().unwrap_or("unknown"),
        running.as_deref().unwrap_or("unknown"),
        target.display()
    ));

    // Do not overwrite a newer installed binary just because the running
    // process is older. This can happen when an administrator double-clicks an
    // older download after installing a newer build manually.
    if !force
        && let Some(installed_version) = installed.as_deref()
        && matches!(
            crate::updates::compare_versions(current, installed_version),
            Some(Ordering::Less)
        )
    {
        println!(
            "安装文件 {installed_version} 高于当前程序 {current}；默认不降级（需要时加 --force）。"
        );
        if !is_filehub(listen) {
            if let Err(error) = service::start_existing() {
                eprintln!("启动现有服务失败：{error:#}");
                log_setup(&format!("start newer installed binary failed: {error:#}"));
                return UpgradeOutcome::Failed;
            }
            let _ = wait_for_health_any(listen);
        }
        return UpgradeOutcome::UpToDate;
    }

    // The service may still be the old process even when the file on disk was
    // already replaced by an earlier attempt. Restarting is enough in that
    // state; comparing only the file version would return "up to date" and
    // leave the old UI running forever.
    if running.as_deref() == Some(current) {
        log_setup("already running current version");
        return UpgradeOutcome::UpToDate;
    }
    if installed.as_deref() == Some(current) {
        println!("磁盘上已是 {current}，但运行中的版本不是；重启服务以应用更新。");
        log_setup("restart to apply already-installed binary");
        return match restart_service(listen) {
            Ok(()) => {
                println!("已重启到 {current}。");
                UpgradeOutcome::Upgraded
            }
            Err(error) => {
                eprintln!("重启失败：{error:#}");
                log_setup(&format!("restart failed: {error:#}"));
                UpgradeOutcome::Failed
            }
        };
    }

    let Some(target_version) = running.as_deref().or(installed.as_deref()) else {
        println!("无法确定已安装版本（二进制可能已被删除或损坏）。");
        log_setup("unknown installed/running version");
        let proceed = if yes {
            true
        } else {
            ask_yes_no("用当前程序重新安装系统服务", true).unwrap_or(false)
        };
        if !proceed {
            return UpgradeOutcome::Declined;
        }
        return run_upgrade(config_path, listen);
    };

    match crate::updates::compare_versions(current, target_version) {
        Some(Ordering::Greater) => {
            println!("检测到 {target_version}，当前程序是 {current}。");
            let proceed = if yes {
                true
            } else {
                ask_yes_no("升级系统服务", true).unwrap_or(false)
            };
            if !proceed {
                return UpgradeOutcome::Declined;
            }
            run_upgrade(config_path, listen)
        }
        Some(Ordering::Less) if force => {
            println!("已安装 {target_version}，当前程序 {current}：按 --force 降级。");
            run_upgrade(config_path, listen)
        }
        Some(Ordering::Less) => {
            println!(
                "已安装 {target_version}，高于当前程序 {current}；默认不降级（需要时加 --force）。"
            );
            if service::query().ok().flatten().is_some()
                && let Err(error) = service::start_existing()
            {
                eprintln!("启动现有服务失败：{error:#}");
                log_setup(&format!("start existing failed: {error:#}"));
                return UpgradeOutcome::Failed;
            }
            let _ = wait_for_health(listen, target_version);
            UpgradeOutcome::UpToDate
        }
        Some(Ordering::Equal) => match restart_service(listen) {
            Ok(()) => UpgradeOutcome::Upgraded,
            Err(error) => {
                eprintln!("启动服务失败：{error:#}");
                log_setup(&format!("start service failed: {error:#}"));
                UpgradeOutcome::Failed
            }
        },
        None => {
            println!("无法比较已安装版本 {target_version} 与当前程序 {current}。");
            log_setup(&format!(
                "uncomparable version installed={target_version} current={current}"
            ));
            let proceed = if yes {
                true
            } else {
                ask_yes_no("用当前程序重装系统服务", true).unwrap_or(false)
            };
            if !proceed {
                return UpgradeOutcome::Declined;
            }
            run_upgrade(config_path, listen)
        }
    }
}

fn run_upgrade(config_path: &Path, listen: SocketAddr) -> UpgradeOutcome {
    println!("即将升级 Windows 服务，可能会请求管理员权限...");
    log_setup(&format!(
        "upgrade requested config={} listen={listen}",
        config_path.display()
    ));
    let request = ElevationRequest {
        config_path: config_path.to_path_buf(),
        data_dir: existing_data_dir(config_path).unwrap_or_else(|| PathBuf::from(DEFAULT_DATA_DIR)),
        listen: listen.to_string(),
        upgrade: true,
    };
    match run_install_request(&request) {
        Ok(()) => {
            println!("已升级到 {}。", env!("CARGO_PKG_VERSION"));
            log_setup("upgrade finished");
            UpgradeOutcome::Upgraded
        }
        Err(error) => {
            eprintln!("升级失败：{error:#}");
            log_setup(&format!("upgrade failed: {error:#}"));
            UpgradeOutcome::Failed
        }
    }
}

fn restart_service(listen: SocketAddr) -> anyhow::Result<()> {
    service::stop_existing()?;
    service::start_existing()?;
    wait_for_health(listen, env!("CARGO_PKG_VERSION"))?;
    Ok(())
}

fn backup_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

fn backup_database(db_path: &Path, stamp: u64) -> anyhow::Result<Vec<(PathBuf, PathBuf)>> {
    let mut backups = Vec::new();
    for suffix in ["", "-wal", "-shm"] {
        let source = PathBuf::from(format!("{}{suffix}", db_path.display()));
        if !source.exists() {
            continue;
        }
        let target = PathBuf::from(format!("{}.bak-{stamp}", source.display()));
        std::fs::copy(&source, &target)
            .with_context(|| format!("无法备份 {}", source.display()))?;
        backups.push((source, target));
    }
    Ok(backups)
}

fn upgrade_install(request: &ElevationRequest) -> anyhow::Result<()> {
    let install = service_install();
    let executable = install
        .as_ref()
        .map(|item| item.executable.clone())
        .unwrap_or_else(|| Path::new(INSTALL_DIR).join("filehub.exe"));
    let config_path = install
        .as_ref()
        .and_then(|item| item.config_path.clone())
        .unwrap_or_else(|| request.config_path.clone());
    let data_dir = existing_data_dir(&config_path).unwrap_or_else(|| request.data_dir.clone());
    let db_path = existing_db_path(&config_path).unwrap_or_else(|| data_dir.join("filehub.db"));
    let listen = existing_listen(&config_path)
        .or_else(|| request.listen.parse::<SocketAddr>().ok())
        .unwrap_or_else(default_listen);
    let old_version = installed_version(&executable);
    log_setup(&format!(
        "upgrade start executable={} config={} data={} listen={listen} old={}",
        executable.display(),
        config_path.display(),
        data_dir.display(),
        old_version.as_deref().unwrap_or("unknown")
    ));

    let stamp = backup_timestamp();
    service::stop_existing().context("无法停止旧服务")?;
    let binary_backup = if executable.exists() {
        let backup = PathBuf::from(format!("{}.bak-{stamp}", executable.display()));
        std::fs::copy(&executable, &backup)
            .with_context(|| format!("无法备份 {}", executable.display()))?;
        Some(backup)
    } else {
        None
    };
    let db_backups = backup_database(&db_path, stamp)?;

    let outcome = (|| -> anyhow::Result<()> {
        let installed = install_executable(&executable)?;
        log_setup(&format!(
            "installed new executable at {}",
            installed.display()
        ));
        // The service is already registered with the real executable path and
        // launch arguments. Starting it in place preserves a custom account,
        // dependencies and the config path; deleting/recreating the service
        // would silently reset them.
        service::start_existing().context("启动新版本服务失败")?;
        wait_for_health(listen, env!("CARGO_PKG_VERSION"))?;
        if !matches!(
            service::query(),
            Ok(Some(windows_service::service::ServiceState::Running))
        ) {
            bail!("服务没有保持运行状态");
        }
        Ok(())
    })();

    match outcome {
        Ok(()) => {
            if listen.ip().is_unspecified() {
                add_firewall_rule(listen.port());
            }
            println!();
            println!("FileHub 已升级到 {}", env!("CARGO_PKG_VERSION"));
            log_setup("upgrade succeeded");
            Ok(())
        }
        Err(error) => {
            eprintln!("升级失败：{error:#}");
            eprintln!("正在回滚...");
            log_setup(&format!("upgrade failed, rolling back: {error:#}"));
            let _ = service::stop_existing();
            if let Some(backup) = &binary_backup {
                let _ = std::fs::copy(backup, &executable);
            }
            for (original, backup) in &db_backups {
                let _ = std::fs::copy(backup, original);
            }
            let _ = service::start_existing();
            if let Some(version) = old_version.as_deref() {
                let _ = wait_for_health(listen, version);
            } else {
                let _ = wait_for_health_any(listen);
            }
            log_setup("rollback finished");
            bail!("升级失败，已回滚到旧版本")
        }
    }
}

fn existing_listen(config_path: &Path) -> Option<SocketAddr> {
    let config = crate::config::load_config_file(Some(config_path)).ok()?;
    let snapshot = crate::config::build_snapshot(&config, &[]).ok()?;
    Some(snapshot.settings.listen)
}

fn existing_data_dir(config_path: &Path) -> Option<PathBuf> {
    let config = crate::config::load_config_file(Some(config_path)).ok()?;
    let snapshot = crate::config::build_snapshot(&config, &[]).ok()?;
    snapshot.settings.db_path.parent().map(Path::to_path_buf)
}

fn existing_db_path(config_path: &Path) -> Option<PathBuf> {
    let config = crate::config::load_config_file(Some(config_path)).ok()?;
    let snapshot = crate::config::build_snapshot(&config, &[]).ok()?;
    Some(snapshot.settings.db_path)
}

fn default_listen() -> SocketAddr {
    SocketAddr::from(([0, 0, 0, 0], DEFAULT_PORT))
}

fn local_url(listen: SocketAddr) -> String {
    let host = match listen.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => "127.0.0.1".to_owned(),
        IpAddr::V6(ip) if ip.is_unspecified() => "[::1]".to_owned(),
        IpAddr::V6(ip) => format!("[{ip}]"),
        IpAddr::V4(ip) => ip.to_string(),
    };
    format!("http://{host}:{}/", listen.port())
}

fn log_setup(message: &str) {
    let dir = platform::default_data_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("setup.log"))
    {
        let _ = writeln!(file, "[{}] {message}", backup_timestamp());
    }
}

fn port_available(listen: SocketAddr) -> bool {
    TcpListener::bind(listen).is_ok()
}

fn health_info(listen: SocketAddr) -> Option<(String, String)> {
    let response = http_get(listen, "/healthz")?;
    let (head, body) = response.split_once("\r\n\r\n")?;
    if !head.lines().next()?.contains(" 200") {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let service = value.get("service")?.as_str()?.to_owned();
    let version = value.get("version")?.as_str()?.to_owned();
    Some((service, version))
}

fn is_filehub(listen: SocketAddr) -> bool {
    health_info(listen).is_some_and(|(service, _)| service == "filehub")
}

fn running_version(listen: SocketAddr) -> Option<String> {
    health_info(listen)
        .filter(|(service, _)| service == "filehub")
        .map(|(_, version)| version)
}

fn wait_for_health(listen: SocketAddr, expected: &str) -> anyhow::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(45);
    let mut last = None;
    while Instant::now() < deadline {
        if let Some((service, version)) = health_info(listen)
            && service == "filehub"
        {
            if version == expected {
                return Ok(());
            }
            last = Some(version);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    bail!(
        "FileHub 没有在 45 秒内以版本 {expected} 就绪（最后看到：{}），请查看 {INSTALL_DIR}\\filehub.log.* 或服务事件",
        last.as_deref().unwrap_or("无响应")
    )
}

fn wait_for_health_any(listen: SocketAddr) -> anyhow::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(45);
    while Instant::now() < deadline {
        if is_filehub(listen) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    bail!("FileHub 没有在 45 秒内就绪，请查看 {INSTALL_DIR}\\filehub.log.* 或服务事件")
}

fn probe_address(listen: SocketAddr) -> SocketAddr {
    if !listen.ip().is_unspecified() {
        return listen;
    }
    match listen.ip() {
        IpAddr::V4(_) => SocketAddr::from(([127, 0, 0, 1], listen.port())),
        IpAddr::V6(_) => SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], listen.port())),
    }
}

fn http_get(listen: SocketAddr, path: &str) -> Option<String> {
    let address = probe_address(listen);
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(1)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut response = String::new();
    stream.read_to_string(&mut response).ok()?;
    Some(response)
}

fn open_browser(url: &str) {
    let _ = Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .status();
}

fn add_firewall_rule(port: u16) {
    let rule = format!("name={FIREWALL_RULE}");
    let local_port = format!("localport={port}");
    let _ = Command::new("netsh")
        .args(["advfirewall", "firewall", "delete", "rule", rule.as_str()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = Command::new("netsh")
        .args([
            "advfirewall",
            "firewall",
            "add",
            "rule",
            rule.as_str(),
            "dir=in",
            "action=allow",
            "protocol=TCP",
            local_port.as_str(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Keep the window open after a failed wizard run so the user can read it.
pub fn pause() {
    if io::stdin().is_terminal() {
        eprintln!();
        eprintln!("按回车退出...");
        let mut line = String::new();
        let _ = io::stdin().read_line(&mut line);
    }
}
