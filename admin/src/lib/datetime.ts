/** Conversions between ISO timestamps and the value format of <input type="datetime-local">. */

const pad = (n: number, w = 2) => String(n).padStart(w, '0');

/** ISO string to local `YYYY-MM-DDTHH:mm:ss` (the datetime-local format). Empty for invalid input. */
export function isoToLocalInput(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '';
  return (
    `${pad(d.getFullYear(), 4)}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}` +
    `T${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`
  );
}

const LOCAL = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(:\d{2}(\.\d+)?)?$/;

/** Local datetime-local value to a UTC ISO string; null when it is not a valid date. */
export function localInputToIso(local: string): string | null {
  if (!LOCAL.test(local)) return null;
  const d = new Date(local); // no zone suffix: interpreted as local time
  return Number.isNaN(d.getTime()) ? null : d.toISOString();
}

/** Short human display of an ISO timestamp (local zone). */
export function formatTimestamp(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
}
