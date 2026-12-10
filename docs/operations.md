# FileHub 运维手册

## 部署

推荐用自带向导完成首次安装：创建服务用户和目录、写配置、把二进制装到 `/usr/local/bin/filehub`、生成并启动 systemd unit，最后打印访问地址和首次设置 token。

```bash
# 从 GitHub Releases 下载对应架构的静态二进制；也可在源码目录执行 make build。
chmod +x filehub-*-x86_64-unknown-linux-musl
sudo ./filehub-*-x86_64-unknown-linux-musl setup          # 交互
sudo ./filehub-*-x86_64-unknown-linux-musl setup --yes    # 默认值，非交互
```

默认值：监听 `0.0.0.0:8080`、数据目录 `/home/filehub`、配置 `/etc/filehub/config.json`、服务用户 `filehub`。没有 systemd 的环境只写配置并提示前台运行命令，不会假装安装成功。

手动安装（不使用向导）：

```bash
sudo install -m 0755 filehub-*-x86_64-unknown-linux-musl /usr/local/bin/filehub
sudo useradd --system --create-home --home-dir /home/filehub --shell /usr/sbin/nologin filehub
sudo mkdir -p /etc/filehub /home/filehub/users /home/filehub/cache
sudo cp config.example.json /etc/filehub/config.json
sudo chown -R filehub:filehub /home/filehub
sudo filehub service install --start
```

使用专用非 root 用户运行，确保 `users_root`、`db_path` 父目录、`cache_dir` 可写。这些目录缺失时会在启动或 `reload_settings` 时自动创建（Unix 下 `users_root`/`cache_dir` 会收紧到 `0700`），但属主仍需提前配置；外部存储根不会被自动创建。

### 外部目录权限

FileHub 的“可写”是应用层判断（root 配置、用户授权）和**服务进程的系统权限**取交集。非 root 运行时，外部目录必须对服务账号可写，否则列表会直接显示“只读（系统）”，写操作返回 `403 PERMISSION_DENIED`。

推荐用属组或 ACL 授权，而不是 `chmod 777`：

```bash
# 属组方式
sudo chgrp -R filehub /mnt/media/photos
sudo chmod -R g+rwX /mnt/media/photos
sudo find /mnt/media/photos -type d -exec chmod g+s {} +

# ACL 方式（不改变原属组）
sudo setfacl -R -m u:filehub:rwX /mnt/media/photos
sudo setfacl -R -d -m u:filehub:rwX /mnt/media/photos
```

目录需要同时具备 `w` 和 `x` 才能在内部创建、删除、重命名条目；只读目录用 `chmod 0555` 即可。FileHub 每次列目录都会探测当前目录，权限变更无需重启即可生效；父列表不会逐个探测子目录，进入子目录后才判定。

**root 运行**：`access(W_OK)` 对 `0555` 目录也会返回可写（root 确实能写），文件系统只读探测基本失效；只读挂载仍能通过 `statvfs` 识别。应用层只读仍然有效，但没有任何系统权限兜底，误删风险由 root 自己承担。保留 `ProtectSystem=strict` + `ReadWritePaths` 限制可写范围，并且不要把 `/`、`/etc`、`/root` 整体添加为读写目录。

**Windows**：无法可靠探测目录 ACL 写权限，列表只反映应用层只读；写失败时统一返回 `403 PERMISSION_DENIED`。以 LocalSystem 运行时同样只挂载必要的数据目录。

## Docker

官方镜像只封装 Release 里的静态 musl 二进制，不在镜像内编译 Rust。每次推送正式版标签时会自动构建并推送 `linux/amd64` 和 `linux/arm64` 多架构镜像；`vX.Y.Z-alpha.N` 等预发布标签不构建镜像：

```bash
docker run -d --name filehub \
  -p 8080:8080 \
  -v filehub-data:/data \
  ghcr.io/llesue/filehub:latest
```

生产环境应固定具体版本（例如 `ghcr.io/llesue/filehub:vX.Y.Z`），不要长期跟踪 `latest`。

首次发布后，GHCR 包默认是 private；需要允许匿名拉取时，在仓库的 Packages 设置里把 `filehub` 改为 public，否则未登录的 `docker pull` 会返回 401。

