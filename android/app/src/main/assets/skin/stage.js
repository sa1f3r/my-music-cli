// Covers and visualizers of the themed screens, drawn from the live sound: the cover as a disc,
// a turning tile or still, in ASCII, pixels or HD, with the visualizer around or under it.
'use strict';
class Stage {
  constructor() {
    this.tex = this.blank();
    this.buf = document.createElement('canvas');
    this.low = document.createElement('canvas');
    this.angle = .3; this.speed = 0;
    this.bands = new Float32Array(32);
    this.scopes = [0, 1, 2].map(() => new Float32Array(256));
    this.pairs = [0, 1, 2].map(() => new Float32Array(1024));
    this.look = { v: '#fff', v2: '#fff', va: '#fff', hub: '#fff', bars: 28 };
    this.mode = { cover: 0, glyph: 2, visualizer: 0 };
    this.names = ['', ''];
    this.sheets = { full: {}, low: {} };
    this.progress = 0;
  }

  // ---- input ----

  /** 32 bands, 256 waveform points and 512 stereo pairs, one byte per character. */
  sound(data) {
    if (data.length < 1312) return;
    for (let i = 0; i < 32; i++) this.bands[i] = data.charCodeAt(i) / 255;
    // The two previous frames stay on screen as an afterglow.
    this.scopes.unshift(this.scopes.pop());
    this.pairs.unshift(this.pairs.pop());
    for (let i = 0; i < 256; i++) this.scopes[0][i] = data.charCodeAt(32 + i) / 127.5 - 1;
    for (let i = 0; i < 1024; i++) this.pairs[0][i] = data.charCodeAt(288 + i) / 127.5 - 1;
  }

  /** Same speed and easing as the terminal player (src/core/art.rs). */
  turn(dt, playing) {
    this.speed += ((playing ? .95 : 0) - this.speed) * (1 - Math.exp(-dt / .32));
    this.angle += this.speed * dt;
  }

  blank() {
    const c = document.createElement('canvas');
    c.width = c.height = 640;
    const g = c.getContext('2d', { willReadFrequently: true });
    const paint = g.createLinearGradient(0, 0, 640, 640);
    paint.addColorStop(0, '#3a5a68'); paint.addColorStop(1, '#152a34');
    g.fillStyle = paint; g.fillRect(0, 0, 640, 640);
    return c;
  }

  async load(url) {
    const wanted = this.wanted = url;
    let picture = null;
    try {
      const answer = await fetch(url);
      if (answer.ok) picture = await createImageBitmap(await answer.blob());
    } catch (e) { /* no cover: the blank one */ }
    if (this.wanted !== wanted) return;
    const tex = this.blank();
    if (picture) tex.getContext('2d').drawImage(picture, 0, 0, 640, 640);
    this.tex = tex;
    this.measure();
  }

  /** Main colours and brightness range of the cover. */
  measure() {
    const c = document.createElement('canvas');
    c.width = c.height = 24;
    const g = c.getContext('2d', { willReadFrequently: true });
    g.drawImage(this.tex, 0, 0, 24, 24);
    const d = g.getImageData(0, 0, 24, 24).data;
    const hues = Array.from({ length: 12 }, () => [0, 0, 0, 0]);
    const light = [];
    for (let i = 0; i < d.length; i += 4) {
      const [r, gr, b] = [d[i], d[i + 1], d[i + 2]];
      const max = Math.max(r, gr, b), e = max - Math.min(r, gr, b);
      light.push((r * .3 + gr * .6 + b * .1 + max) / 510);
      if (e < 12) continue;
      const h = max === r ? ((gr - b) / e + 6) % 6 : max === gr ? (b - r) / e + 2 : (r - gr) / e + 4;
      const bin = hues[Math.floor(h * 2) % 12];
      bin[0] += e; bin[1] += r * e; bin[2] += gr * e; bin[3] += b * e;
    }
    light.sort((a, b) => a - b);
    this.range = [light[23], light[545]];
    const top = hues.sort((a, b) => b[0] - a[0]).filter((h) => h[0] > 60).slice(0, 2)
      .map((h) => [h[1] / h[0], h[2] / h[0], h[3] / h[0]]);
    const main = top[0] || [150, 160, 170], second = top[1] || main;
    // Bright enough for a line on a dark screen, like the terminal's accents.
    const lift = (c) => { const k = 215 / Math.max(...c, 1); return c.map((v) => Math.min(255, v * Math.max(1, k) + 25)); };
    this.gradient = [lift(second), lift(main).map((v) => v * .4 + 150), lift(main)];
    this.edge = `rgb(${main.map((v) => Math.round(255 * Math.min(1, (v / 255) ** 2.2 * 1.25 + .2) ** .4545))})`;
  }

