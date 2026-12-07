<script lang="ts">
  import { onMount, untrack } from 'svelte';
  import { updateRoomSettings, type CallRoom } from './api';
  import { problem } from './ui';
  import { cropLayout, croppedIcon, readRoomIcon } from './room-icon';
  import Face from './Face.svelte';
  import Icon from './Icon.svelte';

  let { room, onsave, onclose }: { room: CallRoom; onsave: (room: CallRoom) => void; onclose: () => void } = $props();
  let dialog: HTMLDialogElement;
  let picker: HTMLInputElement;
  let name = $state(untrack(() => room.name));
  let icon = $state(untrack(() => room.icon ?? null));
  let iconChanged = $state(false);
  let source = $state<HTMLCanvasElement | null>(null);
  let preview = $state('');
  let zoom = $state(1), x = $state(0), y = $state(0);
  let busy = $state(false), loading = $state(false), error = $state('');
  let drag: { x: number; y: number; ox: number; oy: number } | null = null;
  let generation = 0;
  const view = $derived(cropLayout(source?.width ?? 216, source?.height ?? 216, zoom, x, y));
  onMount(() => { dialog.showModal(); return () => { generation++; }; });
  async function choose(file?: File) {
    if (!file) return;
    const request = ++generation;
    loading = true; error = '';
    try {
      const image = await readRoomIcon(file);
      if (request !== generation) return;
      source = image; iconChanged = true; preview = image.toDataURL('image/png'); zoom = 1; x = y = 0;
    } catch (e) { if (request === generation) error = problem(e); }
    finally { if (request === generation) loading = false; }
  }
  function zoomChanged() { const next = cropLayout(source!.width, source!.height, zoom, x, y); x = next.x; y = next.y; }
  function move(e: PointerEvent) {
    if (!drag || busy) return;
    const next = cropLayout(source!.width, source!.height, zoom, drag.ox + e.clientX - drag.x, drag.oy + e.clientY - drag.y);
    x = next.x; y = next.y;
  }
  function nudge(e: KeyboardEvent) {
    if (!['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown'].includes(e.key)) return;
    e.preventDefault();
    const next = cropLayout(source!.width, source!.height, zoom, x + (e.key === 'ArrowLeft' ? -4 : e.key === 'ArrowRight' ? 4 : 0), y + (e.key === 'ArrowUp' ? -4 : e.key === 'ArrowDown' ? 4 : 0));
    x = next.x; y = next.y;
  }
  async function save() {
    if (busy || loading || !name.trim()) return;
    busy = true; error = '';
    try {
      const changed = iconChanged ? source ? croppedIcon(source, zoom, x, y) : icon : undefined;
      const saved = await updateRoomSettings(room.id, name.trim(), changed);
      onsave(saved.room);
      if (saved.warning) error = saved.warning;
      else onclose();
    } catch (e) { error = problem(e); }
    finally { busy = false; }
  }
</script>

