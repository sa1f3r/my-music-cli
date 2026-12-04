# my-music-cli

Личный форк [noobsera13-hash/music-cli](https://github.com/noobsera13-hash/music-cli): быстрый портативный Hi-Res аудиоплеер для терминала (Windows и Linux) на Rust (`ratatui` + `symphonia` + `cpal` / `wasapi` + `rustfft`). Здесь: всё, что умеет оригинал, плюс скорость воспроизведения, скачивание играющего трека в исходном качестве с обложкой и тегами, mp3 по желанию и обновление библиотеки на лету.

![music-cli demo](assets/demo.gif)

## Что нового в форке

### Скорость воспроизведения 0.5x–2.0x

- Индикатор `» 1.00x` стоит рядом с громкостью и работает так же: колесо мыши **над индикатором** меняет скорость на ±0.05x, клик сбрасывает на 1.0x. С клавиатуры: `x` / `c` (±0.05x, можно зажать), `Shift+X` / `Shift+C` сбрасывают на 1.0x.
- По умолчанию тональность меняется вместе со скоростью, как тумблер «изменить тональность» в CapCut: чистые slowed и sped up версии без артефактов (varispeed через ресемплер).
- В настройках (`O` → `T`) включается режим с сохранением тональности: темп меняется, высота голоса нет (time-stretch WSOLA).
- Длительность трека и текущая позиция показываются с учётом скорости: трек на 3:00 при 0.75x показывает 4:00.
- Скорость сохраняется между запусками и не сбрасывается после перемотки.
- На радио скорость не применяется: это живой эфир.

### Скачивание трека с YouTube (`D`)

- `D` скачивает трек YouTube, который **играет сейчас**, с любой вкладки и из любого вида, в папку локальной библиотеки. Если с YouTube ничего не играет, скачивается выбранная карточка на вкладке YouTube.
- **Качество как при прослушивании.** Берётся тот же поток, что играет плеер: Opus ~130–160 kbps (с Premium AAC 256k, если YouTube его отдаёт). Копии «DRC» со сжатой громкостью пропускаются. Раньше скачивался AAC 128k, и разница была слышна.
- **Без перекодирования.** Opus переупаковывается из WebM в обычный `.opus` (Ogg) бит в бит, прямо в плеере.
- **Обложка и теги** вписываются в файл: исполнитель, название, альбом (если есть), год и квадратная обложка (обрезана по центру превью, JPEG). ffmpeg не нужен.
- **Формат по выбору:** в настройках (`O` → `F`) можно переключиться на **mp3 320k**. Это перекодирование, поэтому чуть хуже оригинала, зато открывается где угодно. Для mp3 один раз скачивается кодировщик LAME (`O` → `L`), в сборку плеера он не входит.
- Скачанный файл сразу появляется в списке локальных треков.

### Обновление библиотеки (`U`)

- `U` пересканирует папки библиотеки: новые файлы появляются без перезапуска.

### Исправления

- Скорость больше не сбрасывается на 1.0x после перемотки.
- Позиция в треке не уплывает при частой смене скорости.
- Скачанные треки больше не теряют качество (AAC 128k → оригинальный Opus) и больше не остаются без обложки и тегов.

## Установка форка

Нужен [Rust](https://rustup.rs) (`cargo`).

### Windows

```powershell
git clone https://github.com/sa1f3r/my-music-cli D:\My-projects\my-music-cli
cd D:\My-projects\my-music-cli
.\install-local.ps1
```

`install-local.ps1` собирает release-версию и кладёт её в `%LOCALAPPDATA%\music-cli\music.exe`, то есть на команду `music`. При первой установке оригинальный `music.exe` сохраняется как `music.original.exe`. Чтобы обновиться, сделай `git pull` и снова запусти скрипт.

### Linux

Нужны `pkg-config` и заголовочные файлы ALSA (см. «Сборка из исходников на Linux» ниже).

```sh
git clone https://github.com/sa1f3r/my-music-cli && cd my-music-cli
cargo build --release --locked
cp target/release/term-player ~/.local/bin/music
```

## Архитектура

Плеер — один бинарник. Всё, что нужно для локальной музыки, радио, обложек, текстов, переупаковки Opus и тегов, уже внутри. Тяжёлые или необязательные вещи вынесены в **модули**: они не входят в сборку, ставятся одной кнопкой из настроек (или берутся из системы) и нужны только для своих функций.

```mermaid
flowchart TB
    user(["Ты: клавиатура и мышь"])

    subgraph bin["music.exe ≈ 11 МБ: один бинарник, работает офлайн"]
        direction TB
        ui["Интерфейс<br/>ratatui + crossterm<br/>src/ui"]
        app["Состояние приложения<br/>очередь, вкладки, настройки<br/>src/app"]

        subgraph audio["Звуковой движок: src/core/audio"]
            direction LR
            decode["Декодер<br/>symphonia + opus<br/>FLAC WAV MP3 OGG Opus AAC ALAC"]
            speed["Скорость 0.5–2.0x<br/>rubato: slowed / sped up<br/>WSOLA: без смены тона"]
            out["Вывод звука<br/>WASAPI Shared / Exclusive<br/>ALSA / PipeWire / Pulse"]
            decode --> speed --> out
        end

        library["Локальная библиотека<br/>скан папок, теги lofty, кэш<br/>src/core/library"]
        art["Обложки и визуализация<br/>image, FFT rustfft<br/>ASCII / Pixel / HD"]
        lyrics["Тексты песен<br/>.lrc, теги, lrclib.net"]
        ytm["YouTube Music<br/>каталог, поиск, волна, аккаунт<br/>src/core/ytm"]
        radio["Интернет-радио<br/>ICY, radio-browser<br/>src/core/stream/radio"]
        save["Сохранение скачанного<br/>WebM → .opus без перекодирования<br/>обложка + теги через lofty<br/>src/core/stream/save.rs"]
    end

    subgraph mods["Необязательные модули: не в сборке, ставятся одной кнопкой"]
        direction TB
        ytdlp["yt-dlp ≈ 24 МБ<br/>надёжный стрим YouTube и скачивание D<br/>Настройки → I · с GitHub yt-dlp/yt-dlp"]
        lame["LAME ≈ 2 МБ загрузка / 1 МБ на диске<br/>только для формата mp3<br/>Настройки → L · с GitHub Chocobo1/lame_win32-build<br/>проверка SHA-256"]
        js["JS-рантайм: deno / node / bun / quickjs<br/>нужен yt-dlp для части форматов YouTube<br/>ставится отдельно, плеер только находит его в PATH"]
    end

    subgraph net["Интернет: нужен только для своих функций"]
        direction TB
        ytsrv[("YouTube / YouTube Music")]
        gh[("GitHub Releases")]
        lrclib[("lrclib.net")]
        rb[("radio-browser.info<br/>и потоки станций")]
    end

    subgraph disk["Диск"]
        direction TB
        music[("Папка с музыкой<br/>сюда же ложатся скачанные треки")]
        data[("%LOCALAPPDATA%\term-player<br/>config.json, кэш библиотеки,<br/>bin\lame")]
    end

    user --> ui --> app
    app --> audio
    app --> library
    app --> art
    app --> lyrics
    app --> ytm
    app --> radio

    library --> music
    app --> data
    ytm --> ytsrv
    ytm -. "стрим и D" .-> ytdlp
    ytdlp --> ytsrv
    ytdlp -.-> js
    ytdlp -- "скачанный файл" --> save
    save -. "формат mp3" .-> lame
    save --> music
    lyrics --> lrclib
    radio --> rb
    ytdlp -. "установка" .-> gh
    lame -. "установка" .-> gh
    lame --> data
```

### Модули и зависимости

| Модуль | Зачем | Размер | Что требует | Как поставить | Без него |
|---|---|---|---|---|---|
| **music.exe** (ядро) | Локальная музыка, радио, обложки, визуализатор, тексты, каталог YouTube Music, скорость, переупаковка Opus, теги | ≈ 11 МБ | Ничего: локальная музыка работает офлайн | `install-local.ps1` или `cargo build` | — |
| **yt-dlp** | Получение потоков YouTube и скачивание `D` | ≈ 24 МБ | Интернет. Для части форматов JS-рантайм | Настройки → `I` (официальный релиз с GitHub) | Плеер пробует играть YouTube напрямую через InnerTube, это работает не всегда. Скачивание недоступно |
| **LAME** | Формат скачивания mp3 320k | ≈ 2 МБ загрузка, ≈ 1 МБ на диске (`lame.exe` + `libmpg123-0.dll`) | Интернет один раз для установки. На Linux — пакет `lame` | Настройки → `L` (Windows). Linux: `apt/pacman/brew install lame` | Скачивание работает в `.opus`, переключатель mp3 подскажет поставить LAME |
| **JS-рантайм** (deno / node / bun / quickjs) | yt-dlp решает им проверки YouTube | десятки МБ, ставится отдельно | — | Сам, через пакетный менеджер. Плеер находит его в `PATH` | yt-dlp работает, но часть форматов может пропасть |
| **ffmpeg** | **Не нужен** | — | — | — | Обложки и теги плеер пишет сам |

### Что ходит в интернет

| Функция | Куда | Когда |
|---|---|---|
| YouTube Music: каталог, поиск, стрим | `music.youtube.com`, `www.youtube.com`, `googleapis.com` (аккаунт) | Только на вкладке YouTube и при входе в аккаунт |
| Скачивание `D` | YouTube через yt-dlp, превью для обложки | По нажатию `D` |
| Тексты песен | `lrclib.net` | Если текста нет локально (`.lrc` или теги) |
| Радио | `radio-browser.info` и потоки станций | На вкладке радио |
| Установка модулей | `github.com` | По кнопке `I` или `L` в настройках |

Локальные треки, обложки из файлов, визуализатор и настройки работают без интернета.

### Карта кода

| Путь | Что там |
|---|---|
| `src/main.rs`, `src/app.rs`, `src/app/` | Запуск, состояние, очередь и переключение треков, логика вкладок |
| `src/ui/` | Отрисовка, ввод, хитбоксы мыши, настройки, справка |
| `src/core/audio/` | Декодер, ресемплинг, скорость (`speed.rs`: varispeed + WSOLA), вывод WASAPI / cpal |
| `src/core/library*` | Скан папок, индекс, плейлисты `.m3u` |
| `src/core/ytm/` | YouTube Music: InnerTube, разбор ответов, аккаунт (cookies, OAuth), превью |
| `src/core/stream/youtube.rs` | Работа с yt-dlp: стрим, скачивание, установка |
| `src/core/stream/save.rs` | WebM/Opus → Ogg Opus, обложка, теги |
| `src/core/stream/lame.rs` | Поиск, установка (SHA-256) и вызов LAME для mp3 |
| `src/core/stream/radio.rs`, `icy.rs`, `http_source.rs` | Радио, ICY-метаданные, HTTP-источник с перемоткой |
| `src/core/art.rs`, `src/core/fft.rs`, `src/core/lyrics.rs` | Обложки, спектр, тексты |
| `src/config.rs` | Настройки в `%LOCALAPPDATA%\term-player\config.json` |

## Оригинальный music-cli

Команды ниже ставят **оригинальную** версию из [noobsera13-hash/music-cli](https://github.com/noobsera13-hash/music-cli), без фич форка.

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
| `x` / `c` · `Shift+X` | Скорость −0.05x / +0.05x · сброс на 1.0x (форк) |
| `D` | Скачать играющий трек YouTube в папку библиотеки (форк) |
| `U` | Обновить список локальных треков (форк) |
| `O` → `T` / `F` / `L` / `I` | Тональность при смене скорости / формат скачивания opus↔mp3 / установить LAME / установить yt-dlp |
| `?` / `Q` | Справка / Выход |
