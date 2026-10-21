import { test } from "node:test";
import assert from "node:assert/strict";
import { escapeHtml, html, joinHtml, NO_HTML, raw, SafeHtml } from "./html.ts";

test("text in a template is escaped", () => {
  const evil = `<img src=x onerror="alert('hi')"> & more`;
  assert.equal(html`<p>${evil}</p>`.value, "<p>&lt;img src=x onerror=&quot;alert(&#39;hi&#39;)&quot;&gt; &amp; more</p>");
});

test("a value in an attribute cannot end the attribute", () => {
  assert.equal(html`<a title="${'" onclick="x'}">`.value, '<a title="&quot; onclick=&quot;x">');
});

test("html made by a template is not escaped again", () => {
  const inner = html`<b>${"a<b"}</b>`;
  assert.equal(html`<p>${inner}</p>`.value, "<p><b>a&lt;b</b></p>");
});

test("a list is its items one after another", () => {
  const items = ["a", "b&c"].map((t) => html`<li>${t}</li>`);
  assert.equal(html`<ul>${items}</ul>`.value, "<ul><li>a</li><li>b&amp;c</li></ul>");
  assert.equal(html`${[1, 2, 3]}`.value, "123");
  assert.equal(html`${[]}`.value, "");
});

test("false, null and undefined are nothing, so a condition can stand for an optional part", () => {
  const show = false as boolean;
  assert.equal(html`<p>${show && html`<b>x</b>`}${null}${undefined}</p>`.value, "<p></p>");
  assert.equal(html`${show ? html`<b>x</b>` : ""}`.value, "");
});

test("numbers are written as they are, including zero", () => {
  assert.equal(html`${0} ${1.5} ${-2}`.value, "0 1.5 -2");
});

test("the template's own text is kept exactly, with its spaces and new lines", () => {
  assert.equal(
    html`
    a  ${"b"}
  `.value,
    "\n    a  b\n  ",
  );
});

test("raw markup and escapeHtml", () => {
  assert.equal(html`${raw("<hr>")}`.value, "<hr>");
  assert.equal(escapeHtml(`<>&"'`), "&lt;&gt;&amp;&quot;&#39;");
  assert.equal(escapeHtml(5), "5");
  assert.ok(NO_HTML instanceof SafeHtml);
  assert.equal(String(html`x`), "x");
});

test("items joined by a separator", () => {
  assert.equal(joinHtml([html`<i>a</i>`, html`<i>b</i>`], "\n").value, "<i>a</i>\n<i>b</i>");
  assert.equal(joinHtml([html`${"<"}`, html`x`]).value, "&lt;x");
  assert.equal(joinHtml([]).value, "");
});
