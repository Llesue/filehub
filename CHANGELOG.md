# Changelog

## v1.1.0 - 2027-01-01

### Added

- Large text files open read-only in a chunked viewer; files up to 8 MiB use a lightweight plain-text editor without live Markdown preview.
- Complete uninstall support for Linux and Windows, keeping configuration and data unless explicitly purged.
- Panorama thumbnails show a 360° badge.

### Fixed

- Deleting or renaming symlinks no longer affects their targets, and hard links cannot bypass read-only roots or trusted links.
- Public shares cannot expose hidden files through symlinks.
- The 360° panorama seam no longer shows a dashed line, and the lightbox background no longer shows occasional vertical artifacts.
- Missing CSRF and token-scope checks were added to remote probe/preview/test and hash batch endpoints.
- Setup warns when listening on plaintext HTTP outside loopback.

## v1.0.2 - 2026-12-29

### Fixed

- Editing after jumping from the Markdown outline no longer moves the cursor back to the last selected heading while typing.

## v1.0.1 - 2026-12-28

A small bug-fix release. It seems FileHub really has very few users: the remote-directory focus issue has been around for so long and nobody filed an issue about it.

### Fixed

- Nested dialogs no longer lose focus to their parent dialog, restoring inputs and actions in remote sharing settings, remote mount server addresses, share QR dialogs and confirmation dialogs.
- Share QR cards show the configured brand name and initial instead of a hardcoded FileHub label.
- Read-only remote shares and shares under read-only roots lock the read-write switch instead of attempting a rejected change.

### Changed

- Remote directory mounts and sharing folders with other instances are enabled by default.
- Copy and move progress lists follow the active file automatically unless the user scrolls up to inspect earlier files.

## v1.0.0 - 2026-12-23

FileHub has reached its expected goals. Starting with 1.0.0 it exits the frequent-update phase and moves to stable maintenance; issues and suggestions are still welcome.

### Fixed

- Custom brand icons stay within their 24px/32px containers on older Chromium/Edge browsers, and login, share and full-screen layouts fall back to `100vh` when `100dvh` is unavailable.
- Older browser compatibility: unsupported `replaceAll`/`Array.at` calls and `:has()` selectors were removed; `color-mix()`, `inset`, `aspect-ratio`, backdrop blur and `ResizeObserver` gained fallbacks; rounded favicon rendering no longer depends on `CanvasRenderingContext2D.roundRect()`.

## v0.4.5 - 2026-12-19

### Fixed

- The notification center and sort popovers stay above a docked text editor instead of being covered by it.

## v0.4.4 - 2026-12-18

### Fixed

- Uploads normalize legacy Android millisecond timestamps to Unix seconds and reject implausible future modification times instead of storing dates centuries ahead or failing at finalize.

## v0.4.3 - 2026-12-18

### Added

- Public share pages preview text and Markdown files in a read-only reader, with encoding detection, Markdown rendering and safe relative-link handling.
- Text files in directory and collection shares show a preview action in grid and list views.
- Single-file text shares open the preview directly after loading metadata, including after unlocking a password-protected share.

### Fixed

- Docked Markdown editor outline items keep their natural height and scroll instead of being compressed and overlapping when a document has many headings.
- Docked Markdown editor outline follows the active heading, scrolling itself as the preview or cursor moves.
- Markdown preview code blocks keep their copy button fixed while scrolling horizontally, and copying falls back to the legacy clipboard path when the browser Clipboard API is unavailable.

## v0.4.2 - 2026-12-17

### Changed

- Long Markdown documents and other text files automatically open docked on desktop when their content would overflow the modal; narrow screens keep the full-screen modal.
- All text editors support manual docking, the action is renamed from Restore to Float, and plain-text docked editors stay centered at a readable width without an outline; auto-docking is decided once per open.
- Federation search uses keyset pagination instead of a 500-result offset cap, and token updates distinguish an omitted expiry from an explicitly permanent value.
- Partial indexed directory sizes are returned immediately as a lower bound while a full refresh runs in the background.
- Local share items for downloads, collections, thumbnails and RTC sessions are resolved from their original root and relative path, so they remain valid if roots change.
- The upload queue no longer runs unused browser-side histogram preprocessing; the terminal keeps bounded scrollback and follows output only while scrolled near the bottom.

### Performance

- Remote transfer probes are capped at 16 MiB, measure relay and direct paths concurrently, and share one decision per root and direction across concurrent jobs.
- Mount listings batch root, token and endpoint queries and offload thumbnail-cache scans; health checks back off when the mount table cannot be read.
- Thumbnail cache hits skip reading the source header, expired failure records retry automatically, crop cache misses are rechecked after acquiring the preview permit, and concurrent requests share jobs and publish one notification.
- Tile status and manifest probing runs off the async runtime, tile writes stop as soon as the byte limit is exceeded, and aborted tile loads are retried instead of marked failed.
- Usage refreshes are serialized with generation tracking, directory-size polling backs off and pauses in hidden tabs, directory navigation no longer leaves the loading-more state stuck, and hidden share-management pages stop polling.
- Federation ZIP streaming reserves stream and ZIP slots before spooling, cleans temporary files on every failure path, and remote cache pruning keeps linear entry accounting.
- Update checks stream with a hard body limit and back off after failure; ffprobe audio probes are time-limited; STUN probes share a total deadline and single-flight selection; remote search and directory transfers avoid per-directory stat calls.

### Fixed

- Read-only API tokens can no longer call write endpoints; terminal WebSockets revalidate the session before every command; password hashing and verification share a bounded worker pool; concurrent setup or admin changes cannot race the last administrator.
- Login rate limiting evicts the oldest failure instead of clearing all records; changing a password revokes API tokens; share password changes, unlock, revoke and link rotation invalidate old tickets and enforce unlock limits.
- Share uploads enforce quota and size limits, merge concurrent chunk bitmaps atomically and clean temp files on purge; public local and remote shares reject path escapes, hidden files and untrusted symlink targets.
- Federation grants reject empty-path root operations, delegated grants follow parent mode and chain-sharing changes, public-share RTC delegation is limited to the share target in read-only mode, and federation data/upload sessions enforce concurrency, quota, timeout and pinned-IP connection limits.
- SSRF validation covers IPv6 NAT64, 6to4, Teredo, site-local and trailing-dot hosts; federation WebSockets connect to the validated IP while preserving the original TLS hostname.
- Upload chunk and completion operations are serialized per session, completion uses atomic no-replace rename with overwrite handling, overwrite usage is recorded as a delta, cross-root transfers use unique temp files cleaned on failure, and command-line cp/mv reauthorize targets and reject symlinks.
- Editor saves preserve file permissions and clean temp files on failure, editor reads/probes are bounded, encoding detection runs off the async runtime, and local saves are serialized per path.
- Unzip rejects invalid Windows file names and cleans temp dirs; archive ZIP stream errors are logged; partial directory-size scans, combined FTS/bigram search, stale job cleanup, job waiter notification and cancelled scan frontier restoration are fixed.
- Windows fixes cover file identity, USN handle lifecycle, service upgrade database backup paths, MFT scan cancellation and entry limits, quick-scan metadata probing off the async runtime, and WIC dimension/buffer overflow checks.
- Media fixes cover bounded TIFF/RAW/JPEG/WIC decoding, TIFF streaming crop rounding, ffmpeg thumbnail scale/output limits, transcode stderr UTF-8 handling and cleanup, and bounded large-JPEG scans.
- Markdown initial previews respect the 300k live-preview limit, and outline extraction is debounced.
- Upload pause/resume races, WebRTC upload cancellation/backpressure waits, download fallback size validation and RTC WebSocket leaks are fixed.
- The frontend disconnects the event stream when the session expires, clears user-scoped state and storage on logout, resets batch counters on account switch, and stops timers/background requests on unified session reset.
- SharePage ignores stale navigation responses, transcode polling stops when the preview changes or is hidden, and navigation clears context timers.
- The filmstrip cancels in-flight thumbnail loads on collapse, the tile compositor does not mark aborted loads as failed and clears entries when manifest metadata changes, and the progress store cancels pending reset timers.
- SSE `remote.unmounted` is delivered to the client, NoticeDialog no longer triggers its action from focused buttons via global Enter handling, federation dialogs and the lightbox trap focus, and global file shortcuts are ignored while a modal or editor is active.
- Storage access degrades safely in private mode, terminal scrollback is bounded and follows output, hidden pages pause polling, and RTC tile/download WebSockets close on every failure path.
- Remote copy progress updates in 512 KiB steps and speed sampling only advances when bytes increase, so displayed speed stays stable instead of oscillating between coarse updates.

### Security

- Hardened public share authorization, federation delegation and upload isolation, SSRF and DNS-rebinding protections, atomic file replacement, symlink and archive extraction validation, password worker limits, session revalidation and modal shortcut isolation.

## v0.4.1 - 2026-12-17

### Added

- Markdown preview resolves relative links and opens local files and folders inside FileHub; external links open in a new window and preview images open in the lightbox.
- Markdown task checkboxes are clickable in preview and write `[ ]` / `[x]` changes back to the source file.
- Markdown preview renders `> [!NOTE]` style callouts and extended syntax: `==highlight==`, `^sup^`, `~sub~` and `++insert++`.
- Markdown code blocks show line numbers and a copy button.
- Markdown editor docks into the main content area with a heading outline: clicking an outline item jumps in preview or editor, the current heading is highlighted, and narrow screens use a collapsible outline drawer.
- Lightbox RGB histogram uses WebGPU compute for images, live video frames and animated GIF/WebP/APNG playback, with the CPU Canvas path retained as fallback.
- 360° panorama viewer renders through WebGPU with the existing WebGL2 renderer and flat-image fallback chain preserved.
- Large-image lightbox composites cached 1:1 tiles locally with WebGPU while zooming and panning, falling back to `/thumb/crop` when tiles or WebGPU are unavailable.
- Upload queue shows locally generated thumbnails, blurred placeholders and histograms, falling back to file-type icons.
- Added `/api/v1/thumb/tile-manifest` and `/api/v1/thumb/tile` for local-root virtual textures.

