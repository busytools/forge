<script lang="ts">
  import Brand from '../components/Brand.svelte';
  import type { DictateModelsWire } from '../wire/models';
  import {
    catchingUpLine,
    heldUpdatesLine,
    inUseRowFacts,
    modelChip,
    roleWord,
    sourceLine,
    voicesLine,
    type FactPart,
  } from './view';

  /**
   * The models page as it is drawn, from one read.
   *
   * `wire` is required and has no default: the app's only input is the
   * server, and a page that fell back to bundled data is the failure the
   * standard names. What the page does about a wire it has not got yet - the
   * loading line, the refusal - is the route's, in `Models.svelte`. The route
   * also hands over the stream's two notices so they draw inside this page's
   * single `<main>` rather than in a second landmark above it; a standalone
   * caller gets the body with neither notice.
   *
   * Nothing here is a control: the three models in use, their facts and
   * their live state, and the way back to the home.
   */
  let {
    wire,
    mark = null,
    resyncing = false,
    held = 0,
  }: {
    wire: DictateModelsWire;
    mark?: string | null;
    resyncing?: boolean;
    held?: number;
  } = $props();
</script>

{#snippet facts(list: FactPart[])}
  {#each list as part, i (`${i}/${part.text}`)}{#if i > 0 && part.glue !== true}{' \u{b7} '}{/if}{#if part.code === true}<code
        >{part.text}</code
      >{:else if part.hl}<b>{part.text}</b>{:else}{part.text}{/if}{/each}
{/snippet}

<main class="wrap models-page">
  {#if resyncing}
    <!-- The stream skipped a version: the record stays drawn and this says
         it may be a beat behind while one whole read lands. -->
    <p class="pending notice">{catchingUpLine}</p>
  {/if}
  {#if held > 0}
    <!-- Rule 25: a frame this client cannot read is kept and said. -->
    <p class="pending notice">{heldUpdatesLine(held)}</p>
  {/if}
  <header class="top pagetop">
    <div class="brand">
      <Brand name={mark} />
      <span class="word">forge</span>
    </div>
    <div class="title">
      <h1 class="t">Models</h1>
      <span class="s">transcribing &middot; cleanup &middot; speaking</span>
    </div>
    <a class="back" href="/">&larr; home</a>
  </header>

  <section class="block">
    <h2 class="hd4">In use <span class="why">what forge runs on this machine today</span></h2>

    {#if wire.in_use.length === 0}
      <!-- Nothing in use is its own state: an empty list here would read as a
           page that broke rather than as a section nobody switched on. -->
      <div class="empty">
        <p class="t">no model is in use</p>
        <p class="d">
          <code>[dictate] enabled</code> is not set in <code>forge.toml</code>, so no dictation
          models are loaded and a take has nothing to run through. Add it and restart forge.
        </p>
      </div>
    {:else}
      {#each wire.in_use as model (`${model.role}/${model.file}`)}
        {@const chip = modelChip(model.state)}
        {@const factsOf = inUseRowFacts(model)}
        <div class="model">
          <span class="role">{roleWord(model.role)}</span>
          <div class="facts">
            <div class="nm">{model.file}</div>
            <div class="meta">{@render facts(factsOf.pinned)}</div>
            <div class="meta">{@render facts(factsOf.measured)}</div>
            {#if model.role === 'speaking' && wire.speaking.enabled}
              <div class="meta">{@render facts(voicesLine(wire.speaking))}</div>
            {/if}
            <div class="meta src">{sourceLine(model)}</div>
          </div>
          <div class="side">
            <span class="chip"><span class="dot {chip.mark}"></span>{chip.text}</span>
          </div>
        </div>
      {/each}
      {#if wire.enabled && wire.models_dir !== null}
        <p class="note">
          dictation files live in <code>{wire.models_dir}</code> &middot; a download is checked by its
          declared byte length and, where the resolved spec carries one, its declared sha256 - a compiled
          default's own digest, or the sha256 a cleanup feed's blobs publish when the boot resolves a
          config-named model from the feed - and by the engine's own load; a dictation role resolved from
          its installed record (the store's row recording the download) has no digest to check, and the
          transcribe feed's files publish none
        </p>
      {/if}
      {#if wire.speaking.enabled && wire.speaking.models_dir !== null}
        <p class="note">
          speaking files live in <code>{wire.speaking.models_dir}</code> &middot; the model installs from
          the Hub, and the engine checks every file against the digest its entry declares before it loads
          it
        </p>
      {/if}
    {/if}
  </section>
</main>