  band(i) { return this.bands[i & 31]; }
  wave(p, lag = 0) { return this.scopes[lag][Math.max(0, Math.min(255, Math.round(p * 255)))]; }

  // ---- frame ----

  draw(stage, strip) {
    if (!this.range) this.measure();
    const cover = stage && this.fit(stage), under = strip && this.fit(strip);
    if (cover) this.drawStage(cover);
    if (under) this.drawStrip(under);
  }

  fit(canvas) {
    const w = canvas.clientWidth, h = canvas.clientHeight;
    if (!w || !h) return null;
    const k = Math.min(2, window.devicePixelRatio || 1);
    if (canvas.width !== Math.round(w * k) || canvas.height !== Math.round(h * k)) {
      canvas.width = Math.round(w * k); canvas.height = Math.round(h * k);
    }
    const g = canvas.getContext('2d');
    g.setTransform(k, 0, 0, k, 0, 0);
    g.clearRect(0, 0, w, h);
    return { g, w, h };
  }

  drawStage({ g, w, h }) {
    const { cover, visualizer } = this.mode;
    const ring = visualizer === 3, rays = visualizer === 1, disc = cover === 0;
    const tape = this.look.tape && cover === 2;
    const A = Math.min(w, h), cx = w / 2, cy = h / 2;
    const S = tape
      ? Math.min(A * (ring ? .66 : rays ? .84 : 1.12), w * (rays ? .6 : .71))
      : A * (ring ? (disc ? .8 : .62) : rays ? .76 : .95);
    if (ring || rays) this.trace(g, w, h, (q) => {
      q.fillStyle = q.strokeStyle = this.look.va;
      if (ring) this.ring(q, cx, cy, A, tape); else if (disc) this.rays(q, cx, cy, A, S); else this.frame(q, cx, cy, A, S, tape);
    }, this.gradient);
    this.cover(g, cx, cy, S);
  }

  ring(q, cx, cy, A, wide) {
    for (const [lag, alpha, width] of [[1, .35, 2], [0, 1, 3]]) {
      q.globalAlpha = alpha; q.lineWidth = width; q.beginPath();
      for (let i = 0; i <= 240; i++) {
        // Both halves mirror each other, so the loop has no seam.
        const p = i / 240, r = A * (.445 + .05 * this.wave(p < .5 ? p * 2 : 2 - p * 2, lag)), f = p * 2 * Math.PI - Math.PI / 2;
        q.lineTo(cx + Math.cos(f) * r * (wide ? 1.42 : 1), cy + Math.sin(f) * r);
      }
      q.closePath(); q.stroke();
    }
    q.globalAlpha = 1;
  }

  rays(q, cx, cy, A, S) {
    for (let i = 0; i < 64; i++) {
      q.save(); q.translate(cx, cy); q.rotate(i / 64 * 2 * Math.PI - Math.PI / 2);
      q.fillRect(S / 2 + A * .015, -A * .0125, A * (.012 + .095 * this.band(i < 32 ? i : 63 - i)), A * .025);
      q.restore();
    }
  }

  frame(q, cx, cy, A, S, wide) {
    const side = S * (this.mode.cover === 1 ? 1 : .9);
    for (let k = 0; k < 4; k++) {
      const T = wide ? (k % 2 ? S * .86 : S * 1.38) : side, O = wide ? (k % 2 ? S * 1.38 : S * .86) : side;
      const n = Math.round(T / (A * .045)), u = T / n;
      q.save(); q.translate(cx, cy); q.rotate(k * Math.PI / 2);
      for (let i = 0; i < n; i++) {
        const l = A * (.012 + .1 * this.band(Math.floor((k % 2 ? n - 1 - i : i) * 32 / n)));
        q.fillRect(-T / 2 + i * u + u * .15, -O / 2 - A * .025 - l, u * .7, l);
      }
      q.restore();
    }
  }

