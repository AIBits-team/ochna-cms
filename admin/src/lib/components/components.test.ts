// @vitest-environment jsdom
import { flushSync, mount, unmount, type Component } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { Collection, Item } from '#lib/api/types.ts';
import { filterFields } from '#lib/filter/filter.ts';
import ConfirmDialog from './ConfirmDialog.svelte';
import FilterBuilder, { type FilterState } from './FilterBuilder.svelte';
import ItemForm from './ItemForm.svelte';
import Pagination from './Pagination.svelte';

const collection: Collection = {
  name: 'article',
  fields: [
    { name: 'title', type: 'string', nullable: false, unique: false, default: null },
    { name: 'views', type: 'integer', nullable: false, unique: false, default: 0 },
    { name: 'featured', type: 'boolean', nullable: true, unique: false, default: null },
    { name: 'meta', type: 'json', nullable: true, unique: false, default: null }
  ]
};

let mounted: ReturnType<typeof mount> | null = null;
afterEach(() => {
  if (mounted) void unmount(mounted);
  mounted = null;
  document.body.replaceChildren();
});

// eslint-disable-next-line @typescript-eslint/no-explicit-any
function render(component: Component<any>, props: Record<string, unknown>) {
  mounted = mount(component, { target: document.body, props });
  flushSync();
}

const $ = <T extends Element>(sel: string) => document.querySelector(sel) as T;
const $$ = <T extends Element>(sel: string) => [...document.querySelectorAll(sel)] as T[];

function type(el: HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement, value: string) {
  el.value = value;
  el.dispatchEvent(new Event(el instanceof HTMLSelectElement ? 'change' : 'input', { bubbles: true }));
  flushSync();
}

function click(el: Element) {
  (el as HTMLElement).click();
  flushSync();
}

describe('FilterBuilder', () => {
  const fields = filterFields(collection);

  function setup(initial: Record<string, unknown> | null = null) {
    const states: FilterState[] = [];
    render(FilterBuilder, { fields, initial, onchange: (s: FilterState) => states.push(s), uid: 't' });
    return () => states[states.length - 1];
  }

  it('starts empty and valid, and says that no filter is set', () => {
    const last = setup();
    expect(last()).toEqual({ filter: null, valid: true, message: null });
    expect($('[data-testid=filter-json]').textContent).toContain('no filter');
  });

  it('builds a condition and shows the generated JSON', () => {
    const last = setup();
    click($('[data-testid=add-condition]'));
    type($('select[aria-label="Field of condition 1"]'), 'views');
    type($('select[aria-label="Operator of condition 1"]'), '_gte');
    // No value yet: incomplete, so the page cannot apply it.
    expect(last().valid).toBe(false);
    type($('input[aria-label="Value of condition 1"]'), '5');
    expect(last()).toEqual({ filter: { views: { _gte: 5 } }, valid: true, message: null });
    expect(JSON.parse($('[data-testid=filter-json]').textContent ?? '')).toEqual({ views: { _gte: 5 } });
  });

  it('offers only operators that fit the field type, and a true/false select for booleans', () => {
    setup();
    click($('[data-testid=add-condition]'));
    type($('select[aria-label="Field of condition 1"]'), 'featured');
    const ops = $$<HTMLOptionElement>('select[aria-label="Operator of condition 1"] option').map((o) => o.value);
    expect(ops).not.toContain('_contains');
    expect(ops).toContain('_nnull');
    expect($('select[aria-label="Value of condition 1"]')).not.toBeNull();
  });

  it('supports OR and NOT on a group', () => {
    const last = setup();
    click($('[data-testid=add-condition]'));
    click($('[data-testid=add-condition]'));
    type($('select[aria-label="Field of condition 1"]'), 'views');
    type($('input[aria-label="Value of condition 1"]'), '1');
    type($('select[aria-label="Field of condition 2"]'), 'views');
    type($('input[aria-label="Value of condition 2"]'), '2');
    type($('[data-testid=combinator]'), 'or');
    click($('[data-testid=negate]'));
    expect(last().filter).toEqual({ _not: { _or: [{ views: { _eq: 1 } }, { views: { _eq: 2 } }] } });
  });

  it('adds a nested group', () => {
    setup();
    click($('[data-testid=add-group]'));
    expect($$('[role=group][aria-label^="Condition group"]')).toHaveLength(1);
  });

  it('loads an existing filter into the builder', () => {
    setup({ _and: [{ views: { _gt: 1 } }, { title: { _contains: 'x' } }] });
    expect($$('[data-testid=condition]')).toHaveLength(2);
    expect($<HTMLSelectElement>('select[aria-label="Field of condition 2"]').value).toBe('title');
    expect($<HTMLInputElement>('input[aria-label="Value of condition 2"]').value).toBe('x');
  });

  it('keeps a filter the builder cannot show as JSON, unchanged', () => {
    const last = setup({ title: { _regex: 'x' } });
    expect($('[data-testid=filter-json-input]')).not.toBeNull();
    expect(last().filter).toEqual({ title: { _regex: 'x' } });
  });

  it('JSON mode reports invalid JSON, then accepts valid JSON', () => {
    const last = setup();
    click($('[data-testid=filter-mode-json]'));
    type($('[data-testid=filter-json-input]'), '{oops');
    expect(last().valid).toBe(false);
    expect(last().message).toMatch(/Invalid JSON/);
    expect($('[aria-invalid=true]')).not.toBeNull();
    type($('[data-testid=filter-json-input]'), '{"views": {"_lt": 3}}');
    expect(last()).toEqual({ filter: { views: { _lt: 3 } }, valid: true, message: null });
  });
});