### Changed

- Docking and edit/preview switching preserve content, cursor and scroll positions; each open starts as a modal and closing a docked editor returns to the file list.
- Unsaved-change and conflict confirmations use action-specific labels.
- WebGPU can be disabled for troubleshooting with `?gpu=0` or `localStorage['filehub.webgpu'] = '0'`; device loss recovers once and then falls back.

### Performance

- Video histograms follow compositor frames with a three-buffer readback ring instead of 250 ms CPU canvas sampling.
- Tile panning and zooming avoid per-gesture server crop requests once the tile cache is ready.

### Fixed

- Large-image crops composite cached tiles directly into the bounded output buffer instead of a full tile-aligned canvas, and crop requests are serialized to prevent OOM kills while zooming very large images.
- Crop decoding now follows the detected image format instead of the file extension, fixing `.jpeg` files whose contents are actually PNG.

### Security

- Tile manifest and tile image endpoints enforce the same root/user and path checks as thumbnails, only serve local roots, and reject out-of-range tile coordinates.

## v0.4.0 - 2026-12-13

### Added

- Search across local and mounted remote directories in one result list, with per-source status for offline, unindexed, timed-out and older peers.
- Directory-scoped search: results start in the current folder (including subfolders) and automatically fall back to all sources when it has no matches.
- Multi-keyword AND search; two-character CJK terms use the bigram index.
- Relevance ordering (exact name, prefix, word boundary, contains), then newest modification time.
- Search results now use the shared file browser with list, thumbnail and tile views, sorting, selection, bulk delete and share.
- A globe marker before remote results shows the source on hover.
- Remote search results from updated peers include preview metadata, so thumbnails render in search results.

### Changed

- `/api/v1/search/all` includes remote roots by default; pass `include_remote=0` for local-only.
- Search scope and filters are consolidated in the path bar; the duplicate search title and result toolbar are gone.
- Sidebar roots are visually deselected during search, and clicking any root exits search.
- Remote peers advertise `search-path` and `search-terms`; capability changes are picked up by the health loop.
- Search API adds `rank`, `scope`, `fallback`, `fallback_reason`, `scope_index_state` and `sources`.
- New `federation.search_interactive_timeout_ms` setting, default 2000 ms.

### Fixed

- Single-root local search now supports cursor pagination.
- Remote search now forwards type, size, modified-time and directory filters.
- Empty search states no longer show a duplicate title, filter bar and sort controls.
- Portrait videos keep their native controls above the thumbnail filmstrip; video mode reserves bottom space so the dock never covers the progress bar.
- Older peers degrade gracefully: scoped search falls back to all, and multi-keyword queries are marked as phrase-matched.

### Performance

- Remote searches run in parallel with an interactive per-peer timeout; known-offline mounts are skipped without a request.
- FTS ranking and keyset pagination use one query per source, avoiding offset scans.

### Security

- Directory-scoped remote search validates the path on both sides and verifies the peer's applied scope before showing results.

## v0.3.3 - 2026-12-11

### Fixed

- 100% lightbox crops now fall back to the original source when the tile cache is not ready, and use tiles when ready, instead of falling back to an upscaled preview.
- Large PNG, BMP and ICO images above the direct-decode limit now use the tile cache instead of failing the crop and leaving the preview on screen.
- Cached thumbnails are validated against the requested size, so a stale small thumbnail can no longer make a full lightbox preview look blurry.
- Leaving the 360° panorama viewer no longer leaves the blurred loading layer on screen; the flat preview stays loaded underneath.
- Short file names such as `cry.gif` are no longer truncated to `cry....`.
- Large JPEG crops align to the scaled TurboJPEG iMCU size, fixing failures at 5/8 and 3/8 scaling.
- JPEG crops above 8192 px no longer decode a downsampled source before cropping.

### Changed

- The tile cache is now a best-effort cache: missing, deferred or failed tiles fall back to the original crop; the preview is only a loading placeholder.
- PNG, BMP and ICO direct crops are encoded as PNG; JPEG crops remain JPEG q90. Tiles remain JPEG q92, with PNG for alpha.
- The 1024 px loading image no longer occupies the reserved lightbox preview slot, so grid thumbnails cannot block the 2048 px preview.

### Performance

- Windows reuses a single full-resolution decode after the first WIC crop fallback; repeat crops for the same image drop from about 10.7 s to about 18 ms.
- Windows tile builds use the WIC JPEG encoder; a 232-tile 235 MP CMYK progressive JPEG builds in about 13.9 s.

## v0.3.2 - 2026-12-11