  drawStrip({ g, w, h }) {
    const kind = this.mode.visualizer, colours = this.look.colourful ? this.gradient : null;
    if (kind === 0 && this.mode.glyph === 0) { this.barsOfText(g, w, h, colours); return; }
    this.trace(g, w, h, (q) => {
      q.fillStyle = q.strokeStyle = this.look.v;
      if (kind === 0) this.bars(q, w, h); else if (kind === 2) this.line(q, w, h); else if (kind === 4) this.vector(q, w, h);
    }, colours);
  }

  bars(q, w, h) {
    const { bars: n, step, v, v2 } = this.look, dots = this.look.dots;
    const u = dots ? Math.floor(w / n / 3) * 3 : w / n, left = Math.floor((w - n * u) / 6) * 3, base = dots ? Math.floor(h / 3) * 3 : h;
    for (let i = 0; i < n; i++) {
      const H = (h - 6) * this.band(Math.floor(i * 32 / n));
      if (step) for (let y = 0; y < Math.max(1, H / step); y++) {
        q.fillStyle = y * step > h * .62 ? v2 : v;
        q.fillRect(left + i * u + (dots ? 0 : 1), base - (y + 1) * step + 1.5, u - (dots ? 3 : 2.5), step - (dots ? 3 : 1.5));
      } else { q.beginPath(); q.roundRect(i * u + 2, h - Math.max(6, H), u - 4, Math.max(6, H), 6); q.fill(); }
    }
  }

  barsOfText(g, w, h, colours) {
    const fw = 7, fh = 10, n = Math.floor(w / fw / 3), rows = Math.floor(h / fh), left = (w - n * fw * 3 + fw) / 2;
    g.font = '700 11px monospace'; g.textAlign = 'center'; g.textBaseline = 'middle';
    for (let i = 0; i < n; i++) {
      const H = Math.max(.35, this.band(Math.floor(i * 32 / n)) * rows);
      g.fillStyle = colours ? this.blend(colours, i / n) : this.look.v;
      for (let y = 0; y < H; y++) {
        const c = Stage.GLYPHS[H - y >= 1 ? Math.min(9, 6 + Math.floor(y / rows * 4)) : 1 + Math.floor((H - y) * 6)];
        g.fillText(c, left + (i * 3 + .5) * fw, h - (y + .5) * fh);
        g.fillText(c, left + (i * 3 + 1.5) * fw, h - (y + .5) * fh);
      }
    }
  }

  line(q, w, h) {
    q.globalAlpha = .22;
    if (this.look.dots) { q.globalAlpha = .6; for (let x = 0; x < w; x += 12) q.fillRect(x, Math.floor(h / 6) * 3, 3, 3); } else {
      const cell = h / 4;
      for (let y = 0; y <= 4; y++) q.fillRect(0, Math.min(h - 1, y * cell), w, 1);
      for (let x = w / 2 % cell; x < w; x += cell) q.fillRect(x, 0, 1, h);
    }
    for (const [lag, alpha] of [[2, .22], [1, .45], [0, 1]]) {
      q.globalAlpha = alpha; q.lineWidth = this.look.dots ? 3.5 : 2.5; q.lineJoin = 'round'; q.beginPath();
      for (let i = 0; i <= 200; i++) q.lineTo(i / 200 * w, h / 2 - (h / 2 - 3) * this.wave(i / 200, lag));
      q.stroke();
    }
    q.globalAlpha = 1;
  }

