<script lang="ts">
  import Face from './Face.svelte';
  import Icon, { type IconName } from './Icon.svelte';
  import Lobby from './Lobby.svelte';
  import { arrange, pinKey } from './layout';
  import { tick } from 'svelte';
  import { copy, firstName, hue, roomLink } from './ui';
  import { keep, kept } from './site';
  import { canChooseSpeaker, chooseDevice, chosenDevice, connected, type DeviceKind, type JoinOptions } from './media';
  import { videoTrack } from './video';
  import {
    ConnectionError,
    ConnectionErrorReason,
    DisconnectReason,
    Room,
    RoomEvent,
    ConnectionState,
    TrackEvent,
    Track,
    type RemoteTrack,
    type VideoCodec,
  } from 'livekit-client';
  import {
    CallConnectionError,
    PRESETS,
    collectTiles,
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
  let name = $state(params.get('name') ?? kept('cubie.name') ?? '');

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
  // The side panel (a sheet on a phone), and the share button's menu.
  type Panel = 'people' | 'transcript' | 'settings';
  let panel = $state<'' | Panel>('');
  let shareMenu = $state(false);
  let popupMax = $state(0);
  let copied = $state(false);
  let copiedTimer: ReturnType<typeof setTimeout> | undefined;
  // Who spoke last, other than you: past six people they get the stage,
  // held a moment so a short word doesn't move every video.
  let lastSpeaker = $state('');
  let speakerAt = 0;
  let speakerTimer: ReturnType<typeof setTimeout> | undefined;
  const SPEAKER_HOLD_MS = 2500;
  // A tile clicked in the strip, big until another is clicked or a share starts.
  let pinned = $state('');
  let screenIds: string[] = [];
  // Under 721 px the panel is a sheet over the stage.
  let narrow = $state(false);
  let panelEl = $state<HTMLElement | undefined>();
  let shareBtn = $state<HTMLButtonElement | undefined>();
  // The tile in fullscreen stays drawn whatever the layout does meanwhile.
  let fullscreenTile = $state('');
  let peopleBtn = $state<HTMLButtonElement | undefined>();
  let stageW = $state(0);
  let stageH = $state(0);
  let joinedAt = $state(0);
  let now = $state(0);
  const canShare = typeof navigator !== 'undefined' && !!navigator.mediaDevices?.getDisplayMedia;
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
  let poked = $state<Record<string, string>>({});
  // When each of those goes off screen again.
  const pokedTimers = new Map<string, ReturnType<typeof setTimeout>>();
  // Settings: the devices this browser has, the ones the call uses, and how
  // loud the microphone is while they're open.
  let devices = $state.raw<MediaDeviceInfo[]>([]);
  let active = $state<Record<DeviceKind, string>>({ audioinput: '', videoinput: '', audiooutput: '' });
  let micLevel = $state(0);
  let deviceError = $state('');

  const refresh = () => {
    if (!room) return;
    tiles = collectTiles(room);
    followSpeaker();
    // A share that starts takes the stage back from a pinned tile.
    const screens = tiles.filter((t) => t.isScreen).map((t) => t.id);
    if (screens.some((id) => !screenIds.includes(id))) pinned = '';
    screenIds = screens;
    // A pin goes with its tile: someone who leaves and comes back isn't pinned again.
    if (pinned && (tiles.length <= 1 || !tiles.some((t) => pinKey(t) === pinned))) pinned = '';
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
    // The transcript opens for everyone when it starts (beside the call;
    // a phone has no room beside it, so there it waits for a tap).
    if (transcribedBy && !before && !panel && !narrow) {
      // Opened by itself: closing it gives the focus to People.
      panelOpener = null;
      panel = 'transcript';
    }
  };

  /** The loudest remote speaker LiveKit names, once the last one has had the stage a moment. */
  function followSpeaker() {
    const r = room;
    if (!r) return;
    // activeSpeakers can still hold someone who has left.
    const top = r.activeSpeakers.find((p) => r.remoteParticipants.get(p.identity) === p && !p.attributes[AWAY_ATTRIBUTE]);
    if (!top || top.identity === lastSpeaker) return;
    // The hold is for someone still here and in this call.
    const held = r.remoteParticipants.get(lastSpeaker);
    const wait = held && !held.attributes[AWAY_ATTRIBUTE] ? speakerAt + SPEAKER_HOLD_MS - Date.now() : 0;
    clearTimeout(speakerTimer);
    if (wait > 0) {
      speakerTimer = setTimeout(followSpeaker, wait);
      return;
    }
    lastSpeaker = top.identity;
    speakerAt = Date.now();
  }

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
      keep('cubie.name', name);
      const { url, token, poke_key: pokeKey } = await requestJoin(roomName.trim());
      // The devices chosen before, where they are: the call plays through
      // that speaker from its first sound, and a camera turned on later
      // opens as that one.
      const list = await navigator.mediaDevices?.enumerateDevices().catch(() => []) ?? [];
      // Hidden until the microphone is allowed, the one chosen may still be
      // here: tried anyway, as each voice's element is routed to it.
      const speaker = canChooseSpeaker ? connected(list, 'audiooutput', chosenDevice('audiooutput')) || chosenDevice('audiooutput') : '';
      const camera = options.videoDeviceId || connected(list, 'videoinput', chosenDevice('videoinput'));
      const microphone = options.audioDeviceId || connected(list, 'audioinput', chosenDevice('audioinput'));
      const r = new Room({
        adaptiveStream: true,
        dynacast: true,
        publishDefaults: { videoCodec: codec },
        ...(speaker ? { audioOutput: { deviceId: speaker } } : {}),
        ...(camera ? { videoCaptureDefaults: { deviceId: camera } } : {}),
        ...(microphone ? { audioCaptureDefaults: { deviceId: microphone } } : {}),
      });
      connecting = r;
      transcribers = new Transcribers();
      // Lets headless tests inspect the call over the DevTools protocol.
      if (import.meta.env.DEV) Object.assign(window, { cubieRoom: r });
      r.on(RoomEvent.TrackSubscribed, (track: RemoteTrack) => {
        if (track.kind === Track.Kind.Audio) void playThrough(r, track, speaker);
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
          // Nothing of this call is shown in the next one.
          recordedBy = null;
          transcribedBy = null;
          sharing = null;
          panel = '';
          shareMenu = false;
          deviceError = '';
          lastSpeaker = '';
          clearTimeout(speakerTimer);
          speakerAt = 0;
          pinned = '';
          screenIds = [];
          clearTimeout(copiedTimer);
          copied = false;
          showPoke(null);
          // The next call starts with nothing of this one's pokes.
          people = [];
          absent = [];
          poked = {};
          pokedTimers.forEach((timer) => clearTimeout(timer));
          pokedTimers.clear();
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
      r.on(RoomEvent.ActiveDeviceChanged, () => { if (room === r) readActive(); })
        .on(RoomEvent.MediaDevicesChanged, () => { if (room === r && panel === 'settings') void listDevices(); });
      try {
        await r.connect(url, token);
      } catch (e) {
        if (e instanceof ConnectionError && [
          ConnectionErrorReason.InternalError, ConnectionErrorReason.Timeout,
          ConnectionErrorReason.WebSocket, ConnectionErrorReason.ServerUnreachable,
        ].includes(e.reason)) {
          throw new CallConnectionError(e);
        }
        throw e;
      }
      room = r;
      status = 'connected';
      joinedAt = now = Date.now();
      refresh();
      void loadPeople();
      // The preview has released its tracks. Reopen only the selected devices,
      // and never turn on a microphone or camera the guest left off.
      await Promise.allSettled([
        ...(options.microphone ? [r.localParticipant.setMicrophoneEnabled(true, { deviceId: options.audioDeviceId }).catch(e => { if (room === r) error = `Microphone could not start: ${e.message}`; })] : []),
        ...(options.camera ? [r.localParticipant.setCameraEnabled(true, { deviceId: options.videoDeviceId }).catch(e => { if (room === r) error = `Camera could not start: ${e.message}`; })] : []),
      ]);
      if (room === r) await useChosen(r);
      if (room === r) refresh();
    } catch (e) {
      await connecting?.disconnect();
      error = (e as Error).message;
      status = 'idle';
      throw e;
    }
  }

  /** Said while the call plays through the default speaker because the
   *  one chosen can't be used yet; gone once it is. */
  const SPEAKER_FALLBACK = 'Playing through your default speaker: the one you chose can’t be used yet.';
  /** A voice, through the speaker in use (or `speaker`, chosen before):
   *  its element is routed first, so no sound comes out of another one.
   *  The chosen one can't be used yet (before the microphone is allowed,
   *  say): it plays through the default one, and says so. Attached, it
   *  follows the speaker as it changes. */
  async function playThrough(r: Room, track: RemoteTrack, speaker: string) {
    const element = document.createElement('audio');
    const sink = r.getActiveDevice('audiooutput') || speaker;
    if (sink && sink !== 'default' && 'setSinkId' in element) {
      const routed = await (element as HTMLAudioElement & { setSinkId(id: string): Promise<void> })
        .setSinkId(sink).then(() => true, () => false);
      if (!routed && r.state !== ConnectionState.Disconnected && !error) error = SPEAKER_FALLBACK;
    }
    // Gone meanwhile (unsubscribed, or the call left): nothing to play.
    const subscribed = [...r.remoteParticipants.values()]
      .some((p) => [...p.trackPublications.values()].some((pub) => pub.track === track));
    if (r.state === ConnectionState.Disconnected || !subscribed) return;
    // LiveKit detaches it before saying the track is gone: it leaves then.
    const detached = (el: HTMLMediaElement) => {
      if (el !== element) return;
      element.remove();
      track.off(TrackEvent.ElementDetached, detached);
    };
    track.on(TrackEvent.ElementDetached, detached);
    document.body.appendChild(track.attach(element));
  }

  /** The microphone and speaker this browser chose last time, once it shows
   *  them (after the microphone is allowed); the camera came from the lobby. */
  async function useChosen(r: Room) {
    const list = await navigator.mediaDevices?.enumerateDevices().catch(() => []) ?? [];
    for (const kind of ['audioinput', 'audiooutput'] as const) {
      if (kind === 'audiooutput' && !canChooseSpeaker) continue;
      const id = connected(list, kind, chosenDevice(kind));
      // The speaker LiveKit was given may not have taken (it can't be used
      // before the microphone is allowed): what the voices play through.
      const differs = kind === 'audiooutput'
        ? [...document.querySelectorAll<HTMLAudioElement>('body > audio')].some((e) => e.sinkId !== id)
        : r.getActiveDevice(kind) !== id;
      if (id && room === r && differs) {
        const switched = await r.switchActiveDevice(kind, id).catch(() => false);
        if (switched && kind === 'audiooutput' && room === r && error === SPEAKER_FALLBACK) error = '';
      }
    }
  }
  async function listDevices() {
    try { devices = await navigator.mediaDevices?.enumerateDevices() ?? []; } catch { devices = []; }
    readActive();
  }
  function readActive() {
    if (!room) return;
    active = {
      audioinput: room.getActiveDevice('audioinput') ?? '',
      videoinput: room.getActiveDevice('videoinput') ?? '',
      audiooutput: room.getActiveDevice('audiooutput') ?? '',
    };
  }
  // Without a name until access is allowed: those can't be chosen.
  const devicesOf = (kind: DeviceKind) => devices.filter((d) => d.kind === kind && d.deviceId);
  /** The one in use, or the system's own before any is chosen. */
  function inUse(kind: DeviceKind) {
    const list = devicesOf(kind);
    if (list.some((d) => d.deviceId === active[kind])) return active[kind];
    return (list.find((d) => d.deviceId === 'default') ?? list[0])?.deviceId ?? '';
  }
  async function useDevice(kind: DeviceKind, id: string) {
    const r = room;
    if (!r) return;
    deviceError = '';
    let failed = '';
    try {
      // False: a track ended up on another device.
      if (!await r.switchActiveDevice(kind, id)) failed = 'it is in use or unavailable';
    } catch (e) {
      failed = (e as Error).message;
    }
    if (room !== r) return;
    // Kept only when it worked, for this call's room.
    if (failed) deviceError = `${DEVICE[kind].label} could not switch: ${failed}`;
    else {
      chooseDevice(kind, id);
      if (kind === 'audiooutput' && error === SPEAKER_FALLBACK) error = '';
    }
    readActive();
  }
  const DEVICE: Record<DeviceKind, { label: string; icon: IconName; none: string }> = {
    audioinput: { label: 'Microphone', icon: 'mic', none: 'Turn your microphone on to choose one.' },
    videoinput: { label: 'Camera', icon: 'video', none: 'Turn your camera on to choose one.' },
    audiooutput: { label: 'Speaker', icon: 'volume', none: 'Your speakers show once your microphone is allowed.' },
  };
  // How loud the microphone is, while Settings are open. Its audio context
  // starts in the click that opens Settings: Safari starts one only in a
  // click.
  let meterAudio: AudioContext | undefined;
  function wakeMeter() {
    try {
      meterAudio ??= new AudioContext({ latencyHint: 'interactive' });
      void meterAudio.resume().catch(() => {});
    } catch {
      // No Web Audio: no meter.
    }
  }
  $effect(() => {
    if (panel === 'settings') return;
    void meterAudio?.close().catch(() => {});
    meterAudio = undefined;
  });
  $effect(() => {
    void active.audioinput;
    const track = panel === 'settings' && micOn ? room?.localParticipant.getTrackPublication(Track.Source.Microphone)?.audioTrack : undefined;
    const context = meterAudio;
    if (!track || !context) return;
    // The call's own track, not a copy: a copy would hold the old
    // microphone open while it switches (Safari can't open both).
    const source = context.createMediaStreamSource(new MediaStream([track.mediaStreamTrack]));
    const analyser = context.createAnalyser();
    analyser.fftSize = 1024;
    source.connect(analyser);
    const samples = new Float32Array(analyser.fftSize);
    const timer = setInterval(() => {
      analyser.getFloatTimeDomainData(samples);
      const power = samples.reduce((sum, s) => sum + s * s, 0) / samples.length;
      const db = 10 * Math.log10(Math.max(power, 1e-12));
      micLevel = Math.min(1, Math.max(0, (db + 60) / 60));
    }, 80);
    return () => { clearInterval(timer); source.disconnect(); micLevel = 0; };
  });
  $effect(() => {
    if (panel !== 'settings') return;
    void listDevices();
    navigator.mediaDevices?.addEventListener('devicechange', listDevices);
    return () => navigator.mediaDevices?.removeEventListener('devicechange', listDevices);
  });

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
    // One at a time: the button stays, but says it's busy until the answer goes.
    if (!call || poked[person.id]) return;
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

  // Both ask the browser and wait: what they say afterwards is for the call
  // they were pressed in, not one left or switched to meanwhile.
  async function share(preset: ScreenSharePreset) {
    closeShareMenu();
    const call = room;
    if (!call) return;
    try {
      if (sharing) await call.localParticipant.setScreenShareEnabled(false);
      if (room !== call) return;
      const [capture, publish] = screenShareOptions(preset);
      await call.localParticipant.setScreenShareEnabled(true, capture, publish);
      if (room !== call) return;
      sharing = preset;
    } catch (e) {
      if (room === call) error = `screen share: ${(e as Error).message}`;
    }
    if (room === call) refresh();
  }

  async function stopShare() {
    closeShareMenu();
    const call = room;
    if (!call) return;
    await call.localParticipant.setScreenShareEnabled(false);
    if (room !== call) return;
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


  // Room under your tile for the invitation while you're alone.
  const ALONE_FOOTER = 132;
  const layout = $derived(arrange(tiles, lastSpeaker, stageW, stageH, ALONE_FOOTER, pinned));
  const aloneBox = $derived(layout.mode === 'alone' && layout.invite ? layout.boxes.values().next().value : undefined);
  const inCall = $derived(tiles.filter((t) => !t.isScreen));
  const screensNow = $derived(tiles.filter((t) => t.isScreen));

  /** Show a tile big, or (pressed on the one shown) go back to choosing by
   *  itself. Focus stays on the button, which moves with its tile (or, gone
   *  past "+N", goes where the layout effect below sends it). */
  function pin(tile: (typeof tiles)[number]) {
    const key = pinKey(tile);
    pinned = pinned === key ? '' : key;
  }

  /** The share menu opens over the toolbar: a sheet over the stage closes first. */
  async function toggleShareMenu() {
    if (shareMenu) return closeShareMenu();
    if (sheetOpen) {
      panel = '';
      await tick();
    }
    // As tall as the room above the button allows; the rest scrolls.
    if (shareBtn) popupMax = Math.max(80, shareBtn.getBoundingClientRect().top - 22);
    shareMenu = true;
  }
  // Stays while it's open, so it can say the transcript stopped.
  const hasTranscript = $derived(!!transcribedBy || lines.length > 0 || panel === 'transcript');

  // The call's time, ticking only while there is a call.
  $effect(() => {
    if (status !== 'connected') return;
    const timer = setInterval(() => (now = Date.now()), 1000);
    return () => clearInterval(timer);
  });
  const elapsed = $derived.by(() => {
    const s = Math.max(0, Math.floor((now - joinedAt) / 1000));
    const h = Math.floor(s / 3600);
    const mm = String(Math.floor(s / 60) % 60).padStart(h ? 2 : 1, '0');
    return `${h ? `${h}:` : ''}${mm}:${String(s % 60).padStart(2, '0')}`;
  });

  function togglePanel(which: Panel, from?: EventTarget | null) {
    if (panel === which) closePanel();
    else openPanel(which, from);
  }
  /** Closed from inside it (×, Escape), the focus goes back to what opened it. */
  function closePanel() {
    // The phone sheet gives the focus back itself (its effect below).
    const inside = !sheetOpen && !!panelEl?.contains(document.activeElement);
    const opener = panelOpener;
    panelOpener = null;
    panel = '';
    if (inside) void tick().then(() => (opener?.isConnected ? opener : peopleBtn)?.focus());
  }
  // What opened the panel: the button clicked (Safari doesn't focus buttons
  // on a click), taken before the stage turns inert under the sheet.
  let panelOpener: HTMLElement | null = null;
  function openPanel(which: Panel, from?: EventTarget | null) {
    if (!panel) panelOpener = from instanceof HTMLElement ? from : null;
    panel = which;
    // Who can be poked may have changed since it was last asked.
    if (which === 'people') void loadPeople();
    if (which === 'settings') wakeMeter();
  }

  async function invite() {
    const call = room;
    // Copied for the call it was pressed in, not one switched to meanwhile.
    if (!(await copy(roomLink(roomName))) || room !== call) return;
    copied = true;
    clearTimeout(copiedTimer);
    copiedTimer = setTimeout(() => (copied = false), 2000);
  }

  function keydown(e: KeyboardEvent) {
    if (e.key !== 'Escape' || document.fullscreenElement) return;
    if (shareMenu) closeShareMenu();
    else if (panel) closePanel();
  }
  // A click anywhere else closes the share menu.
  function closeMenus(e: MouseEvent) {
    if (shareMenu && !(e.target as Element).closest?.('.share')) shareMenu = false;
  }
  function closeShareMenu() {
    if (!shareMenu) return;
    shareMenu = false;
    shareBtn?.focus();
  }
  /** The share menu's keys: arrows move, Escape and Tab close it. */
  function menuKeys(e: KeyboardEvent) {
    const items = [...(e.currentTarget as HTMLElement).querySelectorAll<HTMLButtonElement>('button')];
    const at = items.indexOf(document.activeElement as HTMLButtonElement);
    const to = e.key === 'ArrowDown' ? (at + 1) % items.length
      : e.key === 'ArrowUp' ? (at <= 0 ? items.length - 1 : at - 1)
      : e.key === 'Home' ? 0 : e.key === 'End' ? items.length - 1 : -1;
    if (to >= 0) {
      e.preventDefault();
      items[to].focus();
    } else if (e.key === 'Escape') {
      e.stopPropagation();
      closeShareMenu();
    } else if (e.key === 'Tab') {
      // The menu goes before the browser would move on from inside it.
      e.preventDefault();
      closeShareMenu();
    }
  }
  const focusFirst = (node: HTMLElement) => { node.querySelector('button')?.focus(); };

  $effect(() => {
    const changed = () => {
      fullscreenTile = (document.fullscreenElement as HTMLElement | null)?.dataset.id ?? '';
    };
    document.addEventListener('fullscreenchange', changed);
    return () => document.removeEventListener('fullscreenchange', changed);
  });

  $effect(() => {
    const query = matchMedia('(max-width: 720px)');
    narrow = query.matches;
    const changed = () => (narrow = query.matches);
    query.addEventListener('change', changed);
    return () => query.removeEventListener('change', changed);
  });
  // The sheet takes the focus while it's open and gives it back after.
  const sheetOpen = $derived(narrow && !!panel);
  $effect(() => {
    if (!sheetOpen || !panelEl) return;
    const opener = panelOpener;
    panelEl.querySelector<HTMLElement>('.tab[aria-pressed=true]')?.focus();
    // The opener may be gone by then (the Live pill when the transcript stops).
    return () => (opener?.isConnected ? opener : peopleBtn)?.focus();
  });

  // A tile's button loses the focus when the tile is replaced (a camera
  // turning on or off) or hidden (moved past "+N"). It goes back to the same
  // person's button, or else to "+N" or People.
  let focusedPin: string | null = null;
  $effect.pre(() => {
    void layout;
    const at = document.activeElement;
    focusedPin = at?.matches('.stage .pick') ? at.closest('[data-pin]')?.getAttribute('data-pin') ?? null : null;
  });
  $effect(() => {
    void layout;
    const key = focusedPin;
    focusedPin = null;
    if (!key || (document.activeElement && document.activeElement !== document.body && !document.activeElement.closest('[hidden]'))) return;
    const own = document.querySelector<HTMLElement>(`.stage [data-pin="${CSS.escape(key)}"]:not([hidden]) .pick`);
    (own ?? document.querySelector<HTMLElement>('.stage .more') ?? peopleBtn)?.focus();
  });

  const px = (box: { x: number; y: number; w: number; h: number }) =>
    `transform:translate(${box.x}px,${box.y}px);width:${box.w}px;height:${box.h}px`;
  const faceSize = (box: { w: number; h: number }) => Math.round(Math.max(32, Math.min(112, Math.min(box.w, box.h) * 0.34)));
</script>

<svelte:window onkeydown={keydown} onclick={closeMenus} />

{#snippet chooser(kind: DeviceKind)}
  {@const list = devicesOf(kind)}
  {@const what = DEVICE[kind]}
  <label class="field">
    <span class="what"><Icon name={what.icon} size={15} />{what.label}</span>
    {#if list.length}
      <select value={inUse(kind)} onchange={(e) => useDevice(kind, e.currentTarget.value)}>
        {#each list as d, i (d.deviceId)}<option value={d.deviceId}>{d.label || `${what.label} ${i + 1}`}</option>{/each}
      </select>
    {:else}
      <span class="hint">{what.none}</span>
    {/if}
  </label>
{/snippet}

<main class:call={status === 'connected'}>
  {#if switching}
    <p class="switching" role="status">Joining “{switching}”…</p>
  {:else if status !== 'connected'}
    <Lobby callError={error} {left} joining={status === 'joining'} onjoin={async (id, displayName, options, title) => { roomName = id; roomTitle = title; name = displayName; await join(options); }} />
  {:else}
    <header class="titlebar">
      <div class="title" title={roomTitle}>
        <b>{roomTitle}</b>
        <span class="time">{elapsed}</span>
      </div>
      <div class="pills">
        {#if recordedBy}
          <span class="pill rec" title="{recordedBy.name} is recording this call{recordedBy.screen ? ' and their screen' : ''}">
            <i></i><span class="long"><span class="who">{firstName(recordedBy.name)}</span> is recording{recordedBy.screen ? ' with screen' : ''}</span><span class="short">REC</span>
          </span>
        {/if}
        {#if transcribedBy}
          <button class="pill" onclick={(e) => togglePanel('transcript', e.currentTarget)} title="{transcribedBy.name}'s Mac is transcribing this call">
            <Icon name="captions" size={13} /><span class="long">Transcribing</span><span class="short">Live</span>
          </button>
        {/if}
        {#if sharing}
          <span class="pill acc"><Icon name="share" size={13} /><span class="long">You're sharing</span><span class="short">Sharing</span></span>
        {/if}
      </div>
      <button class="ghost invite" onclick={invite} title="Copy the call's link"
        aria-label={copied ? 'Link copied' : "Invite: copy the call's link"}>
        <Icon name={copied ? 'check' : 'user-plus'} size={15} /><span>{copied ? 'Link copied' : 'Invite'}</span>
      </button>
    </header>

    {#if error}
      <div class="note bad" role="alert">
        <span>{error}</span>
        <button class="icon-btn" aria-label="Dismiss" onclick={() => (error = '')}><Icon name="x" size={15} /></button>
      </div>
    {/if}

    <div class="body">
      <section class="stage" bind:clientWidth={stageW} bind:clientHeight={stageH} aria-label="Call" inert={sheetOpen}>
        {#each tiles as tile (tile.id)}
          {@const box = layout.boxes.get(tile.id)}
          <div
            class="tile"
            class:screen={tile.isScreen}
            class:speaking={tile.speaking && !tile.away && !tile.isScreen}
            class:away={tile.away}
            class:small={!!box && box.w < 200}
            hidden={!box && fullscreenTile !== tile.id}
            style={box ? px(box) : undefined}
            role="figure"
            aria-label={tile.isScreen ? `${tile.name}'s screen` : tile.name}
            data-pin={pinKey(tile)}
            data-id={tile.id}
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
            {:else if box}
              <div class="avatar" style:--h={hue(tile.name.trim())}><Face name={tile.name} size={faceSize(box)} /></div>
            {/if}
            <span class="label">
              {#if tile.isScreen}<Icon name="share" size={12} />
              {:else if tile.away}<Icon name="moon" size={12} />
              {:else if tile.muted}<span class="off" role="img" aria-label="muted"><Icon name="mic-off" size={12} /></span>{/if}
              <span class="who">{tile.isLocal ? (tile.isScreen ? 'Your screen' : 'You') : tile.isScreen ? `${firstName(tile.name)}'s screen` : tile.name}</span>
              {#if tile.away}<span class="dim">away</span>{/if}
            </span>
            {#if layout.mode === 'focus' && box}
              {@const what = tile.isScreen ? `${tile.name}'s screen` : tile.name}
              {@const big = layout.main === tile.id}
              {@const held = pinned === pinKey(tile)}
              <!-- One button that changes with its tile, so the focus stays on it
                   when the tile goes big or small, pinned or by itself. -->
              <button class="pick" class:corner={big} class:icon-btn={big} class:held
                title={big ? 'Keep it big' : undefined}
                aria-label={big ? `Keep ${what} big` : `Show ${what} big`}
                aria-pressed={big ? held : undefined}
                onclick={() => (big && !held ? (pinned = pinKey(tile)) : pin(tile))}>{#if big}<Icon name={held ? 'x' : 'pin'} size={15} />{/if}</button>
            {/if}
            {#if tile.isScreen && !tile.isLocal}
              <button class="expand icon-btn" title="Fullscreen" aria-label="Fullscreen"
                onclick={(e) => fullscreen(e.currentTarget.parentElement!)}><Icon name="expand" size={15} /></button>
            {/if}
          </div>
        {/each}
        {#if layout.more}
          <button class="tile more" style={px(layout.more)} onclick={(e) => openPanel('people', e.currentTarget)}
            aria-label="{layout.more.n} more: show everyone">+{layout.more.n}</button>
        {/if}
        {#if aloneBox}
          <div class="alone" style:top="{aloneBox.y + aloneBox.h + 20}px">
            <b>Waiting for others</b>
            <span>Send them the link to this call.</span>
            <button class="primary" onclick={invite}>
              <Icon name={copied ? 'check' : 'copy'} size={15} />{copied ? 'Link copied' : 'Copy link'}
            </button>
          </div>
        {/if}
      </section>

      <!-- Outside the stage, which is inert under a sheet: a poke can always be answered. -->
      {#if poke}
        <div class="poke" role="alert">
          <Face name={poke.from} size={32} />
          <span><b>{firstName(poke.from)}</b> wants you in “{poke.roomName}”</span>
          <div class="row">
            <button class="ghost" onclick={() => showPoke(null)}>Not now</button>
            <button class="primary" onclick={joinPoked}>Leave and join</button>
          </div>
        </div>
      {/if}

      {#if panel}
        <button class="scrim" aria-label="Close" tabindex="-1" onclick={closePanel}></button>
        <aside class="panel" bind:this={panelEl} role={narrow ? 'dialog' : 'complementary'}
          aria-label={panel === 'people' ? 'People' : panel === 'settings' ? 'Settings' : 'Transcript'}>
          <div class="tabs">
            <button class="tab" aria-pressed={panel === 'people'} onclick={() => openPanel('people')}>
              People <span class="n">{inCall.length}</span>
            </button>
            {#if hasTranscript}
              <button class="tab" aria-pressed={panel === 'transcript'} onclick={() => openPanel('transcript')}>Transcript</button>
            {/if}
            <button class="tab" aria-pressed={panel === 'settings'} onclick={() => openPanel('settings')}>Settings</button>
            <span class="sp"></span>
            <button class="icon-btn" aria-label="Close" onclick={closePanel}><Icon name="x" size={16} /></button>
          </div>
          {#if panel === 'people'}
            <div class="scroll">
              {#each inCall as person (person.id)}
                <div class="person" class:away={person.away}>
                  <Face name={person.name} size={28} />
                  <span class="name">{person.name}{person.isLocal ? ' (you)' : ''}{person.away ? ' · away' : ''}</span>
                  <span class="mic" class:off={person.muted} role="img" aria-label={person.muted ? 'Muted' : 'Microphone on'}><Icon name={person.muted ? 'mic-off' : 'mic'} size={15} /></span>
                </div>
              {/each}
              {#each screensNow as screen (screen.id)}
                <div class="person">
                  <span class="glyph"><Icon name="share" size={16} /></span>
                  <span class="name">{screen.isLocal ? 'Your screen' : `${screen.name}'s screen`}</span>
                  {#if layout.main === screen.id && pinned !== pinKey(screen)}<span class="status">On the stage</span>{/if}
                  <!-- One toggle for the pin, so the focus stays in the row. -->
                  <button class="small-btn" aria-pressed={pinned === pinKey(screen)}
                    aria-label="Pin {screen.isLocal ? 'your screen' : `${screen.name}'s screen`} big"
                    onclick={() => {
                      const pinning = pinned !== pinKey(screen);
                      pin(screen);
                      if (pinning && sheetOpen) closePanel();
                    }}>{pinned === pinKey(screen) ? 'Pinned' : 'Pin'}</button>
                </div>
              {/each}
              {#if absent.length > 0}
                <h4>Not in the call</h4>
                <p class="hint">A poke reaches someone who is in another call.</p>
                {#each absent as person (person.id)}
                  <div class="person absent">
                    <Face name={person.name} size={28} />
                    <span class="name">{person.name}{person.away ? ' · away' : ''}</span>
                    <span class="status" aria-live="polite">{poked[person.id] ?? ''}</span>
                    <!-- Stays while the poke is on its way, so the focus does too. -->
                    <button class="small-btn" aria-disabled={!!poked[person.id]}
                      onclick={() => pokeSomeone(person)}>Poke</button>
                  </div>
                {/each}
              {/if}
            </div>
            <div class="panel-foot">
              <button class="copylink" onclick={invite} title="Copy">
                <span>{roomLink(roomName).replace(/^https?:\/\//, '')}</span>
                <Icon name={copied ? 'check' : 'copy'} size={14} />
              </button>
              <a href={`/?manage=${encodeURIComponent(roomName)}`} target="_blank" rel="noopener noreferrer">Room access</a>
            </div>
          {:else if panel === 'settings'}
            <div class="scroll settings">
              {@render chooser('audioinput')}
              <div class="meter" role="meter" aria-label="Microphone level" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(micLevel * 100)}>
                <i style:transform="scaleX({micLevel})"></i>
              </div>
              <p class="hint">{micOn ? 'Say something: the bar moves when it hears you.' : 'Your microphone is off.'}</p>
              {@render chooser('videoinput')}
              {#if canChooseSpeaker}{@render chooser('audiooutput')}{/if}
              {#if deviceError}<p class="hint bad" role="alert">{deviceError}</p>{/if}
              <p class="hint kept">This browser remembers what you choose for your next call.</p>
            </div>
          {:else}
            <div class="transcript-head">
              {#if transcribedBy}<i class="live"></i>{/if}
              <span>{transcribedBy ? `On ${firstName(transcribedBy.name)}'s Mac` : 'Stopped'}</span>
              {#if transcribedBy}
                <button class="small-btn" onclick={stopTranscript}>Stop for everyone</button>
              {/if}
            </div>
            <div class="scroll lines" bind:this={transcriptEl}>
              {#if lines.length === 0}
                <p class="hint empty">
                  {transcribedBy ? 'What anyone says shows up here.' : 'Nobody transcribes this call. Start it from the Cubie app for Mac.'}
                </p>
              {/if}
              {#each lines as line, i (line.key)}
                <div class="said" class:mine={line.mine}>
                  {#if i === 0 || lines[i - 1].speaker !== line.speaker}
                    <span class="when">{line.mine ? '' : `${firstName(line.name)} · `}{clock(line.atMs)}</span>
                  {/if}
                  <span class="bubble" class:draft={!line.done}>{line.text}</span>
                </div>
              {/each}
            </div>
          {/if}
        </aside>
      {/if}
    </div>

    <footer class="bar">
      <div class="group">
        <button class="tb" class:off={!micOn} onclick={toggleMic}
          aria-label={micOn ? 'Mute' : 'Unmute'} title={micOn ? 'Mute' : 'Unmute'}>
          <Icon name={micOn ? 'mic' : 'mic-off'} size={20} />
        </button>
        <button class="tb" class:off={!camOn} onclick={toggleCam}
          aria-label={camOn ? 'Turn camera off' : 'Turn camera on'} title={camOn ? 'Turn camera off' : 'Turn camera on'}>
          <Icon name={camOn ? 'video' : 'video-off'} size={20} />
        </button>
        {#if canShare}
          <div class="share">
            <button class="tb" class:acc={!!sharing} bind:this={shareBtn} onclick={toggleShareMenu}
              aria-label="Share screen" title={sharing ? 'Sharing your screen' : 'Share screen'} aria-haspopup="menu" aria-expanded={shareMenu}>
              <Icon name="share" size={20} />
            </button>
            {#if shareMenu}
              <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
              <div class="popup" role="menu" tabindex="-1" aria-label="Share your screen" style:max-height={popupMax ? `${popupMax}px` : null} use:focusFirst onkeydown={menuKeys}>
                <div class="popup-h">Share your screen for</div>
                {#each PRESETS as preset (preset.fps)}
                  <button role="menuitemradio" aria-checked={sharing?.fps === preset.fps} onclick={() => share(preset)}>
                    <span class="ck">{#if sharing?.fps === preset.fps}<Icon name="check" size={14} />{/if}</span>
                    <span>{preset.mode === 'text' ? 'Text and slides' : 'Video and motion'}</span>
                    <span class="sp"></span><span class="dim">{preset.fps} fps</span>
                  </button>
                {/each}
                {#if sharing}
                  <div class="popup-sep"></div>
                  <button role="menuitem" class="stop" onclick={stopShare}><span class="ck"></span>Stop sharing</button>
                {/if}
              </div>
            {/if}
          </div>
        {/if}
      </div>
      <div class="group">
        <button class="tb" class:sel={panel === 'people'} bind:this={peopleBtn} onclick={(e) => togglePanel('people', e.currentTarget)}
          aria-label="People" title="People" aria-pressed={panel === 'people'}>
          <Icon name="users" size={20} />
        </button>
        {#if hasTranscript}
          <button class="tb" class:sel={panel === 'transcript'} onclick={(e) => togglePanel('transcript', e.currentTarget)}
            aria-label="Transcript" title="Transcript" aria-pressed={panel === 'transcript'}>
            <Icon name="captions" size={20} />
          </button>
        {/if}
        <button class="tb" class:sel={panel === 'settings'} onclick={(e) => togglePanel('settings', e.currentTarget)}
          aria-label="Microphone and camera settings" title="Microphone and camera" aria-pressed={panel === 'settings'}>
          <Icon name="settings" size={20} />
        </button>
      </div>
      <button class="leave" onclick={leave} title="Leave the call" aria-label="Leave">
        <Icon name="phone-off" size={18} /><span>Leave</span>
      </button>
    </footer>
  {/if}
</main>

<style>
  /* The call is dark, as the Mac app's call window is (docs/UI.md). Nothing
     here blurs or animates over video: every frame would pay for it. */
  main { height: 100%; display: flex; flex-direction: column; }
  .call {
    --stage: #0e0f12; --raised: #1d1f25; --raised2: #2a2d35; --hover: rgb(255 255 255 / 7%);
    --line: rgb(255 255 255 / 8%); --text: #f2f3f5; --dim: #9ba1ac; --faint: #8a909c;
    /* Fills under white text are darker than the accent, for 4.5:1. */
    --accent: #4f8cff; --accent-fill: #2a66e0; --live: #3fd07a; --danger: #cc3339; --rec: #ff453a;
    color-scheme: dark; background: var(--stage); color: var(--text); font-size: 14px;
    padding: 0 0 env(safe-area-inset-bottom);
  }
  :where(.call) button { font: inherit; color: inherit; border: 0; background: none; padding: 0; cursor: pointer; }
  :where(.call) button:focus-visible, :where(.call) a:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  .switching { margin: auto; color: #9aa3b2; }

  /* Title bar */
  .titlebar { flex: none; display: flex; align-items: center; gap: 12px; height: 52px; padding: 0 12px 0 18px; }
  .title { flex: 0 1 auto; display: flex; align-items: baseline; gap: 10px; min-width: 0; }
  .title b { font-size: 15px; font-weight: 650; letter-spacing: -0.01em; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .time { color: var(--dim); font-size: 13px; font-variant-numeric: tabular-nums; }
  /* The pills never shrink: a long room name gives way first. */
  .pills { flex: none; display: flex; gap: 6px; }
  .pill .short { display: none; }
  .pill.rec .who { display: inline-block; max-width: 16ch; overflow: hidden; text-overflow: ellipsis; vertical-align: bottom; }
  .pill { display: inline-flex; align-items: center; gap: 6px; height: 24px; padding: 0 10px; border-radius: 999px; font-size: 12px; font-weight: 600; white-space: nowrap; background: var(--raised); color: var(--dim); }
  .pill.rec { color: var(--rec); background: color-mix(in srgb, var(--rec) 14%, transparent); }
  .pill.rec i { width: 7px; height: 7px; border-radius: 50%; background: currentColor; }
  .pill.acc { color: var(--accent); background: color-mix(in srgb, var(--accent) 15%, transparent); }
  .invite { flex: none; margin-left: auto; }
  .ghost { display: inline-flex; align-items: center; gap: 7px; height: 34px; padding: 0 14px; border-radius: 10px; background: var(--raised); font-weight: 600; font-size: 13px; white-space: nowrap; }
  .ghost:hover { background: var(--raised2); }
  .primary { display: inline-flex; align-items: center; justify-content: center; gap: 7px; height: 36px; padding: 0 16px; border-radius: 10px; background: var(--accent-fill); color: #fff; font-weight: 600; font-size: 13.5px; white-space: nowrap; }
  .primary:hover { filter: brightness(1.08); }
  .icon-btn { display: grid; place-items: center; width: 30px; height: 30px; border-radius: 8px; color: var(--dim); }
  .icon-btn:hover { background: var(--hover); color: var(--text); }
  /* Over a video, the dark backdrop stays on hover. */
  .tile .icon-btn:hover { background: rgb(10 11 14 / 85%); color: #fff; }
  /* In fullscreen the tile is just the video: no click-to-pin layer over it. */
  .tile:fullscreen .pick { display: none; }
  .note { flex: none; display: flex; align-items: center; gap: 8px; margin: 0 12px 8px; padding: 6px 6px 6px 14px; border-radius: 10px; font-size: 13px; }
  .note span { flex: 1; min-width: 0; overflow-wrap: anywhere; }
  .note.bad { background: color-mix(in srgb, var(--danger) 16%, transparent); color: #ffb4ae; }

  /* Stage: tiles are placed by `arrange` and only ever moved. */
  .body { flex: 1; display: flex; min-height: 0; position: relative; }
  .stage { flex: 1; position: relative; min-width: 0; margin: 0 12px; overflow: hidden; }
  .tile { position: absolute; left: 0; top: 0; border-radius: 14px; overflow: hidden; background: var(--raised); contain: strict; }
  .tile[hidden] { display: none; }
  .tile::after { content: ''; position: absolute; inset: 0; border-radius: inherit; box-shadow: inset 0 0 0 3px var(--live); opacity: 0; transition: opacity 0.2s; pointer-events: none; }
  .tile.speaking::after { opacity: 1; }
  .tile.away { opacity: 0.45; }
  .tile.screen { background: #000; }
  .avatar { position: absolute; inset: 0; display: grid; place-items: center; background: radial-gradient(circle at 50% 45%, hsl(var(--h) 30% 30% / 0.6), transparent 70%); }
  video { width: 100%; height: 100%; object-fit: cover; display: block; }
  video.contain { object-fit: contain; }
  video.mirror { transform: scaleX(-1); }
  .label { position: absolute; left: 8px; bottom: 8px; max-width: calc(100% - 16px); display: flex; align-items: center; gap: 5px; height: 24px; padding: 0 9px; border-radius: 8px; background: rgb(10 11 14 / 70%); color: #fff; font-size: 12px; font-weight: 600; }
  .label .who { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .label .off { display: grid; color: #ff8a80; }
  .label .dim { color: var(--dim); font-weight: 500; }
  .small .label { left: 6px; bottom: 6px; height: 20px; padding: 0 7px; font-size: 11px; }
  .expand { position: absolute; top: 8px; right: 8px; background: rgb(10 11 14 / 70%); color: #fff; opacity: 0; transition: opacity 0.15s; }
  .tile:hover .expand, .expand:focus-visible { opacity: 1; }
  @media (hover: none) { .expand { opacity: 1; } }
  .tile:fullscreen { border-radius: 0; background: #000; }
  .tile:fullscreen video { object-fit: contain; }
  .pick { position: absolute; inset: 0; z-index: 1; border-radius: inherit; cursor: pointer; }
  .pick.corner { inset: 8px auto auto 8px; z-index: 2; background: rgb(10 11 14 / 70%); color: #fff; }
  /* Keeping the big tile big is offered on hover and focus only. */
  @media (hover: hover) {
    .pick.corner:not(.held) { opacity: 0; transition: opacity 0.15s; }
    .tile:hover .pick.corner, .pick.corner:focus-visible { opacity: 1; }
  }
  .pick:focus-visible { outline-offset: -3px; }
  .expand { z-index: 2; }
  .more { display: grid; place-items: center; font-size: 20px; font-weight: 650; color: var(--dim); background: var(--raised); }
  .more:hover { background: var(--raised2); color: var(--text); }
  .alone { position: absolute; left: 0; right: 0; display: flex; flex-direction: column; align-items: center; gap: 4px; text-align: center; }
  .alone b { font-size: 16px; font-weight: 650; }
  .alone span { color: var(--dim); font-size: 13.5px; margin-bottom: 10px; }
  .poke { position: absolute; top: 8px; left: 50%; transform: translateX(-50%); z-index: 7; width: max-content; max-width: calc(100% - 16px); display: flex; flex-wrap: wrap; align-items: center; justify-content: center; gap: 10px 12px; padding: 10px 10px 10px 12px; border-radius: 16px; background: var(--raised2); box-shadow: 0 12px 32px rgb(0 0 0 / 45%), inset 0 0 0 0.5px rgb(255 255 255 / 12%); }
  .poke > span { min-width: 0; overflow-wrap: anywhere; }
  .poke .row { display: flex; gap: 8px; }
  .poke .ghost { background: rgb(255 255 255 / 8%); }

  /* Side panel */
  .panel { flex: none; width: 320px; display: flex; flex-direction: column; min-height: 0; margin: 0 12px 0 0; border-radius: 14px; background: var(--raised); }
  .scrim { display: none; }
  .tabs { flex: none; display: flex; align-items: center; gap: 4px; height: 48px; padding: 0 8px 0 10px; border-bottom: 1px solid var(--line); }
  .tabs .tab { height: 32px; padding: 0 10px; border-radius: 8px; color: var(--dim); font-weight: 600; font-size: 13px; }
  .tabs .tab:hover { color: var(--text); }
  .tabs .tab[aria-pressed='true'] { background: var(--hover); color: var(--text); }
  .n { color: var(--faint); font-weight: 500; margin-left: 2px; }
  .sp { flex: 1; }
  .scroll { flex: 1; min-height: 0; overflow-y: auto; padding: 8px 14px 12px; }
  .person { display: flex; align-items: center; gap: 10px; min-height: 44px; }
  .person.away { opacity: 0.5; }
  .person .name { flex: 1; min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .person .mic { display: grid; color: var(--faint); }
  .person .mic.off { color: #ff8a80; }
  .glyph { width: 28px; display: grid; place-items: center; color: var(--dim); }
  .person .status { max-width: 50%; font-size: 12px; color: var(--dim); text-align: right; }
  /* A poke's answer goes on a line of its own, under the name; empty, the
     live region stays rendered but out of the row. */
  .person.absent { flex-wrap: wrap; row-gap: 2px; }
  .person.absent .status { order: 3; flex-basis: 100%; max-width: none; padding-left: 38px; text-align: left; }
  .person.absent .status:empty { position: absolute; }
  h4 { margin: 18px 0 2px; font-size: 12px; font-weight: 600; color: var(--faint); letter-spacing: 0.02em; }
  .hint { margin: 0 0 4px; color: var(--faint); font-size: 12.5px; line-height: 1.4; }
  .small-btn { flex: none; height: 28px; padding: 0 12px; border-radius: 999px; background: var(--raised2); font-size: 12.5px; font-weight: 600; white-space: nowrap; }
  .small-btn[aria-pressed='true'] { background: none; color: var(--dim); }
  .small-btn[aria-disabled='true'] { opacity: 0.45; cursor: default; }
  .small-btn:hover { background: #363a44; }
  .panel-foot { flex: none; display: flex; flex-direction: column; gap: 8px; padding: 12px 14px 14px; border-top: 1px solid var(--line); font-size: 13px; }
  .copylink { display: flex; align-items: center; gap: 8px; height: 36px; padding: 0 12px; border-radius: 10px; background: var(--stage); color: var(--dim); text-align: left; }
  .copylink span { flex: 1; min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .copylink:hover { color: var(--text); }
  .panel-foot a { color: var(--accent); text-decoration: none; font-weight: 550; align-self: flex-start; }
  .panel-foot a:hover { text-decoration: underline; }
  .transcript-head { flex: none; display: flex; align-items: center; gap: 8px; padding: 10px 14px 4px; color: var(--dim); font-size: 12.5px; }
  .transcript-head span { flex: 1; min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
  .live { width: 7px; height: 7px; border-radius: 50%; background: var(--rec); flex: none; }
  .empty { text-align: center; margin-top: 24px; }
  .said { display: flex; flex-direction: column; align-items: flex-start; margin-top: 3px; }
  .said.mine { align-items: flex-end; }
  .when { font-size: 11px; color: var(--faint); margin: 10px 4px 3px; }
  .bubble { max-width: 86%; padding: 6px 11px; border-radius: 14px; background: var(--raised2); line-height: 19px; font-size: 13.5px; overflow-wrap: anywhere; }
  .mine .bubble { background: color-mix(in srgb, var(--accent) 30%, var(--raised)); }
  .bubble.draft { color: var(--dim); }
  .settings { display: flex; flex-direction: column; gap: 6px; padding-top: 14px; }
  .field { display: flex; flex-direction: column; gap: 8px; margin-top: 10px; }
  .field:first-child { margin-top: 0; }
  .what { display: flex; align-items: center; gap: 7px; font-size: 12.5px; font-weight: 600; color: var(--dim); }
  .field select { width: 100%; height: 38px; padding: 0 10px; border: 0; border-radius: 10px; background: var(--stage); color: var(--text); font: inherit; font-size: 13.5px; }
  .field select:focus-visible { outline: 2px solid var(--accent); outline-offset: 1px; }
  .meter { height: 6px; margin-top: 4px; border-radius: 3px; background: var(--stage); overflow: hidden; }
  .meter i { display: block; height: 100%; background: var(--live); transform-origin: left; transform: scaleX(0); transition: transform 80ms linear; }
  .hint.bad { color: #ffb4ae; }
  .hint.kept { margin-top: 14px; }

  /* Toolbar */
  .bar { flex: none; display: flex; align-items: center; justify-content: center; gap: 10px; padding: 12px; }
  .group { display: flex; gap: 6px; padding: 5px; border-radius: 999px; background: var(--raised); }
  .tb { position: relative; width: 44px; height: 44px; border-radius: 50%; display: grid; place-items: center; background: var(--raised2); }
  .tb:hover { background: #363a44; }
  .tb.off { background: var(--text); color: #c22a2f; }
  .tb.off:hover { background: #fff; }
  .tb.acc { background: var(--accent-fill); color: #fff; }
  .tb.sel { background: var(--text); color: var(--stage); }
  .leave { display: inline-flex; align-items: center; gap: 8px; height: 54px; padding: 0 22px 0 18px; border-radius: 999px; background: var(--danger); color: #fff; font-weight: 650; }
  .leave:hover { filter: brightness(1.1); }
  .share { position: relative; }
  .popup { position: absolute; bottom: calc(100% + 14px); overflow-y: auto; overscroll-behavior: contain; left: 50%; transform: translateX(-50%); z-index: 4; width: 250px; padding: 6px; border-radius: 14px; background: var(--raised2); box-shadow: 0 16px 40px rgb(0 0 0 / 50%), inset 0 0 0 0.5px rgb(255 255 255 / 12%); font-size: 13px; }
  .popup-h { padding: 6px 8px 4px; font-size: 11.5px; font-weight: 600; color: var(--dim); }
  .popup button { display: flex; align-items: center; gap: 8px; width: 100%; height: 34px; padding: 0 10px 0 6px; border-radius: 8px; text-align: left; }
  .popup button:hover { background: var(--accent-fill); color: #fff; }
  .popup button:hover .dim { color: rgb(255 255 255 / 80%); }
  .popup .ck { width: 16px; display: grid; place-items: center; }
  .popup .dim { color: var(--dim); font-variant-numeric: tabular-nums; }
  .popup-sep { height: 1px; margin: 5px 4px; background: var(--line); }
  .popup .stop { color: #ff8a80; }

  /* Narrower, the pills say it in a word, so the room name keeps some room. */
  @media (max-width: 1000px) {
    .pill .long { display: none; }
    .pill .short { display: inline; }
  }
  @media (max-width: 720px) {
    .titlebar { height: 48px; padding: 0 8px 0 14px; gap: 8px; }
    .invite span, .pill.acc { display: none; }
    .invite { width: 36px; padding: 0; justify-content: center; }
    .stage { margin: 0 8px; }
    .bar { gap: 8px; padding: 10px 8px; }
    .group { gap: 4px; padding: 4px; }
    .tb { width: 46px; height: 46px; }
    .leave { width: 54px; padding: 0; justify-content: center; }
    .leave span { display: none; }
    /* The panel is a sheet over the call. */
    .scrim { display: block; position: absolute; inset: 0; z-index: 5; background: rgb(0 0 0 / 50%); cursor: default; }
    .panel { position: absolute; left: 0; right: 0; bottom: 0; z-index: 6; width: auto; height: min(70%, 520px); margin: 0; border-radius: 18px 18px 0 0; box-shadow: 0 -12px 40px rgb(0 0 0 / 40%); }
    .tabs { height: 52px; }
  }
  @media (prefers-reduced-motion: reduce) { .tile::after, .expand, .pick.corner, .meter i { transition: none; } }
</style>
