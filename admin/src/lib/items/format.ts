import { formatTimestamp } from '../datetime';

/** Text for a table cell. */
export function formatCell(value: unknown, type: string, max = 80): string {
  if (value === null || value === undefined) return '–';
  let text: string;
  if (type === 'boolean' || typeof value === 'boolean') text = value ? 'Yes' : 'No';
  else if (type === 'timestamp' && typeof value === 'string') text = formatTimestamp(value);
  else if (typeof value === 'object') text = JSON.stringify(value);
  else text = String(value);
  return text.length > max ? text.slice(0, max - 1) + '…' : text;
}