  vector(q, w, h) {
    const R = Math.min(w, h) / 2 - 2;
    q.save(); q.translate(w / 2, h / 2); q.lineWidth = 1; q.globalAlpha = .35;
    if (this.look.dots) for (let d = -R; d <= R; d += 12) { q.fillRect(d, 0, 3, 3); q.fillRect(0, d, 3, 3); }
    else { q.strokeRect(-R, -R, 2 * R, 2 * R); q.beginPath(); for (const [x, y] of [[1, 1], [1, -1], [0, 1], [1, 0]]) { q.moveTo(-x * R, -y * R); q.lineTo(x * R, y * R); } q.stroke(); }
    q.lineJoin = 'round';
    if (this.mode.glyph === 1) {
      // Lines this thick would fuse into a blot: every sample is a pixel of its own.
      const xy = this.pairs[0], snap = (v, half) => Math.floor((half + v) / 3) * 3 - half;
      q.globalAlpha = 1;
      for (let i = 0; i < 1024; i += 2) q.fillRect(snap((xy[i + 1] - xy[i]) * .53 * R, w / 2), snap(-(xy[i] + xy[i + 1]) * .53 * R, h / 2), 3, 3);
      q.restore();
      return;
    }
    for (const [lag, alpha, width] of [[2, .16, 1.5], [1, .32, 1.5], [0, .22, 5], [0, 1, 1.6]]) {
      const xy = this.pairs[lag];
      q.globalAlpha = alpha; q.lineWidth = width; q.beginPath();
      // Mono is a vertical line, wide stereo spreads out (src/ui/scope.rs).
      for (let i = 0; i < 1024; i += 4) q.lineTo((xy[i + 1] - xy[i]) * .53 * R, -(xy[i] + xy[i + 1]) * .53 * R);
      q.stroke();
    }
    q.restore(); q.globalAlpha = 1;
  }

  /** Draws a visualizer the way the cover is drawn: lit dots, big pixels or a smooth line. */
  trace(g, w, h, paint, colours) {
    const glyph = this.mode.glyph;
    if (glyph === 2) { paint(g); return; }
    const k = glyph === 0 ? 3.4 : 3, b = this.low;
    b.width = Math.ceil(w / k); b.height = Math.ceil(h / k);
    const q = b.getContext('2d', { willReadFrequently: true });
    q.setTransform(1 / k, 0, 0, 1 / k, 0, 0);
    paint(q);
    const image = q.getImageData(0, 0, b.width, b.height), d = image.data;
    if (glyph === 1) {
      for (let i = 3; i < d.length; i += 4) d[i] = d[i] > 95 ? 255 : 0;
      q.putImageData(image, 0, 0);
      g.imageSmoothingEnabled = false; g.drawImage(b, 0, 0, b.width * k, b.height * k); g.imageSmoothingEnabled = true;
      return;
    }
    for (let x = 0; x < b.width; x++) {
      const column = colours && this.blend(colours, x / b.width);
      for (let y = 0; y < b.height; y++) {
        const i = (y * b.width + x) * 4, a = d[i + 3];
        if (a < 34) continue;
        g.globalAlpha = Math.min(1, a / 150);
        g.fillStyle = column || `rgb(${d[i]},${d[i + 1]},${d[i + 2]})`;
        g.beginPath(); g.arc((x + .5) * k, (y + .5) * k, 1.35, 0, 7); g.fill();
      }
    }
    g.globalAlpha = 1;
  }

  blend(colours, p) {
    const f = Math.max(0, Math.min(.999, p)) * (colours.length - 1), i = Math.floor(f), u = f - i;
    return `rgb(${colours[i].map((v, j) => Math.round(v + (colours[i + 1][j] - v) * u))})`;
  }

  // ---- cover ----

