import type { VideoTrack } from 'livekit-client';

/** Keep playback attached across speaker and other call-state updates. */
export function videoTrack(element: HTMLVideoElement, initial: VideoTrack) {
  let track = initial;
  track.attach(element);
  return {
    update(next: VideoTrack) {
      if (next === track) return;
      track.detach(element);
      track = next;
      track.attach(element);
    },
    destroy() {
      track.detach(element);
      element.srcObject = null;
    },
  };
}
