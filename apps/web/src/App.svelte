<script lang="ts">
  import Lobby from './Lobby.svelte';
  import type { JoinOptions } from './media';
  import { videoTrack } from './video';
  import {
    DisconnectReason,
    Room,
    RoomEvent,
    Track,
    type RemoteTrack,
    type VideoCodec,
  } from 'livekit-client';
  import {
    PRESETS,
    collectTiles,
    presetLabel,
    recorder,
    transcriber,
    requestJoin,
    screenShareOptions,
    type ScreenSharePreset,
    type Tile,
  } from './call';
  import { api, type Person, type RoomDetail } from './api';
  import { AWAY_ATTRIBUTE, POKE_LIFETIME_MS, POKE_TOPIC, chime, notHere, pokeAfter, pokeIn, type Poke } from './poke';
  import {
    TRANSCRIPT_TOPIC,
    Transcribers,
    apply,
    askToStop,
    clock,
    linesIn,
    type Line,
  } from './transcript';

  // Dev-only test participants: `?room=<created-id>&name=Bot&autojoin=1`, plus `codec=vp8`
  // (camera codec) and `mic=0` (join without a microphone).
  const params = new URLSearchParams(location.search);
  // H.264 by default: desktop receivers decode it in hardware and draw the
  // frames without a CPU copy (~40% less CPU than VP8 in our measurements).
  const codec = (params.get('codec') ?? 'h264') as VideoCodec;
  let roomName = $state('');
  let roomTitle = $state('');
  let name = $state(params.get('name') ?? localStorage.getItem('cubie.name') ?? '');

  let room: Room | undefined;
  let status = $state<'idle' | 'joining' | 'connected'>('idle');
  let error = $state('');
  // How the call this page was just in ended: the page after it says so.
  let left = $state<'' | 'left' | 'ended' | 'removed'>('');
  // LiveKit objects must not be deep-proxied by Svelte, hence $state.raw.
  let tiles = $state.raw<Tile[]>([]);
  let micOn = $state(false);
  let camOn = $state(false);
  let sharing = $state<ScreenSharePreset | null>(null);
  let recordedBy = $state<{ name: string; screen: boolean } | null>(null);
  let transcribedBy = $state<{ identity: string; name: string } | null>(null);
  let lines = $state<Line[]>([]);
  let transcriptOpen = $state(false);
  let transcriptEl = $state<HTMLElement | undefined>();
  let transcribers = new Transcribers();
  // Someone wants you in another call: until you answer, or it ends.
  let poke = $state<Poke | null>(null);
  let pokeTimer: ReturnType<typeof setTimeout> | undefined;
  // Per room, up to when its pokes were said to be over (see `pokeAfter`).
  const pokesOver = new Map<string, number>();
  // On the way from one call into the one you were poked into: its name.
  let switching = $state('');
  let joiningPoked = false;
  // The call Leave was pressed in, from the click on.
  let leaving: Room | undefined;
  // Who can join this room (accounts see it), who of them isn't here, and
  // what became of your pokes.
  let people = $state<Person[]>([]);
  let absent = $state<(Person & { away: boolean })[]>([]);
  let pokeOpen = $state(false);
  let poked = $state<Record<string, string>>({});
  // When each of those goes off screen again.
  const pokedTimers = new Map<string, ReturnType<typeof setTimeout>>();

  const refresh = () => {
    if (!room) return;
    tiles = collectTiles(room);
    absent = notHere(
      people,
      [...room.remoteParticipants.values()].map((p) => ({ identity: p.identity, away: !!p.attributes[AWAY_ATTRIBUTE] })),
    );
    micOn = room.localParticipant.isMicrophoneEnabled;
    camOn = room.localParticipant.isCameraEnabled;
    if (!room.localParticipant.isScreenShareEnabled) sharing = null;
    recordedBy = recorder(room);
    transcribers.update(room);
    const before = transcribedBy;
    transcribedBy = transcriber(room);
    // The transcript opens for everyone when it starts.
    if (transcribedBy && !before) transcriptOpen = true;
  };

  // Follows the newest line while you're at the bottom.
  $effect.pre(() => {
    void lines.length;
    const el = transcriptEl;
    if (!el) return;
    const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
    if (atBottom) queueMicrotask(() => el.scrollTo({ top: el.scrollHeight }));
  });

  async function join(options: JoinOptions) {
    if (status !== 'idle') return;
    let connecting: Room | undefined;
    error = '';
    left = '';
    status = 'joining';
    try {
      name = name.trim() || 'Guest';
      localStorage.setItem('cubie.name', name);
      const { url, token, poke_key: pokeKey } = await requestJoin(roomName.trim());
      const r = new Room({
        adaptiveStream: true,
        dynacast: true,
        publishDefaults: { videoCodec: codec },
      });
      connecting = r;
      transcribers = new Transcribers();
      // Lets headless tests inspect the call over the DevTools protocol.
      if (import.meta.env.DEV) Object.assign(window, { cubieRoom: r });
      r.on(RoomEvent.TrackSubscribed, (track: RemoteTrack) => {
        if (track.kind === Track.Kind.Audio) document.body.appendChild(track.attach());
        refresh();
      })
        .on(RoomEvent.TrackUnsubscribed, (track: RemoteTrack) => {
          // Svelte owns the video elements; only audio is inserted by hand.
          if (track.kind === Track.Kind.Audio) track.detach().forEach((el) => el.remove());
          // LiveKit emits this before clearing publication.track. Reading it
          // now would put the stopped track (and its last frame) back on screen.
          queueMicrotask(() => { if (room === r) refresh(); });
        })
        .on(RoomEvent.Disconnected, (reason) => {
          if (room === r) {
            left = reason === DisconnectReason.ROOM_DELETED ? 'ended'
              : reason === DisconnectReason.PARTICIPANT_REMOVED ? 'removed' : 'left';
          }
          room = undefined;
          tiles = [];
          lines = [];
          transcriptOpen = false;
          showPoke(null);
          // The next call starts with nothing of this one's pokes.
          people = [];
          absent = [];
          poked = {};
          pokedTimers.forEach((timer) => clearTimeout(timer));
          pokedTimers.clear();
          pokeOpen = false;
          status = 'idle';
        })
        .on(RoomEvent.DataReceived, (payload, participant, _kind, topic) => {
          // From the server only, by the key it gave this page: anyone in
          // the call can send on the topic.
          if (topic === POKE_TOPIC) {
            const message = participant ? null : pokeIn(payload, pokeKey);
            const next = message ? pokeAfter(poke, message, r.name, pokesOver) : poke;
            if (next !== poke) {
              if (next && (poke?.room !== next.room || poke.from !== next.from)) chime();
              showPoke(next);
            }
            return;
          }
          if (topic !== TRANSCRIPT_TOPIC || !participant) return;
          if (!transcribers.trust(participant)) {
            console.warn('transcript lines from someone who does not transcribe:', participant.identity);
            return;
          }
          const incoming = linesIn(payload);
          if (incoming.length) lines = apply(lines, participant.identity, incoming, r);
        });
      for (const ev of [
        RoomEvent.ParticipantConnected,
        RoomEvent.ParticipantDisconnected,
        RoomEvent.LocalTrackPublished,
        RoomEvent.LocalTrackUnpublished,
        RoomEvent.TrackMuted,
        RoomEvent.TrackUnmuted,
        RoomEvent.ActiveSpeakersChanged,
        RoomEvent.ParticipantAttributesChanged,
      ]) {
        r.on(ev, refresh);
      }
      await r.connect(url, token);
      room = r;
      status = 'connected';
      refresh();
      void loadPeople();
      // The preview has released its tracks. Reopen only the selected devices,
      // and never turn on a microphone or camera the guest left off.
      await Promise.allSettled([
        ...(options.microphone ? [r.localParticipant.setMicrophoneEnabled(true, { deviceId: options.audioDeviceId }).catch(e => { if (room === r) error = `Microphone could not start: ${e.message}`; })] : []),
        ...(options.camera ? [r.localParticipant.setCameraEnabled(true, { deviceId: options.videoDeviceId }).catch(e => { if (room === r) error = `Camera could not start: ${e.message}`; })] : []),
      ]);
      if (room === r) refresh();
    } catch (e) {
      await connecting?.disconnect();
      error = (e as Error).message;
      status = 'idle';
      throw e;
    }
  }

  function showPoke(next: Poke | null) {
    clearTimeout(pokeTimer);
    poke = next;
    if (next) pokeTimer = setTimeout(() => (poke = null), POKE_LIFETIME_MS);
  }

  /** Into the call you were poked into, with the microphone and camera
   *  as they are here. This page leaves its call first, so it asks before
   *  that whether you can still get in there. */
  async function joinPoked() {
    const to = poke;
    const from = room;
    // One at a time: another poke may come while this one is on its way.
    if (!to || !from || joiningPoked) return;
    joiningPoked = true;
    try {
      await switchTo(to, from);
    } finally {
      joiningPoked = false;
    }
  }

  async function switchTo(to: Poke, from: Room) {
    showPoke(null);
    let allowed = true;
    try {
      await api<RoomDetail>(`/rooms/${encodeURIComponent(to.room)}`);
    } catch (e) {
      allowed = false;
      if (room === from) error = `Can't join “${to.roomName}”: ${(e as Error).message}`;
    }
    // Left meanwhile, or in another call by now: that click was for the
    // call it was pressed in.
    if (!allowed || room !== from || leaving === from) return;
    // The microphone and camera you chose, not the browser's first ones.
    const options = {
      microphone: micOn,
      camera: camOn,
      audioDeviceId: from.getActiveDevice('audioinput'),
      videoDeviceId: from.getActiveDevice('videoinput'),
    };
    // No lobby in between; if joining fails, the lobby is that room's.
    switching = to.roomName;
    history.replaceState(null, '', `/?room=${encodeURIComponent(to.room)}`);
    try {
      await from.disconnect();
      roomName = to.room;
      roomTitle = to.roomName;
      await join(options);
    } catch {
      // The lobby says why.
    } finally {
      switching = '';
    }
  }

  /** Who else can join this room. Guests aren't told, and can't poke. */
  async function loadPeople() {
    const call = room;
    let found: Person[] = [];
    try {
      found = (await api<RoomDetail>(`/rooms/${encodeURIComponent(roomName)}`)).people ?? [];
    } catch {
      // Nobody to poke, then.
    }
    // Left, or in another call by now: that one asks for its own.
    if (!call || room !== call) return;
    people = found;
    refresh();
  }

  async function pokeSomeone(person: Person) {
    const call = room;
    if (!call) return;
    const first = person.name.split(' ')[0];
    clearTimeout(pokedTimers.get(person.id));
    poked[person.id] = 'Poking…';
    let said: string;
    try {
      const { reached, here } = await api<{ reached: boolean; here: boolean }>(
        `/rooms/${encodeURIComponent(roomName)}/poke`,
        { principal: person.id },
      );
      said = reached ? `${first} is poked`
        : here ? `${first} is in the call already`
        : `${first} isn't in a call, so a poke can't reach them yet`;
    } catch (e) {
      said = (e as Error).message;
    }
    // Left, or in another call by now: this answer is no longer its business.
    if (room !== call) return;
    poked[person.id] = said;
    // The server takes one poke per person every ten seconds.
    pokedTimers.set(person.id, setTimeout(() => {
      pokedTimers.delete(person.id);
      delete poked[person.id];
    }, 12_000));
  }

  /** Anyone can stop the transcript, for everyone. */
  async function stopTranscript() {
    if (room && transcribedBy) await askToStop(room, transcribedBy.identity);
  }

  async function leave() {
    // Said at once: a switch waiting on the server mustn't go on after it.
    leaving = room;
    await room?.disconnect();
  }

  async function toggleMic() {
    await room?.localParticipant.setMicrophoneEnabled(!micOn);
    refresh();
  }

  async function toggleCam() {
    await room?.localParticipant.setCameraEnabled(!camOn);
    refresh();
  }

  async function share(preset: ScreenSharePreset) {
    if (!room) return;
    try {
      if (sharing) await room.localParticipant.setScreenShareEnabled(false);
      const [capture, publish] = screenShareOptions(preset);
      await room.localParticipant.setScreenShareEnabled(true, capture, publish);
      sharing = preset;
    } catch (e) {
      error = `screen share: ${(e as Error).message}`;
    }
    refresh();
  }

  async function stopShare() {
    await room?.localParticipant.setScreenShareEnabled(false);
    sharing = null;
    refresh();
  }

  // Screen shares go fullscreen on a double-click or the ⤢ button; Esc leaves.
  // iPhone Safari can only do that for the video element itself.
  function fullscreen(tile: HTMLElement) {
    if (document.fullscreenElement) {
      document.exitFullscreen();
      return;
    }
    const video = tile.querySelector('video') as
      | (HTMLVideoElement & { webkitEnterFullscreen?: () => void })
      | null;
    if (tile.requestFullscreen) tile.requestFullscreen().catch(() => {});
    else video?.webkitEnterFullscreen?.();
  }

  const cols = $derived(Math.max(1, Math.ceil(Math.sqrt(tiles.length))));