  cover(g, cx, cy, S) {
    const glyph = this.mode.glyph;
    if (glyph === 2) { g.save(); g.translate(cx, cy); this.paint(g, S); g.restore(); return; }
    const text = glyph === 0, small = S < 130;
    const h = S * 1.06, w = h * (this.look.tape && this.mode.cover === 2 ? 1.36 : 1);
    const cols = text ? Math.floor(w / (small ? 3.4 : 5)) : Math.round(w / (small ? 2.5 : 5));
    const rows = text ? Math.floor(h / (small ? 5.4 : 7.8)) : Math.round(h / (small ? 2.5 : 5));
    const b = this.buf;
    b.width = cols; b.height = rows;
    const q = b.getContext('2d', { willReadFrequently: true });
    q.setTransform(cols / w, 0, 0, rows / h, cols / 2, rows / 2);
    q.imageSmoothingQuality = 'high';
    this.paint(q, S);
    if (!text) {
      g.imageSmoothingEnabled = false; g.drawImage(b, cx - w / 2, cy - h / 2, w, h); g.imageSmoothingEnabled = true;
      return;
    }
    const shot = q.getImageData(0, 0, cols, rows), d = shot.data;
    const lo = Math.min(.3, this.range[0] * .62), hi = Math.max(lo + .25, this.range[1] * .96);
    // Three thousand signs a frame: written row by row in one colour, then tinted all at once
    // with the little picture itself, one pixel per sign.
    const cw = w / cols, ch = h / rows, k = Math.min(2, window.devicePixelRatio || 1);
    const layer = this.signs ??= document.createElement('canvas');
    layer.width = Math.ceil(w * k); layer.height = Math.ceil(h * k);
    const m = layer.getContext('2d');
    m.setTransform(k, 0, 0, k, 0, 0);
    m.font = `700 ${small ? 5.8 : 8.4}px monospace`; m.textBaseline = 'middle'; m.fontKerning = 'none'; m.fillStyle = '#fff';
    const wide = m.measureText('0').width;
    m.letterSpacing = `${cw - wide}px`;
    for (let y = 0, i = 0; y < rows; y++) {
      let line = '';
      for (let x = 0; x < cols; x++, i += 4) {
        if (d[i + 3] < 90) { line += ' '; continue; }
        const max = Math.max(d[i], d[i + 1], d[i + 2]);
        const L = ((d[i] * .3 + d[i + 1] * .6 + d[i + 2] * .1 + max) / 510 - lo) / (hi - lo);
        line += Stage.GLYPHS[Math.max(1, Math.min(9, 1 + L * 9.5 | 0))];
        for (let c = 0; c < 3; c++) d[i + c] = d[i + c] * 1.3 + 18;
        d[i + 3] = 255;
      }
      if (line.trim()) m.fillText(line, (cw - wide) / 2, (y + .5) * ch);
    }
    q.setTransform(1, 0, 0, 1, 0, 0);
    q.putImageData(shot, 0, 0);
    m.globalCompositeOperation = 'source-in';
    m.imageSmoothingEnabled = false;
    m.drawImage(b, 0, 0, w, h);
    g.drawImage(layer, cx - w / 2, cy - h / 2, layer.width / k, layer.height / k);
  }

  paint(g, S) {
    const kind = this.mode.cover;
    g.save();
    if (kind === 0) this.disc(g, S / 2);
    else if (kind === 1 && this.look.tape) this.caseTurning(g, S);
    else if (kind === 1) this.box(g, this.tex, .94, .94, .085, S / 2 / 1.31, this.edge);
    else if (this.look.tape) this.cassette(g, S * 1.36);
    else {
      const T = S * .88, b = this.band(1);
      g.fillStyle = this.look.va;
      for (let i = 3; i > 0; i--) { const d = S * .02 * i * (.6 + b); g.globalAlpha = .1 + .12 * b; g.fillRect(-T / 2 - d, -T / 2 - d, T + 2 * d, T + 2 * d); }
      g.globalAlpha = 1; g.drawImage(this.tex, -T / 2, -T / 2, T, T);
    }
    g.restore();
  }

  disc(g, R) {
    const circle = (r, colour) => { g.beginPath(); g.arc(0, 0, r, 0, 7); g.fillStyle = colour; g.fill(); };
    circle(R, '#0b1013');
    g.save(); g.beginPath(); g.arc(0, 0, R * .97, 0, 7); g.clip(); g.rotate(this.angle); g.drawImage(this.tex, -R, -R, 2 * R, 2 * R); g.restore();
    if (R > 40) {
      g.lineWidth = 1; g.strokeStyle = 'rgba(8,20,26,.28)';
      for (let r = .3; r < .96; r += .085) { g.beginPath(); g.arc(0, 0, R * r, 0, 7); g.stroke(); }
      g.fillStyle = 'rgba(255,255,255,.13)';
      for (const f of [.5, 3.64]) { g.beginPath(); g.moveTo(0, 0); g.arc(0, 0, R * .97, f, f + .34); g.fill(); }
    }
    circle(R * .075, this.look.hub); circle(Math.max(1, R * .02), '#0b1013');
  }