<dialog bind:this={dialog} oncancel={(e) => { if (busy) e.preventDefault(); else onclose(); }} onclose={onclose} aria-labelledby="room-settings-title">
  <form onsubmit={(e) => { e.preventDefault(); void save(); }}>
    <header><h2 id="room-settings-title">Room settings</h2><button class="chip dismiss" type="button" aria-label="Cancel" disabled={busy} onclick={onclose}>×</button></header>
    <label class="name">Room name<input class="in" bind:value={name} maxlength="64" required disabled={busy} /></label>
    <div class="icon-label">Room icon</div>
    {#if source}
      <button type="button" class="crop" disabled={busy} aria-label="Position room icon. Drag or use arrow keys." tabindex="0" onkeydown={nudge}
        onpointerdown={(e) => { if (busy) return; e.currentTarget.setPointerCapture(e.pointerId); drag = { x: e.clientX, y: e.clientY, ox: view.x, oy: view.y }; }}
        onpointermove={move} onpointerup={() => drag = null} onpointercancel={() => drag = null}>
        <img src={preview} alt="" draggable="false" style:width="{view.w}px" style:height="{view.h}px" style:left="{128 - view.w / 2 + view.x}px" style:top="{128 - view.h / 2 + view.y}px" />
        <span class="mask"></span>
      </button>
      <p class="hint">Drag to position</p>
      <label class="zoom"><span>Zoom</span><input type="range" min="1" max="3" step="0.01" value={zoom} oninput={(e) => { zoom = e.currentTarget.valueAsNumber; zoomChanged(); }} disabled={busy} /><span>{Math.round(zoom * 100)}%</span></label>
    {:else}
      <div class="current"><Face name={name} icon={icon} size={88} /></div>
    {/if}
    <input class="file" bind:this={picker} type="file" accept=".png,.jpg,.jpeg,.webp,image/png,image/jpeg,image/webp" onchange={() => { void choose(picker.files?.[0]); picker.value = ''; }} disabled={busy || loading} tabindex="-1" />
    <div class="image-actions"><button class="sm" type="button" disabled={busy || loading} onclick={() => picker.click()}>{loading ? 'Opening…' : source || icon ? 'Change image' : 'Choose image'}</button>
      {#if source || icon}<button class="lk" type="button" disabled={busy || loading} onclick={() => { source = null; preview = ''; icon = null; iconChanged = true; error = ''; }}>Remove</button>{/if}</div>
    <p class="hint">PNG, JPG or WebP · up to 10 MB</p>
    {#if error}<p class="err" role="alert">{error}</p>{/if}
    <footer><button class="sm" type="button" disabled={busy} onclick={onclose}>Cancel</button><button class="sm pri" disabled={busy || loading || !name.trim()}>{busy ? 'Saving…' : 'Save changes'}</button></footer>
  </form>
</dialog>

<style>
  dialog { width: min(400px, calc(100% - 32px)); max-height: calc(100% - 32px); padding: 24px; border: 1px solid var(--line); border-radius: var(--r-lg); background: var(--field); color: var(--text); box-shadow: 0 24px 80px #0005; }
  dialog::backdrop { background: rgb(0 0 0 / 50%); }
  header, footer, .image-actions, .zoom { display: flex; align-items: center; gap: 12px; }
  header { justify-content: space-between; margin-bottom: 22px; }
  h2 { margin: 0; font-size: 19px; }
  .dismiss { font-size: 26px; line-height: 1; padding: 4px; border-radius: 8px; }
  .name, .icon-label { display: block; font-size: 13px; font-weight: 550; color: var(--dim); }
  .in { margin: 7px 0 20px; height: 44px; text-align: left; font-size: 16px; }
  .icon-label { margin-bottom: 14px; }
  .current { display: flex; justify-content: center; margin: 20px 0; }
  .crop { display: block; padding: 0; border: 0; position: relative; width: 256px; height: 256px; margin: auto; overflow: hidden; background: var(--raised); border-radius: 10px; cursor: grab; touch-action: none; }
  .crop:active { cursor: grabbing; }
  .crop:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }
  .crop img { position: absolute; max-width: none; pointer-events: none; user-select: none; }
  .mask { position: absolute; width: 216px; height: 216px; top: 20px; left: 20px; border-radius: 50%; box-shadow: 0 0 0 200px rgb(0 0 0 / 50%); outline: 1px solid rgb(255 255 255 / 70%); pointer-events: none; }
  .hint { margin: 8px 0 0; text-align: center; font-size: 12px; color: var(--faint); }
  .zoom { margin: 18px 0; font-size: 12px; color: var(--dim); }
  .zoom input { flex: 1; min-width: 0; accent-color: var(--accent); }
  .zoom span:last-child { width: 36px; text-align: right; font-variant-numeric: tabular-nums; }
  .file { display: none; }
  .image-actions { justify-content: center; margin-top: 16px; font-size: 13px; }
  footer { justify-content: flex-end; margin-top: 24px; padding-top: 18px; border-top: 1px solid var(--line); }
  @media (max-width: 360px) { dialog { padding: 16px; width: calc(100% - 16px); } }
</style>