Building the [Micasa](https://github.com/Llesue/micasa) project taught us a lot; this release feeds many of those features and settings back into FileHub.

### Added

- A 360° panorama viewer in the lightbox: 2:1 equirectangular images open it automatically, it auto-rotates, and a toolbar button or `P`/`Esc` toggles it. Panoramas use an 8192 px texture instead of the normal lightbox preview.
- A persistent details panel with file dimensions, colour space, page count, EXIF camera fields and an RGB histogram. The histogram stays 2:1, and video histograms follow the playing frame.
- A 1:1 tile cache for very large images. Progressive JPEG, large PNG and TIFF now load only the visible tiles at 100% instead of re-decoding the whole file.
- High-resolution crops for the zoomed lightbox, double-click fit/100% with a smooth return, image rotation through EXIF Orientation, colour inversion, alpha-preserving PNG previews, and a delayed loading mark.
- RAW files (CR2, CR3, NEF, ARW, DNG and more), ICO, multi-page TIFF and AVIF previews. AVIF requires ffmpeg.
- CMYK and ICC-tagged JPEG/TIFF previews are converted to sRGB.
- Large JPEGs use DCT-scaled decoding and large TIFFs stream strip by strip, with a bounded large-image worker pool.
- A bottom filmstrip for folder navigation, capped at 70% of the available viewport, loading thumbnails outward from the current image in both directions.

### Changed

- The details panel reserves a real column: opening it resizes the image, video or panorama viewport and recrops the sharp 100% region. Portrait videos now fit inside the stage instead of overflowing.
- Linux JPEG decoding uses the C libjpeg-turbo TurboJPEG API; Windows uses WIC for JPEG decoding, cropping and shell-thumbnail fallbacks.
- Tile caches are content-addressed, 1024 px, alpha-aware, limited to 5 GiB and cleaned after 7 days without use. The trigger threshold adapts to measured decode cost and defers work when CPU or memory is low.
- Animated PNG and WebP files play the original animation instead of a static server thumbnail.
- The details histogram follows video playback from the current frame instead of showing the poster thumbnail.
- Windows builds link the C runtime statically and no longer need the Visual C++ redistributable.
- Builds fail when artifacts exceed their size budget, and the web app keeps the initial bundle under the configured gzip limit.

### Fixed

- Adobe CMYK/YCCK JPEG previews no longer appear inverted or nearly black.
- Transparent PNG and RGBA TIFF previews keep their alpha channel instead of showing the hidden background.
- Remote avatars use a stable peer/grant/owner/version identity and cannot switch to another user's image when a mount or grant identifier is reused.
- Large TIFF pages no longer fail with decoder-limit errors.

### Performance

- CMYK conversion and 1:1 tile encoding run in parallel. Building a 235 MP sample cache dropped from 77 s to about 21 s on Windows and from 16 s to about 5 s on Linux, with byte-identical tiles.
- Decoded tiles stay in a bounded 64 MB memory LRU; tile probes and the `used` timestamps are cached/throttled, so panning and status polling do less disk I/O.
- The web entry bundle is about 47% smaller (214 KB to 113 KB gzipped); admin, shares, audit, preferences, preview, terminal and editor screens load on demand.
- Release binaries use fat LTO and are about 8% smaller: the Linux x86_64 artifact dropped from 30 MiB to 28 MiB.

## v0.3.1 - 2026-12-06

### Added

- Remote sharing settings show each shared folder as a card with downstream-sharing switches, a read/write switch, token count and revoke action.
- Assigning external paths supports multi-select and per-path read/write permissions.
- The custom CSS editor now has CSS syntax highlighting, `.css` upload, a byte counter and a variables/selectors reference.
- Stable CSS variables and `data-fh-*` hooks for custom CSS; see `docs/custom-css.md`.

### Changed

- Settings controls are unified: capsule switches for on/off settings, square checkboxes for multi-select and permission matrices, and capsule read/write switches.
- Status-only information is rendered as gray text instead of pill-shaped controls.
- External paths, user roots and remote mounts use compact access-row cards; remote shares use a card list.
- Revoking a shared directory or access token, and promoting a user to admin, now require confirmation; row-level pending states prevent double submits.
- Shared `ui-*` primitives replace duplicated dialog, button, input and table styles.
- Tab in Markdown and plain-text editors inserts a real tab at the cursor instead of indenting the whole line, with four-column tab stops; Markdown preview uses the same tab size.
- Local roots use the server icon; remote roots without an avatar use the globe icon.

### Fixed

- English token counts showed “1 tokens”; Chinese could display an internal singular key. Counts are now correct in both languages.
- Editable controls and read-only status looked the same on remote mount and settings screens.
- Read-only file entries show a lock icon with a reason tooltip instead of a text badge, freeing filename space; read-only text files no longer expose edit actions.
- Markdown preview now honors table center and right alignment markers.
- Custom branding icons are rounded in the browser tab favicon.

## v0.3.0 - 2026-12-05

### Added

- STUN servers in Admin → Settings: an ordered list checked from top to bottom, with the first reachable server used for WebRTC ICE.
- A unified transfer status card for copy, move, upload, download and public-share transfers, with byte progress, speed, ETA, file counts and the data-plane phase (`probing`, `connecting`, `selected`, `fallback`, `done`).
- Multi-hop direct sessions: recursive delegation lets D–E–F–G (and longer or branched chains) request a short-lived direct token from the origin instead of only the immediate peer.
- Public-share direct downloads. Local shares connect the visitor to the share instance; remote and multi-hop shares connect the visitor to the origin instance while the share instance only authorizes and relays signaling. Add `federation.public_share_direct` (default `true`) to disable direct sharing when the origin must stay hidden.
- `federation.webrtc_min_job_bytes` (default 16 MiB), `federation.webrtc_advantage` (default 1.3) and `federation.webrtc_public_first` (default `true`) for automatic path selection.

### Changed

- WebRTC is no longer the default data plane. WS/HTTP is the baseline; a direct path is probed over two consecutive windows after a warm-up, and is only selected when it is at least 1.3x faster. Slow direct paths are cached so the next job does not repeat the probe.
- WebRTC data frames are 64 KiB instead of 16 KiB, raising sustained throughput from about 13 MiB/s to about 33 MiB/s.
- Browser downloads start over HTTP and only compare WebRTC when HTTP is slow, resuming the partial file over the winning path. Browser uploads use HTTP by default and only fall back to WebRTC when HTTP fails.
- Federation upload probes now measure arrival goodput at the receiving peer. Older peers that do not advertise receiver-side probing skip WebRTC upload selection instead of trusting local send-buffer speed.
- The public WebRTC path binds the default-route interface and advertises srflx candidates first; overlay/LAN host candidates are stripped from the public attempt and remain available in the fallback.
- Chained direct sessions now preserve the origin-side path scope, so A–C and longer chains actually use the direct channel instead of failing with `NOT_FOUND` and falling back.
- Public-share uploads keep the existing HTTP chunk path; share downloads use the same automatic selection as federated transfers.
- Unified UI terminology: 分享 is a public share link; 共享 is remote/federated sharing. Remote shares use “共享目录”, never “远程分享”.
- Remote directory permissions are split into `allow_public_share` (create public share links) and `allow_chain_grant` (create further grants / remote sharing). The legacy `allow_chain_share` is still accepted and maps to both; existing grants keep both permissions until changed.
- Remote mounts treat read-only as a latch: an upstream read-only grant forces downstream mounts read-only, but restoring the upstream to read-write does not silently re-enable writes. Each level must explicitly switch back, and a mount can switch to read-write only when its upstream grant allows it.

### Fixed

- Browser WebRTC downloads could corrupt the output file when a direct stream failed mid-transfer and the HTTP fallback resumed from a stale offset. The file position is now tracked exactly; uncertain writes restart from zero, and the final size is checked before close.
- Beta.1 selected WebRTC on LAN paths that were already faster over HTTP/WS, reducing copy and browser transfers to 6–12 MiB/s.
- WebRTC upload and download progress bars stayed at 0% because they were computed from a one-item counter instead of bytes.
- Two floating progress cards could overlap; they are now one card with single-task and batch sections.
- “Relay won” decisions are cached for 60 seconds; mount, grant, token and settings changes invalidate measured direct-path decisions.
- Windows unit tests now open files with `FILE_WRITE_ATTRIBUTES` when restoring mtimes; the hard-link disk-usage assertion is Unix-only.
- Linux per-asset `.sha256` files no longer contain a `dist/` path prefix.

## v0.3.0-beta.2 - 2026-12-04

### Added

- A unified transfer status card for copy, move, upload, download and public-share transfers, with byte progress, speed, ETA, file counts and the data-plane phase (`probing`, `connecting`, `selected`, `fallback`, `done`).
- Multi-hop direct sessions: recursive delegation lets D–E–F–G (and longer or branched chains) request a short-lived direct token from the origin instead of only the immediate peer.
- Public-share direct downloads. Local shares connect the visitor to the share instance; remote and multi-hop shares connect the visitor to the origin instance while the share instance only authorizes and relays signaling. Add `federation.public_share_direct` (default `true`) to disable direct sharing when the origin must stay hidden.
- `federation.webrtc_min_job_bytes` (default 16 MiB) and `federation.webrtc_advantage` (default 1.3) for automatic path selection.

### Changed

- WebRTC is no longer the default data plane. WS/HTTP is the baseline; a direct path is probed over two consecutive windows after a warm-up, and is only selected when it is at least 1.3x faster. Slow direct paths are cached so the next job does not repeat the probe.
- WebRTC data frames are 64 KiB instead of 16 KiB, raising sustained throughput from about 13 MiB/s to about 33 MiB/s.
- Browser downloads start over HTTP and only compare WebRTC when HTTP is slow, resuming the partial file over the winning path. Browser uploads use HTTP by default and only fall back to WebRTC when HTTP fails.
- Chained direct sessions now preserve the origin-side path scope, so A–C and longer chains actually use the direct channel instead of failing with `NOT_FOUND` and falling back.
- Public-share uploads keep the existing HTTP chunk path; share downloads use the same automatic selection as federated transfers.

### Fixed

- Beta.1 selected WebRTC on LAN paths that were already faster over HTTP/WS, reducing copy and browser transfers to 6–12 MiB/s.
- WebRTC upload and download progress bars stayed at 0% because they were computed from a one-item counter instead of bytes.
- Two floating progress cards could overlap; they are now one card with single-task and batch sections.
- Windows unit tests now open files with `FILE_WRITE_ATTRIBUTES` when restoring mtimes; the hard-link disk-usage assertion is Unix-only.
- Linux per-asset `.sha256` files no longer contain a `dist/` path prefix.

## v0.3.0-beta.1 - 2026-12-04

### Added

- Instance-to-instance data transport with a WebSocket tunnel and a WebRTC data channel; transfers prefer WebRTC, fall back to the WebSocket tunnel, and keep HTTP as the final fallback.
- A–C chained direct sessions with short-lived delegated sub-grants; delegated tokens die with the parent token or grant and are pruned after their TTL.
- WebRTC path-quality probing and mid-transfer stall detection; slow or stalled direct transfers switch to the WebSocket tunnel and resume from the stored offset.
- Browser-to-instance WebRTC downloads and uploads for local roots, including server-side upload resume when the same file is selected again.
- A 30-second data-transport connection pool, a negative cache for failed direct paths, and the admin `GET /api/v1/admin/transport` endpoint.
- Copy and move preserve modification times by default, with an option in the transfer dialog to disable it.
- Directory sizes report logical size and actual disk usage together, including hard-link deduplication.
- Official multi-arch container images on GHCR for stable releases, with a Compose sample; prereleases do not publish images.

### Changed

- Browser uploads use a single Upload button; a single local file of 8 MiB or more automatically tries WebRTC, while multi-file, folder, smaller, remote or unsupported cases use HTTP, and failures fall back without a second picker.
- Remote transfers reuse one data session per peer for the whole job; older peers keep using HTTP without a protocol error.

### Fixed

- Right-click download on a single folder now streams a ZIP named after the folder instead of returning `path is not a file`.
- Peer downloads without a `Content-Length` no longer produce an empty file.
- Directory size cache rows keep actual block usage and hard-link counts.

## v0.3.0-alpha.6 - 2026-12-04

### Changed

- Browser uploads use a single Upload button. A single local file of 8 MiB or more automatically tries WebRTC; multi-file, folder, smaller, remote or unsupported cases use HTTP, and any WebRTC failure falls back without a second file picker.

### Fixed

- Right-click download on a single folder now streams a ZIP instead of returning `path is not a file`. The menu labels it Download (ZIP) and hides it when the account has ZIP disabled.

## v0.3.0-alpha.5 - 2026-12-03

### Added

- Official multi-arch container images on GHCR. Stable release tags publish `linux/amd64` and `linux/arm64` images built from the same static binaries as the release archives; a Compose sample is included. Prereleases do not build images.
- Browser-to-instance WebRTC downloads and uploads. Chromium-based browsers can download local-root files over a direct data channel (8 MiB and above, with a save picker) and upload files through a WebRTC button in the toolbar. Failures fall back to HTTP without a second prompt.
- Browser uploads resume from the server-side offset when the same file is selected again; the upload id is kept in local storage until completion.
- Data-transport connection pool: healthy sessions are reused for 30 seconds across jobs, so consecutive transfers do not pay a new ICE/WebSocket handshake.
- Direct-path negative cache: after a failed or too-slow WebRTC attempt, the root skips RTC for `federation.direct_failure_seconds` (default 600) and uses WS directly.
- Admin transport endpoint `GET /api/v1/admin/transport` with RTC attempts, probe results, stalls, fallback counts, pooled sessions and cached direct failures.

### Changed

- Browser WebRTC transfers are limited to local roots; remote roots keep the existing HTTP path so the instance does not become a second relay layer.

## v0.3.0-alpha.4 - 2026-12-03

### Added

- Mid-transfer WebRTC stall detection. A stream aborts when it makes no progress for `federation.transfer_stall_seconds` (default 15) or its rolling goodput falls below `federation.transfer_min_kbps` (default 128 KiB/s).
- Stalled downloads resume over the WebSocket tunnel from the exact byte offset already written. Stalled uploads resume the same remote upload session at the offset the server actually stored.
- Remote-to-remote copies without a resumable path fall back to the existing HTTP transfer path on a stall instead of failing the job.

### Changed

- A peer that ignores a download `Range` request is now handled by draining the prefix on the serving side, so resume still starts at the requested offset.

## v0.3.0-alpha.3 - 2026-12-03

### Added

- WebRTC path quality probing. Jobs of 8 MiB or more transfer a small sample over the established data channel and measure goodput; if it is below `federation.webrtc_min_mbps` (default 1 MiB/s) the job falls back to the WebSocket tunnel instead of accepting a throttled UDP path.
- `federation.webrtc_probe` and `federation.webrtc_min_mbps` configuration keys. Small jobs below 1 MiB skip the ICE handshake and use the WebSocket tunnel directly.

### Changed

- WebRTC remains enabled for jobs of 1 MiB and above; the probe only samples jobs large enough to amortize the extra bytes.

## v0.3.0-alpha.2 - 2026-12-03

### Added

- Chained mounts can now go direct from the downstream instance to the origin. The middle instance asks the origin for a short-lived sub-grant and token restricted to the chained path, mode, and parent token; the downstream instance uses that only for the data plane.
- Delegated tokens die with the parent token or grant and are pruned after their TTL. Revoking the upstream grant or token stops new direct sessions before the TTL expires.

### Fixed

- Peer downloads without a `Content-Length` (for example a gzip-compressed proxied response) no longer produce an empty file; the data protocol now treats the size as unknown and streams until the end frame.

## v0.3.0-alpha.1 - 2026-12-03

### Added

- Instance-to-instance data transport with a dedicated WebSocket tunnel and a WebRTC data channel. Transfers try the direct WebRTC channel, fall back to the WebSocket tunnel, and keep the existing HTTP streaming path as the final fallback.
- Copy and move preserve modification times by default. The transfer dialog exposes a "Preserve modified time" option, and directory timestamps are restored after their children.
- Directory sizes report logical size and actual disk usage together, including hard-link deduplication. Hovering a directory size shows the actual usage and hard-link file count when they differ.

### Changed

- Federation mounts advertise `data-ws` and `webrtc` capabilities; older peers keep using HTTP without a protocol error.
- Remote transfers reuse one data session per peer for the whole job instead of opening a new connection per file.

### Fixed

- Directory size cache rows now keep the actual block usage and hard-link count alongside the configured logical/disk total.

## v0.2.14 - 2026-12-02

### Added

- Press F2 to rename the selected file or folder, reusing the context-menu rename flow.
- The directory picker root selector shows a folder icon for local roots and the peer owner's avatar for remote roots, with keyboard navigation.

### Changed

- The editor's Save button now saves and closes; Ctrl/Cmd+S saves without closing. Saves use a content snapshot so typing during a save cannot be marked as saved, and conflict/encoding retries keep the original close intent.
- Directory picker requests are sequenced so quickly changing roots or paths cannot show stale contents.
- The lightbox uses a gradient top overlay with share, zoom, original, download, details, delete and close actions, drops the bottom bar, and adds semi-transparent previous/next buttons. Video and audio keep native seeking and get mobile navigation buttons.
- Hidden entries (dotfiles and the Windows hidden attribute) are shown semi-transparent when hidden files are visible.
- Browser back/forward, mouse side buttons and trackpad navigation now walk directory history; back/forward closes an open overlay first instead of navigating behind it, and inside the lightbox the mouse side buttons switch to the previous/next item.
- Wheel zoom in the lightbox now zooms around the mouse pointer instead of the image center.

### Fixed

- Markdown preview images handle the URL encoding produced by `marked` (Chinese names and spaces) and clamp `..` at the root instead of leaving a broken relative URL.
- Pinch zoom stays anchored to the midpoint between the fingers after the image has been panned.
- Toggling between the preview and the original image keeps the current zoom/pan, shows the preview until the original has loaded instead of a black frame, and caches the original layer so later toggles do not download it again.
- Mouse side buttons in the lightbox no longer start an image drag, and the forward button advances the gallery instead of relying on a forward history entry.
- Windows setup upgrades compare the running service version as well as the installed file, verify the expected version after restart, preserve the registered executable, config path and service account, keep custom data directories, and write `setup.log`; failed upgrades no longer open the old UI silently, and declining an upgrade starts the installed service before opening it.
- Windows setup treats versions it cannot compare (for example a pre-release) explicitly instead of silently skipping the upgrade.

## v0.2.13 - 2026-12-02

### Added

- Streaming, resumable federation uploads: one long PATCH per file with `Upload-Offset`, `HEAD`-based resume, and chained relay. Chunked uploads remain the fallback for older peers and mixed chains.

### Fixed

- A chained mount no longer alternates between online and offline when the middle node's upstream is down: the peer's grant list reports `root_online`, consumers mark the mount `UPSTREAM_OFFLINE`, and upstream state notifications only publish on a real transition.

## v0.2.12 - 2026-12-02

### Added

- Chained sharing: a mounted remote directory can be shared again when the upstream grant enables "Allow chained sharing"; loops, depth, and permissions are enforced hop by hop.
- Remote directories can be exposed as public share links; the sharing instance proxies listing, downloads, thumbnails, ZIP and uploads to the origin instance.
- The file-list context menu and the blank-area menu can share a remote folder or the current folder, including a mount root.
- Remote share dialogs show the proxy hint and lock read-only when the upstream mount is read-only. Grant rows can switch between read-only and read-write and show chained depth.
- Mount details show whether chained sharing is allowed and the source chain; administrators can set the maximum chained depth.
- Linux: `filehub setup` creates the service user, directories and config, installs the binary and starts a generated systemd unit; `filehub service start|stop|restart|status` wrap `systemctl` and never daemonize on their own.
- Linux upgrades back up the binary and database, validate the new build with `--check-config`, wait for `/healthz`, and roll back automatically when the new version cannot start.
- Linux `setup`/`service install` only accept a successful `/healthz` payload from FileHub itself, so another process holding the port cannot mask a failed start.

### Fixed

- Remote browsing no longer knocks mounts offline: the settings page refreshes grants in the background, remote directory-size walks are bounded and cached for 30 seconds, and a single failed request or presence disconnect no longer flips the mount state.
- A confirmed grant/token revocation removes the mount again (transient failures only mark it), and a missing grant path returns NOT_FOUND instead of GRANT_REVOKED.
- Chained uploads no longer fail with 404: the middle instance binds proxied upload sessions to the peer token. Copying a file into a brand-new destination folder creates the parent directory, and finished jobs keep their final byte count.
- The copy/move destination picker no longer lists offline remote roots, and the submit path rejects them if the state changed while the dialog was open.
- A locally read-only remote mount now rejects mkdir, upload, delete, rename, copy, move, unzip and cross-root transfers instead of only hiding the editor save button.
- Chained unzip requires write permission, so a read-only downstream grant can no longer write through the chain.
- Nested grants keep the caller's path, so A can navigate a subdirectory grant without producing `sub/sub`.
- Remote public shares support root-directory ZIP, show the mount alias instead of the internal `__filehub_remote__` token, record downloads, and refresh on a timer because remote content has no local event stream.
- Mode changes propagate to downstream mounts and public shares immediately; stale federation list caches and the open directory are refreshed.
- Remote file permissions are preserved: 0444 files open read-only, valid remote symlinks are shown, and upload sessions are restricted to the grant path.
- Disabling chained sharing now revokes existing downstream grants and public shares instead of only blocking new ones.

### Changed

- Chained transfers use 2 MB chunks with an adaptive in-flight window, retry transient chunk failures, report stored bytes instead of read-ahead bytes, and let long downloads run under an idle timeout. Timeouts now surface as REMOTE_TIMEOUT instead of "remote offline".
- The remote share dialog refreshes while it is open when grants change, and sidebar drag order is persisted on drop.
- Markdown preview resolves relative images (`pic/screen.png`, `../assets/shot.png`) against the Markdown file's directory; absolute URLs and data URIs are left unchanged.
- Windows `filehub setup` offers to upgrade an installed service instead of opening the old UI, backs up the binary and database, and rolls back on failure; `filehub service install` reports a running service with next steps instead of failing.
- File lists expose filesystem read-only/no-access state, hide broken or unauthorized symlinks, label hardlinks only for regular files, and use a server icon for remote roots.

## v0.2.11 - 2026-11-30

### Added

- Remote sharing can create ZIP archives inside a shared remote directory: the peer performs the compression, so Linux and Windows peers write the archive on their own filesystem.
- Remote directory groups, access token cards and user cards are collapsible and start collapsed.
- The copy/move destination picker and the remote grant picker now share one inline directory browser, including a `.. 上一级 ..` row; grant browsing still excludes symlinks.

### Changed

- Settings, sharing and remote dialogs now share one typography, card, row, control, motion and primary/secondary hierarchy.
- Remote directory rows show a hover summary with path, peer version, permission, latency and last-seen time.
- Renaming a remote directory updates the sidebar immediately. Testing a link now updates the peer version and no longer reports 10000ms for offline peers.
- Pencil edit affordances appear on hover or keyboard focus and remain visible on touch devices.
- Sidebar directory reordering uses a live placement animation and the normal pointer cursor. The selection summary no longer repeats directory counts and 0 B.
- Copy, move and upload progress show the transfer speed; the cancel action sits below the progress bar.
- Media, archives and other pre-compressed downloads skip gzip, and byte sizes scale automatically from KB through TB.
- Copying to a remote directory uploads 8 MB chunks over three parallel requests, so large files are no longer capped by per-chunk round trips.
- Browser uploads also send three 8 MB chunks in parallel per file, so a single large upload is no longer limited to one request at a time.

### Fixed

- Copying or moving a file from a subdirectory now keeps the full source path instead of using only its file name, which previously failed with `NOT_FOUND` on remote and local transfers.
- Transfer failures now include per-file reasons and error codes, shown in a persistent notice instead of only a failed count.
- Grant names use normal weight, token grant names are secondary, and revoked grants no longer remain in access tokens.
- Cancelling a copy or move now lets the worker abort in-flight uploads and delete partial temp files instead of leaving them behind.
- Server-sent events are no longer compressed, so live updates arrive immediately and shutdown no longer triggers an internal panic.
- Hovering a remote directory in the sidebar now shows the address, peer version, permission, latency or offline/last-seen, without repeating the alias or grant name.

## v0.2.10 - 2026-11-29

### Added

- Remote directory management is grouped by access token and shows the token name, server address, alternate-address count and peer version.
- Two-step mount wizard: connect to a server, then select and rename multiple remote folders.
- Mounted folders show online/offline state and thumbnail cache usage; aliases can be edited in place and unmounting asks for confirmation.
- Server addresses are managed in a separate dialog and are tried from top to bottom.
- Remote sharing settings now uses separate dialogs for authorization folders, tokens and adding folders to a token; token and grant names and the token expiry can be edited in place, and token activity is available from "Details".

### Changed

- Remote directory rows use fixed columns so folder names, thumbnail cache, permission and actions line up; mobile rows stay on one line and hide the thumbnail cache.
- Remote share rows keep the folder name and path on one line, and token details use a compact card layout on mobile.
- Loopback reverse proxies are trusted by default, and forwarded addresses are resolved from right to left, so token activity shows the real client IP instead of `127.0.0.1`.

### Fixed

- Switching a remote mount to read-write now checks the remote grant first; a read-only grant can no longer be upgraded locally.
- Revoking a shared folder also removes it from every access token, so token cards no longer list revoked grants.

## v0.2.9 - 2026-11-29

### Fixed

- Switching accounts no longer shows the previous account's avatar: the avatar URL now includes the user id, and login clears stale preferences before loading the new account.

## v0.2.8 - 2026-11-28

### Added

- Windows first-run wizard: asks for the port, listen address, data directory, and whether to install the service, then writes the config, copies the executable to `C:\Program Files\FileHub`, installs and starts the service, adds a firewall rule when listening on `0.0.0.0`, and opens the browser.
- On first start the setup token is written to `<data dir>\setup-token.txt` (readable only by the service account and administrators); the wizard copies it to the clipboard and removes the file after setup.
- `filehub service install --start` installs and starts the service in one step; the wizard and CLI share the same installation path.

### Changed

- Directory listings default to the tile view sorted by modification time, newest first; view and sort preferences are stored per directory in localStorage and no longer leak across directories.
- Roots already offline when the page loads are treated as a baseline, so long-offline remote directories no longer toast "offline" on every visit; real online/offline transitions still notify.
- The user-home usage scan now counts each directory entry once.

### Fixed

- When several hard links point at one file, used space counts its bytes once; the entry count still counts every path.
- Windows file IDs deduplicate hard links when available; if the ID cannot be obtained, usage falls back to per-path counting.

## v0.2.7 - 2026-11-26

### Added

- The admin user list shows each user's avatar, and admins can crop and replace another user's avatar; the change is audited, increments the avatar version and notifies the target user.

### Fixed

- Remote directories no longer repeat the first page when loading more; only the first page is cached and cursor requests bypass the cache, with `limit` included in the cache key.
- Full index scans no longer fail with `database is locked`; read-then-write frontier and root-order transactions now start with `BEGIN IMMEDIATE`.
- Text-file Tab now matches editor behavior: a partial same-line selection is replaced with a tab, full-line and multiline selections indent, and an empty selection inserts a tab.
- Chinese text in the editor now occupies exactly two Latin cells without changing the Latin mono font, restoring space-padded column alignment.
- Per-user federation mount and share toggles disappear immediately when their global feature is disabled.

## v0.2.6 - 2026-11-26

### Added

- Directory indexing now waits for changes to settle, compares mtimes before rebuilding, and merges repeated requests through a change gate.
- Quick and full scans persist their cursors and frontiers, run under a time budget and resume on the next pass instead of starting over.
- Administrators can set `normal`, `background`, `on_demand` or `ignore` index policies per path through the API, with inheritance, override removal and audit entries.
- `GET /api/v1/index/metrics` exposes change-gate, scan, queue and database lock metrics.
- A watchdog cancels index and directory-size jobs that stay queued or stop reporting progress.
- `GET /api/v1/hash`, `POST /api/v1/hashes`, `GET /list?hashes=1` and properties expose cached SHA-256 values with size and mtime validation.
- Uploads accept a client `sha256` with `verify=auto|required|none`; verified uploads store the hash and return `verified` and `hash_status`.
- `GET /api/v1/me` advertises hash capabilities for Android 0.1.5 while older clients keep their existing behavior.
- Admin-created users and password resets use a temporary password, and `POST /api/v1/me/password/forced` completes the required change.
- Expired shares are persisted as revoked, emit `share.revoked`, and disappear from open public share pages immediately.

### Changed

- Login only rejects empty or oversized passwords, so existing accounts with short passwords can still sign in.
- Permanent passwords must be 8-128 characters and cannot match the username or a short common-password list.
- Index concurrency now follows `jobs.index_workers`, and the obsolete `index.scan_workers` setting was removed.

### Fixed

- Quick scan no longer rescans rows from the previous pass or skips rows when the cursor advances.
- Browsing an unchanged directory no longer queues another index job.
- Search no longer shows directories that are halfway through being rebuilt.
- `dir_size` scans stop at a 60 second and 200k directory budget, and stuck jobs no longer occupy workers indefinitely.
- SQLite writes from indexing are serialized and background IO is capped, removing `database is locked` spikes during large syncs.
- Upload overwrite now verifies the incoming SHA-256 before deleting the existing target.
- An administrator can no longer reset their own password through the user admin endpoint.

### Security

- Password resets revoke the user's sessions and API tokens, and a forced change keeps only the current session.

## v0.2.5 - 2026-11-25

### Added

- Remote mounts keep a WebSocket presence channel. A dropped socket marks the mount offline immediately; reconnects use exponential backoff with jitter, and older peers fall back to the health loop.
- The channel also pushes `grant.revoked`, `token.revoked`, `capabilities.changed`, `welcome` (instance identity) and `shutdown` events; unknown events are ignored by older clients.
- `grant.updated` reports label or mode changes; `welcome` and every ping carry the token prefix so a rotation is noticed within the heartbeat interval even if the event was lost.
- Health checks run per mount with a 10 second budget, so unreachable peers cannot starve a healthy mount.
- Federation requests enforce `federation.enabled_inbound`, the share feature and the user's disabled flag.
- The sidebar shows a toast when a remote directory goes online or offline.
- Every sidebar group can be reordered by dragging, not just offline roots. Only the dragged group's slots are permuted, so a root that goes offline keeps its position when it returns.
- Avatar and display-name changes push `owner.changed`; `welcome` carries the owner name and avatar version so reconnects align immediately.
- The Markdown editor toggles preview and editing with `Ctrl/Cmd+Shift+P`, and `Ctrl/Cmd+S` saves without closing the editor.
- Mobile image previews use a blurred full-screen backdrop, tap to toggle the chrome, and double-tap to zoom to 150% without leaving fullscreen.

### Fixed

- EXIF make, model and lens values from Android camera uploads no longer show trailing padding bytes.
- Exposure and f-number are formatted as `1/101 s` and `f/1.6` instead of long floating point values.
- Pinch zoom keeps the image anchored under the fingers.
- Online/offline toasts now follow the event stream, so a parallel health refresh cannot swallow the transition.
- Offline remote roots are no longer clickable and no longer open a blocking dialog.
- A revoked token removes the mount as soon as the peer answers 401/403.
- Revoking a grant, or deleting the shared directory, now removes the mount instead of leaving it looking online while every browse fails.
- Search hides index rows whose paths no longer exist and removes them in the background.
- A quick scan now treats a vanished parent under a reachable root as a deletion, instead of keeping it as if it were an offline disk.
- Stopping the service closes event streams, terminal and presence sockets, cancels background jobs and waits for their cleanup, so restarts no longer hang. The Windows service reports `StopPending` while it drains.

## v0.2.4 - 2026-11-24

### Added

- The share QR dialog shows the generated card: file type, file name, a square QR code and the expiry date. The card can be downloaded or its link copied with a short message.
- The share page image preview supports two-finger pinch zoom and panning.

### Fixed

- `GET /api/v1/roots` no longer reports a reachable remote as offline. A health check from the last two minutes is trusted; only stale mounts are probed, with a 3-8 second budget.
- Remote health checks run every 20 seconds and publish `roots.changed` when a mount comes back or drops, so the sidebar updates without a reload.
- Opening an offline remote root clears the previous root's list and forces read-only mode; upload, delete, rename and drag-and-drop are disabled.
- Multi-file download from a share works again: repeated form fields are parsed as a list instead of failing deserialization.
- Browser downloads stream through a form endpoint, so selecting several files starts the ZIP immediately instead of buffering it in memory.
- On phones the share selection bar puts the count and size above the buttons, and tapping blank space clears the selection.
- Dragging a text selection out of the editor or another dialog no longer closes it.

## v0.2.3 - 2026-11-23

### Added

- `GET /api/v1/roots` reports an `online` flag for remote roots. An unreachable peer or a revoked token no longer looks like a server error.
- The sidebar marks remote roots offline, and a failed request shows a readable notification instead of a generic failure.
- The editor detects UTF-16 without a BOM, GBK/GB18030, Big5, Shift-JIS, EUC-KR, Windows code pages and ISO-8859-1/15. Binary files are refused instead of being re-encoded on save.

### Fixed

- An unreachable remote now returns `503 REMOTE_OFFLINE` instead of `500 INTERNAL_ERROR`. An HTTP 4xx from the peer keeps its original status and is never reported as offline.
- An explicit `encoding=iso-8859-1` request keeps its label instead of echoing `windows-1252`.

## v0.2.2 - 2026-11-22

### Fixed

- Creating an existing directory now returns 409 instead of 500, so Android photo sync can safely ignore an already-created target directory. Entry counts only change when a directory is actually created.
- Missing parents, file-name collisions and permission errors return distinct client errors instead of being reported as server failures.
- Update checks run every hour in the background, notify connected clients over SSE, and stop polling after a new version is found.

## v0.2.1 - 2026-11-22

### Added

- Remote mounts can store several ordered addresses. The first healthy address is used; the mount fails over automatically and prefers the LAN address again when it recovers.
- Address lists can be edited from the mount manager or token folder view, with one address per line.
- Upload sessions accept an optional source modified time (`mtime`, Unix seconds) and preserve it for local, remote and public-share uploads.

### Changed

- Small screens use the tile view only, with a compact icon top bar and a search dialog instead of the inline search field.

### Fixed

- English translations for remote directory state labels and folder picker messages.
- Mobile file rows no longer grow vertically from hidden action buttons.
- Context menus keep their submenus inside the viewport.
- Remote mount row menus are rendered above the dialog scroll container, so they are not clipped, and close when clicking blank space. "Read/write" labels use the same green as the online state.
- The mobile selection toolbar fits 320px screens.
- Narrow phone top bars no longer overflow, and the tile view fits 320px screens.
- Small-screen context menus no longer show sort or view-switch entries; sort remains available from the compact top bar.
- Restored the tile-view icon after it was accidentally replaced by the thumbnail icon when adding the sort icon.
- Remote mount dialogs use the dynamic viewport height and respect the bottom safe area.

## v0.2.0 - 2026-11-21

### Added

- Remote directory mounts between FileHub instances, with token-scoped read-only or read-write grants.
- Browse, download, upload, create, rename, copy, move and delete files on mounted directories.
- Remote filename search, recursive ZIP downloads, in-place ZIP extraction, and audio track probing with local transcoding.
- Remote thumbnails and directory sizes are proxied, with local metadata, thumbnail and transcoding caches; remote thumbnails are cached per mount with a visible cache size.
- Capability-driven UI: actions the peer does not support are hidden or disabled.
- Thumbnail warm-up for remote directories, token rotation, and paste-ready invite text in the mount wizard.
- Mounting is a two-step flow (address and token on one screen, folder selection next), and the sidebar shows remote status, latency, cache usage and the mount source on hover.
- The grant dialog includes a folder browser, and the mount manager supports renaming, latency and cache usage.
- Remote sharing is managed from a dialog: tokens can add or remove granted folders inline, rotate, revoke, and show revoked items in a collapsed section.
- Streaming transfers between local and remote roots, and between two remote roots, with background jobs and per-item results.
- Peer upload sessions restore from the authorization side after a reload or crash.
- Sidebar GitHub link and an optional update check against GitHub Releases.
- Per-user switches for remote mounts and outgoing shares.

### Changed

- Virtual remote roots are skipped by usage scans and the search index.
- Text files in read-only mounts open in a read-only editor.

### Security

- Hashed federation tokens, grant-bound path resolution, SSRF address classification and pinned DNS.
- Mandatory idempotency keys for federation writes (with body-hash conflict detection), upload ETag preconditions, per-token rate limits, and audit records for remote writes.
- Upload sessions are bound to the token that created them; revoked grants return 410 and every federation response carries `X-FileHub-Federation: 1`.

## v0.1.12 - 2026-11-20

### Fixed

- Audit log timestamps stay on one line in the English UI, and the table scrolls horizontally on narrow screens.

## v0.1.11 - 2026-11-20

### Added

- Share QR codes in the share list and after creating a share.
- Editor encoding picker with UTF-16, GBK/GB18030, Big5, Shift_JIS, EUC-KR and Windows-1252 round-trips.
- Terminal command history via ↑/↓, persisted in localStorage.
- Online indicator next to active users in the admin console.
- CodeMirror 6 editor with lazy-loaded language support and Prism highlighting in Markdown previews.
- PWA manifest, icons and iOS meta tags for installing FileHub to the home screen.

### Changed

- Share links are now stable: copying no longer rotates the token; a separate "Reset link" action does.
- Expired shares are shown as stopped; enabling one extends it by one day and reports the new expiry.
- The share expiry control is now an action selector instead of a misleading current-value dropdown.
- Share list actions update in place instead of unmounting the list and jumping to the top.
- Terminal close now hides the window and keeps the session and scrollback.
- The viewed directory polls its mtime every 5 seconds and refreshes in place after external changes.
- Admin settings apply the six previously inert symlink/index switches; restart-only fields are labelled.
- Windows-only log retention is hidden on other platforms.
- Markdown previews debounce rendering, pause live preview above 300KB, and style tables, quotes, lists and images.

- Share dates use relative labels ("3 days ago", "in 5 hours") with the absolute time on hover.
- Stopped shares only expose "Enable share" and "Delete"; other controls return after enabling.
- The account menu is anchored below the avatar on mobile instead of the bottom edge.
- Closing the terminal disconnects the WebSocket; minimizing keeps the session alive.

- English translation coverage is now checked in `make check` and CI; missing keys fail the build.

- Login is rate-limited per IP and Argon2 verifications are capped, preventing random-username CPU and memory abuse.
- Share password attempts are limited per share and IP instead of locking the share globally.
- The editor rejects known binary signatures before encoding detection.
- Terminal close now disconnects and destroys the session; minimize keeps it alive.

- Terminal command history is namespaced per user and cleared on logout.
- `security.cookie_secure` is rejected unless the request arrives over HTTPS.
- The PWA manifest uses a dedicated maskable icon with a safe margin.

- The public share page no longer shows the live-connection dot; activity messages remain.

### Fixed

- Share management "copy link" no longer invalidates previously shared links.
- Expired shares no longer make every expiry dropdown read "permanent".
- Enabling an expired share is no longer a silent no-op.
- Mobile dialogs are bottom sheets, respect safe areas and lock background scrolling.
- Mobile file actions are reachable through a visible "⋯" menu.

## v0.1.10 - 2026-11-20

### Fixed

- Image dimension detection and the preview gate now sniff the content format instead of trusting the file extension; PNG payloads saved as `.jpg` (common in Immich backups) preview normally again.
- Unsupported image formats now report "Unrecognized image format" instead of the misleading "Image is too large (unknown size)".
- Linux aarch64 builds use `access(2)` instead of `faccessat2`, which Android/Termux seccomp rejects with `SIGSYS` (the process died with `invalid system call` right after startup).

## v0.1.9 - 2026-11-19

### Security

- Terminal `rm`/`cp`/`mv` reject the storage root and self-recursive copies; destructive deletes invalidate usage and path caches.
- Public-share uploads no longer write through dangling symlink leaves: exclusive `create_new` writes, conflict suffixing, and symlink-aware target selection.
- Login runs a dummy Argon2 verification for unknown users and verifies disabled users before returning 401, removing username enumeration.
- Per-user feature policies for terminal, ZIP, and extraction are enforced server-side (API, WebSocket, public share ZIP).
- Cache/avatar directories use `0700`, temp/thumbnail/avatar files and the SQLite database use `0600`.
- Per-user entry limit (`max_entries_per_user`, default 1,000,000) blocks inode exhaustion from uploads, mkdir/touch/cp/ln, and extraction.

### Added

- ZIP archive jobs (`POST /archive/zip`) with progress, cancellation, quota checks, temp file + atomic rename, and numeric conflict suffixes.
- Terminal `help`, `-h`/`--help`, `zip`, `unzip`, `job`/`jobs`, long-format `ls` with cached directory sizes and summaries, and a 4-digit code for high-risk deletes.
- Safe unzip: zip-slip/symlink/duplicate/encryption rejection, entry/size/ratio limits, temp directory + atomic rename, and terminal integration.
- Search result sorting, list/grid views, thumbnails, multi-select, and single-root bulk delete/share.
- Search pathbar shows the query, filters, loading state, and loaded result count instead of the current directory.
- Pathbar collapses middle segments into a `…` menu; no horizontal scrollbar.
- File-name display only keeps short ASCII extensions; directories and odd suffixes are never split.
- Central file classifier: directories always win, text uses an allowlist, unknown types are probed before opening the editor.
- Transparent brand icons no longer show the accent background.
- Fixed the flex-grow gap between short file names and their extension; the search pathbar no longer keeps the folder icon.
- Video audio detection and audio-only transcoding (AC3/EAC3/DTS/TrueHD) with cached AAC output when ffmpeg is available.
- Terminal disk/quota sizes roll over to TB above 1024 GB.
- Selection summary (count, total size, type distribution) and directory sizes in search results from the index/cache.
- Multi-select drag now moves every selected item.
- Terminal `roots` plus cross-root `cp/mv` via `@id:/path` or `@alias:/path`, using transfer jobs.
- Terminal job lists sort running → queued → finished and use status colors; `ls`/`tree`/summaries use ANSI colors.
- Right-click a ZIP to extract into the matching directory; new `POST /archive/unzip`.
- Blank-area menu "Directory overview": direct entry counts, known size, type mix, largest files/folders.
- Minimizable terminal that can be restored from the sidebar.
- `jobs.archive_workers` / `jobs.archive_per_user` (defaults 1/2) bound archive/unzip concurrency.

### Fixed

- Linux aarch64 builds use `access(2)` instead of `faccessat2`, which Android/Termux seccomp rejects with `SIGSYS` (the process died with `invalid system call` right after startup).

## v0.1.8 - 2026-11-19

### Added

- `GET /api/v1/fs/image-info` header-only preview check; over-limit images show the dimensions and a download link without opening the lightbox.
- `thumbnails.preview_edge` (512–4096, default 2048) with an admin setting; preview thumbnails now use the long edge instead of the short edge.
- Admin settings for `thumbnails.jpeg_max_pixels`, `max_pixels`, and `max_source_bytes`, including source display and override reset.
- Structured job failure notifications with job kind, object label, and stable error code.
- Completion notifications for long copy/move/delete/upload operations, with thresholds and deduplication.
- Share visit/download/upload notifications for the creator, throttled per share/item with a local preference toggle.
- Setup accepts an optional `language` and stores it as the first admin's preference.
- `read_only_reason` on directory listings (`policy` / `filesystem`) and `writable` / `read_only_reason` / `line_ending` on `GET /file`.
- `FileName` component: single-line names with the extension always visible, used by delete, transfer, share, properties, and preview dialogs.

### Changed

- The preview blur layer stays mounted for the whole lightbox lifetime and fades to `visibility: hidden`; it no longer gets removed mid-fade.
- The blur layer uses a pre-blurred canvas with edge-pixel replication at the same size as the sharp image, removing the previous ~15% zoom and feathered edges. The sharp image is explicitly stacked above the persistent blur node so a compositor reorder cannot flash a blur-only frame.
- Animated GIFs use the original file as the sharp preview, so they play immediately; the preview/original toggle is hidden for GIFs and SVGs.
- Small images are capped at their natural width at 100% zoom; large images still fit the viewport.
- Double-clicking an SVG opens the image lightbox; "Edit source" is available from the lightbox and context menu. SVG payloads are rendered through a blob URL and are never served inline.
- Filesystem read-only directories are detected with `W_OK|X_OK` plus read-only mount checks; writes return `403 PERMISSION_DENIED`, while policy read-only keeps `403 FORBIDDEN`.
- Read-only directories and files open the editor in read-only mode, with save hidden, `Ctrl/Cmd+S` inert, and no editing-presence report.
- Copy/move target pickers disable confirmation when the destination is not writable.
- The editor confirms before closing unsaved changes, preserves CRLF on save, uses `wrap="off"` so line numbers stay aligned, and reports `too_large`/`not_utf8`/`binary` separately.
- Sorting uses per-column default directions, refreshes in place without unmounting the list, and highlights the active column; grid/tile views gained a sort menu.
- Live and indexed sorting now agree: directories always come first and the name secondary key follows the primary direction.
- The multi-select context menu only shows batch-capable actions: preview selected media, download as ZIP, share, copy, move, delete. Rename/play/properties are hidden for multi-select.
- View icons are now list, thumbnail (four tiles), and tile (two stacked tiles).
- Long names in the sidebar and transfer dialog use single-line ellipsis; the breadcrumb scrolls to the current directory and keeps the read-only tag visible.
- Thumbnail and background scan failures no longer produce user notifications; file-list 404s name the missing directory.

### Fixed

- `download?inline=true` returned `Content-Disposition: inline` for SVG because the subtype check compared against `svg+xml`; SVG is now always an attachment.
- JPEG pixel limit raised to 1 GP; images above 100 MP skip the 320px grid thumbnail and stale `too_large` failure records are invalidated when limits change.
- `PermissionDenied` IO errors were mapped to 500 and now map to 403 `PERMISSION_DENIED` across list, download, editor, and upload paths.
- Preview thumbnails no longer generate a 6–7.5MP image for 16:9 or 3:2 photos by default.
- Sort direction reset on column changes and stale-name ordering inconsistencies.
- Editor long lines, CRLF rewrites, silent close, and generic “cannot preview” messages.
- Delete confirmations wrapped long filenames and pushed the extension onto a second line.

### Blocking and responsiveness fixes

- Deleting, renaming, copying, moving and index cleanup no longer delete cache subtrees with a single case-insensitive `LIKE` transaction. Exact paths are invalidated in the request; descendants are removed in background batches using primary-key range predicates.
- `indexed_dirs` entries are removed through bounded `index_entries` batches, so FTS triggers no longer hold the SQLite writer lock for a whole subtree.
- Usage is no longer recomputed by a full home-directory walk for every upload session; uploads use the per-user cached snapshot, usage invalidation keeps the last value for a background refresh, the TTL is 15 minutes, and refreshes are serialized.
- Listing probes (`dir_mtime_ns` / `has_symlinks`) run in `spawn_blocking` instead of a Tokio worker thread.
- The admin page renders after loading users/paths/settings; usage, roots and status load in a second wave through one bulk roots endpoint.
- Settings are written through a single coalescing queue with optimistic UI and inline save state; single-value controls auto-save, while custom CSS and file uploads keep explicit buttons.
- `dir_size_use_logical` cache clearing and thumbnail failure-record cleanup run in background batches.
- Thumbnail cache pruning is rate-limited to once per minute instead of walking the whole cache after every generated image.
- Interactive copy/move jobs keep a reserved share of the job queue, and audit enqueueing is best-effort instead of blocking request handlers.
- Search runs on Enter or the search button, requires at least 3 characters, and uses one unified FTS query across the top-level roots. Covered child roots are skipped, so a root with few matches no longer forces a separate full FTS scan. Slow searches are logged. ZIP and bulk delete resolve all paths against one cached roots/links snapshot. API-token last-used updates are asynchronous and throttled.
- Search results use cursor pagination (100 per page, load more); the cursor follows the FTS rowid without a sorting pass, so common terms stay fast. Result keys include the root id, fixing duplicate-path render errors that left the UI stuck on "Searching…". Searches no longer trigger recursive full-index jobs.
- Two-character Chinese searches use a new name-bigram index (`index_name_bigrams`), populated during indexing and backfilled for existing entries; pure ASCII searches still require three characters.
- Jumping to a search result now asks the server for the page containing the file (`focus`), so files beyond the first 200 rows are selected and scrolled into view instead of silently doing nothing; missing entries show a toast and refresh the directory index.
- Inline AAC playback skips the tiny leading ADTS primer frame written by WeChat recordings; downloads keep the original bytes and Range offsets are remapped.
- The audit page is rendered alone instead of underneath the still-mounted admin page; delete audit records now include the deleted path and item count.
- Switching storage roots no longer keeps the previous root's rows visible with "Calculating…" sizes; the view shows a loading state until the new root arrives.
- Admin status caches directory-size counts and bounds informational DB queries, so entering system settings no longer waits for a multi-second scan. Thumbnail jobs stay in memory instead of writing three SQLite rows each, and maintenance pruning is batched.
- Leaving a directory cancels queued list-thumbnail jobs for the old view; closing the lightbox cancels its preview job. Running short list thumbnails are allowed to finish, while long copy/move/delete/upload/index jobs are never cancelled by navigation.
- Settings focus/blur without a value change no longer writes to the database; grouped numeric fields only submit changed keys.
- The external-path alias input is focused and selected on the first click, so clicking elsewhere blurs and exits immediately.
- API token `last_used_at` writes are throttled to once every five minutes, and directory-size requests in the file browser are limited to six concurrent probes.

### Verification

- `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-targets`.
- `pnpm lint`, `pnpm check`, `pnpm test`, `pnpm build`.
- Non-root filesystem permission tests also run as `nobody`.


## v0.1.7 - 2026-11-17

### Added

- SSE event bus and authenticated `/api/v1/events` stream with heartbeat, per-user filtering, `X-Accel-Buffering: no` and scoped public-share events.
- Real-time job progress, usage updates, share changes, admin audit/slow-request events and notifications.
- Asynchronous thumbnails by default: cache misses return a transparent placeholder immediately and reload when `thumbnail.ready` arrives; `wait=1` keeps the synchronous 120-second path as a fallback.
- Editor presence hints (`edit.presence`) with a 60-second TTL and a "another tab is editing" indicator; saves are never blocked.
- Topbar notification center with unread count, local persistence and a small dropdown list.
- Token-scoped public share event stream for visits, downloads, uploads and thumbnails, with live feedback on the share page.
- Frontend EventSource client with BroadcastChannel forwarding, localStorage leader election and per-tab fallback.
- Optional folder upload path creation now creates each directory level and deduplicates within a batch.

### Changed

- Share management refreshes immediately on share events in addition to the 15-second fallback.
- Public share pages reconnect their event stream and fall back to synchronous thumbnails if the stream fails.
- Audio playback pauses automatically when another tab starts playing.
- Uploads run three files concurrently with a merged, per-file progress queue. Files can be paused, resumed, cancelled and retried individually; completed files leave the list immediately.
- Paused or interrupted uploads resume from the server-side chunk bitmap after the same file is selected again; active copy/move jobs are reattached after a page reload.
- Copy/move progress bars use bytes instead of file counts; interactive transfers use a separate worker pool so index and directory-size scans cannot leave a move at "queued".
- Image preview shows a blurred cached thumbnail clipped to the sharp image bounds, fades the sharp image in over 80ms, then removes the blurred layer; no feathered edges remain. Thumbnail long edge is capped at 4096.
- Full-size preview thumbnails use a reserved worker lane (`thumbnails.preview_workers`, default 1), so scrolling a folder full of large photos no longer blocks preview generation.
- Double-clicking an audio file opens the player instead of the lightbox; the player gained a compact persisted volume slider next to the controls, and opening a video pauses music until the video is closed. Video volume and mute state are persisted separately.
- The audio player is hidden while the lightbox is open; playback continues for images and is paused/resumed by video as before.
- Each directory pins its first resolved view and sort mode, so changing the view in a subdirectory no longer changes the parent directory.
- The preview blur uses the same 320px thumbnail as the grid, avoiding a duplicate thumbnail generation.
- Background index writes are committed in bounded chunks, the DB pool prefers idle connections, and cache invalidation for a path chain is applied in one transaction; slow deletes are logged with phase timings.
- Index invalidation now keeps the last directory-size value as `stale` instead of deleting it, and quick scans aggregate ready child sizes into the parent. Directories no longer fall back to "calculating" just because a quick scan marked their index partial.
- Directory-size scans have their own worker lane (`jobs.dir_size_workers`, default 1), so a long index or full scan cannot leave a directory at "calculating".
- Delete/copy/move completion only refreshes the list when the user is still viewing the source or destination directory; navigating away during a slow operation no longer pulls the view back.

### Fixed

- The terminal preference now actually hides the terminal entry and shortcut.
- Folder uploads accept zero-byte files and no longer fail the batch because of them.
- Windows filenames are validated by UTF-16 length, so long Chinese photo names no longer fail upload.
- Notification bell uses the same borderless icon-button styling as the theme toggle.
- Clicking a search result scrolls the matching entry into view.
- Upload preemption no longer raises a notice titled "Operation failed"; the paused file is shown in the queue instead.
- Info notices now default to a "Notice" title instead of "Operation failed".

### Verification

- `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --all-targets`.
- `pnpm lint`, `pnpm check`, `pnpm test`, `pnpm build`.

## v0.1.6 - 2026-11-17

### Added

- Video thumbnails seek to one third of the duration using ffmpeg metadata only; no ffprobe dependency. Probe failures fall back to the configured second offset.
- Per-directory view and sort preferences, with global defaults for directories that have no saved choice yet.
- Admin-controlled global custom CSS, served from a public immutable endpoint and applied to the app, login and share pages.
- Expanded file type icons: Windows executables/libraries/installers/shortcuts, fonts, disk images, ebooks, design files, databases, Office/WPS/iWork/OFD and more media formats.
- Drag-and-drop feedback: source dimming, valid/invalid target highlighting and move completion toast.
- Audio player uses play/pause/stop/previous/next icons; stop resets playback to 0:00.

### Changed

- System settings are grouped into feature switches, downloads/quotas, and new-user defaults. Disabling thumbnails, editor or terminal now hides the matching user preference row.
- New users inherit the current system defaults for hidden files, theme (including follow-system), language, upload conflict policy, quota and feature switches.
- Editor saves update usage by file-size delta instead of invalidating and rescanning the whole home directory.
- Deleting a user is now a soft delete: the row is retained, the user disappears from the admin list, sessions/API tokens are removed, shares are revoked, and the home directory is preserved.
- Soft-deleted and disabled users cannot authenticate; last-admin and self-delete checks remain.
- Stopped shares return 410 `SHARE_REVOKED`; expired shares return 410 `SHARE_EXPIRED`; unknown links remain 404. The share page shows the matching message.
- Admin refreshes keep the page mounted and preserve scroll position; external path and root removals require confirmation.
- Removed two duplicate indexes from `index_entries` (migration `0021`); new installs and upgrades stop maintaining redundant B-trees.

### Fixed

- Read-only context menus hide rename, move, delete, new file/folder and upload actions instead of leaving disabled entries.
- Audio player close button no longer loses clicks to the drag handler; long titles truncate without pushing the close button out.
- Admin user deletion requires typing the username before confirming.
- Admin pages no longer unmount the whole panel during background refreshes.

### Verification

- `cargo test --all-targets`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo fmt --check`.
- `pnpm lint`, `pnpm check`, `pnpm test`, `vite build`.
- Playwright coverage for admin grouping/preferences hiding, scroll preservation, soft delete, revoked shares, read-only menus, drag/drop, audio controls and file icons.

## v0.1.5 - 2026-11-17

### Fixed

- Context submenus for sort and view now open outside the first-level menu instead of being laid out inside its scroll container, which produced scrollbars and clipped or misplaced submenus.

### Changed

- Release publishing now builds bilingual release notes from `CHANGELOG.md` and `CHANGELOG.zh-CN.md`.

### Verification

- Playwright covers wide and narrow submenu placement, confirms the blank-area menu is no longer a scroll container, and checks that the file menu still scrolls.

## v0.1.4 - 2026-11-17

### Added

- Directory sizes use stale-while-revalidate: the last known value is returned immediately and shown dimmed while a background refresh runs; failed refreshes keep the previous value.
- A high-latency hint appears when startup or directory loading takes unusually long.
- Persisted quick-scan overflow candidates (`pending_index_dirs`, migration `0016`) so a burst of new directories is indexed across subsequent scans instead of being dropped after 500 entries.
- Read-only state for the current directory in list responses and public directory shares; the web UI greys out upload/write actions and shows a read-only breadcrumb label.
- Public share grid/list with thumbnails, selection, download, double-click preview, ZIP download and chunked uploads with cancel/retry.
- Public share media streaming with Range/ETag/inline responses, directory pagination and per-share rate limiting.
- Collection shares: one token for multiple selected files (new `share_items` table), excluding directories.
- Global branding: `ui.brand_name` plus a re-encoded PNG icon served from a public endpoint with ETag; login page, app shell, share page, title and favicon follow it.
- File properties dialog with Unix mode, symlink state, image dimensions and JPEG/TIFF EXIF metadata.
- Floating, draggable audio player for the main file browser and public share pages.
- Thumbnail diagnostics: failure reasons, `/thumb/status`, `/thumb/retry`, admin limits for source size/pixels/JPEG pixels.
- `log.retention_days` for Windows service log cleanup and `security.public_rate_limit_per_minute`.
- `--patch` / `--minor` / `--major` modes for `scripts/bump-version.mjs`, plus matching Makefile targets.
- Caddy and Nginx reverse proxy examples (forwarded headers, `trusted_proxies`, WebSocket, upload limits, buffering, timeouts) in both READMEs and `docs/operations.md`.
- systemd hardening recommendations and Windows service log retention docs.

### Changed

- View mode is now a global preference (`filehub.view`); switching directories keeps the selected list/thumbnail/tile layout, with old per-path values as fallback. The saved mode is applied before the first directory request instead of after it returns.
- Symlink state is shown as a chain icon before the file name (broken chain for broken or unreadable targets) instead of a badge on the file icon.
- The first screen falls back to the browser language instead of always English; signed-in user preferences still win.
- Share management refreshes on focus/visibility and every 15 seconds without reloading the page.
- Admin root changes (assign/remove/permission/external path) refresh the sidebar immediately without resetting the current browse position.
- Expired sessions, upload sessions and their `.filehub-upload-*.part` temp files are pruned hourly; stale `.filehub-edit-*.tmp` files are cleaned once per day with a bounded walk.
- File lists always show relative time (weeks/months/years included); the tooltip carries the absolute timestamp.
- `sort=size` uses indexed directory sizes and refreshes unknown sizes in the background.
- Thumbnail tile view now shares the 320px cache with the grid; JPEGs use DCT-scaled decoding (512 MiB / 250 MP defaults).
- Public share visits are counted once per root page load; thumbnails/downloads no longer inflate the counter.
- Audit IP uses the TCP peer unless it matches `security.trusted_proxies` (IP or CIDR), then honors forwarded headers.
- WAL tuning: explicit autocheckpoint, 64 MiB journal size limit, and TRUNCATE checkpoints on maintenance and graceful shutdown.

### Fixed

- Large JPEGs no longer return 404 because of the 50 MB/50 MP limits; damaged images report a reason instead of a broken tile.
- The quota card no longer stays at “统计中…” on first load; usage is polled until the background calculation finishes.
- Public directory shares no longer expose dotfiles or accept hidden paths for download/thumbnail/ZIP.
- Read-only directory shares no longer show an upload button.
- Short videos whose configured seek offset has no frame now fall back to the first frame instead of returning 404.
- Switching `jobs.dir_size_use_logical` clears cached directory sizes so both modes cannot mix stale values.
- Quick scans now queue up to 500 new directories per pass (was 100).
- Context menus are measured after rendering and clamped to the viewport, with keyboard navigation and scrollable submenus.
- Dialogs now trap focus and restore it on close.

### Verification

- `cargo test --all-targets`, including maintenance, read-only share/list, search-kind, quick-scan overflow, video-thumbnail, audit-IP, public-share, collection and properties tests.
- `cargo clippy --all-targets --all-features -- -D warnings` and `cargo xwin check --target x86_64-pc-windows-msvc`.
- `pnpm lint`, `pnpm check`, `pnpm test`, `vite build`.
- Playwright QA at 390/1024/1440 for language fallback, view persistence, read-only UI, share refresh, sidebar refresh, long filenames, virtualization, marquee, share grid/selection/preview/upload, collection shares, branding, properties and keyboard focus flows.

## v0.1.3 - 2026-11-16

### Added

- Persistent background job framework for directory sizes, copy/move, indexing, and thumbnails, with deduplication, bounded queues, progress, cancellation, and restart recovery.
- Background directory-size worker with nested-directory result caching, TTL refresh, active-ancestor deduplication, and indexed subtree-size aggregation.
- Scheduled index maintenance: quick scans every 10 minutes, periodic full scans, automatic index on first browse, and bounded recursive indexing for new subdirectories.
- Windows USN Journal incremental indexing with per-volume journal state, parent file-id path resolution, rename/delete subtree handling, and automatic MFT fallback.
- Index metadata for MIME type, creation time, preview availability, and hidden state, exposed through list and search APIs.
- Search filters for size range, modified time, file/directory type, and media kind, with a new filter panel in the web UI.
- Usage cache with background refresh, plus a batch usage endpoint for the admin page.
- Audit log keyset pagination, retention policy, and asynchronous batched writes with graceful-shutdown flush.
- Thumbnail negative-cache markers, small/large decode semaphores, configurable FFmpeg seek/timeout with process kill, true LRU eviction, and `If-None-Match`/304 support.
- Optional `du`-style directory sizes with Unix hardlink deduplication.
- Frontend request abort/generation guards, virtualized list and thumb/tile grids, transfer job progress/cancel, and page keep-alive for admin/settings/shares.
- Admin status page with job queues, directory-size cache, database/WAL sizes, index schedule, and recent slow requests.
- Migrations `0011` through `0015`.

### Changed

- Copy/move APIs now enqueue background transfer jobs instead of blocking the request.
- `POST /api/v1/index` now returns a job id and runs asynchronously.
- `/api/v1/usage` returns immediately with `computing=true` while a background refresh runs.
- Directory-size responses now include `queued`/`running`/`ready`/`error`, `partial`, `stale`, and `error` fields.
- Thumbnail generation is executed through the job manager, while the HTTP request waits for the shared result.
- Search index rows now carry richer metadata; old rows are marked stale once and rebuilt by the first quick scan.

### Fixed

- Large directory scans no longer block HTTP requests or browsing.
- Entering nested directories no longer triggers redundant parent/child scans.
- Repeated thumbnail failures no longer re-decode the same file on every request.
- Long searches no longer overwrite newer results in the web UI.
- Mobile layout overflow in the top bar and admin header.

### Upgrade notes

- Migrations run automatically on startup. Existing indexed directories are marked stale and rebuilt by the first quick scan (default within 10 minutes), or immediately via a manual index.
- New settings include `index.scheduled_scans`, `index.quick_scan_minutes`, `index.full_scan_hours`, and `jobs.dir_size_use_logical`.
- The Windows USN implementation is covered by cross-compilation checks but should be validated on the target NTFS volume before production rollout.

### Verification

- `make check`
- `cargo test --all-targets`
- `cargo xwin check --target x86_64-pc-windows-msvc`
- Playwright QA at 1440px and 390px, including 503-file list/thumb/tile virtualization.