  /** A box turning in front of a camera, as in src/core/art.rs (sample_spin_3d). */
  box(g, front, hx, hy, hz, K, edge, back, spine) {
    const cam = 3.35, c = Math.cos(this.angle), s = Math.sin(this.angle), step = 1 / g.getTransform().a;
    const scale = (lx, lz) => cam / (cam + lx * s - lz * c);
    const corner = (lx, lz) => { const k = scale(lx, lz); return [(lx * c + lz * s) * k * K, hy * k * K]; };
    const shade = (a, b, alpha) => {
      g.fillStyle = `rgba(4,10,14,${alpha.toFixed(3)})`; g.beginPath();
      g.moveTo(a[0], -a[1]); g.lineTo(b[0], -b[1]); g.lineTo(b[0], b[1]); g.lineTo(a[0], a[1]); g.fill();
    };
    const columns = (picture, from, to, place) => {
      for (let x = Math.min(from, to), end = Math.max(from, to); x < end; x += step) {
        const [u, k] = place(Math.min(end, x + step / 2) / K);
        g.drawImage(picture, Math.max(0, Math.min(picture.width - 1, u * picture.width)), 0, 1, picture.height, x, -hy * k * K, Math.min(step * 1.5, end - x), 2 * hy * k * K);
      }
    };
    const clamp = (v, m) => Math.max(-m, Math.min(m, v));
    const side = -cam * s > hx ? 1 : -cam * s < -hx ? -1 : 0;
    if (side) {
      const lx = side * hx, a = corner(lx, hz), b = corner(lx, -hz);
      g.fillStyle = edge; g.beginPath(); g.moveTo(a[0], -a[1]); g.lineTo(b[0], -b[1]); g.lineTo(b[0], b[1]); g.lineTo(a[0], a[1]); g.fill();
      if (spine) {
        columns(spine, a[0], b[0], (x) => { const lz = clamp((x * (cam + lx * s) - lx * c * cam) / (s * cam + x * c), hz); return [.5 - side * lz / hz / 2, scale(lx, lz)]; });
        shade(a, b, .42 * (1 - Math.abs(s)));
      }
    }
    const face = cam * c > hz ? 1 : cam * c < -hz ? -1 : 0;
    if (!face) return;
    const lz = face * hz, a = corner(-hx, lz), b = corner(hx, lz);
    columns(face < 0 && back || front, a[0], b[0], (x) => { const lx = clamp((x * (cam - lz * c) - lz * s * cam) / (c * cam - x * s), hx); return [.5 + face * lx / hx / 2, scale(lx, lz)]; });
    const lit = face > 0 ? .35 + .72 * Math.abs(c) : (.28 + .58 * Math.abs(c)) * .85;
    shade(a, b, 1 - Math.min(1, lit) ** .4545);
  }

  // ---- cassette deck ----

  cassette(g, W) {
    const plate = (x, y, w, h, r, colour) => { g.fillStyle = colour; g.beginPath(); g.roundRect(x, y, w, h, r); g.fill(); };
    const dot = (x, y, r, colour) => { g.fillStyle = colour; g.beginPath(); g.arc(x, y, r, 0, 7); g.fill(); };
    g.save(); g.scale(W / 350, W / 350); g.translate(-175, -107);
    plate(0, 0, 350, 214, 12, '#30373a'); plate(3, 3, 344, 208, 10, '#1f2426');
    g.save(); g.beginPath(); g.roundRect(16, 12, 318, 154, 7); g.clip(); g.drawImage(this.tex, 0, 200, 640, 310, 16, 12, 318, 154); g.restore();
    plate(82, 118, 186, 44, 22, '#11181a'); plate(130, 123, 90, 34, 3, '#4a3226'); plate(130, 123, 22 + 18 * (1 - this.progress), 34, 3, '#2a1a12');
    for (const x of [106, 244]) {
      dot(x, 140, 19, '#f4f5f1');
      g.save(); g.translate(x, 140); g.scale(.78, .78); g.rotate(this.angle * 1.6);
      dot(0, 0, 18, '#1b2022'); g.fillStyle = '#f4f5f1';
      for (let i = 0; i < 6; i++) { g.rotate(Math.PI / 3); g.fillRect(-3, -19, 6, 9); }
      dot(0, 0, 6, '#f4f5f1'); g.restore();
    }
    g.fillStyle = '#3a4245'; g.beginPath(); g.moveTo(70, 212); g.lineTo(82, 174); g.lineTo(268, 174); g.lineTo(280, 212); g.fill();
    dot(112, 196, 6, '#d3d6d6'); dot(238, 196, 6, '#d3d6d6');
    g.restore();
  }

