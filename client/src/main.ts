import { mount } from 'svelte';

import './assets/web.css';
import App from './App.svelte';
import { startPerfProbe } from './perf';
import { platform } from './platform';
import { report } from './report';
import { guardBackspaceNavigation } from './shell/backspace';

const target = document.getElementById('app');
if (!target) {
  throw new Error('index.html has no #app to mount into');
}

// The frame probe, before the mount so the boot's own frames are measured
// too. **Every build starts one**: the Tauri platform writes its records
// through `client_perf`, and the web platform sends the same batches over
// its socket once the connection is taken (`perf.ts` holds the run's opening
// line until then).
startPerfProbe();

// **The page's history belongs to the router**, so the webview's own
// Backspace-navigation is cancelled before any surface mounts. The disposer is
// deliberately unused: the page lives as long as the app.
guardBackspaceNavigation();

// **A webview reload or crash-and-reload starts the shell's key monitor from
// no claim**: before any page canvas mounts, the page tells the shell the
// keyboard is not in a page canvas, so a monitor left claiming the menu's
// chords is reset.
void platform()
  .setBrowserKeyboard(false)
  .catch((why: unknown) => {
    report('the shell was not told whether the page holds the keyboard', why);
  });

mount(App, { target });
