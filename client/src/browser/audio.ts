/**
 * The page's sound, played by every client's page.
 *
 * The server relays the viewed page's audio as raw interleaved 16-bit
 * packets over the socket; this schedules them with Web Audio so a stream
 * plays without a gap per packet.
 */

let context: AudioContext | null = null;
let nextAt = 0;

/**
 * Play one packet of interleaved 16-bit samples, scheduled after whatever is
 * already playing.
 */
export function playSamples(samples: Int16Array, sampleRate: number, channels: number): void {
  if (typeof AudioContext === 'undefined') return;
  if (channels <= 0 || sampleRate <= 0) return;
  const frames = Math.floor(samples.length / channels);
  if (frames <= 0) return;
  try {
    context ??= new AudioContext();
    void context.resume();
    const buffer = new AudioBuffer({ numberOfChannels: channels, length: frames, sampleRate });
    for (let channel = 0; channel < channels; channel += 1) {
      const plane = buffer.getChannelData(channel);
      for (let frame = 0; frame < frames; frame += 1) {
        plane[frame] = (samples[frame * channels + channel] ?? 0) / 32767;
      }
    }
    const source = context.createBufferSource();
    source.buffer = buffer;
    source.connect(context.destination);
    const at = Math.max(context.currentTime, nextAt);
    source.start(at);
    nextAt = at + buffer.duration;
  } catch {
    // A refused context is a silent page, not a broken one.
  }
}
