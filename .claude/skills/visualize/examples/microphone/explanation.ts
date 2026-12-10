import type { ExplanationSpec, Story } from "../../kit/model/types.ts";
import { fact } from "../../kit/model/facts.ts";
import { formatFact } from "../../kit/model/units.ts";
import { simModel } from "./model.ts";

/**
 * How a microphone becomes text: the sound wave, the capsule and diaphragm,
 * the coil and magnet, the ADC, the energy frames, and the speech model.
 */

const story: Story = {
  title: "How a microphone becomes text",
  about:
    "A microphone turns air pressure into text: the capsule, the diaphragm, " +
    "the coil and magnet, the ADC, the frames and the model.",
  sceneId: "microphone",
  modes: ["3d"],
  variants: [
    { name: "word", label: "A single word", defaults: { seconds: 0.5 } },
    { name: "sentence", label: "A full sentence", defaults: { seconds: 2 } },
  ],
  controls: [
    {
      id: "seconds",
      label: "Length of sound",
      min: 0.1,
      max: 4,
      step: 0.1,
      unit: "s",
    },
  ],
  telemetry: [
    {
      id: "samples",
      label: "samples",
      format: (sim) => formatFact(fact(sim, "samples"), "unit"),
    },
    {
      id: "bytes",
      label: "bytes",
      format: (sim) => formatFact(fact(sim, "bytes"), "unit"),
    },
    {
      id: "frames",
      label: "frames",
      format: (sim) => formatFact(fact(sim, "frames"), "unit"),
    },
  ],
  steps: [
    {
      step: 1,
      tab: "Question",
      title: "The question",
      narration:
        "[A microphone turns sound into text|capsule]. The chain is short: air pressure " +
        "moves a diaphragm, the diaphragm moves a coil in a magnetic field, the coil makes a " +
        "voltage, an ADC samples that voltage, and a model turns the samples into text. This " +
        "page walks the chain one part at a time.",
      focus: ["capsule"],
      reveal: ["capsule"],
      camera: { preset: "hero" },
      callouts: [{ target: "capsule", label: "the microphone", place: "top" }],
    },
    {
      step: 2,
      tab: "Sound",
      title: "The sound wave",
      narration:
        "Sound is a pressure wave. [The wave pushes and pulls the air|capsule] in front of " +
        "the capsule, and the capsule's grille lets the pressure reach the diaphragm inside. " +
        "The capsule protects the parts and lets the air in.",
      focus: ["capsule"],
      reveal: ["capsule"],
      camera: { preset: "wave" },
      callouts: [{ target: "capsule", label: "the capsule grille", place: "top" }],
    },
    {
      step: 3,
      tab: "Diaphragm",
      title: "The diaphragm",
      narration:
        "The pressure pushes the thin diaphragm. [The diaphragm moves in and out|diaphragm] " +
        "with the wave, and its motion follows the shape of the sound. A light diaphragm " +
        "follows the air closely, so its movement is a copy of the pressure.",
      focus: ["diaphragm"],
      reveal: ["capsule", "diaphragm"],
      camera: { preset: "diaphragm" },
      callouts: [{ target: "diaphragm", label: "the diaphragm", place: "bottom" }],
    },
    {
      step: 4,
      tab: "Coil",
      title: "The coil and the magnet",
      narration:
        "The diaphragm is attached to a coil of wire. [The coil sits in the gap of a " +
        "magnet|coil], so every movement changes the magnetic field around the wire. A " +
        "changing field pushes electrons along the coil and makes a small voltage: the signal.",
      focus: ["coil", "magnet", "signal"],
      reveal: ["capsule", "diaphragm", "coil", "magnet", "signal"],
      camera: { preset: "coil" },
      callouts: [
        { target: "coil", label: "the voice coil", place: "top" },
        { target: "magnet", label: "the magnet", place: "bottom" },
      ],
    },
    {
      step: 5,
      tab: "ADC",
      title: "The ADC",
      narration:
        "An ADC measures the voltage at a fixed rate: {sampleRate}. Each sample is " +
        "{bitDepth:bare} bits. 16 kHz sampling captures sound up to 8 kHz, which is the " +
        "Nyquist limit. For {seconds} of sound, the ADC writes {sampleRate} × {seconds} = " +
        "{samples}. Each sample takes two bytes, so the capture is {bytes}.",
      focus: ["adc"],
      reveal: ["capsule", "diaphragm", "coil", "magnet", "signal", "adc"],
      camera: { preset: "adc" },
      callouts: [{ target: "adc", label: "the ADC", place: "top" }],
    },
    {
      step: 6,
      tab: "Frames",
      title: "The frames",
      narration:
        "The samples are grouped into short frames. At 20 milliseconds a frame, one second " +
        "is fifty frames. For {seconds} of sound, that is {frames}. Each frame measures the " +
        "energy of its slice, and the PCM stream behind the frames holds {samples}, or " +
        "{bytes}.",
      focus: ["frames"],
      reveal: ["capsule", "diaphragm", "coil", "magnet", "signal", "adc", "frames"],
      camera: { preset: "frames" },
      callouts: [{ target: "frames", label: "the PCM frames", place: "left" }],
    },
    {
      step: 7,
      tab: "Text",
      title: "The model and the text",
      narration:
        "The frames go to a speech model. [The model reads the shape of the sound|text] over " +
        "time and writes the words it hears. The microphone's job ends at the frame list; " +
        "the text is the model's answer. One capture of {seconds} is {samples}, or {bytes}.",
      focus: ["text", "frames"],
      reveal: [
        "capsule",
        "diaphragm",
        "coil",
        "magnet",
        "signal",
        "adc",
        "frames",
        "text",
      ],
      camera: { preset: "text" },
      callouts: [],
      tryOut: {
        prompt: "Can you push one capture past {target}?",
        check: (sim) => fact(sim, "frames").value > fact(sim, "target").value,
        success: "You reached {frames} in {seconds}.",
        reachable: [{ seconds: 4 }],
      },
    },
  ],
  claims: [
    {
      text: "16 kHz sampling captures sound up to 8 kHz",
      step: 5,
      test: (sim) =>
        fact(sim, "sampleRate").value === 16000 &&
        fact(sim, "nyquist").value === fact(sim, "sampleRate").value / 2,
    },
    {
      text: "each sample takes two bytes",
      step: 5,
      test: (sim) =>
        fact(sim, "bytesPerSample").value === 2 &&
        fact(sim, "bytes").value ===
          fact(sim, "samples").value * fact(sim, "bytesPerSample").value,
    },
    {
      text: "at 20 milliseconds a frame, one second is fifty frames",
      step: 6,
      test: (sim) =>
        fact(sim, "frameMs").value === 20 &&
        fact(sim, "framesPerSecond").value === 1000 / fact(sim, "frameMs").value &&
        fact(sim, "frames").value ===
          Math.round(fact(sim, "seconds").value * fact(sim, "framesPerSecond").value),
    },
  ],
  coverage: {
    source: "the PCM and Nyquist frequency references listed in sources",
    topics: [
      { topic: "the capsule and the sound wave", core: true, where: "step:2" },
      { topic: "the diaphragm", core: true, where: "step:3" },
      {
        topic: "electromagnetic induction in the coil and magnet",
        core: true,
        where: "step:4",
      },
      { topic: "sampling and the Nyquist limit", core: true, where: "step:5" },
      { topic: "PCM bytes", core: true, where: "step:5" },
      { topic: "energy frames", core: true, where: "step:6" },
      { topic: "the speech model and the text", core: true, where: "step:7" },
    ],
  },
  sources: [
    {
      id: "pcm",
      label: "Pulse-code modulation, Wikipedia",
      url: "https://en.wikipedia.org/wiki/Pulse-code_modulation",
      retrieved: "2026-12-10",
      quote:
        "Pulse-code modulation (PCM) is a method used to digitally represent analog signals.",
    },
    {
      id: "nyquist",
      label: "Nyquist frequency, Wikipedia",
      url: "https://en.wikipedia.org/wiki/Nyquist_frequency",
      retrieved: "2026-12-10",
      quote:
        "For a given sampling rate (samples per second), the Nyquist frequency (cycles per " +
        "second) is the frequency whose cycle-length (or period) is twice the interval " +
        "between samples, thus 0.5 cycles/sample.",
    },
  ],
  illustrative: [],
  allow: [
    {
      value: 50,
      unit: "frames",
      why: "the frames in one second at 20 milliseconds a frame, a rate the sentence spells out",
    },
  ],
};

const explanation: ExplanationSpec = { simModel, story };
export default explanation;
