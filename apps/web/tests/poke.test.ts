import assert from 'node:assert/strict';
import { test } from 'node:test';
import { notHere, pokeAfter, pokeIn } from '../src/poke.ts';

const bytes = (value: unknown) => new TextEncoder().encode(typeof value === 'string' ? value : JSON.stringify(value));

test('a poke and its end are read with your key; anything else is dropped', () => {
  const poke = { type: 'poke', room: 'family', room_name: 'Family', from: 'Anna', at: 7, key: 'mine' };
  assert.deepEqual(pokeIn(bytes(poke), 'mine'), {
    type: 'poke',
    poke: { room: 'family', roomName: 'Family', from: 'Anna', at: 7 },
  });
  const over = { type: 'over', room: 'family', at: 9, key: 'mine' };
  assert.deepEqual(pokeIn(bytes(over), 'mine'), { type: 'over', room: 'family', at: 9 });
  // Made up by someone in the call: they don't have your key. Nor does
  // anyone when the server gave none.
  for (const yours of ['theirs', '', undefined]) {
    assert.equal(pokeIn(bytes(poke), yours), null);
    assert.equal(pokeIn(bytes(over), yours), null);
  }
  assert.equal(pokeIn(bytes({ ...poke, key: undefined }), 'mine'), null);
  assert.equal(pokeIn(bytes('poke'), 'mine'), null);
  assert.equal(pokeIn(bytes({ ...poke, type: 'later' }), 'mine'), null);
  assert.equal(pokeIn(bytes({ ...poke, room_name: undefined }), 'mine'), null);
  // A room is only ever an id: it goes into the address joined next.
  assert.equal(pokeIn(bytes({ ...poke, room: 'a/../b?x' }), 'mine'), null);
  assert.equal(pokeIn(bytes({ ...over, room: 7 }), 'mine'), null);
});

test('"over" takes back the pokes before it, not one sent since', () => {
  const poke = { room: 'family', roomName: 'Family', from: 'Anna', at: 7 };
  const none = () => new Map<string, number>();
  assert.equal(pokeAfter(poke, { type: 'over', room: 'family', at: 7 }, 'standup', none()), null);
  assert.equal(pokeAfter(poke, { type: 'over', room: 'family', at: 6 }, 'standup', none()), poke);
  assert.equal(pokeAfter(poke, { type: 'over', room: 'other', at: 9 }, 'standup', none()), poke);
  assert.equal(pokeAfter(null, { type: 'over', room: 'family', at: 9 }, 'standup', none()), null);
  // A newer poke replaces the one on show; one into the room you're in is nothing.
  const next = { ...poke, room: 'design', at: 8 };
  assert.equal(pokeAfter(poke, { type: 'poke', poke: next }, 'standup', none()), next);
  assert.equal(pokeAfter(poke, { type: 'poke', poke: next }, 'design', none()), poke);
});

test('a poke that arrives late changes nothing', () => {
  const newer = { room: 'design', roomName: 'Design', from: 'Lena', at: 8 };
  const older = { room: 'family', roomName: 'Family', from: 'Anna', at: 7 };
  const over = new Map<string, number>();
  // Older than the one on show.
  assert.equal(pokeAfter(newer, { type: 'poke', poke: older }, 'standup', over), newer);
  // Its call was said to be over before it got here.
  assert.equal(pokeAfter(null, { type: 'over', room: 'family', at: 9 }, 'standup', over), null);
  assert.equal(pokeAfter(null, { type: 'poke', poke: older }, 'standup', over), null);
  // An older "over" arriving after doesn't move that back.
  assert.equal(pokeAfter(null, { type: 'over', room: 'family', at: 5 }, 'standup', over), null);
  assert.equal(pokeAfter(null, { type: 'poke', poke: older }, 'standup', over), null);
  // The call is on again: a poke sent since is shown.
  const again = { ...older, at: 10 };
  assert.equal(pokeAfter(null, { type: 'poke', poke: again }, 'standup', over), again);
});

test('who can be poked: not here, or stepped away', () => {
  const people = [{ id: 'anna', name: 'Anna' }, { id: 'max', name: 'Max' }, { id: 'lena', name: 'Lena' }];
  const inCall = [
    { identity: 'anna:1', away: false },
    { identity: 'max:1', away: true },
    // On a second device Anna is away: she's still here.
    { identity: 'anna:2', away: true },
  ];
  assert.deepEqual(notHere(people, inCall), [
    { id: 'max', name: 'Max', away: true },
    { id: 'lena', name: 'Lena', away: false },
  ]);
});
