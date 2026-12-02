<script lang="ts">
  let items: string[] = [];
  async function load() {
    const response = await fetch("/api/items");
    items = (await response.json()).items;
  }
  load();
</script>

{#each items as item, index (index)}
  <div on:click={() => items.splice(index, 1)}>{item}</div>
{/each}
