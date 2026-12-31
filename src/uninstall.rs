//! Complete uninstall command for Linux and Windows.

#![allow(clippy::print_stdout, clippy::print_stderr)]

use anyhow::bail;

pub fn run(yes: bool, purge_data: bool, force: bool) -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::run(yes, purge_data, force)
    }
    #[cfg(windows)]
    {
        windows::run(yes, purge_data, force)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (yes, purge_data, force);
        bail!("uninstall is not supported on this platform");
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::service_linux as service;
    use std::io::{self, IsTerminal, Write};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    pub fn run(yes: bool, purge_data: bool, force: bool) -> anyhow::Result<()> {
        service::require_root()?;
        let has_systemd = Path::new("/run/systemd/system").is_dir();
        let unit = service::read_unit();
        if let Some(contents) = unit.as_deref()
            && !service::is_managed(contents)
            && !force
        {
            bail!(
                "{} 不是 FileHub 生成的 unit，未做任何修改；确认删除请加 --force",
                service::UNIT_PATH
            );
        }
        if !yes {
            if !io::stdin().is_terminal() {
                bail!("卸载需要交互确认；非交互模式请加 --yes");
            }
            if !confirm(
                &format!(
                    "将卸载 FileHub 系统服务并删除二进制；配置和数据{}保留。继续？",
                    if purge_data { "也将" } else { "默认" }
                ),
                false,
            )? {
                println!("已取消。");
                return Ok(());
            }
            if purge_data
                && !confirm(
                    "确认同时删除配置、数据库、用户文件和缓存？不可恢复！",
                    false,
                )?
            {
                println!("已取消，未删除任何数据。");
                return Ok(());
            }
        }

        let config_path = unit
            .as_deref()
            .and_then(service::exec_start)
            .and_then(|(_, config)| config)
            .unwrap_or_else(|| PathBuf::from(service::DEFAULT_CONFIG));
        let binary = unit
            .as_deref()
            .and_then(service::exec_start)
            .and_then(|(binary, _)| service::resolve_binary(&binary))
            .unwrap_or_else(|| PathBuf::from(service::BINARY_PATH));
        let service_user = unit
            .as_deref()
            .and_then(service::unit_user)
            .unwrap_or_else(|| service::DEFAULT_USER.to_owned());

        if unit.is_some() && has_systemd {
            let _ = Command::new("systemctl")
                .args(["disable", "--now", service::UNIT_NAME])
                .status();
            println!("已停止并禁用 FileHub 系统服务。");
        }
        if Path::new(service::UNIT_PATH).exists() {
            std::fs::remove_file(service::UNIT_PATH)?;
            println!("已删除 {}", service::UNIT_PATH);
        }
        if has_systemd {
            let _ = Command::new("systemctl").args(["daemon-reload"]).status();
            let _ = Command::new("systemctl")
                .args(["reset-failed", service::UNIT_NAME])
                .status();
        }
        if binary.exists() {
            std::fs::remove_file(&binary)?;
            println!("已删除 {}", binary.display());
        }
        if let Some(parent) = binary.parent()
            && let Ok(entries) = std::fs::read_dir(parent)
        {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if (name.starts_with("filehub.bak-") || name.starts_with("filehub-"))
                    && entry.path().is_file()
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }

        if purge_data {
            purge(&config_path, &service_user)?;
        } else {
            println!("配置和数据已保留：{}", config_path.display());
        }
        Ok(())
    }

    fn purge(config_path: &Path, service_user: &str) -> anyhow::Result<()> {
        let mut paths: Vec<PathBuf> = Vec::new();
        let config_value = std::fs::read(config_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
        let default_data = PathBuf::from(service::DEFAULT_DATA);
        let db_path = config_value
            .as_ref()
            .and_then(|value| value.get("db_path"))
            .and_then(serde_json::Value::as_str)
            .map(PathBuf::from)
            .unwrap_or_else(|| default_data.join("filehub.db"));
        let users_root = config_value
            .as_ref()
            .and_then(|value| value.get("users_root"))
            .and_then(serde_json::Value::as_str)
            .map(PathBuf::from)
            .unwrap_or_else(|| default_data.join("users"));
        let cache_dir = config_value
            .as_ref()
            .and_then(|value| value.get("cache_dir"))
            .and_then(serde_json::Value::as_str)
            .map(PathBuf::from)
            .unwrap_or_else(|| default_data.join("cache"));
        for suffix in ["", "-wal", "-shm"] {
            let mut db = db_path.clone().into_os_string();
            db.push(suffix);
            paths.push(PathBuf::from(db));
        }
        paths.push(users_root);
        paths.push(cache_dir);
        paths.push(config_path.to_path_buf());
        for path in &paths {
            guarded_remove(path)?;
        }
        if let Some(parent) = config_path.parent()
            && std::fs::read_dir(parent).is_ok_and(|mut entries| entries.next().is_none())
        {
            let _ = std::fs::remove_dir(parent);
        }
        if let Some(data_dir) = db_path.parent()
            && !data_dir.starts_with("/etc")
            && std::fs::read_dir(data_dir).is_ok_and(|mut entries| entries.next().is_none())
        {
            let _ = std::fs::remove_dir(data_dir);
        }
        println!("已删除配置和数据文件。");
        if remove_service_user_if_safe(service_user) {
            println!("已删除系统用户 {service_user}。");
        } else {
            println!("保留系统用户 {service_user}（无法确认是安装向导创建，或手工检查后删除）。");
        }
        Ok(())
    }

    fn guarded_remove(path: &Path) -> anyhow::Result<()> {
        if !path.exists() && std::fs::symlink_metadata(path).is_err() {
            return Ok(());
        }
        let normalized = path.to_string_lossy();
        if matches!(
            normalized.as_ref(),
            "/" | "/home" | "/usr" | "/etc" | "/var" | "/tmp" | "/root" | "/srv"
        ) {
            bail!("拒绝删除系统路径：{normalized}");
        }
        if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
            std::fs::remove_file(path)?;
        } else if path.is_dir() {
            std::fs::remove_dir_all(path)?;
        } else {
            std::fs::remove_file(path)?;
        }
        println!("已删除 {}", path.display());
        Ok(())
    }

    fn remove_service_user_if_safe(user: &str) -> bool {
        if user.is_empty() || user == "root" {
            return false;
        }
        let Ok(output) = Command::new("getent").args(["passwd", user]).output() else {
            return false;
        };
        if !output.status.success() {
            return false;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let fields: Vec<&str> = text.trim().split(':').collect();
        if fields.len() < 7 {
            return false;
        }
        let shell = fields[6];
        let home = fields[5];
        if !(shell.ends_with("nologin") || shell.ends_with("/false")) {
            return false;
        }
        if !(home.starts_with("/home/") || home == service::DEFAULT_DATA) {
            return false;
        }
        Command::new("userdel")
            .arg(user)
            .status()
            .is_ok_and(|status| status.success())
    }

    fn confirm(label: &str, default: bool) -> anyhow::Result<bool> {
        let suffix = if default { "[Y/n]" } else { "[y/N]" };
        loop {
            print!("{label} {suffix}: ");
            io::stdout().flush()?;
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            let answer = line.trim().to_ascii_lowercase();
            if answer.is_empty() {
                return Ok(default);
            }
            match answer.as_str() {
                "y" | "yes" => return Ok(true),
                "n" | "no" => return Ok(false),
                _ => println!("请输入 y 或 n。"),
            }
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::*;

    pub fn run(yes: bool, purge_data: bool, force: bool) -> anyhow::Result<()> {
        let _ = (yes, force);
        crate::service::uninstall()?;
        let _ = std::process::Command::new("netsh")
            .args(["advfirewall", "firewall", "delete", "rule", "name=FileHub"])
            .status();
        let _ = std::process::Command::new("reg")
            .args([
                "delete",
                r"HKLM\Software\Microsoft\Windows\CurrentVersion\Uninstall\FileHub",
                "/f",
            ])
            .status();
        if purge_data {
            let data = std::path::Path::new(r"C:\ProgramData\FileHub");
            if data.exists() {
                std::fs::remove_dir_all(data)?;
                println!("已删除 {}", data.display());
            }
        } else {
            println!("配置和数据已保留：C:\\ProgramData\\FileHub");
        }
        let exe = std::env::current_exe().ok();
        if let Some(exe) = exe
            && let Some(dir) = exe.parent()
            && dir
                .to_string_lossy()
                .to_ascii_lowercase()
                .contains("program files")
        {
            println!("请手动删除安装目录：{}", dir.display());
        }
        Ok(())
    }
}
