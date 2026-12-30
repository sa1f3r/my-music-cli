// The themed screens: takes the player's state from the Rust engine (src/skin.rs) through
// `Phone`, lays it out with the chosen theme (themes/*.html) and sends commands back.
'use strict';
const App = (() => {
  const THEMES = [['deck', 'Дека'], ['pixel', 'Пиксель'], ['turntable', 'Вертушка'], ['console', 'Консоль'], ['terminal', 'Терминал']];
  const PALETTES = [['classic', 'Классика'], ['dark', 'Тёмная'], ['soft', 'Мягкая'], ['evening', 'Вечерняя']];
  const COVERS = ['диск', 'плитка', 'статика'], GLYPHS = ['ascii', 'pixel', 'hd'];
  const COVER_ICONS = ['disc', 'tile', 'still'], HUDS = { deck: 'lcd', pixel: 'scr', turntable: 'gl', console: 'scr2' };
  const VISUALIZERS = ['столбики', 'вокруг', 'осцилл.', 'кольцо', 'вектор', 'выкл'];
  const TABS = ['local', 'youtube', 'soundcloud', 'radio'];
  const FOLDER = 'data:image/svg+xml,' + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 40"><rect width="40" height="40" fill="#35586a"/><path d="M8 12h9l3 4h12v14H8z" fill="#ffd98a"/></svg>');

  // What the engine says, and what only the screen knows.
  const S = { player: {}, lyrics: { kind: 'none', lines: [] }, rows: [], local: { crumbs: [] }, youtube: { shelves: [], moods: [] }, soundcloud: { items: [] }, radio: { stations: [] }, settings: {} };
  const V = { page: 'list', text: false, top: 0, height: 700, line: 60, columns: 1 };
  const stage = new Stage();
  let rev = 0, theme = '', palette = -1, look = {}, view = null, screen = '', heardAt = 0, tops = {}, typing = 0;

  const send = (what, value, more) => Phone.command(JSON.stringify({ do: what, value, ...more }));
  // The answer to a tap comes within a frame or two: do not wait for the usual tenth of a second.
  const soon = () => { setTimeout(poll, 20); setTimeout(poll, 50); };
  const act = (what, value) => () => { send(what, value); soon(); };
  const show = (page) => () => { if (page === 'settings') send('settings'); V.page = page; render(); };
  const fps = () => Phone.fps?.() || 30;
  const clock = (ms) => { const s = Math.max(0, Math.floor(ms / 1000)); const m = Math.floor(s / 60); return (m >= 60 ? Math.floor(m / 60) + ':' + String(m % 60).padStart(2, '0') : m) + ':' + String(s % 60).padStart(2, '0'); };
  const picture = (id, side) => (id ? `/cover/${id}?s=${side}` : '');
  const remote = (url) => (url ? '/thumb?u=' + encodeURIComponent(url.replace(/=w\d+-h\d+/, '=w320-h320').replace(/=s\d+/, '=s320').replace(/-t500x500\./, '-t300x300.')) : '');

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
          dur: saved ? '✓ скачано' : dur ? clock(dur) : id || S.youtube.covers ? '' : '›', pick: () => { send('ytOpen', i, { card }); soon(); },
        })),
      }));
      tube.id = S.player.id;
    }
    return tube;
  }
  // SoundCloud is one shelf on the same screen as YouTube.
  let cloud = [], cloudOf = null;
  const CLOUD = { busy: '↓ качаю…', done: '✓ скачано', preview: 'превью 30 с' };
  function tracks() {
    const c = S.soundcloud;
    if (cloudOf !== c || cloud.id !== S.player.id) {
      cloudOf = c;
      cloud = !c.items.length ? [] : [{
        title: c.title, more: c.more, load: act('scMore'), wide: c.covers ? '' : 'grid-template-columns:minmax(0,1fr);gap:0;padding:0',
        items: c.items.map(([id, title, sub, img, dur, state], i) => ({ title, sub, img: remote(img) || 'note.svg', on: id === S.player.id, dur: CLOUD[state] || (dur ? clock(dur) : ''), pick: act('scOpen', i) })),
      }];
      cloud.id = S.player.id;
    }
    return cloud;
  }
  const cloudSays = (c) => c.busy && !c.items.length ? 'ищу…' : c.error || (c.items.length ? '' : 'Найди трек или вставь ссылку на трек, плейлист или профиль');
  function radio() {
    if (stationsOf !== S.radio) {
      stationsOf = S.radio;
      stations = S.radio.stations.map((s, i) => ({ title: s.name, sub: s.info, q: s.rate, on: s.playing, fav: s.favorite, star: s.favorite ? '★' : '☆', pick: act('station', i), favT: act('favorite', i) }));
    }
    return stations;
  }

  // ---- everything a theme can show ----

  const choice = (names, current, pick) => names.map((label, i) => ({ label, icon: names === COVERS ? COVER_ICONS[i] : '', on: i === current, pick: pick(i) }));
  const memo = {};
  // Lists made on the spot are remade only when what they show changes.
  const keep = (name, key, make) => { const k = JSON.stringify(key); if (!memo[name] || memo[name].k !== k) memo[name] = { k, v: make() }; return memo[name].v; };

  // ---- volume and speed ----

  const times = (v) => (v / 100).toFixed(2) + '×';
  const told = { vol: 'volume', speed: 'speed' };
  /** What the knob shows: the hand's value while it turns, then the engine's. */
  const level = (kind) => V.turning?.kind === kind ? V.turning.value : S.player[told[kind]] ?? 100;
  let sent = 0, sending = 0, letGo = 0;
  function set(kind, value, turning) {
    V.turning = { kind, value };
    const go = () => { sent = performance.now(); if (V.turning) send(told[V.turning.kind], V.turning.value); };
    clearTimeout(sending);
    // The hand is faster than anyone hears: thirty changes a second are enough.
    if (performance.now() - sent > 33) go(); else sending = setTimeout(go, 33);
    clearTimeout(letGo);
    plate(kind === 'vol' ? 'громкость' : 'скорость', kind === 'vol' ? String(value) : times(value), kind === 'vol' ? value / 100 : (value - 50) / 150);
    if (!turning) release();
    paint();
  }
  function release() {
    Knobs.hide();
    letGo = setTimeout(() => { V.turning = null; poll(); render(); }, 220);
  }
  const nudge = (by) => set('vol', Math.max(0, Math.min(100, level('vol') + by)));

  /** The value in the middle of the screen, not under the finger. */
  function plate(label, value, share) {
    if (screen === 'player') Knobs.show(label, value, share, HUDS[theme], (!V.text && canvases.stage) || root.querySelector('.lines'));
  }

  function values() {
    const p = S.player, l = S.local, y = S.youtube, s = S.settings, ms = position(), dur = p.dur || 0, k = speed();
    const share = (V.seeking != null ? V.seeking / 10 : dur ? Math.round(ms / dur * 400) / 4 : 0) + '%', live = !!p.live, busy = p.state === 'buffering';
    const text = lyricValues(ms), kind = p.visualizer, place = l.place;
    const tab = Math.max(0, TABS.indexOf(p.tab)), sc = p.tab === 'soundcloud', c = S.soundcloud, covers = !!(sc ? c : y).covers;
    const search = sc ? c.search : tab === 0 ? l.search : undefined;
    const station = radio().find((x) => x.on), vol = level('vol'), spd = level('speed'), spDeg = Knobs.KINDS.speed.turn(spd);
    return {
      palC: 'p' + Math.max(0, palette), click,
      // player
      title: p.title || 'Ничего не играет', artist: p.artist || (p.id ? '' : 'выбери трек в списке'), album: p.album || '', quality: [p.quality, p.showLyrics && p.id && !live && !S.lyrics.lines.length && (S.lyrics.kind === 'loading' ? 'ищу текст…' : 'без текста')].filter(Boolean).join(' · '),
      pos: p.place ? `${p.place[0]} из ${p.place[1]}` : live ? 'в эфире' : '', time: busy ? '…' : live ? 'эфир' : clock(ms / k), left: live || !dur ? '' : '-' + clock((dur - ms) / k),
      sec: dur ? Math.round(ms / dur * 400) * 2.5 : 0, secPct: share,
      seek: (e) => { if (!dur) return; V.seeking = +e.target.value; const at = V.seeking / 1000 * dur; plate(`из ${clock(dur / k)}`, clock(at / k), V.seeking / 1000); paint(); },
      seekEnd: (e) => { V.seeking = null; Knobs.hide(300); if (!dur) return; const at = Math.round(e.target.value / 1000 * dur); S.player = { ...p, pos: at }; heardAt = performance.now(); act('seek', at)(); paint(); },
      playing: playing() || busy, paused: !playing() && !busy, playLabel: playing() ? 'Пауза' : 'Играть', toggle: act('toggle'),
      nx: act('next'), pv: act('previous'), b10: act('skip', -10000), f10: act('skip', 10000),
      vol, volDeg: `rotate(${Knobs.KINDS.vol.turn(vol)}deg)`, volArc: `${vol} 200`, volP: `${vol}%`, volOff: vol !== 100, volR: () => set('vol', 100),
      volUp: () => nudge(5), volDn: () => nudge(-5),
      speed: spd, speedT: times(spd), spDeg: `rotate(${spDeg}deg)`, spArc: `0 ${Math.min(50, 50 + spDeg / 2.7)} ${Math.abs(spDeg) / 2.7} 200`, spP: `${(spd - 50) / 1.5}%`, spOff: spd !== 100, spR: () => set('speed', 100),
      shuffle: !!p.shuffle, shuffleT: act('shuffle'), rep: p.repeat > 0, repL: ['повтор', 'все', 'трек'][p.repeat || 0], repT: act('repeat'),
      canDl: p.download && p.download !== 'none', dl: p.download === 'busy' || p.download === 'done', dlL: { ready: 'скачать', busy: 'качаю…', done: 'скачано' }[p.download], dlT: act('download'),
      cvS: keep('cv', p.cover, () => choice(COVERS, p.cover, (i) => act('cover', i))), cm: keep('cm', p.glyph, () => choice(['ASCII', 'Pixel', 'HD'], p.glyph, (i) => act('glyph', i))),
      cvL: COVERS[p.cover], cvI: COVER_ICONS[p.cover], vzI: kind ?? 5, repI: p.repeat || 0, cvT: act('cover', (p.cover + 1) % 3), cmL: GLYPHS[p.glyph], cmT: act('glyph', (p.glyph + 1) % 3), vzL: VISUALIZERS[kind], vzT: act('visualizer'),
      cvDeg: `rotate(${p.cover * 50 - 50}deg)`, cmDeg: `rotate(${p.glyph * 50 - 50}deg)`, vzDeg: `rotate(${kind * 36 - 90}deg)`,
      arm: `rotate(${p.cover === 0 && p.id ? 4 + (dur ? Math.round(ms / dur * 170) / 10 : 0) : -14}deg)`,
      vec: kind === 4, line: kind === 0 || kind === 2, noStrip: kind === 1 || kind === 3 || kind === 5,
      ...text, lyrB: () => { V.text = false; act('lyrics')(); }, lyrA: p.showLyrics ? 'Убрать текст песни' : 'Показать текст песни',
      main: !V.text, full: V.text, txT: () => { takeBack(); Motion.turn('fade', () => { V.text = !V.text; paint(); }); }, lines: V.text ? sheetLines(text.lineAt) : [],
      // around the lists
      tabs: keep('tabs', [tab, V.page], () => choice(['Музыка', 'YouTube', 'SoundCloud', 'Радио'], V.page === 'settings' ? -1 : tab, (i) => () => { V.page = 'list'; act('tab', TABS[i])(); render(); })),
      settingsOn: V.page === 'settings', openSettings: show('settings'), openPlayer: show('player'), close: show('list'),
      views: keep('views', l.view, () => choice(['Треки', 'Альбомы', 'Артисты', 'Плейлисты'], l.view, (i) => () => { V.top = 0; V.restore = true; act('view', i)(); })),
      q: search, setQ: (e) => { const q = e.target.value; clearTimeout(typing); typing = setTimeout(() => { V.top = 0; V.restore = true; act('search', q)(); }, 150); },
      find: (e) => { e.preventDefault?.(); if (e.key && e.key !== 'Enter') return; clearTimeout(typing); V.top = 0; V.restore = true; send('search', e.target.value); act('submit')(); e.target.blur(); },
      now: keep('now', [p.id, p.title, p.artist], () => ({ title: p.title || 'Ничего не играет', artist: p.artist || (p.id ? '' : 'выбери трек'), img: picture(p.id, 200) || 'note.svg' })),
      inside: !!place, outside: !place, placeT: place?.title || '', placeS: place ? [place.subtitle, place.tracks].filter(Boolean).join(', ') : '', placeImg: picture(place?.cover, 400), hasTracks: place ? !/^0 /.test(place.tracks) : false,
      up: act('up'), playAll: () => { act('playAll')(); show('player')(); },
      sortL: l.sort, sortT: act('sort'), sortA: l.sortDown ? '↓' : '↑', sortD: act('sortDown'), sortable: l.view === 0 && !place,
      ...visibleRows(), none: !S.rows.length, noneT: l.scanning ? `сканирую папку… ${l.scanned}` : l.search ? 'ничего не найдено' : l.folder ? 'здесь нет треков' : 'выбери папку с музыкой в настройках',
      // YouTube and SoundCloud
      yt: sc ? tracks() : shelves(), ytT: y.title || '', ytBack: act('ytBack'), ytCan: !sc && !!y.back, ytMsg: sc ? cloudSays(c) : y.message, ytSign: !sc && y.message && !y.signedIn && !/(…|\.\.\.)$/.test(y.message), wave: !sc ? act('ytWave') : c.items.length ? act('scOpen', 0) : null, waveT: sc ? 'Играть всё' : 'Моя волна', waveS: sc ? c.title || 'SoundCloud' : 'бесконечная подборка', hasChips: !sc, ytHome: y.root,
      covG: covers, covL: !covers, cov: keep('cov', covers, () => choice(['обложки', 'текст'], covers ? 0 : 1, (i) => () => { if ((i === 0) !== covers) act('streamView')(); })),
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
      smooth: `${fps()} кадров в секунду`, nextSmooth: () => { const all = [30, 60, 120].filter((n) => n <= Math.max(60, Phone.fpsMost?.() || 60)); Phone.setFps?.(all[(all.indexOf(fps()) + 1) % all.length]); render(); },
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
    if (S.player.tab !== 'local' && TABS.includes(S.player.tab)) return S.player.tab;
    return S.local.place?.kind === 'album' ? 'album' : S.local.view === 1 && !S.local.place ? 'albums' : 'tracks';
  }

  // ---- drawing ----

  const root = document.getElementById('screen');
  let templates = {}, canvases = {}, lastLine = -1, touchedText = 0;

  let turning = false;
  function render() {
    if (!templates.player || turning) return;
    const next = wantedScreen();
    if (!view || screen === next) { paint(); return; }
    turning = true;
    if (screen === 'player') Knobs.cancel();
    takeBack();
    Motion.turn(next === 'player' ? 'up' : screen === 'player' ? 'down' : 'fade', () => { turning = false; paint(); });
  }

  function paint() {
    const next = wantedScreen(), where = next + JSON.stringify([S.local.view, S.local.crumbs]);
    if (screen !== next) {
      view?.remove(); view = null; screen = next; root.dataset.screen = next;
    }
    if (V.where !== where) {
      // Every list remembers where it was scrolled to.
      tops[V.where] = V.top; V.where = where; V.top = tops[where] || 0; V.restore = true; V.fresh = true;
    }
    V.columns = next === 'albums' ? look.columns || 2 : 1;
    const scope = values();
    if (!view) { view = View.mount(templates[next === 'soundcloud' ? 'youtube' : next], root); watch(); }
    view.update(scope);
    fitWords();
    Motion.follow(root, next);
    soften(scope);
    bars(next);
    const seen = canvases;
    canvases = { stage: root.querySelector('[data-r=stage]'), strip: root.querySelector('[data-r=strip]') };
    if (canvases.stage !== seen.stage || canvases.strip !== seen.strip) moved = true;
    stage.progress = S.player.dur ? position() / S.player.dur : 0;
    lend(scope);
    wake();
    measureList();
    followLyrics(scope.lineAt);
  }

  /** Long lines of a song: first the neighbours give way, then the line itself is cut. */
  let fitted = '';
  function fitWords() {
    const words = root.querySelector('.ly'), panel = words?.closest('[data-p]');
    if (!panel) { fitted = ''; return; }
    const key = words.textContent + panel.clientHeight + panel.clientWidth;
    if (key === fitted && words.fitted) return;
    fitted = key; words.fitted = true;
    words.classList.remove('t1', 't2', 't3');
    const canvas = panel.querySelector('[data-r=strip]'), flat = canvas && canvas.parentNode === panel;
    const over = () => { const a = panel.getBoundingClientRect(), b = words.getBoundingClientRect(), pad = parseFloat(getComputedStyle(panel).paddingBottom); return b.bottom > a.bottom + .5 - Math.min(pad, 4) || panel.scrollHeight > panel.clientHeight + 1 || words.previousElementSibling && b.top < words.previousElementSibling.getBoundingClientRect().bottom - 1 || flat && canvas.clientHeight < 30; };
    for (const step of ['t1', 't2', 't3']) { if (!over()) return; words.classList.add(step); }
  }

  // What was replaced on the spot appears softly: the next line of a song, another cover, a list.
  let shown = {};
  function soften(scope) {
    const p = S.player, now = { line: scope.lineAt, song: p.id, cover: [p.id, p.cover, p.glyph, p.visualizer].join(), strip: [p.glyph, p.visualizer].join(), play: scope.playing };
    const changed = (key) => shown[key] !== undefined && shown[key] !== now[key];
    if (screen === 'player') {
      if (changed('line') && changed('song') === false) Motion.appear(root.querySelectorAll('.ly>*'), 8);
      if (changed('song')) Motion.appear(root.querySelectorAll('h1'), 6);
      if (changed('cover')) Motion.appear([root.querySelector('[data-r=stage]')], 0, 380);
      if (changed('strip')) Motion.appear([root.querySelector('[data-r=strip]')], 0, 300);
    }
    if (changed('play')) Motion.appear(root.querySelectorAll('[aria-label=Пауза] svg,[aria-label=Играть] svg'), 0, 180);
    if (V.fresh && S.rowsRev !== V.freshRev) { V.fresh = false; V.freshRev = S.rowsRev; Motion.appear([root.querySelector('[data-items]')], 10, 200); }
    if (changed('cover') || changed('strip')) moved = true;
    shown = now;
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
      if (news.player.id !== S.player.id || !stage.asked) { stage.asked = true; stage.load(picture(news.player.id, 640) || '/none').then(() => { moved = true; }); }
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

  const paletteOf = (name) => Math.max(0, PALETTES.findIndex(([id]) => id === name));
  async function dress(id, colours) {
    const index = paletteOf(colours);
    if (id === 'terminal' || !THEMES.some(([name]) => name === id)) return;
    if (id !== theme) {
      theme = id;
      const page = new DOMParser().parseFromString(await (await fetch(`themes/${id}.html`)).text(), 'text/html');
      if (theme !== id) return;
      await fontsOf(page);
      // The palette may have been changed while the files were read.
      Motion.turn('fade', () => wear(page, paletteOf(S.settings.palette)));
      return;
    }
    if (index !== palette) Motion.turn('fade', () => { colour(index); paint(); });
  }

  // The letters of a theme are read before it is shown, so they do not jump.
  const fontsOf = (page) => {
    const names = [...new Set(page.querySelector('style').textContent.match(/Handjet|Jost|Roboto Condensed|Tiny5/g))];
    return Promise.race([Promise.all(names.map((n) => document.fonts.load(`500 16px "${n}"`, 'Aя'))), new Promise((ok) => setTimeout(ok, 600))]);
  };

  function wear(page, index) {
    document.getElementById('theme').textContent = page.querySelector('style').textContent;
    templates = Object.fromEntries([...page.querySelectorAll('template')].map((t) => [t.id, t.innerHTML]));
    look = JSON.parse(page.getElementById('look').textContent);
    view?.remove(); view = null; screen = '';
    Motion.forget(); shown = {};
    colour(index);
    paint();
  }

  function colour(index) {
    palette = index;
    root.className = 'p' + index;
    const css = getComputedStyle(root), get = (name) => css.getPropertyValue(name).trim();
    stage.look = { ...look, v: get('--v'), v2: get('--v2') || get('--v'), va: get('--va') };
    V.bars = '';
    moved = true;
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

  // ---- the phone itself draws the moving pictures (StageLayer.kt): sixty frames there cost less
  // than thirty on a page. The page draws them only while screens change, and on phones without it.

  let given = '', lent = false;
  const hex = (c) => { const n = (c.match(/[\d.]+/g) || []).map(Number); return c[0] === '#' ? (c.length < 6 ? '#' + [...c.slice(1, 4)].map((x) => x + x).join('') : c) : '#' + [Math.round((n[3] ?? 1) * 255), n[0] | 0, n[1] | 0, n[2] | 0].map((x) => x.toString(16).padStart(2, '0')).join(''); };
  /** The plate with a value lies over the picture: the phone leaves its place free. */
  function hole(at, k) {
    const h = Knobs.place();
    if (!h) return null;
    const r = h.getBoundingClientRect();
    return [(r.left - at[0]) / k, (r.top - at[1]) / k, r.width / k, r.height / k, parseFloat(getComputedStyle(h).borderTopLeftRadius) || 0].map((n) => Math.round(n * 10) / 10);
  }
  function lend(scope) {
    const p = S.player, c = canvases.stage;
    if (!Phone.stage || screen !== 'player' || !c || turning || Motion.busy || document.hidden) return;
    const spot = (x) => { const r = x.getBoundingClientRect(); return [r.left, r.top, r.width, r.height, x.clientWidth, x.clientHeight].map((n) => Math.round(n * 100) / 100); };
    const at = spot(c), k = at[2] / at[4] || 1, over = root.querySelector('svg g[style*=rotate]'), box = over?.closest('svg').getBoundingClientRect();
    const o = {
      width: document.documentElement.clientWidth, stage: at, strip: canvases.strip && !scope.noStrip ? spot(canvases.strip) : null,
      cover: p.cover, glyph: p.glyph, visualizer: p.visualizer, playing: playing(), song: p.id || '', artist: stage.names[0], album: stage.names[1],
      progress: Math.round(stage.progress * 100) / 100, look: { ...stage.look, v: hex(stage.look.v), v2: hex(stage.look.v2), va: hex(stage.look.va), hub: hex(stage.look.hub), swatches: 0 },
      arm: over ? [(box.left - at[0]) / k, (box.top - at[1]) / k, parseFloat(scope.arm.slice(7)), ...[0, 1, 2].map((i) => hex(getComputedStyle(over.children[i]).stroke)), hex(getComputedStyle(over.children[3]).fill)] : null,
      plate: hole(at, k),
      holes: [...root.querySelectorAll('[data-fit] .rb')].map((b) => { const r = b.getBoundingClientRect(); return [(r.left + r.width / 2 - at[0]) / k, (r.top + r.height / 2 - at[1]) / k, (r.width / 2 + 3) / k]; }),
    };
    const key = JSON.stringify(o);
    if (key === given) return;
    given = key;
    Phone.stage(JSON.stringify({ ...o, angle: stage.angle, speed: stage.speed }));
  }

  /** The phone's picture is on the screen: the page's own one under it goes. */
  function taken() {
    if (!given) return;
    lent = true;
    for (const c of [canvases.stage, canvases.strip]) if (c) { const g = c.getContext('2d'); g.setTransform(1, 0, 0, 1, 0, 0); g.clearRect(0, 0, c.width, c.height); }
  }

  function takeBack() {
    if (!given) return;
    given = '';
    if (lent) {
      lent = false;
      [stage.angle, stage.speed] = Phone.place().split(' ').map(Number);
      if (S.player.visualizer !== 5) stage.sound(Phone.heard());
      stage.draw(canvases.stage, canvases.strip);
    }
    Phone.stage(null);
    moved = true;
    wake();
  }

  let last = 0, moved = true;
  // Runs only while there is something to draw: lists cost nothing between their updates.
  let running = false, saving = false;
  function wake() {
    if (running || lent || document.hidden || !(canvases.stage || canvases.strip)) return;
    running = true; saving = Phone.saving();
    requestAnimationFrame(frame);
  }
  function frame(now) {
    if (lent || document.hidden || !(canvases.stage || canvases.strip)) { running = false; return; }
    // Thirty pictures a second, whatever the screen's own rate is: a 120 Hz phone would do four times the work.
    const dt = Math.min(.1, (now - last) / 1000), on = playing();
    last = now;
    // A stopped picture is drawn once more after everything has settled.
    const p = S.player, resting = p.cover === 2 && !look.tape && p.visualizer === 5;
    const still = resting || !on && Math.abs(stage.speed) < .002 && stage.bands.every((b) => b < .01) && now - heardAt > 500;
    // At rest it only looks in now and then.
    setTimeout(() => requestAnimationFrame(frame), still && !moved ? 150 : saving ? 60 : p.visualizer === 5 ? 34 : 26);
    if (still && !moved) return;
    moved = !still;
    stage.turn(dt, on);
    // Without a visualizer nobody needs the spectrum, and the player does not work it out.
    if (p.visualizer === 5) stage.bands.fill(0); else stage.sound(Phone.heard());
    stage.draw(canvases.stage, canvases.strip);
  }

  /** Back button: true if there was something to close. */
  function back() {
    const step = S.settings.picker ? act('folderClose') : V.page === 'player' && V.text ? values().txT
      : V.page !== 'list' ? show('list') : S.player.tab === 'youtube' && S.youtube.back ? act('ytBack') : S.player.tab === 'local' && S.local.place ? act('up') : null;
    step?.();
    return !!step;
  }

  function start() {
    root.addEventListener('click', click);
    // On pause nothing else would hand the picture over to the phone.
    Motion.settled = render;
    Knobs.start(root, {
      value: level,
      start: (kind, value) => set(kind, value, true),
      move: (kind, value, home) => { if (S.settings.sounds) Phone.tick?.(home); set(kind, value, true); },
      end: () => release(),
      again: (name) => values()[name](),
    });
    Knobs.gone(render);
    // A slider let go by a scroll or a call says nothing: the place shown must not stay behind.
    root.addEventListener('pointercancel', () => setTimeout(() => { if (V.seeking != null) { V.seeking = null; Knobs.hide(0); render(); } }, 60));
    window.addEventListener('resize', () => { moved = true; fit(); render(); });
    fit(); poll();
    // The player needs its clock and words ten times a second, lists only the seconds.
    const tick = () => {
      if (!document.hidden) { fit(); if (!poll() && playing()) render(); }
      setTimeout(tick, screen === 'player' ? 100 : 250);
    };
    setTimeout(tick, 100);
    document.fonts.ready.then(() => { stage.caseOf = null; });
    document.addEventListener('visibilitychange', () => { if (document.hidden) takeBack(); else { moved = true; wake(); render(); } });
    wake();
  }
  return { start, back, taken, redraw: () => { moved = true; }, S, V, stage, render };
})();
App.start();
