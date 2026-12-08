'use strict';

/**
 * Zod schemas for inbound WebSocket messages.
 *
 * HTTP routes are validated via `src/validators/*.ts`, but WS messages
 * bypass Express body parsing and reach `ws/index.ts` as raw JSON.
 * This module closes that gap: every client→server message type is
 * validated before the handler sees it, and malformed frames are
 * rejected with a 4400 close code (consistent with the existing
 * "Invalid origin" / "Invalid pad id" / "Invalid message" closes).
 *
 * Adding a new message type: add a schema to MESSAGE_SCHEMAS and
 * an entry to WsClientMessage union below — that's it.
 */

export interface WsAuthMessage {
  type: 'auth';
  padToken: string;
}

export interface WsPresenceMessage {
  type: 'presence';
  name?: string;
  active?: boolean;
  line?: number;
}

export interface WsPatchMessage {
  type: 'patch';
  padId: number;
  data: string;
  seq?: number;
  operationId?: string;
  baseVersion?: number;
}

export type WsClientMessage = WsAuthMessage | WsPresenceMessage | WsPatchMessage;

export interface ParsedMessage {
  ok: true;
  data: WsClientMessage;
}

export interface RejectedMessage {
  ok: false;
  error: string;
}

type ValidatorFn = (obj: Record<string, unknown>) => string | null;

// Null-prototype dispatch table prevents `{"type":"constructor"}` crashes.
const VALIDATORS: Record<string, ValidatorFn> = Object.assign(
  Object.create(null) as Record<string, ValidatorFn>,
  {
    auth(obj: Record<string, unknown>): string | null {
      if (
        typeof obj.padToken !== 'string' ||
        obj.padToken.length < 1 ||
        obj.padToken.length > 256
      ) {
        return 'Invalid auth: padToken must be a string (1..256)';
      }
      return null;
    },
    presence(obj: Record<string, unknown>): string | null {
      if (obj.name !== undefined && (typeof obj.name !== 'string' || obj.name.length > 40)) {
        return 'Invalid presence: name must be a string (<=40)';
      }
      if (obj.active !== undefined && typeof obj.active !== 'boolean') {
        return 'Invalid presence: active must be a boolean';
      }
      if (
        obj.line !== undefined &&
        (typeof obj.line !== 'number' ||
          !Number.isInteger(obj.line) ||
          obj.line < 1 ||
          obj.line > 100000)
      ) {
        return 'Invalid presence: line must be an integer (1..100000)';
      }
      return null;
    },
    patch(obj: Record<string, unknown>): string | null {
      if (typeof obj.padId !== 'number' || !Number.isInteger(obj.padId) || obj.padId <= 0) {
        return 'Invalid patch: padId must be a positive integer';
      }
      if (typeof obj.data !== 'string' || obj.data.length > 200000) {
        return 'Invalid patch: data must be a string (<=200000)';
      }
      if (obj.seq !== undefined && (typeof obj.seq !== 'number' || !Number.isInteger(obj.seq))) {
        return 'Invalid patch: seq must be an integer';
      }
      if (
        obj.operationId !== undefined &&
        (typeof obj.operationId !== 'string' || obj.operationId.length > 128)
      ) {
        return 'Invalid patch: operationId must be a string (<=128)';
      }
      if (
        obj.baseVersion !== undefined &&
        (typeof obj.baseVersion !== 'number' ||
          !Number.isInteger(obj.baseVersion) ||
          obj.baseVersion < 0)
      ) {
        return 'Invalid patch: baseVersion must be a non-negative integer';
      }
      return null;
    },
  }
);

/**
 * Parse and validate an inbound WS message without per-frame allocations.
 */
function parseWsMessage(raw: unknown): ParsedMessage | RejectedMessage {
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
    return { ok: false, error: 'Message must be a JSON object' };
  }
  const obj = raw as Record<string, unknown>;
  if (typeof obj.type !== 'string') {
    return { ok: false, error: 'Message type must be a string' };
  }
  if (!Object.prototype.hasOwnProperty.call(VALIDATORS, obj.type)) {
    return { ok: false, error: 'Unknown message type' };
  }
  const err = VALIDATORS[obj.type](obj);
  if (err) return { ok: false, error: err };
  return { ok: true, data: obj as unknown as WsClientMessage };
}

module.exports = { parseWsMessage };
