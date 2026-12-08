'use strict';

const express = require('express');
const helmet = require('helmet');
const path = require('path');
const { JSON_BODY_LIMIT, TRUST_PROXY_HOPS } = require('./config');
const { authenticate } = require('./middlewares/auth');
const { createRateLimiter, extractPadTokens } = require('./middlewares/security');
const errorHandler = require('./middlewares/errorHandler');
const { mountRoutes } = require('./routes');
const logger = require('./utils/logger');

function createApp(
  services: any,
  getServerPort: (() => number) | null,
  getPadClients: (padId: number) => Set<any> | undefined
) {
  const app = express();
  const { padService } = services;
  app.set('trust proxy', TRUST_PROXY_HOPS);
  app.disable('x-powered-by');

  // Security headers (relaxed CSP for inline SVG favicon)
  app.use(
    helmet({
      contentSecurityPolicy: {
        directives: {
          defaultSrc: ["'self'"],
          styleSrc: ["'self'", "'unsafe-inline'"],
          // All scripts are self-hosted under /vendor — no CDN in the allow
          // list means a compromised CDN cannot inject script into the page.
          scriptSrc: ["'self'"],
          imgSrc: ["'self'", 'data:', 'blob:'],
          // 'self' already covers same-origin ws/wss (the only sockets the
          // client opens); a bare ws:/wss: would admit sockets to ANY host.
          connectSrc: ["'self'"],
          manifestSrc: ["'self'"],
          workerSrc: ["'self'"],
          baseUri: ["'self'"],
          fontSrc: ["'self'", 'https:', 'data:'],
          formAction: ["'self'"],
          frameAncestors: ["'self'"],
          objectSrc: ["'none'"],
          scriptSrcAttr: ["'none'"],
          upgradeInsecureRequests: null,
        },
      },
      crossOriginEmbedderPolicy: false,
      referrerPolicy: { policy: 'strict-origin-when-cross-origin' },
    })
  );

  // Access log. Registered on 'finish' rather than on the request so the entry
  // can carry the status code and duration, which are unknown at request time.
  // Health probes are skipped: Docker and Caddy poll them every few seconds and
  // they would otherwise drown out real traffic in the log stream.
  const ACCESS_LOG_SKIP_PATHS = new Set(['/api/health', '/api/health/ready']);
  app.use((req: any, res: any, next: any) => {
    if (ACCESS_LOG_SKIP_PATHS.has(req.path)) return next();
    const startedAt = process.hrtime.bigint();
    res.on('finish', () => {
      const durationMs = Number(process.hrtime.bigint() - startedAt) / 1e6;
      const meta = {
        method: req.method,
        path: req.path,
        status: res.statusCode,
        durationMs: Math.round(durationMs * 10) / 10,
        ip: req.ip || req.socket.remoteAddress,
      };
      if (res.statusCode >= 500) logger.error(meta, 'request failed');
      else if (res.statusCode >= 400) logger.warn(meta, 'request rejected');
      else logger.info(meta, 'request completed');
    });
    next();
  });

  // Rate limiting — general API limiter (exempt health probes so continuous
  // Docker / proxy polling cannot lock out the instance with HTTP 429)
  const generalLimiter = createRateLimiter(
    15 * 60 * 1000,
    300,
    'Too many requests, please try again later.',
    { skip: (req: any) => req.path === '/health' || req.path === '/health/ready' }
  );
  app.use('/api/', generalLimiter);

  // Delete limiter — guards destructive pad soft-deletes and permanent trash purges.
  const deleteLimiter = createRateLimiter(15 * 60 * 1000, 10, 'Too many delete requests.', {
    skip: (req: any) => req.method !== 'DELETE',
  });
  app.use(['/api/pads/', '/api/trash/'], deleteLimiter);

  // Prevent iOS Safari from caching HTML (ensures fresh CSS/JS refs). Must
  // run before static: serve-static only sets Cache-Control when none exists.
  app.use((req: any, res: any, next: any) => {
    if (req.path === '/' || req.path.endsWith('.html') || req.path === '/sw.js') {
      res.setHeader('Cache-Control', 'no-store, no-cache, must-revalidate');
    }
    next();
  });

  // Static files before body parsing and session auth: page assets (JS/CSS/
  // images, vendored libs) are public by construction, and routing them
  // through authenticate would cost every request a cookie parse + HMAC check
  // + users-table lookup for nothing. public/ already contains public/vendor,
  // so no separate /vendor mount is needed.
  // Cache vendored browser libs across reloads; generic static files below keep defaults.
  app.use(
    '/vendor',
    express.static(path.join(__dirname, '..', 'public', 'vendor'), { maxAge: '7d' })
  );
  app.use(express.static(path.join(__dirname, '..', 'public')));

  // Body parser
  app.use(express.json({ limit: JSON_BODY_LIMIT }));

  // Authenticate (sets req.userId, never blocks)
  app.use(authenticate);

  // Read-only while the database is damaged. db/sqlite.ts refuses to migrate
  // or re-index a database that failed its boot-time integrity check and the
  // readiness probe reports 503; this closes the other half — writes. SQLite
  // advises against writing to a corrupted database, and anything accepted
  // meanwhile is lost the moment the operator restores a backup anyway. Reads
  // stay up so the damage can be inspected.
  app.use('/api', (req: any, res: any, next: any) => {
    if (req.method === 'GET' || req.method === 'HEAD' || req.method === 'OPTIONS') return next();
    const integrity = services.db.databaseIntegrity?.();
    if (integrity && !integrity.ok) {
      return res.status(503).json({
        error: 'Database integrity check failed: the instance is read-only until it is restored',
        code: 'DB_INTEGRITY',
      });
    }
    next();
  });

  // Full-text search (FTS5) — scoped to pads the current user can access.
  // Tokenization, the MATCH / LIKE split, snippets and the permission filter
  // live in padService.search (routes never touch `db` directly).
  app.get('/api/search', (req: any, res: any, next: any) => {
    try {
      res.json({
        results: padService.search(req.userId, req.query.q, extractPadTokens(req)),
      });
    } catch (e) {
      next(e);
    }
  });

  // Mount all API routes
  mountRoutes(app, services, getServerPort, getPadClients);

  // Return JSON 404 for unmatched /api/* routes instead of Express's default HTML response
  app.use('/api', (_req: any, res: any) => {
    res.status(404).json({ error: 'Not found' });
  });

  // Global error handler
  app.use(errorHandler);

  return app;
}

module.exports = { createApp };
