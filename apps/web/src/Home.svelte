<script lang="ts">
  import { onMount } from 'svelte';
  import { api, type CallRoom, type Principal, type RoomDetail } from './api';
  import { copy, firstName, problem, roomLink as link, validEmail } from './ui';
  import Face from './Face.svelte';
  import Icon from './Icon.svelte';
  import RoomSettings from './RoomSettings.svelte';

  // Signed in, no link: one button to start a call, and your rooms.
  let { me, opened = '', onme, onroom, onstart, onsignout }:
    { me: Principal; opened?: string; onme: (principal: Principal) => void;
      /** To a room's door. */ onroom: (id: string) => void;
      /** Straight into a call just made. */ onstart: (room: CallRoom) => void;
      onsignout: () => Promise<void> } = $props();
  let rooms = $state<CallRoom[]>([]);
  let detail = $state<RoomDetail | null>(null);
  let started = $state<CallRoom | null>(null);
  let menu = $state(false);
  let adding = $state(false);
  let settings = $state(false);
  let newName = $state('');
  let newKind = $state<'private' | 'public'>('private');
  let myName = $state('');
  let invitation = $state('');
  let friend = $state('');
  let friendLink = $state('');
  let copied = $state('');
  let error = $state('');
  let busy = $state(false);
  let alive = true;
  const mine = $derived(detail?.room.owner === me.id);
  const kinds = { private: 'Private', public: 'Anyone with the link', direct: 'A call for two' } as const;

  async function run(action: () => Promise<void>) {
    if (busy) return;
    busy = true; error = '';
    try { await action(); } catch (e) { if (alive) error = problem(e); }
    finally { busy = false; }
  }
  async function refresh() { const list = await api<CallRoom[]>('/rooms'); if (alive) rooms = list; }
  async function open(id: string) {
    const found = await api<RoomDetail>(`/rooms/${id}`);
    if (!alive) return;
    detail = found; invitation = ''; settings = false; copied = ''; menu = false;
  }
  const again = () => open(detail!.room.id);
  async function clip(text: string, what: string) { if (await copy(text)) { copied = what; setTimeout(() => { if (copied === what) copied = ''; }, 2500); } }
  const start = () => run(async () => {
    started = await api<CallRoom>('/rooms', { name: `Call with ${firstName(me.name) || 'me'}`, kind: 'direct' });
  });
  const create = () => run(async () => {
    const room = await api<CallRoom>('/rooms', { name: newName.trim(), kind: newKind });
    newName = ''; adding = false;
    await refresh(); await open(room.id);
  });
  const invite = () => run(async () => {
    const made = await api<{ url: string }>(`/rooms/${detail!.room.id}/invites`, { kind: 'guest' });
    try { await again(); } finally { invitation = made.url; }
    await clip(made.url, 'invitation');
  });
  const close = () => {
    if (confirm(`Close ${detail!.room.name}? Everyone in it is disconnected, and its link stops working.`)) void run(async () => {
      await api(`/rooms/${detail!.room.id}`, {}, 'DELETE');
      detail = null; await refresh();
    });
  };
  /** The sheet goes first: what it shows follows `started`. */
  function joinStarted() { const room = started; started = null; if (room) onstart(room); }
  const saveName = () => run(async () => { onme(await api<Principal>('/auth/me', { name: myName.trim() }, 'PATCH')); menu = false; });
  onMount(() => {
    void run(async () => { await refresh(); if (opened) await open(opened); });
    const focus = () => { if (!busy) void refresh().catch(() => {}); };
    window.addEventListener('focus', focus);
    return () => { alive = false; window.removeEventListener('focus', focus); };
  });
</script>

