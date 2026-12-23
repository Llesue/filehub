<script lang="ts">
  import { onMount, tick } from 'svelte';
  import { api } from '../api';
  import { language, t } from '../i18n';
  import Icon from './Icon.svelte';
  import { overlayGuard } from '../overlayGuard';

  let {
    root,
    userId,
    cwd,
    csrf,
    minimized = false,
    visible = true,
    onClose,
    onMinimize,
    onRefresh,
  }: {
    root: number;
    userId: number;
    cwd: string;
    csrf: string;
    minimized?: boolean;
    visible?: boolean;
    onClose: () => void;
    onMinimize?: () => void;
    onRefresh: () => void;
  } = $props();

  type Line = { kind: 'system' | 'input' | 'output' | 'error' | 'prompt'; text: string };

  let workdir = $state('');
  let input = $state('');
  let lines = $state<Line[]>([]);
  let busy = $state(false);
  let started = false;
  let history: string[] = [];
  let historyIndex = -1;
  let historyDraft = '';
  let pendingDelete = $state<string | null>(null);
  let pendingCode = $state<string | null>(null);
  let pendingCodeLine = $state<string | null>(null);
  let inputElement = $state<HTMLInputElement | null>(null);
  let terminalBody = $state<HTMLElement | null>(null);
  let followOutput = true;
  let socket = $state<WebSocket | null>(null);
  let connected = $state(false);
  let offsetX = $state(0);
  let offsetY = $state(0);
  let dragging = false;
  let dragStart = { x: 0, y: 0 };

  function formatBytes(value: number | null | undefined): string {
    if (value === null || value === undefined) return t($language, '不限');
    if (value < 1024) return `${value} B`;
    if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KB`;
    if (value < 1024 * 1024 * 1024) return `${(value / 1024 / 1024).toFixed(1)} MB`;
    if (value < 1024 ** 4) return `${(value / 1024 ** 3).toFixed(1)} GB`;
    return `${(value / 1024 ** 4).toFixed(1)} TB`;
  }

  async function loadInfo(): Promise<void> {
    try {
      const [usage, listing] = await Promise.all([
        api.usage(),
        api.list(root, cwd, 'name', 'asc', false),
      ]);
      const directories = listing.entries.filter((entry) => entry.is_dir).length;
      const files = listing.entries.length - directories;
      const diskTotal = usage.disks.reduce((sum, disk) => sum + disk.total, 0);
      const diskUsed = usage.disks.reduce((sum, disk) => sum + disk.used, 0);
      setLines([
        { kind: 'system', text: t($language, '当前目录：/{path}', { path: workdir }) },
        {
          kind: 'system',
          text: t($language, '用户配额：{used} / {quota}', {
            used: formatBytes(usage.used_bytes),
            quota: formatBytes(usage.quota_bytes),
          }),
        },
        {
          kind: 'system',
          text: t($language, '物理磁盘：{used} / {total}', {
            used: formatBytes(diskUsed),
            total: formatBytes(diskTotal),
          }),
        },
        {
          kind: 'system',
          text: t($language, '本目录：{dirs} 个目录，{files} 个文件', {
            dirs: directories,
            files,
          }),
        },
      ]);
    } catch (error) {
      setLines([
        {
          kind: 'error',
          text: error instanceof Error ? error.message : t($language, '无法读取终端信息'),
        },
      ]);
    }
  }

  type ServerMessage =
    | { type: 'ready'; cwd: string }
    | { type: 'result'; output: string; cwd: string }
    | { type: 'confirm'; prompt: string; code: string; expires_at: number }
    | { type: 'error'; message: string };

  const ANSI_COLORS: Record<string, string> = {
    '30': 'ansi-gray',
    '31': 'ansi-red',
    '32': 'ansi-green',
    '33': 'ansi-yellow',
    '34': 'ansi-blue',
    '35': 'ansi-magenta',
    '36': 'ansi-cyan',
    '37': 'ansi-white',
    '90': 'ansi-gray',
    '91': 'ansi-red',
    '92': 'ansi-green',
    '93': 'ansi-yellow',
    '94': 'ansi-blue',
    '95': 'ansi-magenta',
    '96': 'ansi-cyan',
    '97': 'ansi-white',
  };

  function ansiSegments(text: string): { text: string; className: string }[] {
    const segments: { text: string; className: string }[] = [];
    let current = '';
    let className = '';
    for (let index = 0; index < text.length; index += 1) {
      if (text[index] === '\u001b' && text[index + 1] === '[') {
        const end = text.indexOf('m', index + 2);
        if (end > 0) {
          if (current) segments.push({ text: current, className });
          current = '';
          for (const code of text.slice(index + 2, end).split(';')) {
            if (code === '0' || code === '') {
              className = '';
            } else if (code === '1') {
              className = className ? `${className} ansi-bold` : 'ansi-bold';
            } else if (ANSI_COLORS[code]) {
              className = className
                ? `${className} ${ANSI_COLORS[code]}`
                : ANSI_COLORS[code];
            }
          }
          index = end;
          continue;
        }
      }
      current += text[index];
    }
    if (current) segments.push({ text: current, className });
    return segments;
  }

  const MAX_LINES = 2000;

  function setLines(next: Line[]): void {
    lines = next.length > MAX_LINES ? next.slice(next.length - MAX_LINES) : next;
  }

  function append(kind: Line['kind'], text: string): void {
    setLines([...lines, { kind, text }]);
  }

  function send(message: unknown): boolean {
    if (socket?.readyState !== WebSocket.OPEN) {
      append('error', t($language, '终端连接尚未建立。'));
      return false;
    }
    socket.send(JSON.stringify(message));
    return true;
  }

  function disconnect(): void {
    socket?.close();
    socket = null;
    connected = false;
    started = false;
    append('system', t($language, '已断开连接。'));
  }

  function connect(): void {
    socket?.close();
    const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    socket = new WebSocket(`${protocol}//${window.location.host}/api/v1/terminal/ws`);
    socket.addEventListener('open', () => {
      send({ type: 'init', root, cwd: workdir, csrf });
    });
    socket.addEventListener('message', (event) => {
      let message: ServerMessage;
      try {
        message = JSON.parse(String(event.data)) as ServerMessage;
      } catch {
        append('error', t($language, '终端返回了无法解析的数据。'));
        return;
      }
      if (message.type === 'ready') {
        connected = true;
        workdir = message.cwd;
        append('system', t($language, '已建立 WebSocket 终端连接。'));
        focusInput();
      } else if (message.type === 'result') {
        if (message.output) append('output', message.output);
        workdir = message.cwd;
        pendingCode = null;
        pendingCodeLine = null;
        busy = false;
        onRefresh();
        focusInput();
      } else if (message.type === 'confirm') {
        append('prompt', message.prompt);
        pendingCode = message.code;
        busy = false;
        focusInput();
      } else {
        append('error', message.message);
        busy = false;
        focusInput();
      }
    });
    socket.addEventListener('close', () => {
      connected = false;
      busy = false;
      append('system', t($language, '终端连接已断开。'));
    });
    socket.addEventListener('error', () => {
      connected = false;
    });
  }

  onMount(() => {
    workdir = cwd;
    try {
      const stored = JSON.parse(localStorage.getItem(`filehub.terminal.history:${userId}`) ?? '[]');
      if (Array.isArray(stored)) {
        history = stored.filter((value): value is string => typeof value === 'string').slice(-200);
      }
    } catch (error) {
      console.warn('terminal history is corrupted', error);
    }
    historyIndex = history.length;
    void loadInfo();
    if (visible) {
      started = true;
      connect();
      requestAnimationFrame(() => inputElement?.focus());
    }
    return () => socket?.close();
  });

  $effect(() => {
    const count = lines.length;
    if (!count || !followOutput) return;
    void tick().then(() => {
      const element = terminalBody;
      if (element && followOutput) element.scrollTop = element.scrollHeight;
    });
  });

  function onTerminalScroll(): void {
    const element = terminalBody;
    if (!element) return;
    followOutput = element.scrollHeight - element.scrollTop - element.clientHeight < 48;
  }

  $effect(() => {
    if (!visible) return;
    if (!started) {
      started = true;
      connect();
    }
    requestAnimationFrame(() => inputElement?.focus());
  });

  function pushHistory(line: string): void {
    if (!line) return;
    if (history[history.length - 1] !== line) history.push(line);
    if (history.length > 200) history.shift();
    historyIndex = history.length;
    historyDraft = '';
    try {
      localStorage.setItem(`filehub.terminal.history:${userId}`, JSON.stringify(history));
    } catch (error) {
      console.warn('failed to persist terminal history', error);
    }
  }

  function navigateHistory(direction: 1 | -1): void {
    if (history.length === 0) return;
    if (direction === -1) {
      if (historyIndex === history.length) historyDraft = input;
      if (historyIndex > 0) historyIndex -= 1;
      input = history[historyIndex] ?? '';
    } else {
      if (historyIndex < history.length - 1) {
        historyIndex += 1;
        input = history[historyIndex] ?? '';
      } else {
        historyIndex = history.length;
        input = historyDraft;
      }
    }
    requestAnimationFrame(() => {
      const element = inputElement;
      if (element) element.selectionStart = element.selectionEnd = element.value.length;
    });
  }

  function focusInput(): void {
    requestAnimationFrame(() => inputElement?.focus());
  }

  function minimizeOrClose(): void {
    if (onMinimize) onMinimize();
    else onClose();
  }

  function startDrag(event: PointerEvent): void {
    if ((event.target as HTMLElement).closest('button')) return;
    dragging = true;
    dragStart = { x: event.clientX - offsetX, y: event.clientY - offsetY };
  }

  function drag(event: PointerEvent): void {
    if (!dragging) return;
    offsetX = event.clientX - dragStart.x;
    offsetY = event.clientY - dragStart.y;
  }

  function execute(line: string, confirm: boolean, confirmCode?: string): void {
    busy = true;
    pendingCodeLine = line;
    if (!send({ type: 'exec', line, confirm, confirm_code: confirmCode })) busy = false;
  }

  async function run(): Promise<void> {
    const line = input.trim();
    if (!line || busy) return;
    input = '';

    if (pendingCode) {
      setLines([...lines, { kind: 'input', text: '$ ********' }]);
      const command = pendingCodeLine ?? '';
      const code = line;
      pendingCode = null;
      if (!command) {
        append('error', t($language, '确认状态已失效，请重新执行命令。'));
        focusInput();
        return;
      }
      execute(command, false, code);
      return;
    }

    setLines([...lines, { kind: 'input', text: `$ ${line}` }]);

    if (line === 'exit' || line === 'quit') {
      disconnect();
      onClose();
      return;
    }

    if (pendingDelete) {
      const command = pendingDelete;
      pendingDelete = null;
      if (line.toLowerCase() === 'y') {
        execute(command, true);
      } else {
        setLines([...lines, { kind: 'system', text: t($language, '已取消删除。') }]);
        focusInput();
      }
      return;
    }

    if (/^rm(?:\s|$)/.test(line) && !/\s-y(?:\s|$)/.test(line)) {
      pendingDelete = line;
      setLines([
        ...lines,
        { kind: 'prompt', text: t($language, '确认删除？输入 y 确认，其他内容取消。') },
      ]);
      focusInput();
      return;
    }

    pushHistory(line);
    execute(line, false);
  }
