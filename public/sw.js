'use strict';

/**
 * CoMark-Notepad — 零依赖极简 App Shell Service Worker
 *
 * 仅对同源静态页面与前端模块采用 Network-First + Cache Fallback；
 * 严格放行 /api/* 与所有非 GET 请求，绝不缓存受保护的正文或附件。
 */

const CACHE_NAME = 'comark-shell-v1';
const SHELL_ASSETS = [
  '/',
  '/manifest.json',
  '/icon.svg',
  '/style.css?v=29',
  '/app.js?v=25',
  '/vendor/diff_match_patch.js',
  '/vendor/hotkeys.min.js',
  '/vendor/alloy_finger.js',
  '/vendor/marked.min.js',
  '/vendor/purify.min.js?v=3.5.1',
];

self.addEventListener('install', (event) => {
  event.waitUntil(
    caches
      .open(CACHE_NAME)
      .then((cache) => cache.addAll(SHELL_ASSETS))
      .catch(() => {})
      .then(() => self.skipWaiting())
  );
});

self.addEventListener('activate', (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(keys.filter((k) => k !== CACHE_NAME).map((k) => caches.delete(k)))
      )
      .then(() => self.clients.claim())
  );
});

async function networkFirst(request, { fallbackRoot = false } = {}) {
  const cache = await caches.open(CACHE_NAME);
  try {
    const res = await fetch(request);
    if (res && res.ok && res.type === 'basic') {
      void cache.put(request, res.clone());
    }
    return res;
  } catch {
    const cached = await cache.match(request);
    if (cached) return cached;
    if (fallbackRoot) {
      const root = await cache.match('/');
      if (root) return root;
    }
    return new Response('Offline', { status: 503, statusText: 'Service Unavailable' });
  }
}

self.addEventListener('fetch', (event) => {
  const { request } = event;
  if (request.method !== 'GET') return;

  const url = new URL(request.url);
  if (url.origin !== self.location.origin) return;
  if (url.pathname.startsWith('/api/') || url.pathname === '/sw.js') return;

  if (request.mode === 'navigate') {
    event.respondWith(networkFirst(request, { fallbackRoot: true }));
    return;
  }
  event.respondWith(networkFirst(request));
});