容器内约定：

- 监听 `0.0.0.0:8080`，对外只暴露给反向代理或需要的网段。
- `/data` 是唯一需要持久化的目录，包含 `filehub.db`、`users/`、`cache/` 和首次启动的 `setup-token.txt`。
- 进程以 `1000:1000` 运行；镜像里的 `/data` 权限是 `0700`。
- 配置固定为 `/etc/filehub/config.json`（默认指向 `/data`）。要改 `trusted_proxies` 等部署级配置时，挂载自己的 config 覆盖它。
- 首次启动用 `docker logs filehub` 里的 setup token 创建管理员；自动化部署可以通过 `FILEHUB_SETUP_TOKEN` 指定。
- 镜像没有 shell、curl 等工具。排障用日志、管理页和 `docker cp`，不要依赖 `docker exec sh`。

### 数据目录权限

命名卷最简单，首次创建时会继承镜像里的 `1000:1000` 和 `0700`：

```bash
-v filehub-data:/data
```

bind mount 必须自己准备目录，Docker 不会把镜像里的属主带到宿主机：

```bash
sudo install -d -o 1000 -g 1000 -m 700 /srv/filehub
docker run -d --name filehub -p 8080:8080 -v /srv/filehub:/data ghcr.io/llesue/filehub:latest
```

宿主机用户不是 1000 时，可以用 `--user "$(id -u):$(id -g)"`，并保证 `/data` 属于该用户；不要为了方便用 root 运行。

### 外部路径

管理页里的“外部路径”只认容器内路径，宿主机目录必须先挂载：

```bash
-v /mnt/media:/mnt/media:ro
```

然后在管理页添加 `/mnt/media`，再分配给用户。只读挂载会显示为只读；需要写入时改成读写挂载，并确保宿主机目录对 UID 1000 可写，优先用属组或 ACL：

```bash
sudo setfacl -R -m u:1000:rwX /mnt/media
sudo setfacl -R -d -m u:1000:rwX /mnt/media
```

要管理很多目录时，可以挂载一个父目录（例如 `-v /mnt:/mnt:ro`），再在管理页按子目录添加，避免每加一个目录就重建容器。不要挂载 `/`、`/etc`、`/root` 或 Docker socket。Docker 的 `-v` 在宿主机路径不存在时会静默创建空目录，重要路径建议先用 `--mount type=bind,source=...,target=...` 或提前 `mkdir` 确认。

### Compose

[`docker/compose.yaml`](../docker/compose.yaml) 是可直接改用的示例，默认包含只读根文件系统、`/tmp` tmpfs、`CAP_DROP=ALL`、`no-new-privileges` 和 30 秒停止宽限期。启动：

```bash
docker compose -f docker/compose.yaml up -d
```

升级：

```bash
docker compose pull
docker compose up -d
```

启动时会自动执行数据库迁移；升级前先停止容器并备份 `/data`。SQLite 使用 WAL，运行中不能只复制 `filehub.db`；推荐停容器后整体复制，或在宿主机用 `sqlite3 /srv/filehub/filehub.db ".backup ..."`。

### 反向代理

FileHub 运行在容器里时，反向代理看到的来源地址通常不是 `127.0.0.1`，而是 Docker bridge 网关（例如 `172.17.0.1`）或代理容器所在网段。把实际来源网段加入 `security.trusted_proxies`，否则审计日志和限速会把所有请求当成代理地址。只填代理到 FileHub 这一段使用的地址，不要信任公网网段。HTTPS 部署同时把 `security.cookie_secure` 设为 `true`。

### ffmpeg

官方镜像不包含 `ffmpeg`，视频缩略图和音频转码默认禁用。需要时基于官方镜像派生：

```dockerfile
FROM ghcr.io/llesue/filehub:vX.Y.Z
COPY --from=mwader/static-ffmpeg:9.1 /ffmpeg /usr/local/bin/ffmpeg
COPY --from=mwader/static-ffmpeg:9.1 /ffprobe /usr/local/bin/ffprobe
```

