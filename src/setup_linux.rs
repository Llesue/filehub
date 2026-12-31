//! Linux first-run setup and upgrades.
//!
//! `filehub setup` is the single entry point for "install me" and "upgrade me":
//! it writes the config, creates the service user, installs the binary, then
//! hands supervision to systemd through [`crate::service_linux`]. Upgrades back
//! up the binary and database and roll back when the new build cannot start.

#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::fs;
use std::io::{self, IsTerminal, Write};
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, bail};

use crate::service_linux as service;

pub enum Outcome {
    /// Nothing left for the caller to start.
    Exit,
    /// Run the server in the foreground with this config file.
    Foreground(PathBuf),
}

struct Answers {
    listen: SocketAddr,
    data_dir: PathBuf,
    config_path: PathBuf,
    user: String,
    install_service: bool,
}

pub fn run(yes: bool, force: bool, config_override: Option<&Path>) -> anyhow::Result<Outcome> {
    service::require_root()?;
    if !yes && !io::stdin().is_terminal() {
        bail!("setup 需要交互终端；非交互环境请加 --yes 使用默认值");
    }
    let systemd = Path::new("/run/systemd/system").is_dir();
    let config_path = config_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(service::DEFAULT_CONFIG));

    if let Some(contents) = service::read_unit() {
        let managed = service::is_managed(&contents);
        if !managed && !force {
            bail!(
                "{} 已存在且不是 FileHub 生成的 unit。\n\
                 确认覆盖请加 --force",
                service::UNIT_PATH
            );
        }
        if !managed {
            service::install(Some(&config_path), true, true, false, None)?;
            print_address_from_config(&config_path)?;
            print_token_from_config(&config_path)?;
            return Ok(Outcome::Exit);
        }
        let installed = service::installed_version(&contents);
        print_existing(&contents, installed.as_deref());
        let current = env!("CARGO_PKG_VERSION");
        let ordering = installed
            .as_deref()
            .and_then(|version| crate::updates::compare_versions(current, version));
        match ordering {
            Some(std::cmp::Ordering::Greater) => {
                if !yes && !confirm(&format!("升级到 {current}"), true)? {
                    return Ok(Outcome::Exit);
                }
                upgrade(&contents, &config_path)?;
                return Ok(Outcome::Exit);
            }
            Some(std::cmp::Ordering::Less) => {
                let installed = installed.unwrap_or_default();
                if !force {
                    bail!(
                        "已安装版本 {installed} 高于当前二进制 {current}，默认不降级。\n\
                         确认降级请加 --force"
                    );
                }
                upgrade(&contents, &config_path)?;
                return Ok(Outcome::Exit);
            }
            Some(std::cmp::Ordering::Equal) => {
                println!("已是最新版本 {current}。");
                let _ = service::status(false);
                return Ok(Outcome::Exit);
            }
            None => {
                println!("无法确定已安装版本（二进制可能已被删除或损坏）。");
                if !yes && !confirm("用当前二进制重新安装", false)? {
                    return Ok(Outcome::Exit);
                }
                upgrade(&contents, &config_path)?;
                return Ok(Outcome::Exit);
            }
        }
    }

    if config_path.exists() {
        println!("检测到已有配置：{}", config_path.display());
        if systemd {
            let install = if yes {
                true
            } else {
                confirm("安装为 systemd 系统服务", true)?
            };
            if install {
                service::install(Some(&config_path), true, false, false, None)?;
                print_address_from_config(&config_path)?;
                print_token_from_config(&config_path)?;
                return Ok(Outcome::Exit);
            }
            println!("未安装系统服务。前台运行：");
            println!("  filehub --config {}", config_path.display());
            return Ok(Outcome::Foreground(config_path));
        }
        println!("当前系统没有 systemd，FileHub 只能前台运行：");
        println!("  filehub --config {}", config_path.display());
        return Ok(Outcome::Foreground(config_path));
    }

    let answers = if yes {
        Answers::defaults(systemd, config_path)
    } else {
        ask(systemd, config_path)?
    };
    warn_plaintext_http(answers.listen);

    if answers.install_service && !service::port_available(answers.listen) {
        bail!(
            "端口 {} 已被占用，请先停止占用它的进程，或换一个端口",
            answers.listen
        );
    }

    ensure_user(&answers.user, &answers.data_dir, answers.install_service)?;
    create_dirs(&answers.data_dir, &answers.user, answers.install_service)?;
    write_config(
        &answers.config_path,
        &answers.data_dir,
        answers.listen,
        answers.install_service.then_some(answers.user.as_str()),
    )?;

    if answers.install_service {
        let executable = std::env::current_exe().context("无法定位 FileHub 可执行文件")?;
        service::install_binary(&executable, Path::new(service::BINARY_PATH))?;
        service::install(
            Some(&answers.config_path),
            true,
            false,
            false,
            Some(&answers.user),
        )?;
        println!();
        print_address(answers.listen);
        print_token(&answers.data_dir);
        println!();
        println!("查看状态：filehub service status");
        println!("查看日志：journalctl -u {}", service::UNIT_NAME);
        return Ok(Outcome::Exit);
    }

    println!("配置已写入：{}", answers.config_path.display());
    println!("前台运行（关闭终端即停止）：");
    println!("  filehub --config {}", answers.config_path.display());
    Ok(Outcome::Foreground(answers.config_path))
}

