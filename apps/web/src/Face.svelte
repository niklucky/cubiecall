<script lang="ts">
  import Icon from './Icon.svelte';
  import { hue, initials } from './ui';
  // A person's or a room's face: initials on their colour, as in the apps.
  let { name, icon = null, size = 40 }: { name: string; icon?: string | null; size?: number } = $props();
  const h = $derived(hue(name.trim()));
</script>
{#if icon}
  <img class="face" src={icon} alt="" width={size} height={size} style:object-fit="cover" />
{:else if name.trim()}
  <span class="face" style:width="{size}px" style:height="{size}px" style:font-size="{Math.round(size * 0.38)}px"
    style:background="linear-gradient(135deg, hsl({h} 55% 52%), hsl({(h + 29) % 360} 60% 38%))">{initials(name)}</span>
{:else}
  <span class="face none" style:width="{size}px" style:height="{size}px"><Icon name="user" size={Math.round(size * 0.4)} /></span>
{/if}
