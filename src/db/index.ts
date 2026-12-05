'use strict';

const { store, FILES_DIR } = require('./store');
const sqlite = require('./sqlite');
const pads = require('./pads');
const files = require('./files');
const users = require('./users');
const invitations = require('./invitations');
const writeGrants = require('./writeGrants');
const revisions = require('./revisions');
const migrate = require('./migrate');

// Search is served by padService.search (through the DataStore facade), so the
// FTS helpers are deliberately NOT re-exported here: routes never touch `db`.

// Boot-time integrity verdict, for the readiness probe.
const databaseIntegrity = sqlite.getIntegrity;

module.exports = {
  store,
  pads,
  files,
  users,
  invitations,
  writeGrants,
  revisions,
  migrate,
  FILES_DIR,
  databaseIntegrity,
};
