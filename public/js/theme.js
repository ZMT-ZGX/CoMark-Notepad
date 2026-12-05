import { $ } from './core.js';

const THEME_COLOR_LIGHT = '#f8f9fa';
const THEME_COLOR_DARK = '#131314';

function readStoredTheme() {
  try {
    return localStorage.getItem('notepad-theme') || 'auto';
  } catch {
    return 'auto';
  }
}

function writeStoredTheme(mode) {
  try {
    if (mode === 'auto') localStorage.removeItem('notepad-theme');
    else localStorage.setItem('notepad-theme', mode);
  } catch {}
}

let themeMode = readStoredTheme();

function syncThemeColor(resolvedTheme) {
  const meta = document.querySelector('meta[name="theme-color"]');
  if (meta) {
    meta.setAttribute('content', resolvedTheme === 'dark' ? THEME_COLOR_DARK : THEME_COLOR_LIGHT);
  }
}

function applyTheme() {
  const resolved = themeMode === 'auto'
    ? (window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light')
    : themeMode;
  document.documentElement.dataset.theme = resolved;
  syncThemeColor(resolved);
}

function toggleTheme() {
  const order = ['auto', 'dark', 'light'];
  themeMode = order[(order.indexOf(themeMode) + 1) % 3];
  writeStoredTheme(themeMode);
  applyTheme();
}

export function initTheme() {
  applyTheme();
  $('#theme-toggle').addEventListener('click', toggleTheme);
  window.matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => {
    if (themeMode === 'auto') applyTheme();
  });
}