impl Answers {
    fn defaults(systemd: bool, config_path: PathBuf) -> Self {
        Self {
            listen: "0.0.0.0:8080".parse().unwrap_or_else(|_| {
                // The literal above is always valid; keep the fallback total.
                SocketAddr::from(([0, 0, 0, 0], 8080))
            }),
            data_dir: PathBuf::from(service::DEFAULT_DATA),
            config_path,
            user: service::DEFAULT_USER.to_owned(),
            install_service: systemd,
        }
    }
}

fn ask(systemd: bool, config_path: PathBuf) -> anyhow::Result<Answers> {
    println!("FileHub 安装向导");
    println!();
    let listen = ask_listen("0.0.0.0:8080")?;
    let data_dir = ask_path("数据目录", service::DEFAULT_DATA)?;
    let config_path = if config_path == Path::new(service::DEFAULT_CONFIG) {
        ask_path("配置文件", service::DEFAULT_CONFIG)?
    } else {
        config_path
    };
    let user = ask_text("服务用户", service::DEFAULT_USER)?;
    let install_service = if systemd {
        confirm("安装为 systemd 系统服务", true)?
    } else {
        println!("当前系统没有 systemd，将只写配置并以前台方式运行。");
        false
    };
    Ok(Answers {
        listen,
        data_dir,
        config_path,
        user,
        install_service,
    })
}

fn ask_listen(default: &str) -> anyhow::Result<SocketAddr> {
    loop {
        let value = prompt(&format!("监听地址 [{default}]: "))?;
        let value = if value.is_empty() {
            default.to_owned()
        } else if value.parse::<u16>().is_ok() {
            format!("0.0.0.0:{value}")
        } else {
            value
        };
        match value.parse::<SocketAddr>() {
            Ok(address) => return Ok(address),
            Err(_) => println!("请输入 IP:端口，例如 0.0.0.0:8080 或 [::]:8080。"),
        }
    }
}

