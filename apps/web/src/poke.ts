// Pokes: someone in a call wants you there, and the server says so in the
// call you're in. Mirrors `PokeMessage` in crates/protocol.

/** The topic the server pokes on. A message on it counts only with the key
 *  the server gave this page as it joined (`poke_key`), which nobody else in
 *  the call has. No sender isn't proof: someone who just left shows as none. */
export const POKE_TOPIC = 'cubie.poke';
/** Set by an app on someone who stepped away into another call. */
export const AWAY_ATTRIBUTE = 'cubie.away';
/** How long a poke stays if nothing takes it back. */
export const POKE_LIFETIME_MS = 600_000;

/** `at`: when it was sent, by the server's clock (unix ms). */
export type Poke = { room: string; roomName: string; from: string; at: number };
/** `over` takes back the pokes into `room` up to `at`. */
export type PokeMessage = { type: 'poke'; poke: Poke } | { type: 'over'; room: string; at: number };

const ROOM_ID = /^[A-Za-z0-9._-]{1,64}$/;
const text = (v: unknown): v is string => typeof v === 'string' && v.length > 0 && v.length <= 200;

/** What the server said, if it's something this page knows and it carries
 *  `key`, yours. Without a key nothing is believed. */
export function pokeIn(payload: Uint8Array, key: string | undefined): PokeMessage | null {
  if (!key) return null;
  let value: unknown;
  try {
    value = JSON.parse(new TextDecoder().decode(payload));
  } catch {
    return null;
  }
  if (typeof value !== 'object' || value === null) return null;
  const m = value as Record<string, unknown>;
  if (m.key !== key || !text(m.room) || !ROOM_ID.test(m.room)) return null;
  const at = typeof m.at === 'number' && Number.isFinite(m.at) ? m.at : 0;
  if (m.type === 'over') return { type: 'over', room: m.room, at };
  if (m.type === 'poke' && text(m.room_name) && text(m.from)) {
    return { type: 'poke', poke: { room: m.room, roomName: m.room_name, from: m.from, at } };
  }
  return null;
}

/** The poke on show after `message`: a newer one replaces it, and `over`
 *  takes it back unless it was sent since. `here`: the room this page is
 *  in. `over`: per room, up to when its pokes were said to be over; kept
 *  here, since a poke from before that may still arrive, and isn't shown. */
export function pokeAfter(
  shown: Poke | null,
  message: PokeMessage,
  here: string,
  over: Map<string, number>,
): Poke | null {
  if (message.type === 'poke') {
    const { room, at } = message.poke;
    const late = at <= (over.get(room) ?? -1) || (shown !== null && at < shown.at);
    return room === here || late ? shown : message.poke;
  }
  over.set(message.room, Math.max(message.at, over.get(message.room) ?? 0));
  return shown && shown.room === message.room && shown.at <= message.at ? null : shown;
}

/** Whose connection an identity is: "<account>:<connection>". */
export const principalOf = (identity: string) => identity.split(':')[0];

/** The people who can join and aren't in the call, or stepped away from it. */
export function notHere<T extends { id: string }>(
  people: T[],
  inCall: { identity: string; away: boolean }[],
): (T & { away: boolean })[] {
  const here = (id: string, away: boolean) =>
    inCall.some((p) => principalOf(p.identity) === id && p.away === away);
  return people.filter((p) => !here(p.id, false)).map((p) => ({ ...p, away: here(p.id, true) }));
}

/** Two soft notes: someone wants you in another call. */
export function chime() {
  try {
    const audio = new AudioContext();
    const now = audio.currentTime;
    for (const [at, hz] of [[0, 880], [0.16, 1175]] as const) {
      const tone = audio.createOscillator();
      const gain = audio.createGain();
      tone.frequency.value = hz;
      gain.gain.setValueAtTime(0.0001, now + at);
      gain.gain.exponentialRampToValueAtTime(0.18, now + at + 0.02);
      gain.gain.exponentialRampToValueAtTime(0.0001, now + at + 0.4);
      tone.connect(gain).connect(audio.destination);
      tone.start(now + at);
      tone.stop(now + at + 0.42);
    }
    setTimeout(() => void audio.close(), 900);
  } catch {
    // No sound, then: the banner still says it.
  }
}
