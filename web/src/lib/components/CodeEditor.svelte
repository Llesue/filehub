<script lang="ts">
  import { onDestroy, onMount, untrack } from 'svelte';
  import { language, t } from '../i18n';

  let {
    value,
    filename = '',
    readonly = false,
    onchange,
    gotoLine = null,
    onCursorLineChange,
  }: {
    value: string;
    filename?: string;
    readonly?: boolean;
    onchange: (next: string) => void;
    gotoLine?: { line: number; token: number } | null;
    onCursorLineChange?: (line: number) => void;
  } = $props();

  let host: HTMLDivElement | null = $state(null);
  let ready = $state(false);
  let failed = $state(false);
  let view: import('@codemirror/view').EditorView | null = null;
  let readOnlyCompartment: import('@codemirror/state').Compartment | null = null;
  let makeReadOnlyExtensions:
    | ((locked: boolean) => import('@codemirror/state').Extension)
    | null = null;
  let scrollIntoViewEffect: typeof import('@codemirror/view').EditorView.scrollIntoView | null =
    null;
  let destroyed = false;
  let handledGotoToken = -1;

  async function loadLanguage(name: string): Promise<import('@codemirror/state').Extension | null> {
    const extension = name.toLowerCase().split('.').pop() ?? '';
    if (['js', 'jsx', 'mjs', 'cjs', 'ts', 'tsx'].includes(extension)) {
      const { javascript } = await import('@codemirror/lang-javascript');
      return javascript({ typescript: extension.startsWith('ts'), jsx: extension === 'jsx' || extension === 'tsx' });
    }
    if (extension === 'json') {
      return (await import('@codemirror/lang-json')).json();
    }
    if (['py', 'pyw'].includes(extension)) {
      return (await import('@codemirror/lang-python')).python();
    }
    if (extension === 'rs') {
      return (await import('@codemirror/lang-rust')).rust();
    }
    if (['html', 'htm', 'svelte'].includes(extension)) {
      return (await import('@codemirror/lang-html')).html();
    }
    if (['css', 'scss'].includes(extension)) {
      return (await import('@codemirror/lang-css')).css();
    }
    if (['md', 'markdown'].includes(extension)) {
      return (await import('@codemirror/lang-markdown')).markdown();
    }
    if (['yaml', 'yml'].includes(extension)) {
      return (await import('@codemirror/lang-yaml')).yaml();
    }
    if (extension === 'sql') {
      return (await import('@codemirror/lang-sql')).sql();
    }
    if (['sh', 'bash', 'zsh'].includes(extension)) {
      const [{ StreamLanguage }, { shell }] = await Promise.all([
        import('@codemirror/language'),
        import('@codemirror/legacy-modes/mode/shell'),
      ]);
      return StreamLanguage.define(shell);
    }
    return null;
  }

  onMount(() => {
    void (async () => {
      try {
        const [
          viewModule,
          stateModule,
          commandsModule,
          languageModule,
        ] = await Promise.all([
          import('@codemirror/view'),
          import('@codemirror/state'),
          import('@codemirror/commands'),
          import('@codemirror/language'),
        ]);
        const language = await loadLanguage(filename);
        if (destroyed || !host) return;
        const { EditorView, keymap, lineNumbers, highlightActiveLine, drawSelection, dropCursor } =
          viewModule;
        const { EditorState, Compartment } = stateModule;
        const {
          defaultKeymap,
          history,
          historyKeymap,
          indentMore,
          indentWithTab,
          indentLess,
        } = commandsModule;
        const {
          syntaxHighlighting,
          defaultHighlightStyle,
          bracketMatching,
          indentOnInput,
          indentUnit,
        } = languageModule;
        scrollIntoViewEffect = viewModule.EditorView.scrollIntoView;
        readOnlyCompartment = new Compartment();
        makeReadOnlyExtensions = (locked) => [
          EditorView.editable.of(!locked),
          EditorState.readOnly.of(locked),
        ];
        const textFile = /\.(txt|tsv|md|markdown)$/i.test(filename);
        const insertTabText: import('@codemirror/state').StateCommand = ({ state, dispatch }) => {
          const shouldIndent = state.selection.ranges.some((range) => {
            if (range.empty) return false;
            const fromLine = state.doc.lineAt(range.from);
            const toLine = state.doc.lineAt(range.to);
            if (fromLine.number !== toLine.number) return true;
            return range.from === fromLine.from && range.to === toLine.to;
          });
          if (shouldIndent) return indentMore({ state, dispatch });
          dispatch(
            state.update(state.replaceSelection('\t'), {
              scrollIntoView: true,
              userEvent: 'input',
            }),
          );
          return true;
        };
        const extensions = [
          lineNumbers(),
          history(),
          drawSelection(),
          dropCursor(),
          indentOnInput(),
          EditorState.tabSize.of(4),
          ...(textFile ? [indentUnit.of('\t')] : []),
          bracketMatching(),
          highlightActiveLine(),
          syntaxHighlighting(defaultHighlightStyle, { fallback: true }),
          keymap.of([
            ...defaultKeymap,
            ...historyKeymap,
            ...(textFile
              ? [
                  { key: 'Tab', run: insertTabText },
                  { key: 'Shift-Tab', run: indentLess },
                ]
              : [indentWithTab]),
          ]),
          readOnlyCompartment.of([
            EditorView.editable.of(!readonly),
            EditorState.readOnly.of(readonly),
          ]),
          EditorView.lineWrapping,
          EditorView.updateListener.of((update) => {
            // This listener runs synchronously inside view.dispatch() calls made
            // from effects. Keep parent callbacks untracked so state they read
            // (like the markdown outline) never becomes an effect dependency.
            untrack(() => {
              if (update.docChanged) onchange(update.state.doc.toString());
              if (update.docChanged || update.selectionSet) {
                const head = update.state.selection.main.head;
                onCursorLineChange?.(update.state.doc.lineAt(head).number - 1);
              }
            });
          }),
          EditorView.theme({
            '&': { height: '100%', backgroundColor: 'var(--surface)', color: 'var(--text)' },
            '.cm-content': {
              padding: '16px 0',
              fontFamily: 'var(--font-mono)',
              fontSize: '14.5px',
              lineHeight: '1.6',
            },
            '.cm-scroller': { overflow: 'auto', overscrollBehavior: 'contain' },
            '.cm-gutters': {
              border: '0',
              backgroundColor: 'var(--surface)',
              color: 'var(--text-2)',
            },
            '.cm-activeLine': {
              backgroundColor: 'var(--editor-active-line-bg)',
            },
            '.cm-activeLineGutter': { backgroundColor: 'transparent' },
            '&.cm-focused': { outline: 'none' },
            '.cm-cursor': { borderLeftColor: 'var(--text)' },
            '.cm-selectionBackground, ::selection': {
              backgroundColor: 'var(--editor-selection-bg) !important',
            },
          }),
        ];
        if (language) extensions.push(language);
        view = new EditorView({
          state: EditorState.create({ doc: value, extensions }),
          parent: host,
        });
        ready = true;
        untrack(() => {
          onCursorLineChange?.(0);
          requestAnimationFrame(() => view?.focus());
        });
      } catch (error) {
        failed = true;
        console.warn('CodeMirror failed to load; falling back to textarea', error);
      }
    })();
    return () => {
      destroyed = true;
      view?.destroy();
      view = null;
    };
  });

  $effect(() => {
    const next = value;
    if (!view) return;
    if (view.state.doc.toString() !== next) {
      view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: next } });
    }
  });

  $effect(() => {
    const locked = readonly;
    if (!view || !readOnlyCompartment || !makeReadOnlyExtensions) return;
    view.dispatch({
      effects: readOnlyCompartment.reconfigure(makeReadOnlyExtensions(locked)),
    });
  });

  $effect(() => {
    const target = gotoLine;
    const currentView = view;
    if (!target || !currentView || target.token === handledGotoToken) return;
    handledGotoToken = target.token;
    untrack(() => {
      const lineNumber = Math.max(1, Math.min(currentView.state.doc.lines, target.line + 1));
      const line = currentView.state.doc.line(lineNumber);
      currentView.dispatch({
        selection: { anchor: line.from },
        effects: scrollIntoViewEffect
          ? scrollIntoViewEffect(line.from, { y: 'start', yMargin: 16 })
          : [],
        scrollIntoView: !scrollIntoViewEffect,
      });
      currentView.focus();
    });
  });

  onDestroy(() => {
    view?.destroy();
    view = null;
  });
