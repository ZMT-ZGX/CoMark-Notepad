import { $ } from './core.js';

const THEME_COLOR_LIGHT = '#f8f9fa';
const THEME_COLOR_DARK = '#131314';
const VALID_MODES = ['auto', 'dark', 'light'];

function readStoredTheme() {
  try {
    const raw = localStorage.getItem('notepad-theme');
    return VALID_MODES.includes(raw) ? raw : 'auto';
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

function resolveTheme(mode) {
  return mode === 'auto'
    ? (window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light')
    : mode;
}

function applyTheme() {
  const resolved = resolveTheme(themeMode);
  document.documentElement.dataset.theme = resolved;
  syncThemeColor(resolved);
}

function toggleTheme() {
  const before = resolveTheme(themeMode);
  let nextIdx = (VALID_MODES.indexOf(themeMode) + 1) % VALID_MODES.length;
  if (resolveTheme(VALID_MODES[nextIdx]) === before) {
    nextIdx = (nextIdx + 1) % VALID_MODES.length;
  }
  themeMode = VALID_MODES[nextIdx];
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
