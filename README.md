# music-cli

> **my-music-cli** — личный форк [noobsera13-hash/music-cli](https://github.com/noobsera13-hash/music-cli). Что добавлено:
>
> - **Скорость воспроизведения 0.5x–2.0x** (индикатор `» 1.00x` рядом с громкостью). Колесо мыши над индикатором или `x` / `c` — ±0.05x, клик или `Shift+X` — сброс на 1.0x. По умолчанию тональность меняется вместе со скоростью (чистые slowed / sped up версии без артефактов). В настройках (`O` → `T`) можно включить режим с сохранением тональности (time-stretch, WSOLA). На радио скорость не применяется.
> - **`D` скачивает трек YouTube, который играет сейчас**, с любой вкладки и вида, в папку локальной библиотеки (как раньше: без играющего трека — выбранную карточку на вкладке YouTube). Качество как при прослушивании (Opus без перекодирования, сохраняется как `.opus`), с обложкой, исполнителем, названием, альбомом и годом. ffmpeg не нужен. В настройках (`O`) можно переключить формат на mp3 320k (`F`): для этого один раз скачивается кодировщик LAME (`L`), в сборку плеера он не входит.
> - **`U` обновляет список локальных треков** — новые файлы в папке появляются без перезапуска.
>
> Установка своей сборки на команду `music`: `.\install-local.ps1` (нужен Rust).

Быстрый портативный Hi-Res аудиоплеер для терминала (Windows и Linux) на Rust (`ratatui` + `symphonia` + `cpal` / `wasapi` + `rustfft`).

![music-cli demo](assets/demo.gif)

## Установка одной командой

### Linux (x86_64)

```sh
curl -fsSL https://raw.githubusercontent.com/noobsera13-hash/music-cli/main/install.sh | sh
```

### Arch Linux (x86_64, pacman) (починил многое https://github.com/Namilsk)

Скачай пакет `music-cli-0.3.1-1-x86_64.pkg.tar.zst` и установи его через `pacman`. [Пакет из релиза v0.3.1](https://github.com/noobsera13-hash/music-cli/releases/download/v0.3.1/music-cli-0.3.1-1-x86_64.pkg.tar.zst)

```sh
sudo pacman -U ./music-cli-0.3.1-1-x86_64.pkg.tar.zst
```

### Windows (PowerShell)

```powershell
irm https://raw.githubusercontent.com/noobsera13-hash/music-cli/main/install.ps1 | iex
```

### Windows (CMD / Командная строка)

```cmd
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/noobsera13-hash/music-cli/main/install.ps1 | iex"
```

После установки открывай любой терминал и пиши:

```sh
music
```

- Если открыть терминал прямо внутри папки с музыкой и написать `music`, плеер сразу откроет треки из этой папки.
- Можно передать папку явно: `music ~/Music` (Linux) или `music "D:\Music"` (Windows).
- `F1` «все треки» показывает музыку из всех папок библиотеки без дублей. Из копий выбирается та, что ближе к корню библиотеки.
- `F4` «плейлисты» открывает папки со всеми их треками. Раскладывай музыку по папкам в файловом менеджере.
- `F5` или «Играть папку» запускает открытую папку вместе с подпапками. `Backspace`, `..` и клик по пути ведут назад. Файлы `.m3u` и `.m3u8` открываются в режиме чтения.

### Сборка из исходников на Linux

Нужны `rust` (`cargo`), `pkg-config` и заголовочные файлы ALSA:
- Debian / Ubuntu: `sudo apt install libasound2-dev pkg-config`
- Fedora: `sudo dnf install alsa-lib-devel pkgconf-pkg-config`
- Arch: `sudo pacman -S alsa-lib pkgconf`

```sh
cargo build --release --locked
cp target/release/term-player ~/.local/bin/music
```

## Возможности

- **Hi-Res локальный звук из коробки (один бинарник):** FLAC, WAV, ALAC, MP3, OGG, Opus, AAC/M4A, sinc-ресемплинг (`rubato`), на Linux вывод через ALSA / PipeWire / PulseAudio (F32/F64/I32/I16/U16), на Windows — WASAPI Shared + событийный **WASAPI Exclusive** с выбором ЦАП (`O`).
- **Обложки и визуализация:** `ASCII` (цветные символы), `Pixel` (`▀`) и `HD` (графика Kitty, Sixel или iTerm2 с переходом на Pixel, если терминал её не поддерживает). Режимы `диск` / `3d ось` / `статика` (`V`), анимация сборки частицами, FFT-визуализатор (Вокруг обложки → Столбики → Выкл, клавиша `E`). В режимах «статика» и «3d ось» спектр обрамляет обложку сплошными полосами с градиентом.
- **Вид плеера (`Tab` / `F`):** Split → Обложка + караоке → Обложка | текст → Чистая обложка → Split. Караоке поддерживает подсветку активного слова (`.lrc`, встроенные теги, автопоиск `lrclib.net` + кэш).
- **Стриминг:**
  - **YouTube Music (`2`):** полноэкранный каталог с обложками, поиск треков и альбомов, кнопка **«Моя волна»** с автопродолжением, быстрый запуск, стрим с перемоткой (HTTP Range + LRU), скачивание трека (`D`), автоустановка `yt-dlp` одной кнопкой (`I`), вход в аккаунт через Настройки (`O` — импорт cookies из браузера / `cookies.txt` или OAuth по коду) и управление коллекциями (`F5`).
  - **Интернет-радио (`3`):** 21 кураторская станция (включая Radio Paradise FLAC, SomaFM, Nightride FM, Radio Record) + поиск по `radio-browser.info`, ICY-метаданные, избранное (`B`).

## Основные клавиши

| Клавиша | Действие |
|---|---|
| `Space` | Пауза / Пуск |
| `←` / `→` | Перемотка −10с / +10с |
| `N` / `P` | Следующий / Предыдущий трек |
| `Tab` / `F` | Сменить вид плеера · `Esc` возвращает в Split |
| `V` / `G` / `E` | Режим обложки / ASCII → Pixel → HD / визуализатор |
| `H` / `Р` | Показать или скрыть руки в Zen с обложкой по центру |
| `1` / `2` / `3` | Локальные / YouTube Music / Радио |
| `/` | Поиск · `S` / `Shift+S` — сортировка · `Z` / `R` — `⇄` / `↻` |
| `O` | Настройки (смена папки `C`, выбор ЦАП, WASAPI Shared/Exclusive `M`) |
| `?` / `Q` | Справка / Выход |
