import type { DomIds } from "./dom-ids.generated.ts";
import { html, type SafeHtml } from "./html.ts";

/**
 * The element with this id. The ids of index.html are known to the compiler (see scripts/gen-dom-ids.mjs), so the element
 * has its own type and a misspelled id is a compile error. An id built at run time gives an HTMLElement.
 */
export function $<K extends keyof DomIds>(id: K): DomIds[K];
export function $(id: string): HTMLElement;
export function $(id: string): HTMLElement {
  const element = document.getElementById(id);
  if (!element) throw new Error(`The page has no element with the id "${id}"`);
  return element;
}

/** The first element matching a selector, below `root`; the page has to have it. */
export function $one<T extends Element = HTMLElement>(selector: string, root: ParentNode = document): T {
  const element = root.querySelector<T>(selector);
  if (!element) throw new Error(`The page has no element matching "${selector}"`);
  return element;
}

/** An icon from the SVG sprite in index.html */
export function icon(name: string): SafeHtml {
  return html`<svg class="icon" aria-hidden="true"><use href="#i-${name}"/></svg>`;
}

/** Point an existing sprite icon (<svg><use></svg>) at another symbol */
export function setIcon(svg: Element, name: string): void {
  $one("use", svg).setAttribute("href", `#i-${name}`);
}

/** The icon-and-label content of a button */
export function iconLabel(name: string, label: string): SafeHtml {
  return html`${icon(name)}<span>${label}</span>`;
}

