'use strict';

const fs = require('fs');
const { FILES_DIR } = require('../config');
const sqlite = require('./sqlite');
const pads = require('./pads');
const files = require('./files');
const users = require('./users');
const invitations = require('./invitations');
const writeGrants = require('./writeGrants');
const revisions = require('./revisions');

fs.mkdirSync(FILES_DIR, { recursive: true });

// Search is served by padService.search (through the DataStore facade), so the
// FTS helpers are deliberately NOT re-exported here: routes never touch `db`.

// Boot-time integrity verdict, for the readiness probe.
const databaseIntegrity = sqlite.getIntegrity;

module.exports = {
  open: sqlite.open,
  close: sqlite.close,
  pads,
  files,
  users,
  invitations,
  writeGrants,
  revisions,
  FILES_DIR,
  databaseIntegrity,
};