镜像里的 `PATH` 已包含 `/usr/local/bin`，启动时会自动检测。`ffmpeg` 和 `ffprobe` 必须来自静态构建，宿主机的动态链接版本不能直接在 scratch 镜像里运行。分发派生镜像时需自行遵守 FFmpeg 及其编解码库的许可证。

### 健康检查

镜像内没有可用的 shell 或 curl，默认不声明 Docker `HEALTHCHECK`；编排层直接探测 `GET /healthz`，返回的 JSON 中 `service` 为 `filehub`。`docker stop` 会触发 SIGTERM，FileHub 会取消后台任务、执行 WAL checkpoint 后退出，建议给大文件任务留出 30 秒以上的停止宽限期。

## 服务管理（Linux）

`systemd` 是 Linux 上唯一的 supervisor：FileHub 进程始终前台运行，`filehub service` 只是 `systemctl` 的薄封装，不会自己 fork、daemon 化或写 PID 文件。

```bash
filehub service status            # 0 active / 3 inactive / 4 未安装
filehub service status --json
sudo filehub service start
sudo filehub service stop
sudo filehub service restart
sudo filehub service install --start
sudo filehub service install --force     # 覆盖非 FileHub 生成的 unit
sudo filehub service install --upgrade   # 刷新 unit 并重启已安装服务
sudo filehub service uninstall           # 只删 unit，保留配置和数据
```

行为约定：

- 需要 root 的命令在非 root 下直接提示 `sudo`，不自动提权。
- 已有 `filehub.service` 且是 FileHub 生成的 unit：`service install` 只打印 unit 路径、状态、版本、配置和后续命令，不覆盖；加 `--force` 才重写。
- 已有同名 unit 但不是 FileHub 生成的：默认拒绝并显示 `systemctl cat filehub.service`，加 `--force` 才覆盖。
- 没有 systemd（容器、WSL、OpenRC 等）：明确报错，不安装 unit。
- 安装前检查端口，避免和手动启动的实例抢端口。
- `uninstall` 默认不删除数据库、配置和用户目录。

## systemd unit

`filehub service install` 生成的 unit（路径、用户、数据目录会按配置调整）：

```ini
# Managed-By: FileHub
[Unit]
Description=FileHub self-hosted file manager
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=filehub
Group=filehub
WorkingDirectory=/home/filehub
ExecStart=/usr/local/bin/filehub --config /etc/filehub/config.json
Restart=on-failure
RestartSec=2
UMask=0077
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ReadWritePaths=/home/filehub
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX
CapabilityBoundingSet=

[Install]
WantedBy=multi-user.target
```

加固项说明：

- `NoNewPrivileges=true`：禁止服务通过 setuid/setgid 程序或 capability 提权
- `PrivateTmp=true`：服务使用独立的 `/tmp`，看不到宿主机其他进程的临时文件
- `ProtectSystem=strict`：整个文件系统只读，仅 `/dev`、`/proc`、`/sys` 保持可写；配置目录 `/etc/filehub` 因此只读，符合运行需要
- `ReadWritePaths=/home/filehub`：只放开数据目录写权限，覆盖 `users_root`、`cache_dir` 和 `db_path` 的父目录；如果这些路径配置到别处，需要逐个加入
- `UMask=0077`：服务创建的新文件默认仅属主可读写，避免上传文件和临时文件被其他用户读取
- `RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX`：只允许 IPv4、IPv6 和 Unix socket，禁止其他地址族
- `CapabilityBoundingSet=`：清空 capability 集合，服务不保留任何 Linux capability

不要设置 `ProtectHome=yes`：systemd 会隐藏整个 `/home`，`/home/filehub` 下的数据对服务不可见，启动、索引、上传都会失败。也不能用 `ProtectHome=read-only`，因为 FileHub 必须写数据目录；保持 `ProtectHome` 未设置即可。

日志输出到 stdout/stderr，由 journald 收集：

```bash
journalctl -u filehub -f
```

## 升级（Linux）

```bash
sudo /path/to/new/filehub setup
```

向导会读取已安装 unit 的二进制和配置，比较版本：