  /** The tape's case: cover card in front, title on the spine, the tape behind clear plastic. */
  caseTurning(g, S) {
    const K = S / 2 / 1.24;
    if (this.mode.glyph === 2) {
      const w = K * (.35 + .78 * Math.abs(Math.cos(this.angle)));
      g.save(); g.translate(0, S * .475); g.scale(1, .1);
      const shadow = g.createRadialGradient(0, 0, 0, 0, 0, w);
      shadow.addColorStop(0, 'rgba(0,0,0,.55)'); shadow.addColorStop(1, 'rgba(0,0,0,0)');
      g.fillStyle = shadow; g.beginPath(); g.arc(0, 0, w, 0, 7); g.fill(); g.restore();
    }
    // Signs and big pixels are put together in ordinary memory. Sheets kept by the graphics chip would
    // travel back from it for every column (ten frames a second), so these modes have small sheets of their own.
    const low = this.mode.glyph !== 2, key = this.names.join('\n') + low;
    if (this.caseOf !== this.tex || this.caseKey !== key) { this.caseOf = this.tex; this.caseKey = key; this.cards(low); }
    const back = this.sheet('back', 480, 624, low);
    back.fillStyle = '#7d8b92'; back.fillRect(0, 0, 480, 624);
    back.save(); back.translate(240, 312); back.rotate(Math.PI / 2); this.cassette(back, 590); back.restore();
    back.fillStyle = 'rgba(255,255,255,.12)'; back.beginPath(); back.moveTo(0, 0); back.lineTo(300, 0); back.lineTo(0, 390); back.fill();
    this.rim(back, 480, 624);
    const { front, back: tape, spine } = this.sheets[low ? 'low' : 'full'];
    this.box(g, front, .75, .975, .17, K, '#f4f5f1', tape, spine);
  }

  sheet(name, w, h, low) {
    const k = low ? .25 : 1, set = this.sheets[low ? 'low' : 'full'];
    const c = set[name] ??= Object.assign(document.createElement('canvas'), { width: Math.round(w * k), height: Math.round(h * k) });
    const g = c.getContext('2d', { willReadFrequently: !!low });
    g.imageSmoothingQuality = low ? 'medium' : 'low';
    g.setTransform(k, 0, 0, k, 0, 0); g.clearRect(0, 0, w, h);
    return g;
  }

  rim(g, w, h) { g.strokeStyle = 'rgba(255,255,255,.6)'; g.lineWidth = 8; g.strokeRect(4, 4, w - 8, h - 8); }

  cards(low) {
    const [artist, album] = this.names, font = '"Roboto Condensed", sans-serif';
    const f = this.sheet('front', 480, 624, low);
    f.fillStyle = '#f4f5f1'; f.fillRect(0, 0, 480, 624); f.drawImage(this.tex, 0, 0, 480, 480);
    f.fillStyle = '#ff5a1f'; f.fillRect(0, 480, 480, 16);
    f.fillStyle = '#1c1f20'; f.textBaseline = 'alphabetic'; f.textAlign = 'left';
    f.font = `700 52px ${font}`; f.fillText(artist, 22, 550, 380); f.font = `500 34px ${font}`; f.fillText(album, 22, 596, 380);
    f.font = `700 84px ${font}`; f.fillText('A', 412, 592);
    const gloss = f.createLinearGradient(0, 0, 480, 624);
    for (const [at, alpha] of [[0, .34], [.3, .05], [.301, 0], [1, 0]]) gloss.addColorStop(at, `rgba(255,255,255,${alpha})`);
    f.fillStyle = gloss; f.fillRect(0, 0, 480, 624); this.rim(f, 480, 624);
    const s = this.sheet('spine', 110, 624, low);
    s.fillStyle = '#f4f5f1'; s.fillRect(0, 0, 110, 624); s.fillStyle = '#ff5a1f'; s.fillRect(0, 0, 110, 58); s.fillRect(0, 600, 110, 24);
    s.save(); s.translate(55, 78); s.rotate(Math.PI / 2); s.fillStyle = '#1c1f20'; s.textAlign = 'left'; s.textBaseline = 'middle';
    s.font = `700 58px ${font}`; s.fillText([artist, album].filter(Boolean).join(' · '), 0, 4, 505); s.restore();
  }
}
Stage.GLYPHS = ' .:-=+*#%@';