describe('ItemForm', () => {
  const noop = () => undefined;

  it('generates one labelled control per field, with defaults prefilled', () => {
    render(ItemForm, { collection, onsaved: noop, oncancel: noop });
    expect($$('[data-field]').map((e) => e.getAttribute('data-field'))).toEqual(['title', 'views', 'featured', 'meta']);
    expect($('[data-field=title] input[type=text]')).not.toBeNull();
    expect($('[data-field=featured] select')).not.toBeNull(); // nullable boolean: three states
    expect($('[data-field=meta] textarea')).not.toBeNull();
    expect($<HTMLInputElement>('[data-field=views] input').value).toBe('0');
    expect($('[data-field=title] label').textContent).toContain('required');
    // The label is wired to the control.
    const label = $<HTMLLabelElement>('[data-field=title] label');
    expect(document.getElementById(label.htmlFor)).toBe($('[data-field=title] input'));
  });

  it('shows client-side validation errors on the fields, without calling the server', () => {
    const onsaved = vi.fn();
    render(ItemForm, { collection, onsaved, oncancel: noop });
    type($('[data-field=views] input'), 'abc');
    click($('[data-testid=save-item]'));
    expect($('[data-field=title] .field-error').textContent).toBe('This field is required');
    expect($('[data-field=views] .field-error').textContent).toBe('Enter a whole number');
    expect($('[data-field=title] input').getAttribute('aria-invalid')).toBe('true');
    expect(onsaved).not.toHaveBeenCalled();
  });

  it('in edit mode keeps Save disabled until something changes', () => {
    const item: Item = {
      id: 'i1',
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
      title: 'Hi',
      views: 3,
      featured: null,
      meta: null
    };
    render(ItemForm, { collection, item, onsaved: noop, oncancel: noop, ondeleted: noop });
    expect($<HTMLButtonElement>('[data-testid=save-item]').disabled).toBe(true);
    type($('[data-field=title] input'), 'Changed');
    expect($<HTMLButtonElement>('[data-testid=save-item]').disabled).toBe(false);
    expect($('[data-testid=delete-item]')).not.toBeNull();
  });
});

describe('ConfirmDialog', () => {
  it('calls confirm and cancel', () => {
    const onconfirm = vi.fn();
    const oncancel = vi.fn();
    render(ConfirmDialog, { open: true, title: 'Delete it?', danger: true, confirmLabel: 'Delete', onconfirm, oncancel });
    expect($('dialog').getAttribute('aria-labelledby')).toBe($('h2').id);
    expect($('h2').textContent).toBe('Delete it?');
    click($('[data-testid=confirm-dialog-confirm]'));
    expect(onconfirm).toHaveBeenCalledTimes(1);
    click($$('.buttons button')[0]);
    expect(oncancel).toHaveBeenCalledTimes(1);
  });

  it('disables both buttons while busy', () => {
    render(ConfirmDialog, { open: true, title: 't', busy: true, onconfirm: () => undefined, oncancel: () => undefined });
    expect($$<HTMLButtonElement>('.buttons button').every((b) => b.disabled)).toBe(true);
  });
});

describe('Pagination', () => {
  it('renders nothing for a single page', () => {
    render(Pagination, { page: 1, pages: 1, onpage: () => undefined });
    expect($('nav')).toBeNull();
  });

  it('marks the current page, disables Previous on the first page and navigates', () => {
    const onpage = vi.fn();
    render(Pagination, { page: 1, pages: 5, onpage });
    expect($('[aria-current=page]').textContent).toBe('1');
    expect($$<HTMLButtonElement>('nav > button')[0].disabled).toBe(true);
    click($$('nav > button')[1]);
    expect(onpage).toHaveBeenCalledWith(2);
  });
});
