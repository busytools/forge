import { mount } from 'svelte';

import './assets/web.css';
import App from './App.svelte';
import { startPerfProbe } from './perf';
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

mount(App, { target });
