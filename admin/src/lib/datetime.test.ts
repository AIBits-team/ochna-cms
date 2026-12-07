import { describe, expect, it } from 'vitest';
import { formatTimestamp, isoToLocalInput, localInputToIso } from './datetime';

describe('datetime', () => {
  it('round-trips an ISO instant through the local input format', () => {
    const iso = '2026-03-04T05:06:07.000Z';
    const local = isoToLocalInput(iso);
    expect(local).toMatch(/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}$/);
    expect(localInputToIso(local)).toBe(iso);
  });

  it('rejects invalid input', () => {
    expect(isoToLocalInput('nope')).toBe('');
    expect(localInputToIso('2026-13-45T10:00')).toBeNull();
    expect(localInputToIso('tomorrow')).toBeNull();
    expect(localInputToIso('')).toBeNull();
  });

  it('accepts the minute-precision value of a datetime-local input', () => {
    expect(localInputToIso('2026-01-31T10:30')).not.toBeNull();
  });

  it('formats for humans and leaves garbage alone', () => {
    expect(formatTimestamp('2026-01-01T00:00:00Z')).toMatch(/2026|2025/);
    expect(formatTimestamp('garbage')).toBe('garbage');
  });
});