fn ask_path(label: &str, default: &str) -> anyhow::Result<PathBuf> {
    loop {
        let value = prompt(&format!("{label} [{default}]: "))?;
        let path = if value.is_empty() {
            PathBuf::from(default)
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

fn ask_text(label: &str, default: &str) -> anyhow::Result<String> {
    let value = prompt(&format!("{label} [{default}]: "))?;
    Ok(if value.is_empty() {
        default.to_owned()
    } else {
        value
    })
}

fn prompt(label: &str) -> anyhow::Result<String> {
    print!("{label}");
    io::stdout().flush().context("无法刷新提示符")?;
    let mut line = String::new();
    io::stdin().read_line(&mut line).context("无法读取输入")?;
    Ok(line.trim().to_owned())
}

fn confirm(label: &str, default: bool) -> anyhow::Result<bool> {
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

fn ensure_user(user: &str, data_dir: &Path, needed: bool) -> anyhow::Result<()> {
    let exists = Command::new("id")
        .args(["-u", user])
        .output()
        .is_ok_and(|output| output.status.success());
    if exists {
        return Ok(());
    }
    if !needed {
        return Ok(());
    }
    let status = Command::new("useradd")
        .args(["--system", "--create-home", "--home-dir"])
        .arg(data_dir)
        .args(["--shell", "/usr/sbin/nologin", user])
        .status()
        .context("无法执行 useradd")?;
    if !status.success() {
        bail!("创建系统用户 {user} 失败");
    }
    println!("已创建系统用户 {user}");
    Ok(())
}

fn create_dirs(data_dir: &Path, user: &str, chown: bool) -> anyhow::Result<()> {
    for dir in [
        data_dir.to_path_buf(),
        data_dir.join("users"),
        data_dir.join("cache"),
    ] {
        fs::create_dir_all(&dir).with_context(|| format!("无法创建 {}", dir.display()))?;
        if chown {
            let status = Command::new("chown")
                .arg("-R")
                .arg(format!("{user}:"))
                .arg(&dir)
                .status()
                .context("无法执行 chown")?;
            if !status.success() {
                bail!("无法把 {} 的所有者改为 {user}", dir.display());
            }
        }
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o750))
            .with_context(|| format!("无法设置 {} 权限", dir.display()))?;
    }
    Ok(())
}

fn write_config(
    config_path: &Path,
    data_dir: &Path,
    listen: SocketAddr,
    user: Option<&str>,
) -> anyhow::Result<()> {
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("无法创建配置目录 {}", parent.display()))?;
    }
    let value = serde_json::json!({
        "listen": listen.to_string(),
        "db_path": data_dir.join("filehub.db").to_string_lossy(),
        "users_root": data_dir.join("users").to_string_lossy(),
        "cache_dir": data_dir.join("cache").to_string_lossy(),
    });
    let rendered = serde_json::to_vec_pretty(&value)?;
    fs::write(config_path, rendered)
        .with_context(|| format!("无法写入配置 {}", config_path.display()))?;
    if let Some(user) = user {
        let status = Command::new("chown")
            .arg(format!("root:{user}"))
            .arg(config_path)
            .status()
            .context("无法执行 chown")?;
        if !status.success() {
            bail!("无法把 {} 的属组改为 {user}", config_path.display());
        }
        fs::set_permissions(config_path, fs::Permissions::from_mode(0o640))
            .with_context(|| format!("无法设置 {} 权限", config_path.display()))?;
    } else {
        fs::set_permissions(config_path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("无法设置 {} 权限", config_path.display()))?;
    }
    Ok(())
}

fn print_existing(contents: &str, installed: Option<&str>) {
    let config = service::exec_start(contents)
        .and_then(|(_, config)| config)
        .unwrap_or_else(|| PathBuf::from(service::DEFAULT_CONFIG));
    println!("已安装 FileHub 系统服务");
    println!("  unit: {}", service::UNIT_PATH);
    println!(
        "  状态: {}",
        if service::is_active() {
            "active (running)"
        } else {
            "inactive"
        }
    );
    println!("  版本: {}", installed.unwrap_or("未知"));
    println!("  配置: {}", config.display());
    println!("  当前二进制: {}", env!("CARGO_PKG_VERSION"));
    println!();
}

fn print_address_from_config(config_path: &Path) -> anyhow::Result<()> {
    let snapshot =
        crate::config::build_snapshot(&crate::config::load_config_file(Some(config_path))?, &[])?;
    print_address(snapshot.settings.listen);
    Ok(())
}

fn print_token_from_config(config_path: &Path) -> anyhow::Result<()> {
    let snapshot =
        crate::config::build_snapshot(&crate::config::load_config_file(Some(config_path))?, &[])?;
    let data_dir = snapshot
        .settings
        .db_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(service::DEFAULT_DATA));
    print_token(&data_dir);
    Ok(())
}

fn warn_plaintext_http(listen: SocketAddr) {
    if listen.ip().is_loopback() {
        return;
    }
    println!("提示：当前使用明文 HTTP 监听 {listen}，局域网内登录密码和会话 Cookie 不会被加密。");
    println!(
        "局域网可信环境可以直接使用；不可信网络请使用 HTTPS 反向代理，并开启 security.cookie_secure。"
    );
}

fn print_address(listen: SocketAddr) {
    let host = if listen.ip().is_unspecified() {
        if listen.is_ipv4() {
            "127.0.0.1".to_owned()
        } else {
            "[::1]".to_owned()
        }
    } else if listen.is_ipv6() {
        format!("[{}]", listen.ip())
    } else {
        listen.ip().to_string()
    };
    println!("FileHub 已启动：http://{host}:{}", listen.port());
}