</script>

<main class:call={status === 'connected'}>
  {#if switching}
    <p class="switching" role="status">Joining “{switching}”…</p>
  {:else if status !== 'connected'}
    <Lobby callError={error} {left} joining={status === 'joining'} onjoin={async (id, displayName, options, title) => { roomName = id; roomTitle = title; name = displayName; await join(options); }} />
  {:else}
    <header>
      <span class="call-title">In “{roomTitle}” as {name}</span>
      {#if recordedBy}
        <span class="rec">
          ● {recordedBy.name} is recording this call{recordedBy.screen ? ' and their screen' : ''}
        </span>
      {/if}
      {#if transcribedBy}
        <span class="rec">● {transcribedBy.name}'s Mac is transcribing this call</span>
      {/if}
      {#if error}<span class="error">{error}</span>{/if}
    </header>
    {#if poke}
      <div class="poke" role="alert">
        <span>{poke.from.split(' ')[0]} wants you in “{poke.roomName}”</span>
        <button class="active" onclick={joinPoked}>Leave and join</button>
        <button onclick={() => showPoke(null)}>Not now</button>
      </div>
    {/if}
    <div class="body">
    <section class="grid" style:grid-template-columns="repeat({cols}, 1fr)">
      {#each tiles as tile (tile.id)}
        <div
          class="tile"
          class:speaking={tile.speaking && !tile.away}
          class:away={tile.away}
          role="figure"
          ondblclick={tile.isScreen ? (e) => fullscreen(e.currentTarget) : undefined}
        >
          {#if tile.track}
            <video
              use:videoTrack={tile.track}
              autoplay
              playsinline
              muted
              class:mirror={tile.isLocal && !tile.isScreen}
              class:contain={tile.isScreen}
            ></video>
          {/if}
          <span class="label">{tile.name}{tile.isLocal ? ' (you)' : ''}{tile.isScreen ? ' · screen' : ''}{tile.away ? ' · away' : ''}</span>
          {#if tile.isScreen && !tile.isLocal}
            <button
              class="expand"
              title="Fullscreen"
              aria-label="Fullscreen"
              onclick={(e) => fullscreen(e.currentTarget.parentElement!)}>⤢</button>
          {/if}
        </div>
      {/each}
    </section>
    {#if transcriptOpen}
      <aside class="transcript">
        <div class="transcript-head">
          <strong>Transcript</strong>
          <span class="muted">
            {transcribedBy ? `On ${transcribedBy.name}'s Mac` : 'Stopped'}
          </span>
          {#if transcribedBy}
            <button onclick={stopTranscript}>Stop for everyone</button>
          {/if}
          <button aria-label="Close" onclick={() => (transcriptOpen = false)}>×</button>
        </div>
        <div class="lines" bind:this={transcriptEl}>
          {#if lines.length === 0}
            <p class="muted empty">
              {transcribedBy ? 'What anyone says shows up here.' : 'Nobody transcribes this call. Start it from the Cubie app for Mac.'}
            </p>
          {/if}
          {#each lines as line, i (line.key)}
            <div class="said" class:mine={line.mine}>
              {#if i === 0 || lines[i - 1].speaker !== line.speaker}
                <span class="who">{line.mine ? '' : `${line.name.split(' ')[0]} · `}{clock(line.atMs)}</span>
              {/if}
              <span class="bubble" class:draft={!line.done}>{line.text}</span>
            </div>
          {/each}
        </div>
      </aside>
    {/if}
    </div>
    {#if pokeOpen && absent.length > 0}
      <div class="pokes">
        <span class="muted">Not in the call. A poke reaches someone who is in another call.</span>
        {#each absent as person (person.id)}
          <div class="person">
            <span>{person.name}{person.away ? ' · away' : ''}</span>
            {#if poked[person.id]}
              <span class="muted" aria-live="polite">{poked[person.id]}</span>
            {:else}
              <button onclick={() => pokeSomeone(person)}>Poke</button>
            {/if}
          </div>
        {/each}
      </div>
    {/if}
    <footer>
      <button class:active={micOn} onclick={toggleMic}>{micOn ? 'Mic on' : 'Mic off'}</button>
      <button class:active={camOn} onclick={toggleCam}>{camOn ? 'Camera on' : 'Camera off'}</button>
      <span class="muted">Share:</span>
      {#each PRESETS as preset (preset.fps)}
        <button class:active={sharing?.fps === preset.fps} onclick={() => share(preset)}>
          {presetLabel(preset)}
        </button>
      {/each}
      {#if sharing}<button onclick={stopShare}>Stop sharing</button>{/if}
      {#if transcribedBy || lines.length > 0}
        <button class:active={transcriptOpen} onclick={() => (transcriptOpen = !transcriptOpen)}>
          Transcript
        </button>
      {/if}
      {#if absent.length > 0}
        <button class:active={pokeOpen} onclick={() => { pokeOpen = !pokeOpen; if (pokeOpen) void loadPeople(); }}>
          Poke…
        </button>
      {/if}
      <a href={`/?manage=${roomName}`} target="_blank" rel="noopener noreferrer">Room access</a>
      <button class="danger" onclick={leave}>Leave</button>
    </footer>
  {/if}
</main>

<style>
  main { height: 100%; display: flex; flex-direction: column; }
  header { display: flex; justify-content: space-between; padding: 8px 16px; border-bottom: 1px solid #262a33; }
  .call-title { min-width: 0; overflow-wrap: anywhere; }
  .body { flex: 1; display: flex; min-height: 0; }
  .grid { flex: 1; display: grid; gap: 8px; padding: 8px; min-height: 0; grid-auto-rows: 1fr; }
  .transcript { width: 320px; display: flex; flex-direction: column; border-left: 1px solid #262a33; min-height: 0; }
  .transcript-head { display: flex; align-items: center; gap: 8px; padding: 8px 12px; border-bottom: 1px solid #262a33; }
  .transcript-head .muted { margin-left: 0; flex: 1; min-width: 0; font-size: 12px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .transcript-head button { white-space: nowrap; }
  .transcript-head button { padding: 2px 8px; font-size: 12px; }
  .lines { flex: 1; overflow-y: auto; padding: 4px 12px 12px; }
  .empty { text-align: center; font-size: 12px; margin-top: 24px; }
  .said { display: flex; flex-direction: column; align-items: flex-start; margin-top: 3px; }
  .said.mine { align-items: flex-end; }
  .who { font-size: 11px; color: #676d78; margin: 8px 4px 3px; }
  .bubble { max-width: 86%; padding: 6px 10px; border-radius: 12px; background: #22242b; line-height: 18px; font-size: 13px; }
  .mine .bubble { background: rgb(79 140 255 / 28%); }
  .bubble.draft { color: #9ba1ac; }
  .tile { position: relative; background: #1b1e25; border-radius: 8px; overflow: hidden; border: 2px solid transparent; min-height: 0; }
  .tile.speaking { border-color: #3fb950; }
  .tile.away { opacity: 0.45; }
  .switching { margin: auto; color: #9aa3b2; }
  .poke { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; justify-content: center; padding: 8px 16px; background: rgb(79 140 255 / 16%); }
  .pokes { display: flex; flex-direction: column; gap: 6px; align-items: center; padding: 8px 16px; border-top: 1px solid #262a33; }
  .pokes .muted { margin-left: 0; font-size: 12px; }
  .person { display: flex; gap: 12px; align-items: center; }
  video { width: 100%; height: 100%; object-fit: cover; display: block; }
  video.contain { object-fit: contain; }
  video.mirror { transform: scaleX(-1); }
  .label { position: absolute; left: 8px; bottom: 8px; padding: 2px 8px; border-radius: 4px; background: rgb(0 0 0 / 55%); }
  .expand { position: absolute; top: 8px; right: 8px; padding: 2px 8px; border: 0; border-radius: 4px; background: rgb(0 0 0 / 55%); color: #fff; font-size: 16px; }
  .tile:fullscreen { border: 0; border-radius: 0; background: #000; }
  .tile:fullscreen video { object-fit: contain; }
  footer { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; justify-content: center; padding: 12px; }
  .muted { color: #9aa3b2; margin-left: 12px; }
  .error { color: #ff7b72; }
  .rec { color: #ff6b61; font-weight: 600; }
  @media (max-width: 640px) {
    .grid { grid-template-columns: 1fr !important; }
    .body { flex-direction: column; }
    .transcript { width: auto; max-height: 40vh; border-left: 0; border-top: 1px solid #262a33; }
  }
</style>
