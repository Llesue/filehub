import { describe, expect, it } from 'vitest';
import {
  INDEX_KEYS,
  JOB_KEYS,
  MEDIA_KEYS,
  NUMBER_DEFAULTS,
  SECURITY_KEYS,
  UPLOAD_KEYS,
  UNZIP_KEYS,
  indexNumberFields,
  jobResourceFields,
  jobRetentionFields,
  logNumberFields,
  securityNumberFields,
  thumbNumberFields,
  unzipNumberFields,
  uploadNumberFields,
} from './adminFields';

const NUMBER_FIELD_ARRAYS = [
  thumbNumberFields,
  uploadNumberFields,
  unzipNumberFields,
  indexNumberFields,
  jobResourceFields,
  jobRetentionFields,
  securityNumberFields,
  logNumberFields,
];
const NUMBER_FIELDS = NUMBER_FIELD_ARRAYS.flat();

describe('admin field schema', () => {
  it('keeps numeric fields and their defaults in sync', () => {
    const fields = new Set(NUMBER_FIELDS.map((field) => field.key));
    for (const key of Object.keys(NUMBER_DEFAULTS)) {
      expect(fields.has(key), `${key} has a default but no input`).toBe(true);
    }
    for (const key of fields) {
      expect(key in NUMBER_DEFAULTS, `${key} has no default`).toBe(true);
    }
  });

  it('does not repeat a setting key across field groups', () => {
    const seen = new Set<string>();
    for (const field of NUMBER_FIELDS) {
      expect(seen.has(field.key), `${field.key} is declared twice`).toBe(false);
      seen.add(field.key);
    }
  });

  it('resets groups that contain every editable key', () => {
    const groups = new Map<string, string[]>([
      ['uploads', UPLOAD_KEYS],
      ['downloads.unzip', UNZIP_KEYS],
      ['jobs', JOB_KEYS],
      ['security', SECURITY_KEYS],
      ['media', MEDIA_KEYS],
      ['index', INDEX_KEYS],
    ]);
    const fields = new Set(NUMBER_FIELDS.map((field) => field.key));
    for (const [group, keys] of groups) {
      for (const key of keys) {
        if (key in NUMBER_DEFAULTS) {
          expect(fields.has(key), `${group} resets ${key} but no number input exists`).toBe(true);
        }
      }
    }
  });
});