</script>

<svelte:window
  onkeydown={(event) => {
    if (event.key === 'Escape') minimizeOrClose();
  }}
  onpointermove={drag}
  onpointerup={() => (dragging = false)}
/>

<div
  class="terminal-overlay"
  class:minimized
  class:hidden={!visible}
  role="presentation"
  use:overlayGuard={minimizeOrClose}
>
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <section
    class="terminal-window"
    style={`transform:translate(${offsetX}px, ${offsetY}px)`}
    aria-label={t($language, '终端')}
    onclick={(event) => {
      event.stopPropagation();
      inputElement?.focus();
    }}
  >
    <header class="titlebar" role="presentation" onpointerdown={startDrag}>
      <div class="tab">
        <span class="tab-dot"></span>
        <span>FileHub Terminal</span>
      </div>
      <div class="window-actions">
        {#if onMinimize}
          <button
            type="button"
            class="close"
            aria-label={t($language, '最小化终端')}
            title={t($language, '最小化终端')}
            onclick={onMinimize}
          >
            <Icon name="minimize" size={16} />
          </button>
        {/if}
        <button
          type="button"
          class="close"
          aria-label={t($language, '关闭终端')}
          onclick={() => {
            disconnect();
            onClose();
          }}
        >
          <Icon name="close" size={16} />
        </button>
      </div>
    </header>
    <div class="terminal-body" bind:this={terminalBody} onscroll={onTerminalScroll}>
      <div class="scrollback">
        {#each lines as line, index (index)}
          <pre class={line.kind}>{#each ansiSegments(line.text) as segment, segmentIndex (segmentIndex)}<span
                class={segment.className}>{segment.text}</span
              >{/each}</pre>
        {/each}
      </div>
      <form
        class="prompt-line"
        onsubmit={(event) => {
          event.preventDefault();
          void run();
        }}
      >
        <span class="prompt">PS /{workdir}&gt;</span>
        <input
          bind:this={inputElement}
          bind:value={input}
          disabled={busy || !connected}
          spellcheck="false"
          onkeydown={(event) => {
            if (event.key === 'ArrowUp') {
              event.preventDefault();
              navigateHistory(-1);
            } else if (event.key === 'ArrowDown') {
              event.preventDefault();
              navigateHistory(1);
            }
          }}
        />
        {#if !connected}
          <button type="button" class="reconnect" onclick={connect}>{t($language, '重连')}</button>
        {/if}
      </form>
    </div>
    <footer class="statusbar">
      <span>/{workdir}</span>
      <span>{busy ? 'running' : 'ready'}</span>
    </footer>
  </section>
</div>

<style>
  .terminal-overlay.minimized {
    display: none;
  }

  .terminal-overlay.hidden {
    display: none;
  }

  .terminal-overlay {
    position: fixed;
    top: 0;
    right: 0;
    bottom: 0;
    left: 0;
    inset: 0;
    z-index: 75;
    display: grid;
    place-items: center;
    padding: 24px 24px max(24px, env(safe-area-inset-bottom, 24px));
    background: transparent;
  }

  .terminal-window {
    display: flex;
    width: min(1040px, 94vw);
    height: min(720px, 88vh);
    flex-direction: column;
    overflow: hidden;
    border: 1px solid var(--terminal-border);
    border-radius: 10px;
    background: var(--terminal-bg);
    color: var(--terminal-fg);
    box-shadow: 0 24px 80px rgb(0 0 0 / 45%);
    font-family: var(--font-mono);
  }

  .titlebar {
    display: flex;
    height: 38px;
    flex: 0 0 38px;
    align-items: center;
    justify-content: space-between;
    padding: 0 8px 0 10px;
    background: var(--terminal-titlebar);
    cursor: move;
    touch-action: none;
    user-select: none;
  }

  .tab {
    display: flex;
    height: 30px;
    align-items: center;
    gap: 8px;
    padding: 0 12px;
    border-radius: 6px 6px 0 0;
    background: var(--terminal-bg);
    color: var(--terminal-fg);
    font-size: var(--fs-12);
  }

  .tab-dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--accent);
  }

  .window-actions {
    display: flex;
    align-items: center;
    gap: 2px;
    margin-left: auto;
  }

  .close {
    display: grid;
    width: 30px;
    height: 30px;
    place-items: center;
    border: 0;
    border-radius: 4px;
    background: transparent;
    color: var(--terminal-muted);
  }

  .close:hover {
    background: var(--terminal-hover);
    color: var(--terminal-fg);
  }

  .terminal-body {
    display: flex;
    min-height: 0;
    flex: 1;
    flex-direction: column;
    padding: 14px 16px 8px;
    overflow: auto;
  }

  .scrollback {
    flex: 0 0 auto;
  }

  pre {
    margin: 0 0 3px;
    white-space: pre-wrap;
    word-break: break-word;
    font-family: var(--font-mono);
    font-size: var(--fs-13);
    line-height: 1.55;
  }

  pre.input {
    color: var(--accent);
  }

  pre.output {
    color: var(--terminal-fg);
  }

  pre.error {
    color: var(--danger);
  }

  pre.system,
  pre.prompt {
    color: var(--terminal-muted);
  }

  pre.prompt {
    color: var(--file-slide);
  }

  .ansi-bold {
    font-weight: 600;
  }

  .ansi-red {
    color: var(--danger);
  }

  .ansi-green {
    color: var(--file-sheet);
  }

  .ansi-yellow {
    color: var(--warning);
  }

  .ansi-blue {
    color: var(--file-doc);
  }

  .ansi-magenta {
    color: var(--file-image);
  }

  .ansi-cyan {
    color: var(--file-code);
  }

  .ansi-gray {
    color: var(--terminal-muted);
  }

  .ansi-white {
    color: var(--terminal-fg);
  }

  .reconnect {
    height: 26px;
    padding: 0 8px;
    border: 1px solid var(--terminal-border);
    border-radius: 5px;
    background: transparent;
    color: var(--terminal-muted);
    font-size: var(--fs-12);
  }

  .prompt-line {
    display: flex;
    flex: 0 0 auto;
    align-items: baseline;
    gap: 8px;
    padding-top: 2px;
  }

  .prompt {
    flex: 0 0 auto;
    color: var(--accent);
    font-size: var(--fs-13);
    white-space: nowrap;
  }

  .prompt-line input {
    min-width: 0;
    flex: 1;
    padding: 0;
    border: 0;
    outline: 0;
    background: transparent;
    color: var(--terminal-fg);
    font-family: var(--font-mono);
    font-size: var(--fs-13);
  }

  .statusbar {
    display: flex;
    height: 26px;
    flex: 0 0 26px;
    align-items: center;
    justify-content: space-between;
    padding: 0 12px;
    background: var(--terminal-titlebar);
    color: var(--terminal-muted);
    font-size: var(--fs-11);
  }
</style>
