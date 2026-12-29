// Movement of the themed screens: the mark of the chosen button slides to the new choice,
// screens flow into each other. Everything is short, one-off and costs nothing at rest.
'use strict';
const Motion = (() => {
  const GROUPS = '.nav,.vw,.seg,.slide,.chips';
  const calm = matchMedia('(prefers-reduced-motion:reduce)');
  const off = () => Motion.off || calm.matches || document.hidden;
  let chosen = new Map();

  const buttons = (group) => [...group.children].filter((x) => x.localName === 'button');
  const place = (x) => ({ left: x.offsetLeft + 'px', top: x.offsetTop + 'px', width: x.offsetWidth + 'px', height: x.offsetHeight + 'px' });

  function plate(group, at, look) {
    const p = document.createElement('span');
    p.className = 'plate';
    Object.assign(p.style, place(at), look);
    group.append(p);
    return p;
  }
  const looks = (x) => {
    const s = getComputedStyle(x);
    return { background: s.background, boxShadow: s.boxShadow, borderRadius: s.borderRadius, border: s.border, borderBottom: s.borderBottom, transform: s.transform };
  };

  function slide(group, from, to) {
    const all = buttons(group);
    // Interrupted halfway: go on from where the mark is now.
    const moving = group.querySelector('.plate.moving');
    const start = moving ? place(moving) : place(from);
    group.finish?.();
    const marked = getComputedStyle(to, '::before').content;
    const plates = [];
    let mover;
    if (marked !== 'none' && marked !== 'normal') {
      // The choice is a sign in front of the text, not a plate behind it.
      group.classList.add('marking');
      mover = plate(group, to, {});
      mover.classList.add('mark');
    } else {
      const usual = looks(from), now = looks(to);
      for (const b of all) plates.push(plate(group, b, b === to ? usual : looks(b)));
      mover = plate(group, to, now);
      all.forEach((b) => b.classList.add('bare'));
    }
    mover.classList.add('moving');
    group.finish = () => {
      group.finish = null;
      group.classList.remove('marking');
      all.forEach((b) => b.classList.remove('bare'));
      [mover, ...plates].forEach((p) => p.remove());
    };
    const end = group.finish;
    mover.animate([start, place(to)], { duration: 260, easing: 'cubic-bezier(.3,.9,.3,1)' }).onfinish = () => { if (group.finish === end) end(); };
    if (group.scrollWidth > group.clientWidth) group.scrollTo({ left: to.offsetLeft - (group.clientWidth - to.offsetWidth) / 2, behavior: 'smooth' });
  }

  return {
    /** After every update: compares the choices with the previous ones. `screen` keeps lists apart. */
    follow(root, screen) {
      const next = new Map(), seen = {};
      for (const group of root.querySelectorAll(GROUPS)) {
        const kind = group.classList[0], n = seen[kind] = (seen[kind] || 0) + 1;
        const all = buttons(group), at = all.findIndex((b) => b.getAttribute('aria-pressed') === 'true');
        // Tabs live through a change of screen, the other rows belong to theirs.
        const key = kind + n + (kind === 'nav' || kind === 'vw' ? '' : screen);
        const was = chosen.get(key);
        next.set(key, at);
        if (was !== undefined && was !== at && at >= 0 && all[was] && !off()) slide(group, all[was], all[at]);
      }
      // Lists are not on the player's screen: their tabs are remembered until they come back.
      for (const [key, at] of chosen) if (!next.has(key) && /^(nav|vw)/.test(key)) next.set(key, at);
      chosen = next;
    },
    forget() { chosen = new Map(); },

    /** Changes the screen; how: "up" and "down" for the player, "fade" for the rest. */
    turn(how, draw) {
      if (off() || !document.startViewTransition) { draw(); return; }
      document.documentElement.dataset.go = how;
      const t = document.startViewTransition(draw), mine = Motion.busy = {};
      t.finished.finally(() => { if (Motion.busy === mine) { Motion.busy = null; Motion.settled?.(); } }).catch(() => {});
      for (const p of [t.ready, t.finished, t.updateCallbackDone]) p.catch(() => {});
    },

    /** One soft appearance of nodes whose content has just been replaced. */
    appear(nodes, shift = 0, duration = 240) {
      if (off()) return;
      for (const x of nodes) x?.animate([{ opacity: .1, translate: `0 ${shift}px` }, { opacity: getComputedStyle(x).opacity, translate: '0 0' }], { duration, easing: 'ease-out' });
    },
    off: false,
    /** Set while one screen flows into another. */
    busy: null,
    /** Called when the new screen has come to rest. */
    settled: null,
  };
})();
