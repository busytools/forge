/**
 * The axe harness two test files share, so a page can be audited either from
 * its server render (`a11y.test.ts`) or from a DOM a mount test has driven
 * into a state a server render cannot reach - an open menu, a dropped card.
 */

import axe from 'axe-core';
import { JSDOM } from 'jsdom';

type AxeWindow = Window & typeof globalThis & { axe: typeof axe };

/**
 * What axe finds wrong with a rendered page.
 *
 * **jsdom performs no layout**, so `color-contrast` comes back INCOMPLETE
 * rather than passing or failing. That is why contrast stays a rule in the
 * standard and this function only ever reports violations: a clean result
 * here is not a claim about contrast.
 */
export async function violationsOf(html: string): Promise<axe.Result[]> {
  // The shell carries what `index.html` carries: a language and a title.
  // Without the title axe reports `document-title` on every page, which is a
  // finding about this harness rather than about the page.
  //
  // `runScripts` is required for `window.eval` to run inside the document
  // rather than in the outer context, which is what lets axe see the DOM.
  const dom = new JSDOM(
    `<!doctype html><html lang="en"><head><title>forge</title></head><body>${html}</body></html>`,
    { runScripts: 'dangerously' },
  );
  // One cast, and this is its reason: the object is jsdom's window, whose
  // type cannot carry the `axe` global that the eval below injects into it.
  const window = dom.window as unknown as AxeWindow;
  window.eval(axe.source);
  const results = await window.axe.run(window.document);
  return results.violations;
}

/**
 * Serializes a live DOM with every open shadow root's children included,
 * each wrapped in a `<div data-shadow>` inside its host, so axe - which
 * reads the light tree only - audits what the viewer draws inside its shadow
 * host. The host element itself stays in place; only its children gain the
 * wrapper.
 */
export function shadowAwareHtml(root: Document | ParentNode): string {
  const source: ParentNode = root instanceof Document ? root.body : root;
  const owner = root instanceof Document ? root : (root.ownerDocument ?? document);
  const htmlNamespace = 'http://www.w3.org/1999/xhtml';
  function copyElement(element: Element): Element {
    const copy = owner.createElementNS(element.namespaceURI ?? htmlNamespace, element.localName);
    for (const attr of Array.from(element.attributes)) copy.setAttribute(attr.name, attr.value);
    for (const child of Array.from(element.childNodes)) copy.appendChild(copyNode(child));
    const shadow = element.shadowRoot;
    if (shadow !== null) {
      const wrap = owner.createElement('div');
      wrap.setAttribute('data-shadow', '');
      for (const child of Array.from(shadow.childNodes)) wrap.appendChild(copyNode(child));
      copy.appendChild(wrap);
    }
    return copy;
  }
  function copyNode(node: Node): Node {
    if (node.nodeType === Node.ELEMENT_NODE) return copyElement(node as Element);
    if (node.nodeType === Node.TEXT_NODE) return owner.createTextNode(node.textContent ?? '');
    return owner.importNode(node, false);
  }
  const out = owner.createElement('div');
  for (const child of Array.from(source.childNodes)) out.appendChild(copyNode(child));
  return new XMLSerializer().serializeToString(out);
}
