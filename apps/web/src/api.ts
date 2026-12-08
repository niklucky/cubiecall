export type Principal = { id: string; kind: 'user' | 'guest'; name: string; email: string | null; admin: boolean };
export type CallRoom = { icon?: string | null; id: string; name: string; kind: 'direct' | 'public' | 'private'; owner: string; guest: string | null; closed: boolean; expires: number | null };
export type Member = { id: string; name: string; kind: string; revoked: boolean };
export type Invite = { hash: string; kind: string; email: string | null; expires: number };
/** An account that can join a room: who to poke into its call. */
export type Person = { id: string; name: string };
export type RoomDetail = { room: CallRoom; people?: Person[]; members?: Member[]; invites?: Invite[] };
export async function api<T>(path: string, body?: unknown, method?: string): Promise<T> {
  const response = await fetch(`/api${path}`, {
    method: method ?? (body === undefined ? 'GET' : 'POST'),
    credentials: 'same-origin',
    headers: { 'Content-Type': 'application/json', 'X-Cubie': '1' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!response.ok) {
    const value = await response.json().catch(() => ({}));
    throw new ApiError(value.error ?? `Request failed (${response.status})`, response.status);
  }
  return response.json();
}

/** An untouched icon is omitted so a name-only save preserves newer images. */
export async function updateRoomSettings(id: string, name: string, icon?: string | null): Promise<{ room: CallRoom; warning?: string }> {
  const result = await api<CallRoom | { ok: true }>(`/rooms/${id}`, { name, ...(icon === undefined ? {} : { icon }) }, 'PATCH');
  if ('id' in result) return { room: result };
  if (!result.ok) throw new Error('Could not save room settings. Try again.');
  const { room } = await api<RoomDetail>(`/rooms/${id}`);
  const warning = icon != null && !('icon' in room) ? 'The room name was saved. Update your Cubie server to change room icons.' : undefined;
  return warning ? { room, warning } : { room };
}

export type Entry = {
  state: 'ready' | 'invite' | 'signin' | 'used' | 'expired' | 'removed' | 'full' | 'private' | 'unavailable';
  /** `host`: whose room it is. `mine`: yours. */
  room?: Pick<CallRoom, 'id' | 'name' | 'kind' | 'icon'> & { host?: string | null; mine?: boolean };
  inviteKind?: 'guest' | 'member';
  inviteEmail?: string;
  emailJoin?: { email: string; name: string };
};
export class ApiError extends Error {
  status: number;
  constructor(message: string, status: number) { super(message); this.status = status; }
}
