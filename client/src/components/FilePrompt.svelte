<script lang="ts">
  /**
   * The web page's file chooser prompt: the server's browser asked for a
   * file and this page has no native dialog to answer with.
   *
   * **An overlay like every other**: the dialog takes the keyboard on open,
   * Escape and Cancel answer empty, Tab stays inside, and the hidden file
   * input opens from the Choose gesture. It reads the theme's tokens only,
   * and its buttons take the 44px finger target under a coarse pointer.
   */
  let {
    id,
    multiple,
    onpick,
    oncancel,
  }: {
    /** The server's dialog id, carried on the root so tests can find it. */
    id: number;
    /** Whether the page's input accepts more than one file. */
    multiple: boolean;
    /** One change on the file input; the prompt itself holds no copy state. */
    onpick: (files: File[]) => void;
    /** Cancel, Escape or the input's own cancel. */
    oncancel: () => void;
  } = $props();

  let dialog = $state<HTMLElement | null>(null);
  let input = $state<HTMLInputElement | null>(null);

  $effect(() => {
    if (dialog !== null) dialog.focus();
  });

  // **The keys belong to the window, not the dialog.** WebKit drops focus to
  // the body on some gestures, and from there a listener on the dialog hears
  // nothing; the modal keeps its keys on the window the same way every other
  // sheet in this client does. **The listener is on the capture phase and
  // stops what it claims**, so a key the prompt takes never reaches a window
  // listener behind it.
  $effect(() => {
    const onKey = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        oncancel();
        return;
      }
      if (event.key !== 'Tab' || dialog === null) return;
      const focusable = [
        ...dialog.querySelectorAll<HTMLElement>('button, [href], input, select, textarea'),
      ].filter((element) => !element.hasAttribute('disabled') && !element.hasAttribute('hidden'));
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      if (first === undefined || last === undefined) return;
      const at = document.activeElement;
      const outside = !(at instanceof Node) || !dialog.contains(at);
      const atStart = outside || at === dialog || at === first;
      const atEnd = outside || at === dialog || at === last;
      if (event.shiftKey && atStart) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && atEnd) {
        event.preventDefault();
        first.focus();
      }
    };
    addEventListener('keydown', onKey, true);
    return () => removeEventListener('keydown', onKey, true);
  });
</script>

<div class="file-prompt" data-forge-file-prompt={String(id)} role="presentation">
  <div
    class="file-prompt-dialog"
    role="dialog"
    aria-modal="true"
    aria-labelledby="forge-file-prompt-title"
    tabindex="-1"
    bind:this={dialog}
  >
    <h2 id="forge-file-prompt-title">the page is asking for a file</h2>
    <div class="file-prompt-actions">
      <button class="file-prompt-action" type="button" onclick={() => input?.click()}>
        Choose
      </button>
      <button class="file-prompt-action" type="button" onclick={oncancel}>Cancel</button>
    </div>
    <input
      class="file-prompt-input"
      type="file"
      {multiple}
      tabindex="-1"
      data-editor="nowhere"
      hidden
      bind:this={input}
      onchange={() => input !== null && onpick(Array.from(input.files ?? []))}
      {oncancel}
    />
  </div>
</div>

<style>
  .file-prompt {
    position: fixed;
    inset: 0;
    /* **Above the browser takeover's bar and the palette.** The app sheet's
       overlay scale tops out at `.takeover-bar` (60) and `.pal` (70); the
       prompt must paint and hit-test above both to be usable mid-takeover. */
    z-index: 80;
    display: flex;
    align-items: center;
    justify-content: center;
    background: color-mix(in srgb, var(--bg) 55%, transparent);
  }

  .file-prompt-dialog {
    background: var(--s1);
    color: var(--text);
    border: 1px solid var(--line);
    border-radius: 12px;
    padding: 20px;
    max-width: 420px;
    width: min(420px, calc(100vw - 32px));
    box-shadow: 0 18px 48px rgba(0, 0, 0, 0.45);
  }

  .file-prompt-dialog h2 {
    font-size: 15px;
    font-weight: 500;
    margin-bottom: 12px;
  }

  .file-prompt-actions {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
  }

  .file-prompt-action {
    padding: 8px 14px;
    border-radius: 8px;
    border: 1px solid var(--line);
    background: var(--s3);
    color: var(--text);
    font: inherit;
    cursor: pointer;
  }

  .file-prompt-input {
    display: none;
  }

  @media (pointer: coarse) {
    .file-prompt-action {
      min-height: 44px;
      min-width: 44px;
    }
  }
</style>