- 新版本：确认后停服务，备份旧二进制到 `/usr/local/bin/filehub.bak-<时间戳>`，备份数据库（`filehub.db` 及 `-wal`/`-shm`），替换二进制，跑 `--check-config`，启动并等待健康检查。
- 健康检查失败：自动停新服务、恢复旧二进制和数据库，再启动旧版本并报错。
- 同版本：提示已是最新。
- 旧版本：默认拒绝降级，`--force` 才继续。
- `--yes`：非交互执行默认动作（有新版本时直接升级）。

`ReadWritePaths` 会自动包含 `db_path` 父目录、`users_root` 和 `cache_dir`；如果配置改了这些路径，重新执行 `sudo filehub service install --force --start` 刷新 unit。

## Windows 服务日志

Windows 服务日志按天写入 `%ProgramData%\FileHub\filehub.log.<date>`（例如 `filehub.log.2026-11-16`）。`log.retention_days` 控制保留天数：默认 `14`，`0` 表示不清理，最大 `3650`。服务启动时和每小时维护任务会删除超过保留期的 `filehub.log.*` 文件。Linux 前台或 systemd 运行时不走这条路径，日志仍由 journald 管理。

## 反向代理

不要把 FileHub 直接暴露到公网。由 Caddy 或 Nginx 终止 TLS，再通过回环地址或私有网络把流量转发给 FileHub。反向代理和 FileHub 在同一台机器时，建议把 `listen` 设为 `127.0.0.1:8080`，避免绕过代理直接访问。

代理必须保留原始 `Host`，并转发客户端地址 `X-Forwarded-For`、`X-Real-IP` 和原始协议 `X-Forwarded-Proto`（`http`/`https`）。这些头必须由代理覆盖，不能追加客户端预置的值，否则客户端可以伪造审计 IP。

FileHub 只在对端地址命中 `security.trusted_proxies` 时才信任转发头。本机回环地址（`127.0.0.1/32`、`::1/128`）默认已在信任列表里，同机反向代理无需额外配置；如果代理在 Docker 或其他机器上，把代理连接 FileHub 时使用的源地址/网段填进去。不匹配时，审计日志记录的是代理地址。公网使用 HTTPS 时把 `security.cookie_secure` 设为 `true`；如果仍在用 HTTP 测试却开启它，浏览器不会保存会话 Cookie。

```json
{
  "security": {
    "cookie_secure": true,
    "trusted_proxies": ["127.0.0.1/32", "::1/128", "172.17.0.0/16"]
  }
}
```

反向代理配置要点：

- WebSocket：`/api/v1/terminal/ws` 需要 HTTP/1.1 以及 `Upgrade`/`Connection` 头。Caddy 自动处理；Nginx 需要下面的 `map` 块。
- 上传请求体上限：要大于 `uploads.chunk_size`（默认 8 MiB），示例给 32 MiB；调大分片后同步调大。
- 下载/ZIP 流式响应：关闭代理缓冲（Nginx `proxy_buffering off` 与 `proxy_request_buffering off`，Caddy `flush_interval -1`）。下载不发送 `X-Accel-Buffering`；实时事件流（`/api/v1/events`、公开分享事件流）会发送 `X-Accel-Buffering: no`，但仍建议在代理侧关闭缓冲。
- 长下载/大 ZIP：示例给 1 小时读写超时；如果归档可能更久，继续调大，或降低 `downloads.zip_max_bytes`。

### Caddy

```caddyfile
files.example.com {
    request_body {
        max_size 32MB
    }

    # WebSocket（包括 /api/v1/terminal/ws）由 reverse_proxy 自动转发。
    reverse_proxy 127.0.0.1:8080 {
        header_up Host {host}
        header_up X-Forwarded-For {remote_host}
        header_up X-Real-IP {remote_host}
        header_up X-Forwarded-Proto {scheme}

        flush_interval -1
        transport http {
            read_timeout 1h
            write_timeout 1h
        }
    }
}
```

Caddy 会自动申请 TLS 证书，`reverse_proxy` 默认支持 WebSocket 升级。`header_up` 会覆盖客户端预置的转发头。

### Nginx

把升级映射放在 `http` 上下文（例如 `/etc/nginx/conf.d/filehub-upgrade.conf`），然后使用下面的 `server` 块：

