# Custom CSS

FileHub loads `/api/v1/custom.css?v=<version>` globally on the login, app and public share pages. Only administrators can edit it.

## Stability levels

Use the most stable option that solves the problem:

1. **CSS variables** (stable) — theme colors, typography, spacing and control sizes.
2. **`data-fh-*` hooks** (stable) — scope styles to a page or component.
3. **`ui-*` classes** (semi-stable) — shared buttons, inputs, switches, tables and status text.
4. **Other class names and `.svelte-*` hashes** (internal) — not an API, may change without notice.

Never target `.svelte-*` hashes. They are generated for scoped styles and change between builds.

## CSS variables

```css
:root {
  --bg: #f7f8fa;
  --surface: #ffffff;
  --surface-2: #f1f3f4;
  --text: #202124;
  --text-2: #5f6368;
  --text-3: #80868b;
  --border: #e3e5e8;
  --accent: #1a73e8;
  --accent-text: #1967d2;
  --accent-soft: #e8f0fe;
  --danger: #b3261e;
  --warning: #b06000;
  --success: #188038;
  --radius: 8px;
  --radius-control: 8px;
  --control-h: 36px;
  --control-h-sm: 32px;
  --switch-w: 36px;
  --switch-h: 20px;
  --switch-on: var(--accent);
  --switch-off: var(--surface-2);
  --switch-thumb-color: #ffffff;
  --status-color: var(--text-2);
}

[data-theme='dark'] {
  --bg: #202124;
  --surface: #292a2d;
  --surface-2: #35363a;
  --text: #e8eaed;
  --text-2: #9aa0a6;
  --border: #3c4043;
  --accent: #8ab4f8;
  --accent-text: #8ab4f8;
  --accent-soft: #1e3a5f;
  --switch-thumb-color: #e8eaed;
}
```

Example: change the accent without touching component selectors:

```css
:root {
  --accent: #0b57d0;
  --accent-text: #0b57d0;
  --accent-soft: #e8f0fe;
}

[data-theme='dark'] {
  --accent: #a8c7fa;
  --accent-text: #a8c7fa;
}
```

## Stable `data-fh-*` hooks

- `data-fh-view`: page scope (`files`, `settings`, `admin`, `shares`, `audit`, `auth`, `share`).
- `data-fh-component`: major block (`app`, `topbar`, `sidebar`, `main`, `file-table`, `file-row`, `dialog`, `setting-group`, `setting-row`, `remote-grant`, `remote-token`, `remote-mount`, `external-path`, `user-root`, `assign-path`, `share-row`, `switch`, `checkbox`, `mode-switch`).
- `data-fh-part`: part inside a component (`name`, `path`, `meta`, `actions`, `permission`, `mode`, `count`, `error`).
- `data-state`: state (`on`, `off`, `selected`, `disabled`, `readonly`, `online`, `offline`).

Example: change only the remote shared-directory path column:

```css
[data-fh-view='settings'] [data-fh-component='remote-grant'] [data-fh-part='path'] {
  color: var(--text-3);
  font-size: var(--fs-11);
}
```

Example: hide the app version:

```css
#app [data-fh-component='app-version'] {
  display: none;
}
```

## Shared `ui-*` classes

These are defined globally and can be overridden with a normal selector:

- `.ui-button`, `.ui-button--primary`, `.ui-button--ghost`, `.ui-button--danger`, `.ui-button--sm`
- `.ui-input`, `.ui-select`, `.ui-input--sm`, `.ui-select--sm`
- `.ui-switch`, `.ui-switch-track`, `.ui-switch-thumb`
- `.ui-checkbox`
- `.ui-status`, `.ui-status-dot`
- `.ui-table`, `.ui-table--cards`
- `.ui-card`, `.ui-dialog`, `.ui-dialog-overlay`

## Specificity

FileHub uses Svelte scoped CSS. A component selector has the shape `.grant-row.svelte-xxxxx` (specificity `0,2,0`). A plain custom selector `.grant-row` (`0,1,0`) loses even when loaded later.

Preferred ways to raise specificity:

```css
/* stable scope + component (0,2,0) */
[data-fh-view='admin'] [data-fh-component='setting-row'] {
  min-height: 40px;
}

/* app root escape hatch (1,1,0) */
#app [data-fh-component='remote-grant'] {
  padding: 4px;
}
```

Avoid `!important` unless there is no other option. Do not use generated `.svelte-*` hashes.

## Notes

- Scope settings styles with `data-fh-view` so the login and public share pages are not affected.
- Use `[data-theme='dark']` for dark-mode overrides.
- Prefer changing a variable over overriding many declarations.
- Custom CSS is limited to 256 KiB and is versioned; saving increments the cache key.

## Control conventions

- A single persisted on/off setting uses a capsule switch (`data-fh-component="switch"`).
- A multi-select list or a permission matrix uses a square checkbox (`data-fh-component="checkbox"`).
- A binary read/write control uses `ModeSwitch`; inherited or read-only permissions are gray status text.
- Status text is not interactive and has no pill background or border.
- Enumerated options with three or more values use a select; binary permissions do not.
- Destructive actions use danger text/buttons and require confirmation.
