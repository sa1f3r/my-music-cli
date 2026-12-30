// Knobs and sliders for volume and speed, the plate with the value over the cover, holding a button.
'use strict';
const Knobs = (() => {
  // What is set: range, the value it returns to, degrees of the knob's mark for a value and back.
  // It clicks from one five to the next.
  const STEP = 5, WAY = 10;
  const KINDS = {
    vol: { min: 0, max: 100, home: 100, turn: (v) => v * 2.7 - 135, back: (a) => (a + 135) / 2.7 },
    speed: { min: 50, max: 200, home: 100, turn: (v) => (v - 100) * (v < 100 ? 2.7 : 1.35), back: (a) => 100 + a / (a < 0 ? 2.7 : 1.35) },
  };
  let held = null, hud = null, hideAt = 0, onTurn = null, repeat = 0, whenGone = null;
  const clamp = (v, a, b) => Math.max(a, Math.min(b, v));

  /**
   * A knob taken by its edge turns with the finger, degree for degree, around its own centre: how
   * round the path is or how far it strays does not matter. In the very centre there is nothing to
   * turn by, so a finger put there pulls: up or right is more. It turns as well once it has come
   * out and gone round.
   */
  class Hand {
    constructor(e, box) {
      this.cx = box.left + box.width / 2; this.cy = box.top + box.height / 2; this.r = Math.max(24, box.width / 2);
      this.x = e.clientX - this.cx; this.y = e.clientY - this.cy;
      this.round = Math.hypot(this.x, this.y) > this.r * .3;
      this.wound = 0; this.dx = this.dy = 0; this.axis = '';
    }
    /** Moves the mark at `angle` of a knob of this kind; returns its new angle. */
    move(e, angle, k) {
      const x = e.clientX - this.cx, y = e.clientY - this.cy, near = Math.min(Math.hypot(x, y), Math.hypot(this.x, this.y)) / this.r;
      const turn = Math.atan2(this.x * y - this.y * x, this.x * x + this.y * y) * 180 / Math.PI, dx = x - this.x, dy = y - this.y;
      this.x = x; this.y = y;
      // Near the centre a tremble is half a turn: it counts for little.
      if (this.round) return clamp(angle + turn * Math.min(1, (near / .4) ** 2), -135, 135);
      if (near > .45) this.wound += turn;
      if (Math.abs(this.wound) > 45) { this.round = true; return angle; }
      this.dx += dx; this.dy += dy;
      // The first few points tell the way; a pull does not change it half way.
      if (!this.axis) { if (Math.hypot(this.dx, this.dy) < 6) return angle; this.axis = Math.abs(this.dx) * 1.3 > Math.abs(this.dy) ? 'x' : 'y'; }
      return k.turn(clamp(k.back(angle) + (this.axis === 'x' ? dx : -dy) / WAY * STEP, k.min, k.max));
    }
  }

  /** A long slider: it moves as far as the finger does, wherever it was taken; a tap brings it there. */
  class Slide {
    constructor(e, box) { this.box = box; this.from = this.x = e.clientX; this.y = e.clientY; this.moved = this.left = false; }
    move(e, value, k) {
      const dx = e.clientX - this.x;
      if (Math.abs(e.clientY - this.y) > 14) this.left = true;
      if (!this.moved && Math.abs(e.clientX - this.from) < 6) return value;
      this.moved = true; this.x = e.clientX;
      return clamp(value + dx / this.box.width * (k.max - k.min), k.min, k.max);
    }
    tap(k) { return this.moved || this.left ? null : clamp(k.min + (this.x - this.box.left) / this.box.width * (k.max - k.min), k.min, k.max); }
  }

  function grab(e) {
    const knob = e.target.closest?.('[data-kn]');
    if (!knob || held || e.button > 0) return;
    const kind = knob.dataset.kn, k = KINDS[kind], slide = 'sl' in knob.dataset, shown = onTurn.value(kind), box = knob.getBoundingClientRect();
    // `at` is where the hand has brought it: degrees of a knob, the value of a slider.
    held = { kind, k, slide, hand: slide ? new Slide(e, box) : new Hand(e, box), pointer: e.pointerId, at: slide ? shown : k.turn(shown), shown, knob };
    try { knob.setPointerCapture(e.pointerId); } catch (x) { /* a test's own event */ }
    knob.classList.add('held');
    onTurn.start(kind, shown);
  }

  function pull(e) {
    if (!held || e.pointerId !== held.pointer) return;
    const { k, slide, hand } = held, all = e.getCoalescedEvents?.();
    for (const step of all?.length ? all : [e]) {
      held.at = hand.move(step, held.at, k);
      const exact = slide ? held.at : k.back(held.at);
      // It leaves a five only when the hand is well on its way to the next: no flutter in between.
      if (Math.abs(exact - held.shown) < STEP * .6 && exact !== k.min && exact !== k.max) continue;
      put(Math.round(exact / STEP) * STEP);
    }
    e.preventDefault();
  }
  function put(value) {
    if (value === held.shown) return;
    held.shown = value;
    onTurn.move(held.kind, value, value === held.k.home);
  }

  function drop(e) {
    if (!held || e.pointerId !== held.pointer) return;
    held.knob.classList.remove('held');
    const tap = e.type === 'pointerup' && held.slide ? held.hand.tap(held.k) : null;
    if (tap !== null) put(Math.round(tap / STEP) * STEP);
    const { kind, shown } = held;
    held = null;
    onTurn.end(kind, shown);
  }

  return {
    KINDS,
    start(root, hooks) {
      onTurn = hooks;
      root.addEventListener('pointerdown', grab);
      root.addEventListener('pointermove', pull);
      for (const x of ['pointerup', 'pointercancel']) root.addEventListener(x, drop);
      hud = document.createElement('div');
      hud.id = 'hud'; hud.setAttribute('aria-hidden', 'true');
      hud.innerHTML = '<small></small><b></b><span><i></i></span>';
      root.append(hud);
      // A button held down goes on by itself.
      const stop = () => { clearInterval(repeat); clearTimeout(repeat); };
      root.addEventListener('pointerdown', (e) => {
        const button = e.target.closest?.('[data-rep]');
        if (!button) return;
        stop();
        repeat = setTimeout(() => { repeat = setInterval(() => hooks.again(button.dataset.rep), 90); }, 380);
      });
      for (const x of ['pointerup', 'pointercancel', 'pointerleave']) root.addEventListener(x, stop, true);
    },
    get held() { return held?.kind || null; },
    /** Lets go of the knob: the screen it belongs to has left. */
    cancel() { if (held) drop({ pointerId: held.pointer }); hud?.classList.remove('on'); whenGone?.(); },

    /** The plate over the middle of the cover: `share` 0..1 fills its line. */
    show(label, value, share, look, over) {
      if (!hud || !over) return;
      const box = over.getBoundingClientRect(), home = hud.parentNode.getBoundingClientRect();
      if (!hud.classList.contains('on')) hud.className = `on ${look}`;
      hud.style.left = box.left - home.left + box.width / 2 + 'px'; hud.style.top = box.top - home.top + box.height / 2 + 'px';
      const [small, big, bar] = hud.children;
      if (small.textContent !== label) small.textContent = label;
      if (big.textContent !== value) big.textContent = value;
      bar.firstChild.style.width = Math.max(0, Math.min(1, share)) * 100 + '%';
      hideAt = 0;
    },
    /** Lets the plate go in a moment; returns true while it is still there. */
    hide(after = 550) { hideAt = performance.now() + after; setTimeout(() => { if (hideAt && performance.now() >= hideAt - 5) { hud.classList.remove('on'); whenGone?.(); } }, after); },
    gone(f) { whenGone = f; },
    /** Its place on the page while it is seen, or null. */
    place() { return hud?.classList.contains('on') ? hud : null; },
  };
})();