```nginx
map $http_upgrade $connection_upgrade {
    default upgrade;
    ''      close;
}

server {
    listen 443 ssl;
    server_name files.example.com;

    ssl_certificate     /etc/letsencrypt/live/files.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/files.example.com/privkey.pem;

    client_max_body_size 32m;

    location / {
        proxy_pass http://127.0.0.1:8080;

        # WebSocket：/api/v1/terminal/ws 使用上面的 upgrade map。
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;

        proxy_request_buffering off;
        proxy_buffering off;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
    }
}
```

`$proxy_add_x_forwarded_for` 会追加客户端预置的 XFF，第一个地址仍可伪造，所以这里必须用 `$remote_addr` 覆盖。代理运行在 Docker 中时，`proxy_pass` 使用容器地址或网桥地址，并把对应的源地址加入 `security.trusted_proxies`。

## 备份与恢复

SQLite 使用 WAL：正常运行时最近的写入可能还在 `filehub.db-wal` 中（自动 checkpoint 阈值 1000 页，WAL 上限约 64MB）。优雅关闭会执行 `wal_checkpoint(TRUNCATE)` 并清空 WAL；硬崩溃后残留的 WAL 会在下次启动时自动恢复。不能只复制 `.db` 文件。推荐：

```bash
sqlite3 /home/filehub/filehub.db ".backup '/backup/filehub-$(date +%F).db'"
```

或：

```bash
sqlite3 /home/filehub/filehub.db "VACUUM INTO '/backup/filehub-$(date +%F).db'"
```

恢复：停止服务 → 用备份替换 `db_path` → 删除旧 `-wal`/`-shm` → 启动。用户文件不在 DB 中，需单独用文件系统快照/rsync 备份 `users_root`。

## 升级

1. 备份 DB 与 `users_root`
2. 替换二进制
3. 启动时自动执行 forward-only 迁移
4. 检查 `journalctl` 与 `/healthz`

## 故障排查

- `503 frontend not built`：发布时未先执行前端构建，重新 `make build`
- 启动失败并提示 users_root：显式配置的目录必须存在且为目录
- 登录 429：同一用户名 5 次失败后锁定 5 分钟
- 上传 507：用户配额不足
- 上传 429：同一用户未完成的会话超过 `uploads.concurrency_per_user`（默认 `32`，暂停的上传也会占用会话），等待过期或取消旧上传
- 上传支持分片续传：刷新页面后重新选择相同文件会复用服务端会话并跳过已收分片；主动取消会删除临时文件
- 0 字节文件可以上传；Windows 文件名按 UTF-16 长度校验
- 缩略图不显示：确认 `thumbnails.enabled`；HEIC 按设计降级为图标；无 ffmpeg 时 AVIF/视频降级为图标；RAW 需要文件内嵌的 JPEG 预览；超大 progressive JPEG / 大 PNG / 大 TIFF 首次放大时后台生成 1:1 tile 缓存；CPU 或可用内存不足时会推迟，期间仍显示预览放大；Windows 上不支持的格式会尝试系统 Shell 缩略图，未安装对应缩略图处理器时仍显示图标

## 后台任务与目录大小

目录大小、复制/移动、索引和缩略图都由进程内后台任务执行，HTTP 请求只负责入队和查询状态。

- `jobs.io_workers` 控制目录大小和索引等后台维护任务的磁盘并发，默认 `1`
- `jobs.interactive_workers` 控制复制/移动等交互任务的并发，默认 `2`；与后台维护任务分开，避免移动任务长时间停在“排队中”
- `jobs.dir_size_workers` 控制目录大小扫描的并发，默认 `1`；与索引任务分开，索引大目录时目录大小仍能刷新
- `jobs.queue_max` 是全局等待队列上限，默认 `256`
- `jobs.dir_size_ttl_seconds` 控制目录大小缓存有效期，默认 `300` 秒
- `jobs.dir_size_use_logical` 默认 `true`（逻辑大小）；设为 `false` 使用磁盘块大小并在 Unix 上按 inode 去重硬链接
- `index.scheduled_scans` 启用后台索引维护，默认 `true`
- `index.quick_scan_minutes` 只 stat 已知目录 mtime，变化才重读，默认 `10` 分钟
- `index.full_scan_hours` 周期性完整重建索引，默认 `24` 小时
- `index.auto_index_on_browse` 在浏览到未索引目录时后台补一次非递归索引，默认 `true`
- 扫描父目录时会同时写入其所有子目录的大小，进入子目录不再重复扫描
- 服务重启后已完成的目录大小仍可用；未完成的后台任务会标记为失败，需要时自动重新入队
- 复制/移动任务可通过 `DELETE /api/v1/jobs/{id}` 取消，已写入的部分目标会被清理

