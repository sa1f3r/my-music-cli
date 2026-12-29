// A tiny template engine for the themed screens. Markup in the theme files uses
//   {{ path }}            a value: text, or inside an attribute
//   onClick="{{ fn }}"    also onInput, onChange
//   <sc-if value="{{ x }}">…</sc-if>   <sc-for list="{{ xs }}" as="x">…</sc-for>
// render() touches only what changed, so it can run ten times a second.
'use strict';
const View = (() => {
  const HOLE = /\{\{\s*([\w.]+)\s*\}\}/g;
  const getter = (path) => {
    const keys = path.split('.');
    return keys.length === 1 ? (s) => s[path] : (s) => keys.reduce((o, k) => (o == null ? o : o[k]), s);
  };
  // "a {{x}} b" -> function of the scope; a single hole keeps its type.
  const compile = (text) => {
    const whole = text.match(/^\s*\{\{\s*([\w.]+)\s*\}\}\s*$/);
    if (whole) return getter(whole[1]);
    const parts = text.split(HOLE).map((part, i) => (i % 2 ? getter(part) : part));
    return (s) => parts.map((p) => (typeof p === 'string' ? p : p(s) ?? '')).join('');
  };

  function bindAttribute(node, attr, out) {
    const { name, value } = attr;
    if (!value.includes('{{')) return;
    node.removeAttribute(name);
    const get = compile(value);
    if (name.startsWith('on')) {
      let scope;
      out.push((s) => { scope = s; });
      node.addEventListener(name.slice(2).toLowerCase(), (e) => { const f = get(scope); if (f) f(e); });
      return;
    }
    let last;
    out.push((s) => {
      const v = get(s);
      if (v === last) return;
      last = v;
      if (name === 'value') {
        // A field being typed in or dragged belongs to the user.
        if (node.type === 'range' ? !node.held : document.activeElement !== node) node.value = v ?? '';
      } else if (v == null || v === '' && name === 'src') node.removeAttribute(name);
      else node.setAttribute(name, v);
    });
  }

  function bind(root, out) {
    for (const node of [...root.childNodes]) {
      if (node.nodeType === 3) {
        if (!node.data.includes('{{')) continue;
        const get = compile(node.data);
        let last;
        out.push((s) => { const v = String(get(s) ?? ''); if (v !== last) node.data = last = v; });
      } else if (node.nodeType === 1) {
        if (node.localName === 'sc-if' || node.localName === 'sc-for') { block(node, out); continue; }
        for (const attr of [...node.attributes]) bindAttribute(node, attr, out);
        if (node.type === 'range') {
          node.addEventListener('pointerdown', () => { node.held = true; });
          for (const e of ['pointerup', 'pointercancel', 'change']) node.addEventListener(e, () => { node.held = false; });
        }
        bind(node, out);
      }
    }
  }

  function instance(template, before) {
    const content = template.cloneNode(true);
    const updates = [];
    bind(content, updates);
    // Blocks inside add and remove nodes of their own, so the borders are remembered, not the nodes.
    const start = document.createComment(''), end = document.createComment('');
    content.prepend(start);
    content.append(end);
    before.parentNode.insertBefore(content, before);
    return {
      update: (s) => updates.forEach((u) => u(s)),
      remove() {
        while (start.nextSibling !== end) start.nextSibling.remove();
        start.remove();
        end.remove();
      },
    };
  }

  function block(node, out) {
    const template = document.createDocumentFragment();
    template.append(...node.childNodes);
    const anchor = document.createComment('');
    node.replaceWith(anchor);
    if (node.localName === 'sc-if') {
      const get = compile(node.getAttribute('value'));
      let shown = null;
      out.push((s) => {
        if (get(s)) (shown ??= instance(template, anchor)).update(s);
        else if (shown) { shown.remove(); shown = null; }
      });
      return;
    }
    const get = compile(node.getAttribute('list'));
    const as = node.getAttribute('as');
    const items = [];
    let last;
    out.push((s) => {
      const list = get(s) || [];
      if (list === last) return; // rows depend on their item only
      last = list;
      while (items.length > list.length) items.pop().remove();
      list.forEach((item, i) => {
        const scope = Object.create(s);
        scope[as] = item;
        (items[i] ??= instance(template, anchor)).update(scope);
      });
    });
  }

  /** Puts a template on the page; returns { update(scope), remove() }. */
  return {
    mount(html, parent) {
      const t = document.createElement('template');
      t.innerHTML = html;
      const end = document.createComment('');
      parent.append(end);
      const shown = instance(t.content, end);
      return { update: shown.update, remove() { shown.remove(); end.remove(); } };
    },
  };
})();