fn print_token(data_dir: &Path) {
    let path = data_dir.join("setup-token.txt");
    match fs::read_to_string(&path) {
        Ok(token) if !token.trim().is_empty() => {
            println!();
            println!("首次设置 token：{}", token.trim());
            println!("（完成首次设置后该文件会自动删除）");
        }
        _ => {
            println!("没有待完成的首次设置（可能已经初始化过）。");
        }
    }
}

fn unix_stamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

/// Back up the SQLite database plus WAL/SHM after the service was stopped.
fn backup_db(db_path: &Path, stamp: u64) -> anyhow::Result<Vec<(PathBuf, PathBuf)>> {
    let mut backups = Vec::new();
    for suffix in ["", "-wal", "-shm"] {
        let source = PathBuf::from(format!("{}{suffix}", db_path.display()));
        if !source.exists() {
            continue;
        }
        let target = PathBuf::from(format!("{}.bak-{stamp}", source.display()));
        fs::copy(&source, &target).with_context(|| format!("无法备份 {}", source.display()))?;
        backups.push((source, target));
    }
    Ok(backups)
}

fn restore_db(backups: &[(PathBuf, PathBuf)]) {
    for (original, backup) in backups {
        let _ = fs::copy(backup, original);
    }
}

fn upgrade(contents: &str, fallback_config: &Path) -> anyhow::Result<()> {
    let Some((raw_binary, unit_config)) = service::exec_start(contents) else {
        bail!("{} 中没有可用的 ExecStart，无法升级", service::UNIT_PATH);
    };
    let Some(binary) = service::resolve_binary(&raw_binary) else {
        bail!(
            "unit 的 ExecStart 指向 {}，但找不到这个可执行文件",
            raw_binary.display()
        );
    };
    let config_path = unit_config.unwrap_or_else(|| fallback_config.to_path_buf());
    let snapshot =
        crate::config::build_snapshot(&crate::config::load_config_file(Some(&config_path))?, &[])?;
    let listen = snapshot.settings.listen;
    let db_path = snapshot.settings.db_path.clone();
    let stamp = unix_stamp();
    let bin_backup = PathBuf::from(format!("{}.bak-{stamp}", binary.display()));

    service::control("stop")?;
    if let Err(error) = fs::copy(&binary, &bin_backup) {
        let _ = service::control("start");
        return Err(error).with_context(|| format!("无法备份旧二进制 {}", binary.display()));
    }
    let db_backups = match backup_db(&db_path, stamp) {
        Ok(backups) => backups,
        Err(error) => {
            let _ = service::control("start");
            return Err(error);
        }
    };
    let outcome = (|| -> anyhow::Result<()> {
        let executable = std::env::current_exe().context("无法定位当前 FileHub 可执行文件")?;
        service::install_binary(&executable, &binary)?;
        let check = Command::new(&binary)
            .arg("--check-config")
            .arg("--config")
            .arg(&config_path)
            .output()
            .context("无法运行 --check-config")?;
        if !check.status.success() {
            bail!(
                "新版本配置检查失败：{}",
                String::from_utf8_lossy(&check.stderr).trim()
            );
        }
        service::control("start")?;
        if !service::wait_health(listen) {
            bail!("新版本启动后健康检查未通过");
        }
        Ok(())
    })();

    match outcome {
        Ok(()) => {
            println!();
            println!(
                "已升级到 {}（旧二进制保留在 {}）",
                env!("CARGO_PKG_VERSION"),
                bin_backup.display()
            );
            print_address(listen);
            Ok(())
        }
        Err(error) => {
            eprintln!("升级失败：{error:#}");
            eprintln!("正在回滚...");
            let _ = service::control("stop");
            let _ = fs::copy(&bin_backup, &binary);
            // A stale WAL from the failed run must not be replayed onto the
            // restored database.
            let _ = fs::remove_file(format!("{}-wal", db_path.display()));
            let _ = fs::remove_file(format!("{}-shm", db_path.display()));
            restore_db(&db_backups);
            let _ = service::control("start");
            let _ = service::wait_health(listen);
            bail!(
                "升级失败，已回滚到旧版本。详情：journalctl -u {}",
                service::UNIT_NAME
            );
        }
    }
}