管理页的“系统状态”会显示后台任务队列、目录大小缓存状态、数据库/WAL 大小和最近慢请求。

## 审计与数据保留

- `jobs.audit_retention_days`：审计日志保留天数，默认 `90`
- `jobs.audit_max_rows`：审计日志最大条数，默认 `200000`
- `jobs.job_retention_days`：已完成任务保留天数，默认 `30`
- 目录大小历史行保留 30 天，由每小时维护任务清理
- 每小时执行一次 WAL checkpoint；备份时仍应使用 `.backup` 或 `VACUUM INTO`

## 索引

- 索引任务在后台队列执行，可按 `GET /api/v1/jobs/{id}` 查看进度并通过 `DELETE` 取消
- 父根覆盖子根时只索引父根，管理页会在子根旁显示“已被父根覆盖”
- `indexed_dirs.total_size_bytes` 保存完整索引的子树大小；部分索引不会当作最终大小使用
- 索引条目保存 `mime_type`、`created_at`、`has_preview`、`is_hidden`，列表和缩略图不再只靠扩展名猜测
- 搜索结果支持 `min_size`、`max_size`、`modified_after`、`modified_before`、`is_dir`、`kind`
- 缩略图失败会写 `.fail` 负缓存标记，同一文件/尺寸不会重复解码；成功结果支持 `ETag`/`If-None-Match` 返回 304
- `thumbnails.preview_workers`（默认 `1`）为预览大图保留独立并发；列表小图使用 `workers - preview_workers` 的通道，滚动目录不会阻塞预览。预览任务还有少量保留队列名额，避免目录缩略图占满队列后返回 503
- 大图 1:1 tile 缓存（`thumbnails.tile_cache`，默认开启）：
  - `tile_trigger_ms` 默认 `500`：按格式的每百万像素耗时估算超过该值才缓存；`0` 表示达到像素下限就缓存
  - `tile_min_pixels` / `tile_max_pixels` 默认 `8MP` / `300MP`
  - `tile_size` 默认 `1024`；不透明 tile 用 JPEG，带 alpha 的 PNG/TIFF 用 PNG
  - 进程内最多缓存 64MB 已解码 tile，加速平移和重复 crop；只占内存，不写盘，重启即清空
  - `tile_cache_max_bytes` 默认 `5GiB`，`tile_cache_max_age_days` 默认 `7` 天，`tile_max_file_bytes` 默认 `1GiB`
  - `tile_ms_per_mp_progressive/tiff/png/other` 是每种格式的初始耗时估计；实际构建耗时保存在 `cache/tiles/calibration.json` 并自动校准
  - 缓存按内容签名寻址，可跨机器预热：`filehub tiles <源文件> --cache <缓存目录>`；多页 TIFF 加 `--page`
- `thumbnails.video_timeout_secs` 现在会真正限制 ffmpeg 抽帧时间，超时会 kill 进程
- 索引条目按 500 条一批提交，避免单个大目录长时间持有 SQLite 写锁；数据库连接池优先使用空闲连接
- 路径缓存失效会合并为一个事务；删除超过 500ms 会记录 `slow delete request`，包含 resolve/remove/cache/audit 各阶段耗时
- 审计日志由后台批量写入（最多 200 条或 1 秒），服务优雅关闭时会 flush
- Windows 上优先使用 MFT + USN Journal 增量；USN 不可用/回退时自动走 MFT/目录扫描。USN 状态按 volume 存在 `usn_state` 表
