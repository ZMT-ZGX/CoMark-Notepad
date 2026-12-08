'use strict';

const express = require('express');
const { getLanIP } = require('../utils/file');

// Cache LAN IP and generated QR SVG at module scope.
const CACHED_LAN_IP = getLanIP();
let cachedQr: { url: string; svg: string } | null = null;

function createRouter(db: any, getServerPort: (() => number) | null) {
  const router = express.Router();

  // Liveness probe (before any auth, for the Docker healthcheck).
  // Deliberately never touches the database: Docker restarts the container
  // after `retries` consecutive failures, and a healthy process that is
  // momentarily blocked on a SQLite checkpoint must not be killed for it.
  router.get('/health', (req: any, res: any) => {
    res.json({
      status: 'ok',
      uptime: process.uptime(),
    });
  });

  // Readiness probe. Unlike liveness this hits SQLite, so it answers
  // "can this instance serve traffic right now". The deploy script gates on
  // it before cutting over. Counts use the metadata-only COUNT(*) helpers —
  // findAll() here would pull every pad body into memory on each probe.
  router.get('/health/ready', (req: any, res: any) => {
    try {
      // The boot-time verdict (db/sqlite.ts checkIntegrity). A damaged
      // database still opens and still answers some queries, so reachability
      // alone is not readiness.
      if (db.databaseIntegrity && !db.databaseIntegrity().ok) {
        return res.status(503).json({ status: 'error', error: 'database integrity check failed' });
      }
      res.json({
        status: 'ok',
        uptime: process.uptime(),
        pads: db.pads.count(),
        files: db.files.count(),
      });
    } catch {
      // Deliberately generic: this endpoint is unauthenticated, so the failure
      // reason must not leak database internals to callers.
      res.status(503).json({ status: 'error', error: 'database unavailable' });
    }
  });

  // QR code (lazy-load `qrcode` on demand and cache rendered SVG)
  router.get('/qrcode', async (req: any, res: any, next: any) => {
    try {
      const port = getServerPort ? getServerPort() : 8000;
      let url = `http://${CACHED_LAN_IP}:${port}`;
      const rawPublicOrigin = process.env.PUBLIC_ORIGIN;
      if (rawPublicOrigin) {
        try {
          const parsed = new URL(rawPublicOrigin);
          if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
            url = parsed.origin;
          }
        } catch {}
      }
      if (!cachedQr || cachedQr.url !== url) {
        const QRCode = require('qrcode');
        cachedQr = { url, svg: await QRCode.toString(url, { type: 'svg', margin: 2, width: 200 }) };
      }
      res.type('image/svg+xml').send(cachedQr.svg);
    } catch (err) {
      next(err);
    }
  });

  return router;
}

module.exports = createRouter;
