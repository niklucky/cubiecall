import { mount } from 'svelte';
import App from './App.svelte';
import './app.css';
import { keep, kept } from './site';

// Existing browser sessions on the old origin and local development installs.
const previousName = kept('quipcall.name');
if (previousName !== null) {
  if (kept('cubie.name') === null) keep('cubie.name', previousName);
  try { localStorage.removeItem('quipcall.name'); } catch { /* Nothing was kept. */ }
}

export default mount(App, { target: document.getElementById('app')! });
