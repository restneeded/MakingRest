// As much of a page as the views need to be built in a test, where there is no browser.
// Importing it puts `document` and `Node` in place.

class FakeNode {
  childNodes: FakeNode[] = [];
  parent: FakeNode | null = null;
  text = "";
  get textContent(): string { return this.text + this.childNodes.map((n) => n.textContent).join(""); }
  set textContent(text: string) { this.replaceChildren(); this.text = String(text); }
  remove() {
    const kept = this.parent?.childNodes.filter((n) => n !== this);
    if (this.parent && kept) this.parent.childNodes = kept;
    this.parent = null;
  }
  replaceChildren() { for (const n of [...this.childNodes]) n.remove(); this.text = ""; }
}

export class FakeElement extends FakeNode {
  className = "";
  dataset: Record<string, string> = {};
  style: Record<string, any> = { setProperty(name: string, value: string) { this[name] = value; } };
  /** The inline style as it was given in one text. */
  css = "";
  title = "";
  value = "";
  hidden = false;
  disabled = false;
  readonly tag: string;
  private listeners: Record<string, ((event: any) => void)[]> = {};
  constructor(tag: string) { super(); this.tag = tag; }

  private names() { return this.className.split(" ").filter(Boolean); }
  get classList() {
    const has = (name: string) => this.names().includes(name);
    const toggle = (name: string, on = !has(name)) => {
      this.className = [...this.names().filter((n) => n !== name), ...(on ? [name] : [])].join(" ");
      return on;
    };
    return {
      contains: has, toggle,
      add: (...names: string[]) => names.forEach((n) => toggle(n, true)),
      remove: (...names: string[]) => names.forEach((n) => toggle(n, false)),
    };
  }

  get children() { return this.childNodes.filter((n) => n instanceof FakeElement) as FakeElement[]; }
  get childElementCount() { return this.children.length; }
  get firstElementChild() { return this.children[0] ?? null; }
  get nextElementSibling() {
    const all = (this.parent as FakeElement | null)?.children ?? [];
    return all[all.indexOf(this) + 1] ?? null;
  }

  private place(at: number, nodes: FakeNode[]) {
    for (const n of nodes) { n.remove(); n.parent = this; }
    this.childNodes.splice(at, 0, ...nodes);
  }
  append(...nodes: FakeNode[]) { this.place(this.childNodes.length, nodes); }
  prepend(...nodes: FakeNode[]) { this.place(0, nodes); }
  insertBefore(node: FakeNode, next: FakeNode) { this.place(this.childNodes.indexOf(next), [node]); }
  after(...nodes: FakeNode[]) {
    const parent = this.parent as FakeElement | null;
    parent?.place(parent.childNodes.indexOf(this) + 1, nodes);
  }
  replaceWith(node: FakeNode) { this.after(node); this.remove(); }

  setAttribute(name: string, value: string) {
    if (name === "hidden" || name === "disabled") this[name] = true;
    else if (name === "title") this.title = value;
    else if (name.startsWith("data-")) this.dataset[name.slice(5)] = value;
    else if (name === "style") this.css = value;
  }
  toggleAttribute(name: string, on: boolean) { if (name === "hidden" || name === "disabled") this[name] = on; }
  addEventListener(name: string, fn: (event: any) => void) { (this.listeners[name] ??= []).push(fn); }
  /** Runs this element's own listeners. Events do not bubble here. */
  fire(name: string, event: Record<string, any> = {}) {
    const full = { target: this, preventDefault() {}, stopPropagation() {}, ...event };
    for (const fn of this.listeners[name] ?? []) fn(full);
  }
  /** Types into a box, then leaves it when `done`. */
  type(value: string, done = true) {
    this.fire("focus");
    this.value = value;
    this.fire("input");
    if (done) this.fire("change");
  }
  focus() {}
  select() {}
  getBoundingClientRect() { return { left: 0, top: 0, width: 0, height: 0 }; }

  /** Every element inside with the class, in page order. */
  all(name: string): FakeElement[] {
    return this.children.flatMap((c) => [...(c.classList.contains(name) ? [c] : []), ...c.all(name)]);
  }
  private tagged(tag: string): FakeElement[] {
    return this.children.flatMap((c) => [...(c.tag === tag ? [c] : []), ...c.tagged(tag)]);
  }
  /** Finds by class alone, or by tag for a selector without one. */
  querySelector(selector: string) { return this.querySelectorAll(selector)[0] ?? null; }
  querySelectorAll(selector: string): FakeElement[] {
    return selector.split(",").map((s) => s.trim()).flatMap((s) => {
      if (s.startsWith(":scope > ")) return this.children.filter((c) => c.tag === s.slice(9));
      // Parts with spaces between them are looked for one inside the other.
      return s.split(/\s+/).reduce<FakeElement[]>((from, part) => from.flatMap((el) =>
        part.includes(".") ? el.all(part.split(".").pop()!) : el.tagged(part)), [this]);
    });
  }
}

Object.assign(globalThis, {
  Node: FakeNode,
  document: {
    createElement: (tag: string) => new FakeElement(tag),
    createTextNode: (text: string) => Object.assign(new FakeNode(), { text }),
  },
});
