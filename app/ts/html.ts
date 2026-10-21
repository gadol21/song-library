// HTML built from templates. Whatever is put into an html`...` template is escaped, unless it is itself made by html`...`
// (or by raw()), so text from a song or a server can never become markup by accident.

export class SafeHtml {
  readonly value: string;

  constructor(value: string) {
    this.value = value;
  }

  toString(): string {
    return this.value;
  }
}

const ESCAPES: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };

export function escapeHtml(text: unknown): string {
  return String(text).replace(/[&<>"']/g, (c) => ESCAPES[c]!);
}

export type Interpolation = SafeHtml | string | number | boolean | null | undefined | readonly Interpolation[];

function render(value: Interpolation): string {
  if (value instanceof SafeHtml) return value.value;
  if (Array.isArray(value)) return value.map(render).join("");
  if (value === null || value === undefined || value === false) return "";
  return escapeHtml(value);
}

/** A template whose values are escaped; a list is the values one after another, and false, null and undefined are nothing. */
export function html(strings: TemplateStringsArray, ...values: Interpolation[]): SafeHtml {
  let out = strings[0]!;
  values.forEach((value, i) => {
    out += render(value) + strings[i + 1]!;
  });
  return new SafeHtml(out);
}

/** The items one after another with `separator` (text) between them */
export function joinHtml(items: readonly SafeHtml[], separator = ""): SafeHtml {
  return new SafeHtml(items.map((item) => item.value).join(escapeHtml(separator)));
}

/** Markup that is known to be safe because the program wrote it (never text from a song or a server). */
export function raw(markup: string): SafeHtml {
  return new SafeHtml(markup);
}

export const NO_HTML = new SafeHtml("");

export function setHtml(element: Element, content: SafeHtml): void {
  element.innerHTML = content.value;
}
