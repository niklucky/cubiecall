import assert from 'node:assert/strict';
import { test } from 'node:test';
import { notHere, pokeIn } from '../src/poke.ts';

const bytes = (value: unknown) => new TextEncoder().encode(typeof value === 'string' ? value : JSON.stringify(value));

test('a poke and its end are read; anything else is dropped', () => {
  assert.deepEqual(pokeIn(bytes({ type: 'poke', room: 'family', room_name: 'Family', from: 'Anna' })), {
    type: 'poke',
    poke: { room: 'family', roomName: 'Family', from: 'Anna' },
  });
  assert.deepEqual(pokeIn(bytes({ type: 'over', room: 'family' })), { type: 'over', room: 'family' });
  assert.equal(pokeIn(bytes('poke')), null);
  assert.equal(pokeIn(bytes({ type: 'later', room: 'family' })), null);
  assert.equal(pokeIn(bytes({ type: 'poke', room: 'family', from: 'Anna' })), null);
  // A room is only ever an id: it goes into the address joined next.
  assert.equal(pokeIn(bytes({ type: 'poke', room: 'a/../b?x', room_name: 'X', from: 'Anna' })), null);
  assert.equal(pokeIn(bytes({ type: 'over', room: 7 })), null);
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