</script>

<div class="code-editor">
  <div class="code-host" bind:this={host}></div>
  {#if !ready}
    <textarea
      class="code-fallback"
      value={value}
      readonly={readonly}
      spellcheck="false"
      oninput={(event) => onchange(event.currentTarget.value)}
      onkeydown={(event) => {
        if (event.key !== 'Tab' || event.shiftKey || readonly) return;
        event.preventDefault();
        event.currentTarget.setRangeText(
          '\t',
          event.currentTarget.selectionStart,
          event.currentTarget.selectionEnd,
          'end',
        );
        onchange(event.currentTarget.value);
      }}
    ></textarea>
  {/if}
  {#if failed}
    <p class="code-error">
      {readonly ? t($language, '只读') : t($language, '编辑器加载失败，使用纯文本模式')}
    </p>
  {/if}
</div>

<style>
  .code-editor {
    position: relative;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }

  .code-host {
    height: 100%;
  }

  .code-fallback {
    position: absolute;
    top: 0;
    right: 0;
    bottom: 0;
    left: 0;
    inset: 0;
    width: 100%;
    height: 100%;
    padding: 16px;
    border: 0;
    outline: 0;
    resize: none;
    background: var(--surface);
    color: var(--text);
    font-family: var(--font-mono);
    font-size: var(--fs-14);
    line-height: 1.6;
  }

  .code-error {
    position: absolute;
    right: 12px;
    bottom: 12px;
    margin: 0;
    padding: 4px 8px;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--surface);
    color: var(--text-2);
    font-size: var(--fs-12);
  }
</style>
