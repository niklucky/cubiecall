import test from 'node:test';
import assert from 'node:assert/strict';
import type { VideoTrack } from 'livekit-client';
import { videoTrack } from '../src/video.ts';

function fixture() {
  const stream = {} as MediaStream;
  let attaches = 0, detaches = 0;
  const track = {
    attach(element: HTMLVideoElement) { ++attaches; element.srcObject = stream; },
    detach(element: HTMLVideoElement) { ++detaches; element.srcObject = null; },
  } as unknown as VideoTrack;
  return { track, stream, counts: () => ({ attaches, detaches }) };
}

test('call-state refreshes do not interrupt an unchanged video stream', () => {
  const { track, stream, counts } = fixture();
  const element = { srcObject: null } as HTMLVideoElement;
  const action = videoTrack(element, track);
  for (let i = 0; i < 100; ++i) action.update(track);
  assert.equal(element.srcObject, stream);
  assert.deepEqual(counts(), { attaches: 1, detaches: 0 });
  action.destroy();
  assert.equal(element.srcObject, null);
  assert.deepEqual(counts(), { attaches: 1, detaches: 1 });
});

test('a replaced track releases the old stream and cleanup releases the new one', () => {
  const first = fixture(), second = fixture();
  const element = { srcObject: null } as HTMLVideoElement;
  const action = videoTrack(element, first.track);
  action.update(second.track);
  assert.deepEqual(first.counts(), { attaches: 1, detaches: 1 });
  assert.deepEqual(second.counts(), { attaches: 1, detaches: 0 });
  assert.equal(element.srcObject, second.stream);
  action.destroy();
  assert.equal(element.srcObject, null);
  assert.deepEqual(second.counts(), { attaches: 1, detaches: 1 });
});
