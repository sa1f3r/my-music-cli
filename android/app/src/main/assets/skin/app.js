// The themed screens: takes the player's state from the Rust engine (src/skin.rs) through
// `Phone`, lays it out with the chosen theme (themes/*.html) and sends commands back.
'use strict';
const App = (() => {
  const THEMES = [['deck', 'Дека'], ['pixel', 'Пиксель'], ['turntable', 'Вертушка'], ['console', 'Консоль'], ['terminal', 'Терминал']];
  const PALETTES = [['classic', 'Классика'], ['dark', 'Тёмная'], ['soft', 'Мягкая'], ['evening', 'Вечерняя']];
  const COVERS = ['диск', 'плитка', 'статика'], GLYPHS = ['ascii', 'pixel', 'hd'];
  const VISUALIZERS = ['столбики', 'вокруг', 'осцилл.', 'кольцо', 'вектор', 'выкл'];
  const FOLDER = 'data:image/svg+xml,' + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 40"><rect width="40" height="40" fill="#35586a"/><path d="M8 12h9l3 4h12v14H8z" fill="#ffd98a"/></svg>');

  // What the engine says, and what only the screen knows.
  const S = { player: {}, lyrics: { kind: 'none', lines: [] }, rows: [], local: { crumbs: [] }, youtube: { shelves: [], moods: [] }, radio: { stations: [] }, settings: {} };
  const V = { page: 'list', text: false, top: 0, height: 700, line: 60, columns: 1 };
  const stage = new Stage();
  let rev = 0, theme = '', palette = -1, look = {}, view = null, screen = '', heardAt = 0, tops = {}, typing = 0;

  const send = (what, value, more) => Phone.command(JSON.stringify({ do: what, value, ...more }));
  const act = (what, value) => () => { send(what, value); poll(); };
  const show = (page) => () => { if (page === 'settings') send('settings'); V.page = page; render(); };
  const clock = (ms) => { const s = Math.max(0, Math.floor(ms / 1000)); const m = Math.floor(s / 60); return (m >= 60 ? Math.floor(m / 60) + ':' + String(m % 60).padStart(2, '0') : m) + ':' + String(s % 60).padStart(2, '0'); };
  const picture = (id, side) => (id ? `/cover/${id}?s=${side}` : '');
  const remote = (url) => (url ? '/thumb?u=' + encodeURIComponent(url.replace(/=w\d+-h\d+/, '=w320-h320').replace(/=s\d+/, '=s320')) : '');

  // ---- time: the engine reports ten times a second, in between it is counted here ----

  const playing = () => S.player.state === 'playing';
  const speed = () => (S.player.live ? 1 : (S.player.speed || 100) / 100);
  const position = () => {
    const p = S.player, now = (p.pos || 0) + (playing() ? (performance.now() - heardAt) * speed() : 0);
    return Math.min(now, p.dur || now);
  };

  // ---- lyrics ----

  let words = [], wordsOf = -2;
  function lyricValues(ms) {
    const { kind, lines } = S.lyrics, synced = kind === 'synced', has = lines.length > 0;
    let at = -1;
    if (synced) while (at + 1 < lines.length && lines[at + 1][0] <= ms) at++;
    if (at !== wordsOf || !synced) { wordsOf = at; words = synced && at >= 0 ? lines[at][1].split(/\s+/).filter(Boolean).map((x) => ({ x: x + ' ', on: false })) : []; }
    if (words.length) {
      // Words take time by their length, like the terminal's karaoke (src/ui/zen_view.rs).
      const start = lines[at][0], end = Math.max(start + 400, (lines[at + 1] || [S.player.dur || start + 3500])[0]);
      const done = Math.min(1, (ms - start) / Math.min(end - start, 7500)), total = words.reduce((n, w) => n + w.x.length, 0);
      let sum = 0;
      const now = words.map((w) => { const on = sum <= done * total; sum += w.x.length; return on; });
      if (now.some((on, i) => on !== words[i].on)) words = words.map((w, i) => ({ x: w.x, on: now[i] }));
    }
    const wanted = S.player.showLyrics && has;
    return {
      lyr: wanted, noLyr: !wanted, hasText: has, lyrOn: !!S.player.showLyrics, words,
      lPrev: synced && at > 0 ? lines[at - 1][1] : '', lCur: synced && at >= 0 ? lines[at][1] || '♪' : synced ? '♪' : 'Текст песни', noWords: !words.length,
      lNext: !synced ? 'нажми, чтобы открыть' : at + 1 < lines.length ? lines[at + 1][1] : '', lineAt: at,
    };
  }
  let sheet = [], sheetOf = null, sheetAt = -9;
  function sheetLines(at) {
    if (sheetOf !== S.lyrics || sheetAt !== at) {
      sheetOf = S.lyrics; sheetAt = at;
      const synced = S.lyrics.kind === 'synced';
      sheet = S.lyrics.lines.map(([ms, x], i) => ({ x: x || '♪', on: synced ? i === at : null, go: () => { if (synced) act('seek', ms)(); } }));
      if (!sheet.length) sheet = [{ x: S.lyrics.kind === 'loading' ? 'ищу текст…' : 'текста нет', on: null, go() {} }];
    }
    return sheet;
  }

  // ---- lists: only the rows on screen exist, a library can have thousands ----

  let cut = {}, cutKey = '';
  function visibleRows() {
    const columns = V.columns, total = Math.ceil(S.rows.length / columns), spare = 4;
    const first = Math.max(0, Math.min(total - 1, Math.floor(V.top / V.line) - spare)), count = Math.ceil(V.height / V.line) + 2 * spare;
    const id = S.player.id, key = [S.rowsRev, first, count, columns, id, V.line].join();
    if (key !== cutKey) {
      cutKey = key;
      const from = first * columns;
      cut = {
        padTop: first * V.line, padBottom: Math.max(0, total - first - count) * V.line,
        tracks: S.rows.slice(from, from + count * columns).map(([kind, cover, title, sub, dur, index], i) => ({
          title, sub, n: String(from + i + 1).padStart(2, '0'), dur: dur ? clock(dur) : kind === 'track' ? '' : '›',
          img: cover ? picture(cover, 200) : FOLDER, on: kind === 'track' && cover === id && !!id,
          pick: act('row', index),
        })),
      };
    }
    return cut;
  }

  let tube = [], tubeOf = null, stations = [], stationsOf = null;
  function shelves() {
    if (tubeOf !== S.youtube || tube.id !== S.player.id) {
      tubeOf = S.youtube;
      tube = S.youtube.shelves.map((shelf, i) => ({
        title: shelf.title, more: shelf.more, load: act('ytMore', i),
        wide: S.youtube.covers ? '' : 'grid-template-columns:minmax(0,1fr);gap:0;padding:0',
        items: shelf.items.map(([id, title, sub, img, dur, saved], card) => ({
          title, sub, img: remote(img) || FOLDER, on: !!id && id === S.player.id,
          dur: saved ? '✓ скачано' : dur ? clock(dur) : id || S.youtube.covers ? '' : '›', pick: () => { send('ytOpen', i, { card }); poll(); },
        })),
      }));
      tube.id = S.player.id;
    }
    return tube;
  }
  function radio() {
    if (stationsOf !== S.radio) {
      stationsOf = S.radio;
      stations = S.radio.stations.map((s, i) => ({ title: s.name, sub: s.info, q: s.rate, on: s.playing, fav: s.favorite, star: s.favorite ? '★' : '☆', pick: act('station', i), favT: act('favorite', i) }));
    }
    return stations;
  }

  // ---- everything a theme can show ----

  const choice = (names, current, pick) => names.map((label, i) => ({ label, on: i === current, pick: pick(i) }));
  const memo = {};
  // Lists made on the spot are remade only when what they show changes.
  const keep = (name, key, make) => { const k = JSON.stringify(key); if (!memo[name] || memo[name].k !== k) memo[name] = { k, v: make() }; return memo[name].v; };

  function values() {
    const p = S.player, l = S.local, y = S.youtube, s = S.settings, ms = position(), dur = p.dur || 0, k = speed();
    const share = (V.seeking != null ? V.seeking / 10 : dur ? Math.round(ms / dur * 400) / 4 : 0) + '%', live = !!p.live, busy = p.state === 'buffering';
    const text = lyricValues(ms), kind = p.visualizer, place = l.place;
    const tab = p.tab === 'youtube' ? 1 : p.tab === 'radio' ? 2 : 0;
    const search = tab === 0 ? l.search : undefined;
    const station = radio().find((x) => x.on);
    return {
      palC: 'p' + Math.max(0, palette), click,
      // player
      title: p.title || 'Ничего не играет', artist: p.artist || (p.id ? '' : 'выбери трек в списке'), album: p.album || '', quality: [p.quality, p.showLyrics && p.id && !live && !S.lyrics.lines.length && (S.lyrics.kind === 'loading' ? 'ищу текст…' : 'без текста')].filter(Boolean).join(' · '),
      pos: p.place ? `${p.place[0]} из ${p.place[1]}` : live ? 'в эфире' : '', time: busy ? '…' : live ? 'эфир' : clock(ms / k), left: live || !dur ? '' : '-' + clock((dur - ms) / k),
      sec: dur ? Math.round(ms / dur * 400) * 2.5 : 0, secPct: share,
      seek: (e) => { V.seeking = +e.target.value; }, seekEnd: (e) => { V.seeking = null; if (dur) act('seek', Math.round(e.target.value / 1000 * dur))(); },
      playing: playing() || busy, paused: !playing() && !busy, playLabel: playing() ? 'Пауза' : 'Играть', toggle: act('toggle'),
      nx: act('next'), pv: act('previous'), b10: act('skip', -10000), f10: act('skip', 10000),
      vol: p.volume ?? 0, volPct: (p.volume ?? 0) + '%', volDeg: `rotate(${(p.volume ?? 0) * 2.7 - 135}deg)`, setVol: (e) => act('volume', +e.target.value)(),
      volUp: () => act('volume', Math.min(100, (p.volume ?? 0) + 5))(), volDn: () => act('volume', Math.max(0, (p.volume ?? 0) - 5))(),
      speed: p.speed ?? 100, speedPct: ((p.speed ?? 100) - 50) / 1.5 + '%', speedT: ((p.speed ?? 100) / 100).toFixed(2) + '×', setSpeed: (e) => act('speed', Math.round(e.target.value / 5) * 5)(), spR: act('speed', 100),
      shuffle: !!p.shuffle, shuffleT: act('shuffle'), rep: p.repeat > 0, repL: ['повтор', 'все', 'трек'][p.repeat || 0], repT: act('repeat'),
      canDl: p.download && p.download !== 'none', dl: p.download === 'busy' || p.download === 'done', dlL: { ready: 'скачать', busy: 'качаю…', done: 'скачано' }[p.download], dlT: act('download'),
      cvS: keep('cv', p.cover, () => choice(COVERS, p.cover, (i) => act('cover', i))), cm: keep('cm', p.glyph, () => choice(['ASCII', 'Pixel', 'HD'], p.glyph, (i) => act('glyph', i))),
      cvL: COVERS[p.cover], cvT: act('cover', (p.cover + 1) % 3), cmL: GLYPHS[p.glyph], cmT: act('glyph', (p.glyph + 1) % 3), vzL: VISUALIZERS[kind], vzT: act('visualizer'),
      cvDeg: `rotate(${p.cover * 50 - 50}deg)`, cmDeg: `rotate(${p.glyph * 50 - 50}deg)`, vzDeg: `rotate(${kind * 36 - 90}deg)`,
      arm: `rotate(${p.cover === 0 && p.id ? 4 + (dur ? Math.round(ms / dur * 170) / 10 : 0) : -14}deg)`,
      vec: kind === 4, line: kind === 0 || kind === 2, noStrip: kind === 1 || kind === 3 || kind === 5,
      ...text, lyrB: () => { V.text = false; act('lyrics')(); }, lyrA: p.showLyrics ? 'Убрать текст песни' : 'Показать текст песни',
      main: !V.text, full: V.text, txT: () => { V.text = !V.text; render(); }, lines: V.text ? sheetLines(text.lineAt) : [],
      // around the lists
      tabs: keep('tabs', [tab, V.page], () => choice(['Музыка', 'YouTube', 'Радио'], V.page === 'settings' ? -1 : tab, (i) => () => { V.page = 'list'; act('tab', ['local', 'youtube', 'radio'][i])(); render(); })),
      settingsOn: V.page === 'settings' ? 'page' : null, openSettings: show('settings'), openPlayer: show('player'), close: show('list'),
      views: keep('views', l.view, () => choice(['Треки', 'Альбомы', 'Артисты', 'Плейлисты'], l.view, (i) => () => { V.top = 0; act('view', i)(); })),
      q: search, setQ: (e) => { const q = e.target.value; clearTimeout(typing); typing = setTimeout(() => { V.top = 0; act('search', q)(); }, 150); },
      find: (e) => { e.preventDefault?.(); if (e.key && e.key !== 'Enter') return; clearTimeout(typing); send('search', e.target.value); act('submit')(); e.target.blur(); },
      now: keep('now', [p.id, p.title, p.artist], () => ({ title: p.title || 'Ничего не играет', artist: p.artist || (p.id ? '' : 'выбери трек'), img: picture(p.id, 200) || 'note.svg' })),
      inside: !!place, outside: !place, placeT: place?.title || '', placeS: place ? [place.subtitle, place.tracks].filter(Boolean).join(', ') : '', placeImg: picture(place?.cover, 400), hasTracks: place ? !/^0 /.test(place.tracks) : false,
      up: act('up'), playAll: () => { act('playAll')(); show('player')(); },
      sortL: l.sort, sortT: act('sort'), sortA: l.sortDown ? '↓' : '↑', sortD: act('sortDown'), sortable: l.view === 0 && !place,
      ...visibleRows(), none: !S.rows.length, noneT: l.scanning ? `сканирую папку… ${l.scanned}` : l.search ? 'ничего не найдено' : l.folder ? 'здесь нет треков' : 'выбери папку с музыкой в настройках',
      // YouTube
      yt: shelves(), ytT: y.title || '', ytBack: act('ytBack'), ytCan: !!y.back, ytMsg: y.message, ytSign: y.message && !y.signedIn && !/(…|\.\.\.)$/.test(y.message), wave: act('ytWave'), ytHome: y.root,
      covG: !!y.covers, covL: !y.covers, cov: keep('cov', y.covers, () => choice(['обложки', 'текст'], y.covers ? 0 : 1, (i) => () => { if ((i === 0) !== y.covers) act('streamView')(); })),
      chips: keep('chips', [y.section, y.signedIn, y.moods, y.root], () => [
        ...[['home', 'Главная'], ['explore', 'Обзор'], ...(y.signedIn ? [['library', 'Моё'], ['likes', 'Лайки']] : [])].map(([id, label]) => ({ label, on: y.section === id, pick: act('ytSection', id) })),
        ...(y.moods || []).map(([label, on], i) => ({ label, on, pick: act('ytMood', i) }))]),
      // radio
      stations: radio(), noStations: !radio().length, radioMsg: S.radio.busy ? 'ищу станции…' : 'ничего не найдено', onAir: station?.title || 'Радио', onAirQ: station?.q || '', onAirS: station ? 'в эфире' : 'выбери станцию',
      needle: (8 + 84 * (station ? radio().indexOf(station) / Math.max(1, radio().length - 1) : 0)) + '%',
      // settings
      themes: keep('themes', s.theme, () => THEMES.map(([id, label]) => ({ label, on: id === s.theme, pick: act('theme', id) }))),
      pals: keep('pals', [s.palette, look.swatches], () => PALETTES.map(([id, label], i) => ({ label, on: id === s.palette, pick: act('palette', id), a: look.swatches?.[i]?.[0], b: look.swatches?.[i]?.[1], c: look.swatches?.[i]?.[2] }))),
      snd: !!s.sounds, sndT: act('sounds'), upd: !!s.autoUpdate, updT: act('autoUpdate'), updS: s.update || '', updN: act('update'), pitch: !!s.keepPitch, pitchT: act('keepPitch'),
      fmt: keep('fmt', s.mp3, () => choice(['opus', 'mp3'], s.mp3 ? 1 : 0, (i) => () => { if ((i === 1) !== s.mp3) act('format')(); })),
      folder: s.folder || 'не выбрана', pickFolder: act('folder'), rescan: act('rescan'), device: s.device || 'системный', manyDevices: s.devices?.length > 0,
      nextDevice: () => { const all = ['', ...(s.devices || [])]; act('device', all[(all.indexOf(s.device || '') + 1) % all.length])(); },
      signL: s.signedIn ? 'Выйти из YouTube' : 'Войти в YouTube', signT: act(s.signedIn ? 'signOut' : 'signIn'), account: s.signedIn ? s.account : '', accountN: s.accountNote || '',
      path: s.picker?.path || '', places: keep('places', s.picker?.places, () => (s.picker?.places || []).map(([label, path]) => ({ label, pick: act('folderGo', path) }))),
      folders: keep('folders', s.picker?.children, () => (s.picker?.children || []).map((title, i) => ({ title, pick: act('folderEnter', i) }))), noFolders: !s.picker?.children?.length,
      folderUp: act('folderUp'), folderChoose: act('folderChoose'), folderClose: act('folderClose'),
      toast: V.toast || '',
    };
  }

  function wantedScreen() {
    if (S.settings.picker) return 'folders';
    if (V.page !== 'list') return V.page;
    if (S.player.tab === 'youtube' || S.player.tab === 'radio') return S.player.tab;
    return S.local.place?.kind === 'album' ? 'album' : S.local.view === 1 && !S.local.place ? 'albums' : 'tracks';
  }

  // ---- drawing ----

  const root = document.getElementById('screen');
  let templates = {}, canvases = {}, lastLine = -1, touchedText = 0;

  function render() {
    if (!templates.player) return;
    const next = wantedScreen(), where = next + JSON.stringify([S.local.view, S.local.crumbs]);
    if (screen !== next) {
      view?.remove(); view = null; screen = next; root.dataset.screen = next;
    }
    if (V.where !== where) {
      // Every list remembers where it was scrolled to.
      tops[V.where] = V.top; V.where = where; V.top = tops[where] || 0; V.restore = true;
    }
    V.columns = next === 'albums' ? look.columns || 2 : 1;
    const scope = values();
    if (!view) { view = View.mount(templates[next], root); watch(); }
    view.update(scope);
    bars(next);
    canvases = { stage: root.querySelector('[data-r=stage]'), strip: root.querySelector('[data-r=strip]') };
    wake();
    measureList();
    followLyrics(scope.lineAt);
  }

  // The system bars continue the screen: its top colour above, its bottom colour below.
  function bars(screen) {
    const css = getComputedStyle(root), foot = screen === 'player' ? '--footp' : '--foot', key = foot + palette + theme;
    if (V.bars === key) return;
    V.bars = key;
    Phone.bars(css.getPropertyValue('--bar').trim(), css.getPropertyValue(foot).trim());
  }

  function watch() {
    const list = root.querySelector('[data-list]');
    list?.addEventListener('scroll', () => { V.top = list.scrollTop; render(); }, { passive: true });
  }

  function measureList() {
    const list = root.querySelector('[data-list]');
    if (!list) return;
    V.height = list.clientHeight || V.height;
    const items = list.querySelector('[data-items]'), item = items?.children[0];
    if (item) {
      const line = item.getBoundingClientRect().height + (parseFloat(getComputedStyle(items).rowGap) || 0);
      if (line > 10 && Math.abs(line - V.line) > .5) { V.line = line; view.update(values()); }
    }
    if (V.restore) { V.restore = false; list.scrollTop = V.top; }
  }

  function followLyrics(at) {
    const box = root.querySelector('.lines');
    if (!box) { lastLine = -1; return; }
    if (!box.watched) { box.watched = true; box.addEventListener('pointerdown', () => { touchedText = Date.now(); }); lastLine = -1; }
    if (at === lastLine || Date.now() - touchedText < 4000) return;
    const line = box.children[at];
    if (line) box.scrollTo({ top: line.offsetTop - box.offsetTop - box.clientHeight / 2 + line.clientHeight / 2, behavior: lastLine < 0 ? 'auto' : 'smooth' });
    lastLine = at;
  }

  // ---- sounds: a quiet answer to a tap, in the theme's own voice ----

  function click(e) {
    const button = e.target.closest?.('button,a');
    if (button && S.settings.sounds) Phone.sound(theme, /Пауза|Играть/.test(button.getAttribute('aria-label') || ''));
  }

  // ---- engine ----

  function poll() {
    const text = Phone.since(rev);
    if (!text) return false;
    const news = JSON.parse(text);
    rev = news.rev;
    if (news.player) {
      heardAt = performance.now();
      if (news.player.id !== S.player.id || !stage.asked) { stage.asked = true; stage.load(picture(news.player.id, 640) || '/none'); }
      if (news.player.status && news.player.status !== S.player.status) toast(news.player.status);
    }
    if (news.rows) S.rowsRev = rev;
    if (news.settings) { const { theme: t, palette: p } = news.settings; Object.assign(S, news); dress(t, p); } else Object.assign(S, news);
    const p = S.player;
    stage.mode = { cover: p.cover, glyph: p.glyph, visualizer: p.visualizer };
    stage.names = [p.artist || '', p.album || p.title || ''];
    render();
    return true;
  }

  let toastTimer = 0;
  function toast(text) { V.toast = text; clearTimeout(toastTimer); toastTimer = setTimeout(() => { V.toast = ''; render(); }, 4000); }

  async function dress(id, colours) {
    const index = Math.max(0, PALETTES.findIndex(([name]) => name === colours));
    if (id === 'terminal' || !THEMES.some(([name]) => name === id)) return;
    if (id !== theme) {
      theme = id;
      const page = new DOMParser().parseFromString(await (await fetch(`themes/${id}.html`)).text(), 'text/html');
      if (theme !== id) return;
      document.getElementById('theme').textContent = page.querySelector('style').textContent;
      templates = Object.fromEntries([...page.querySelectorAll('template')].map((t) => [t.id, t.innerHTML]));
      look = JSON.parse(page.getElementById('look').textContent);
      view?.remove(); view = null; screen = ''; palette = -1;
    }
    if (index !== palette) {
      palette = index;
      root.className = 'p' + index;
      const css = getComputedStyle(root), colour = (name) => css.getPropertyValue(name).trim();
      stage.look = { ...look, v: colour('--v'), v2: colour('--v2') || colour('--v'), va: colour('--va') };
      V.bars = '';
    }
    render();
  }

  // ---- size: themes are drawn 390 wide; short screens get a wider page, so everything fits ----

  let tallest = 0, wide = 0;
  function fit() {
    const [w, h] = Phone.size().split(' ').map(Number);
    if (!w || !h) return;
    if (w !== wide) { wide = w; tallest = 0; }
    // The keyboard makes the page shorter: that must not shrink the letters.
    tallest = Math.max(tallest, h);
    const width = Math.round(Math.max(390, 720 * w / tallest));
    const meta = document.querySelector('meta[name=viewport]'), content = `width=${width}`;
    if (meta.content !== content) meta.content = content;
    const box = root.querySelector('[data-fit]');
    if (box) box.style.setProperty('--fit', Math.min(1.25, box.clientWidth / 390, box.clientHeight / 382));
  }

  let last = 0, moved = true;
  // Runs only while there is something to draw: lists cost nothing between their updates.
  let running = false;
  function wake() {
    if (running || document.hidden || !(canvases.stage || canvases.strip)) return;
    running = true;
    requestAnimationFrame(frame);
  }
  function frame(now) {
    if (document.hidden || !(canvases.stage || canvases.strip)) { running = false; return; }
    // Thirty pictures a second, whatever the screen's own rate is: a 120 Hz phone would do four times the work.
    setTimeout(() => requestAnimationFrame(frame), 26);
    const dt = Math.min(.1, (now - last) / 1000), on = playing();
    last = now;
    // A stopped picture is drawn once more after everything has settled.
    const still = !on && Math.abs(stage.speed) < .002 && stage.bands.every((b) => b < .01) && now - heardAt > 500;
    if (still && !moved) return;
    moved = !still;
    stage.turn(dt, on);
    stage.sound(Phone.heard());
    stage.progress = S.player.dur ? position() / S.player.dur : 0;
    stage.draw(canvases.stage, canvases.strip);
  }

  /** Back button: true if there was something to close. */
  function back() {
    const step = S.settings.picker ? act('folderClose') : V.page === 'player' && V.text ? () => { V.text = false; render(); }
      : V.page !== 'list' ? show('list') : S.player.tab === 'youtube' && S.youtube.back ? act('ytBack') : S.player.tab === 'local' && S.local.place ? act('up') : null;
    step?.();
    return !!step;
  }

  function start() {
    root.addEventListener('click', click);
    window.addEventListener('resize', () => { moved = true; fit(); render(); });
    fit(); poll();
    setInterval(() => { if (!document.hidden) { fit(); if (!poll() && playing()) render(); } }, 100);
    document.fonts.ready.then(() => { stage.caseOf = null; });
    document.addEventListener('visibilitychange', () => { moved = true; wake(); });
    wake();
  }
  return { start, back, redraw: () => { moved = true; }, S, V, stage, render };
})();
App.start();