<header class="top">
  <button class="brand" onclick={() => { detail = null; error = ''; menu = false; }}><img src="/favicon.svg" width="28" height="28" alt="" />Cubie</button>
  <nav class="toplinks" aria-label="Cubie"><a href="/docs/">Docs</a><a href="/download/">Download</a><a href="/releases/">What’s new</a></nav>
  <div class="who">
    <button class="chip" aria-expanded={menu} onclick={() => { menu = !menu; myName = me.name; }}><span>{me.name}</span><Face name={me.name} size={32} /></button>
    {#if menu}
      <div class="menu">
        <form onsubmit={(e) => { e.preventDefault(); void saveName(); }}>
          <label>Your name<input class="in" bind:value={myName} maxlength="64" autocomplete="name" required disabled={busy} /></label>
          <button class="sm pri" disabled={busy || !myName.trim() || myName.trim() === me.name}>Save</button>
        </form>
        <p class="foot">Signed in as {me.email} · <button class="lk" disabled={busy} onclick={() => run(onsignout)}>Sign out</button></p>
      </div>
    {/if}
  </div>
</header>

<main class="home">
  {#if error}<p class="err" role="alert">{error}</p>{/if}
  {#if detail}
    {@const room = detail.room}
    <button class="lk crumb" onclick={() => { detail = null; error = ''; }}><Icon name="left" size={16} />Your rooms</button>
    <div class="cols">
      <section class="card">
        <div class="li head"><Face name={room.name} icon={room.icon} size={64} /><div><h1>{room.name}</h1><small>{room.kind === 'private' ? 'Private · only people you invite' : kinds[room.kind]}</small></div>{#if mine}<button class="sm room-settings" aria-label="Room settings" disabled={busy} onclick={() => settings = true}><Icon name="settings" size={19} /></button>{/if}</div>
        <div class="acts">
          <button class="btn" onclick={() => onroom(room.id)}>Join call</button>
          {#if room.kind !== 'private'}
            <button class="btn quiet" onclick={() => clip(link(room.id), 'link')}>{copied === 'link' ? 'Copied' : 'Copy link'}</button>
          {:else if mine}
            <button class="btn quiet" disabled={busy} onclick={invite}>Invite someone</button>
          {/if}
        </div>
        {#if room.kind === 'private'}
          {#if mine}
            {#if invitation}
              <div class="linkbox">{invitation}</div>
              <p class="foot">{copied === 'invitation' ? 'Copied. ' : ''}Send it to one person. They sign up with their email, then they’re in. <button class="lk" onclick={() => clip(invitation, 'invitation')}>Copy again</button></p>
            {:else}
              <p class="foot">Each invitation link works for one person. They sign up with their email, then they’re in.</p>
            {/if}
          {/if}
        {:else}
          <p class="foot">Anyone with the link joins with just their name{room.kind === 'direct' ? ': one person, for this call' : ''}.</p>
        {/if}
        {#if room.expires && mine}
          <p class="foot">This call’s link works until {new Date(room.expires * 1000).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' })} unless it’s in use.
            <button class="lk" disabled={busy} onclick={() => run(async () => { await api(`/rooms/${room.id}/keep`, {}); await again(); await refresh(); })}>Keep it as a room</button></p>
        {/if}
        {#if mine}
          <p class="foot last"><a class="lk" href={`quipcall://open/${room.id}`}>Open in the Mac app</a> · <button class="lk bad" disabled={busy} onclick={close}>Close this room</button></p>
        {:else}
          <p class="foot last"><a class="lk" href={`quipcall://open/${room.id}`}>Open in the Mac app</a></p>
        {/if}
      </section>
      {#if mine && (detail.members?.length || detail.invites?.length)}
        <section class="card people">
          <h3>People</h3>
          {#each detail.members ?? [] as person (person.id)}
            <div class="li"><Face name={person.name} size={36} /><div><b>{person.name}</b><small>{person.revoked ? 'Removed' : person.kind === 'guest' ? 'Joined without an account' : 'Has access'}</small></div>
              <button class="sm" disabled={busy} onclick={() => run(async () => { try { await api(`/rooms/${room.id}/members/${person.id}`, {}, 'DELETE'); } finally { await again(); } })}>{person.revoked ? 'Disconnect again' : 'Remove'}</button></div>
          {/each}
          {#each detail.invites ?? [] as waiting (waiting.hash)}
            <div class="li"><span class="face none" style:width="36px" style:height="36px"><Icon name="clock" size={16} /></span><div><b class="plain">{waiting.email ?? 'Invitation not used yet'}</b><small>Expires {new Date(waiting.expires * 1000).toLocaleDateString([], { day: 'numeric', month: 'long' })}</small></div>
              <button class="sm" disabled={busy} onclick={() => run(async () => { await api(`/rooms/${room.id}/invites/${waiting.hash}`, {}, 'DELETE'); await again(); })}>Cancel</button></div>
          {/each}
        </section>
      {/if}
    </div>
  {:else}
    <section class="hello">
      <div><h1>Hi, {firstName(me.name)}</h1><p class="sub">Start a call and you get a link to send. Anyone can join it with just their name.</p></div>
      <button class="btn" disabled={busy} onclick={start}>Start a call</button>
    </section>
    <div class="cols">
      <section>
        <h3>Your rooms<button class="lk" onclick={() => (adding = !adding)}>{adding ? 'Cancel' : '+ New room'}</button></h3>
        {#if adding}
          <form class="new card" onsubmit={(e) => { e.preventDefault(); void create(); }}>
            <!-- svelte-ignore a11y_autofocus -->
            <input class="in" aria-label="Room name" bind:value={newName} maxlength="64" placeholder="Room name" required disabled={busy} autofocus />
            <div class="seg" role="radiogroup" aria-label="Who can join">
              <button type="button" role="radio" aria-checked={newKind === 'private'} onclick={() => (newKind = 'private')}>Private</button>
              <button type="button" role="radio" aria-checked={newKind === 'public'} onclick={() => (newKind = 'public')}>Anyone with the link</button>
            </div>
            <p class="foot">{newKind === 'private' ? 'Only people you invite can join. They need an account.' : 'Anyone with the link joins with just their name.'}</p>
            <button class="btn" disabled={busy || !newName.trim()}>Create room</button>
          </form>
        {/if}
        <div class="rooms">
          {#each rooms as room (room.id)}
            <div class="li"><Face name={room.name} icon={room.icon} size={44} />
              <button class="rowlink" disabled={busy} onclick={() => run(() => open(room.id))}><b>{room.name}</b><small>{kinds[room.kind]}</small></button>
              <button class="sm" onclick={() => onroom(room.id)}>Join</button></div>
          {/each}
        </div>
        {#if !rooms.length && !adding}<p class="foot empty">No rooms yet. A room is a link that stays: make one for the people you call often.</p>{/if}
      </section>
      <aside>
        <section class="card">
          <h2>Cubie on your computer</h2>
          <p class="foot">In the app a call is one small pill over your work, and it can transcribe, record and summarize your calls.</p>
          <p class="apps"><a class="sm" href="/download/">Get the app</a><a class="lk" href="/docs/">Read the docs</a></p>
        </section>
        {#if me.admin}
          <section class="card">
            <h2>Invite someone to Cubie</h2>
            <form class="inline" onsubmit={(e) => { e.preventDefault(); void run(async () => { friendLink = (await api<{ url: string }>('/auth/invites', { email: friend.trim() })).url; await clip(friendLink, 'friend'); }); }}>
              <input class="in" type="email" aria-label="Their email" bind:value={friend} placeholder="Their email" required disabled={busy} />
              <button class="sm pri" disabled={busy || !validEmail(friend)}>Invite</button>
            </form>
            {#if friendLink}<div class="linkbox">{friendLink}</div><p class="foot">{copied === 'friend' ? 'Copied. ' : ''}Send them this link. It works for that email, for a week.</p>{/if}
          </section>
        {/if}
      </aside>
    </div>
  {/if}
</main>

{#if started}
  {@const room = started}
  <div class="sheet" role="dialog" aria-modal="true" aria-label="Your call is ready">
    <div>
      <div class="mark good"><Icon name="check" size={34} /></div>
      <h1>Your call is ready</h1>
      <p class="sub">Send this link to anyone. They join with just their name.</p>
      <div class="linkbox">{link(room.id)}</div>
      <button class="btn" onclick={() => clip(link(room.id), 'call')}>{copied === 'call' ? 'Copied' : 'Copy link'}</button>
      <button class="btn quiet" onclick={joinStarted}>Join call</button>
      <p class="foot"><button class="lk" onclick={() => (started = null)}>Not now</button></p>
    </div>
  </div>
{/if}

{#if settings && detail}
  <RoomSettings room={detail.room} onclose={() => settings = false} onsave={(room) => { detail = { ...detail!, room }; rooms = rooms.map(r => r.id === room.id ? room : r); }} />
{/if}
<style>.room-settings { display: grid; place-items: center; padding: 0; width: 34px; }</style>
