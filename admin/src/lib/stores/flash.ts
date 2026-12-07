/**
 * One-shot hand-over between two pages: the create form remembers the id it just created so that the
 * edit page can explain a 404/403 right after it ("created, but your role cannot read it back") instead
 * of claiming the item does not exist. The server returns only the readable fields of a created row, and
 * a row outside the role's read filter is invisible to it.
 */
let createdId: string | null = null;

export const flash = {
  markCreated(id: string): void {
    createdId = id;
  },
  /** True once for the id that was just created. */
  takeCreated(id: string): boolean {
    const hit = createdId === id;
    if (hit) createdId = null;
    return hit;
  }
};
