<script lang="ts">
  import type { FullAutoFill } from 'svelte/elements';
  import type { Editor } from './editors';

  /**
   * The one text box in the client.
   *
   * Its editor is a prop rather than a convention, because the routing that
   * decides the keyboard reads it - and a box that cannot say which editor it
   * is cannot be routed to.
   *
   * Everything a surface needs of its own element stays a prop: its class,
   * because the sheet is the sheet's business; its element kind, because the
   * connect screen connects on Enter and its own rules match `input`; and the
   * attributes a label, an error state or a list needs to reach it.
   */
  let {
    editor,
    value = $bindable(),
    placeholder,
    element = 'textarea',
    type = 'text',
    class: className = '',
    aria = {},
    rows,
    id,
    name,
    autocapitalize,
    autocomplete = 'off',
    inputmode,
    oninput,
    onkeydown,
    onpaste,
    field,
  }: {
    editor: Editor;
    value: string;
    placeholder?: string;
    element?: 'textarea' | 'input';
    /** A single-line box's input type, for a field whose value is a secret. */
    type?: 'text' | 'password' | undefined;
    class?: string;
    aria?: {
      controls?: string | undefined;
      activeDescendant?: string | undefined;
      autocomplete?: 'none' | 'list' | 'both' | 'inline' | undefined;
      invalid?: boolean | undefined;
      describedBy?: string | undefined;
      /** The box's own name, for a surface whose placeholder is not one. */
      label?: string | undefined;
    };
    rows?: number;
    id?: string;
    name?: string;
    autocapitalize?: 'off' | 'none' | 'on' | 'characters' | 'sentences' | 'words' | undefined;
    /** The browser's autofill hint; `off` unless the box names its own. */
    autocomplete?: FullAutoFill;
    /** The soft keyboard a phone shows: `numeric` for a one-time code. */
    inputmode?: 'none' | 'text' | 'tel' | 'url' | 'email' | 'numeric' | 'decimal' | 'search';
    oninput?: (event: Event) => void;
    onkeydown?: (event: KeyboardEvent) => void;
    /** A paste into the box: the composer takes the images it carries. */
    onpaste?: (event: ClipboardEvent) => void;
    field?: (el: HTMLElement | null) => void;
  } = $props();

  let node = $state<HTMLElement | null>(null);

  // Through an effect rather than `bind:this`, because the handle is a callback
  // the surface keeps rather than a variable this component owns.
  //
  // **And it reports the teardown.** A surface that swaps this field out - the
  // dock draws a take's card in the words row - would otherwise keep a handle
  // to a detached node, and its own effects would never see the field go.
  $effect(() => {
    field?.(node);
    return () => {
      field?.(null);
    };
  });
</script>

{#if element === 'input'}
  <input
    class={className}
    data-editor={editor}
    {type}
    {placeholder}
    {id}
    {name}
    {autocapitalize}
    {autocomplete}
    {inputmode}
    spellcheck="false"
    aria-label={aria.label}
    aria-autocomplete={aria.autocomplete}
    aria-controls={aria.controls}
    aria-activedescendant={aria.activeDescendant}
    aria-invalid={aria.invalid}
    aria-describedby={aria.describedBy}
    bind:this={node}
    bind:value
    {oninput}
    {onkeydown}
    {onpaste}
  />
{:else}
  <textarea
    class={className}
    data-editor={editor}
    {placeholder}
    {id}
    {name}
    {rows}
    {autocomplete}
    spellcheck="false"
    aria-label={aria.label}
    aria-autocomplete={aria.autocomplete}
    aria-controls={aria.controls}
    aria-activedescendant={aria.activeDescendant}
    aria-invalid={aria.invalid}
    aria-describedby={aria.describedBy}
    bind:this={node}
    bind:value
    {oninput}
    {onkeydown}
    {onpaste}></textarea>
{/if}
