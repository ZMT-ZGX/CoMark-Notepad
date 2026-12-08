'use strict';

/**
 * Zero-dependency request schema validators (replaces runtime `zod` load while
 * keeping the `.safeParse(raw)` contract used by middlewares/validate.ts).
 */

export interface SchemaIssue {
  path: string[];
  message: string;
}

export type SafeParseResult<T = Record<string, unknown>> =
  { success: true; data: T } | { success: false; error: { issues: SchemaIssue[] } };

interface FieldValidator {
  _parse(value: unknown): { ok: true; value: unknown } | { ok: false; message: string };
  _isOptional: boolean;
  _isNullable: boolean;
  _hasDefault: boolean;
  _defaultValue: unknown;
}

class StringField implements FieldValidator {
  _isOptional = false;
  _isNullable = false;
  _hasDefault = false;
  _defaultValue: unknown = undefined;
  private _trim = false;
  private _min: number | null = null;
  private _max: number | null = null;

  trim(): this {
    this._trim = true;
    return this;
  }
  min(n: number): this {
    this._min = n;
    return this;
  }
  max(n: number): this {
    this._max = n;
    return this;
  }
  nullable(): this {
    this._isNullable = true;
    return this;
  }
  optional(): this {
    this._isOptional = true;
    return this;
  }

  _parse(value: unknown): { ok: true; value: unknown } | { ok: false; message: string } {
    if (typeof value !== 'string') return { ok: false, message: 'Expected string' };
    const out = this._trim ? value.trim() : value;
    if (this._min !== null && out.length < this._min) {
      return { ok: false, message: `Too small: expected >= ${this._min} chars` };
    }
    if (this._max !== null && out.length > this._max) {
      return { ok: false, message: `Too big: expected <= ${this._max} chars` };
    }
    return { ok: true, value: out };
  }
}

class NumberField implements FieldValidator {
  _isOptional = false;
  _isNullable = false;
  _hasDefault = false;
  _defaultValue: unknown = undefined;
  private _int = false;
  private _positive = false;
  private _min: number | null = null;
  private _max: number | null = null;

  int(): this {
    this._int = true;
    return this;
  }
  positive(): this {
    this._positive = true;
    return this;
  }
  nonnegative(): this {
    return this.min(0);
  }
  min(n: number): this {
    this._min = n;
    return this;
  }
  max(n: number): this {
    this._max = n;
    return this;
  }
  default(v: number): this {
    this._hasDefault = true;
    this._defaultValue = v;
    return this;
  }
  optional(): this {
    this._isOptional = true;
    return this;
  }

  _parse(value: unknown): { ok: true; value: unknown } | { ok: false; message: string } {
    if (typeof value !== 'number' || !Number.isFinite(value)) {
      return { ok: false, message: 'Expected number' };
    }
    if (this._int && !Number.isSafeInteger(value)) {
      return { ok: false, message: 'Expected integer' };
    }
    if (this._positive && value <= 0) {
      return { ok: false, message: 'Expected > 0' };
    }
    if (this._min !== null && value < this._min) {
      return { ok: false, message: `Expected >= ${this._min}` };
    }
    if (this._max !== null && value > this._max) {
      return { ok: false, message: `Expected <= ${this._max}` };
    }
    return { ok: true, value };
  }
}

class BooleanField implements FieldValidator {
  _isOptional = false;
  _isNullable = false;
  _hasDefault = false;
  _defaultValue: unknown = undefined;

  optional(): this {
    this._isOptional = true;
    return this;
  }

  nullable(): this {
    this._isNullable = true;
    return this;
  }

  _parse(value: unknown): { ok: true; value: unknown } | { ok: false; message: string } {
    if (typeof value !== 'boolean') return { ok: false, message: 'Expected boolean' };
    return { ok: true, value };
  }
}

class StringArrayField implements FieldValidator {
  _isOptional = false;
  _isNullable = false;
  _hasDefault = false;
  _defaultValue: unknown = undefined;
  private _maxItems: number | null = null;
  private _itemMax: number | null = null;

  optional(): this {
    this._isOptional = true;
    return this;
  }

  maxItems(n: number): this {
    this._maxItems = n;
    return this;
  }

  itemMax(n: number): this {
    this._itemMax = n;
    return this;
  }

  _parse(value: unknown): { ok: true; value: unknown } | { ok: false; message: string } {
    if (!Array.isArray(value)) return { ok: false, message: 'Expected array' };
    if (this._maxItems !== null && value.length > this._maxItems) {
      return { ok: false, message: `Expected at most ${this._maxItems} items` };
    }
    const out: string[] = [];
    for (let i = 0; i < value.length; i++) {
      const item = value[i];
      if (typeof item !== 'string') {
        return { ok: false, message: `Expected string at index ${i}` };
      }
      if (this._itemMax !== null && item.length > this._itemMax) {
        return { ok: false, message: `String at index ${i} exceeds max length ${this._itemMax}` };
      }
      out.push(item);
    }
    return { ok: true, value: out };
  }
}

function object(shape: Record<string, FieldValidator>) {
  const entries = Object.entries(shape);
  return {
    safeParse(raw: unknown): SafeParseResult {
      if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
        return { success: false, error: { issues: [{ path: [], message: 'Expected object' }] } };
      }
      const src = raw as Record<string, unknown>;
      const data: Record<string, unknown> = {};
      const issues: SchemaIssue[] = [];

      for (const [key, field] of entries) {
        const val = src[key];
        if (val === undefined) {
          if (field._hasDefault) {
            data[key] = field._defaultValue;
          } else if (!field._isOptional) {
            issues.push({ path: [key], message: 'Required' });
          }
          continue;
        }
        if (val === null) {
          if (field._isNullable) {
            data[key] = null;
          } else {
            issues.push({ path: [key], message: 'Expected non-null value' });
          }
          continue;
        }
        const parsed = field._parse(val);
        if (!parsed.ok) {
          issues.push({ path: [key], message: parsed.message });
        } else {
          data[key] = parsed.value;
        }
      }

      return issues.length === 0 ? { success: true, data } : { success: false, error: { issues } };
    },
  };
}

const s = {
  object,
  string: () => new StringField(),
  number: () => new NumberField(),
  boolean: () => new BooleanField(),
  stringArray: () => new StringArrayField(),
};

export { s };
