# bible-rs

Bible: a very fast, native desktop Bible reader for macOS, Windows, and Linux, written in Rust. Just the Bible — beautifully
typeset, searchable as you type, with highlights, notes and bookmarks kept on your computer. A
[Windows build](WINDOWS.md) runs the same app.

![Reading John 1 in the King James Version](docs/screenshots/reader-light.png)

- **Instant.** The first frame already shows the text — about 15 ms of work on top of opening a
  window; full-text search across the whole Bible in under 2 ms (most queries well under 1 ms);
  scrolling costs ~0.2 ms of CPU per frame. [Numbers below.](#performance)
- **Typeset for reading.** Literata serif, a comfortable measure, superscript verse numbers,
  chapter and section headings, poetry with hanging indents, LORD in small capitals, optional red
  letters, paragraphs or verse-per-line, adjustable size, light / sepia / dark.
- **Seven public-domain translations built in** (KJV, WEB, BSB, ASV, YLT, Darby, Webster), side by
  side in parallel columns or one verse across all of them. Add the NLT and the NET Bible free in
  one click, the ESV with a free key, others with an API.Bible key or a file you own
  ([which translations, and how](TRANSLATIONS.md)).
- **Keyboard-first.** ⌘K jumps anywhere (`jn 3:16`, `Rom 8`, `1co13`, even `revalation 21`),
  ← → turn chapters, ⌘F searches, ⌘[ ⌘] go back and forward, 1–6 highlight.
- **Yours.** Highlights, notes and bookmarks live in a local SQLite file and export to JSON or
  Markdown. No accounts, no feeds, no network unless you add an online translation.

<table>
<tr>
<td><img src="docs/screenshots/psalm-sepia.png" alt="Psalm 23 in the Berean Standard Bible, sepia theme"></td>
<td><img src="docs/screenshots/dark-verse-per-line.png" alt="Matthew 5 in dark theme, verse per line, red letters"></td>
</tr>
<tr>
<td><img src="docs/screenshots/search.png" alt="Instant search with highlighted hits"></td>
<td><img src="docs/screenshots/jump-palette.png" alt="⌘K jump palette"></td>
</tr>
<tr>
<td><img src="docs/screenshots/compare.png" alt="Compare one verse across every translation"></td>
<td><img src="docs/screenshots/study-notes.png" alt="Notes, highlights and bookmarks"></td>
</tr>
<tr>
<td><img src="docs/screenshots/books.png" alt="Book and chapter picker"></td>
<td><img src="docs/screenshots/settings-translations.png" alt="Translations: bundled, imported and online"></td>
</tr>
</table>

![Psalm 1 in three parallel translations](docs/screenshots/parallel.png)

## Features

**Reading**
- Continuous scrolling through all 1,189 chapters — only what is on screen is ever typeset.
- Paragraph mode (verses flow inside paragraphs, first-line indents) or verse-per-line (numbers
  in the margin); poetry keeps its line structure in both.
- Book titles, chapter headings, section headings and Psalm superscriptions where the translation
  has them; words of Christ in red (⌘R); KJV translator additions in italics.
- Text size (⌘+ ⌘− ⌘0), line spacing, line length, justification, verse numbers and headings are
  all adjustable; light, sepia and dark themes (⌘⇧L).
- Remembers where you were.

**Navigation**
- ⌘K palette: references with fuzzy book names and typos, recent places, translations, commands.
- Book/chapter picker in the toolbar and the sidebar (⌘B); type a book's name (`jo`, `1co`, `rom 8`) to light it and return to open it.
- Back/forward history (⌘[ ⌘], ⌥← ⌥→), previous/next chapter (← →).

**Search** (⌘F)
- Results update as you type; every word must appear (word prefixes by default, or whole words).
- `"exact phrase"`, `-excluded` words, whole Bible / Old Testament / New Testament / one book.
- Matches highlighted in the results; ↑ ↓ and ⏎ jump to the verse, which flashes.

**Study**
- Click a verse (⇧-click for a range, J/K to move) to select it, then: highlight in six colours
  (1–6, 0 to clear), write a note (N), bookmark (B / ⌘D), copy (⌘C, or ⇧⌘C with the reference)
  or compare translations (C). Right-click opens the verse menu with all of these.
- Drag across words (in a verse or across verses) to highlight or copy just them.
- Notes and bookmarks show in the margin; the Study sidebar lists everything.
- Export to Markdown (⌘E) or JSON (⌘⇧E); JSON imports back.

**Translations**
- Instant switching (⌘1…⌘9 or the toolbar), parallel columns (⌘⇧P) aligned verse by verse, and a
  compare view showing one verse in every installed translation.

**Mac**
- Native menu bar, unified title bar, Metal rendering on the low-power GPU, app icon,
  `scripts/bundle-macos.sh` → `.app` + `.dmg`.

## Translations

### Bundled — all public domain

| | Translation | Notes |
|---|---|---|
| KJV | King James Version (1769) | Red letters, italics for translator additions, small-caps LORD. Public domain except in the UK (Crown letters patent). |
| WEB | World English Bible | Modern English, red letters. Public domain; "World English Bible" is a trademark of eBible.org (text unaltered). |
| BSB | Berean Standard Bible | Modern English with section headings. Dedicated to the public domain in 2023. |
| ASV | American Standard Version (1901) | |
| YLT | Young's Literal Translation (1898) | |
| DBY | Darby Translation (1890) | |
| WBS | Webster Bible (1833) | |

All seven come from eBible.org's USFM editions; download URLs and SHA-256 digests are pinned in
[`xtask/src/main.rs`](xtask/src/main.rs) and the data is rebuilt with `cargo run -p xtask --
build-data`. Provenance, licence statements and what was deliberately left out are in
[`LICENSES/`](LICENSES/README.md).

**Copyrighted translations (NLT, NASB, LSB, ESV, NIV, …) are never part of this repository** —
no text, no derived index, no test fixtures. You can add them yourself in either of two ways.

### Import a translation you own

Settings (⌘,) → Translations → **Import file…** / **Import folder…** (or ⌘I), or from a terminal:

```sh
bible-rs import ~/Downloads/MyBible.zip --abbrev NASB --name "New American Standard Bible"
```

Supported formats:

| Format | What to point at |
|---|---|
| **USFM** | a `.usfm`/`.sfm` file, a folder of them, or a `.zip` |
| **OSIS XML** | the `.xml`/`.osis` file |
| **Zefania XML** | the `.xml` file |
| **SWORD module** | the module `.zip`, its unpacked folder, or its `mods.d/*.conf` file. zText/RawText drivers in KJV, KJVA, NRSV or NRSVA versification; OSIS, ThML and GBF markup. **Locked modules** (e.g. purchased from a publisher) work with your unlock key: enter it in the *SWORD unlock key* field (or `--key`). |

The text is converted to bible-rs's format and stored only in your data folder
(`~/Library/Application Support/bible-rs/translations/` on macOS). Deuterocanonical books are
skipped. Remove an import from the same settings page or with `bible-rs remove <id>`.

### Online translations

Chapters are fetched from each publisher's own API as you read, and shown with the publisher's
notice (which links to their site, as their terms ask). [TRANSLATIONS.md](TRANSLATIONS.md) covers
every major modern translation: how to get it free, or why it has to be bought.

| Service | Translations | Key |
|---|---|---|
| **NLT API** (Tyndale) | New Living Translation | None needed. An optional free key from <https://api.nlt.to/> raises the limits |
| **NET Bible API** (bible.org) | NET Bible | None needed |
| **ESV API** (Crossway) | English Standard Version | Free for non-commercial use: <https://api.esv.org/> |
| **API.Bible** (American Bible Society) | Whatever your plan and the publishers allow, e.g. NASB, NKJV, CSB, AMP | <https://api.bible/> |

1. Settings (⌘,) → Translations → **Online translations**.
2. NLT and NET: click **Add NLT** or **Add NET**. ESV: **Get Free Key…** opens api.esv.org; paste
   the key and click **Add ESV**. API.Bible: paste your key, click **List My Bibles…**, and **Add**
   the ones you want. Keys are stored in the **macOS Keychain** (on Linux, a `secrets.json` that
   only you can read).
3. Pick the translation like any other, alone or in parallel columns.

What is stored locally follows each API's terms:

- **NLT API.** 50 verses a request and 500 requests a day without a key (500 and 5,000 with
  one). Longer chapters are fetched in several ranges, requests are spaced at least a second apart,
  and the day's count is kept so the limit is never passed. At most 500 verses are kept on disk,
  and never a complete book.
- **NET Bible API.** Requests are spaced at least a second apart. The NET's terms set no storage
  limit, so fetched chapters are kept for 30 days.
- **ESV API.** At most 500 verses and never more than half of any book are kept on disk. The
  oldest chapters go first, and a one-chapter book is shown but not stored. Requests are spaced at
  least a second apart (the limit is 60 a minute).
- **API.Bible.** Fewer than 500 consecutive verses are cached, and nothing older than 14 days is
  used. The copyright returned with each chapter is shown with API.Bible's citation, and each
  displayed chapter is reported through API.Bible's Fair Use Management System (FUMS) with an
  anonymous device id.

Full-text search covers local translations (bundled and imported). Online translations are read
chapter by chapter, and appear in parallel and compare views as their chapters load.

## Keyboard shortcuts

| | |
|---|---|
| ⌘K | Jump to a reference, translation or command |
| ⌘F or / | Search |
| ← / → | Previous / next chapter |
| ↑ ↓, Space, ⇧Space, PgUp/PgDn | Scroll |
| ⌘[ / ⌘] (⌥← / ⌥→) | Back / forward |
| Click, ⇧-click, J / K | Select a verse, a range, next / previous verse |
| Drag, ⇧-click | Choose words, extend them |
| 1–6, 0 | Highlight colour, remove highlight |
| N · B or ⌘D · ⌘C · ⇧⌘C · C | Note · bookmark · copy · copy with reference · compare |
| ⌘1…⌘9 | Switch translation |
| ⌘⇧P | Parallel translations |
| ⌘L · ⌘R · ⌘⇧L | Verse-per-line · red letters · theme |
| ⌘+ ⌘− ⌘0 · ⌘T | Text size · text & layout |
| ⌃⌘F | Focus mode |
| ⌘B · ⌘, · ⌘/ | Sidebar · settings · shortcut help |
| ⌘E · ⌘⇧E · ⌘I | Export Markdown · export JSON · import translation |

⌘/ shows them in the app:

![Keyboard shortcuts overlay](docs/screenshots/shortcuts.png)

## Deep links

`bible://` links open the app at a passage, selected. The path uses the same reference format as
[route.bible](https://route.bible) URLs, so `https://route.bible/jhn.3.16-18` becomes
`bible://jhn.3.16-18` by changing the host:

| | |
|---|---|
| `bible://jhn.3.16` | John 3:16 |
| `bible://jhn.3.16-18` | John 3:16–18 (a range within one chapter) |
| `bible://rom.8` | Romans 8 |
| `bible://1co.13.4-7?translation=web` | 1 Corinthians 13:4–7 in the WEB, if installed |

Books are lower-case USFM codes (`gen`, `psa`, `mat`, `jhn`, `1co`, `php`, `phm`, `jud`, …).
OSIS names (`John.3.16`, `1Cor.13.4-7`) and anything ⌘K understands (`bible://jn3:16`,
`bible://John%203:16`) work too. A range that runs into another chapter (`jhn.3.16-jhn.4.2`)
opens at its first verse.

On macOS the app bundle registers the scheme, so links open the app whether or not it is
running. From a terminal, `bible-rs open bible://jhn.3.16-18` (or `bible-rs bible://…`) starts
the app there; `bible-rs open "jn 3:16"` takes a plain reference.

## Performance

Measured on the machine bible-rs was built on: a headless Ubuntu VPS (AMD EPYC 7B13, 16 vCPUs)
with **no GPU** — the app runs under Xvfb with Mesa's llvmpipe software OpenGL, so window and frame
timings are pessimistic compared with a Mac. Criterion medians (`cargo bench`); startup is the
median of 15 launches (`scripts/bench-startup.sh`). macOS numbers from CI are [further
down](#on-macos).

**Startup** — target: first painted text in under 150 ms

| | Median |
|---|---|
| bible-rs: launch → first frame built (chapter typeset, ready to draw) | 118 ms |
| bible-rs: launch → first frame presented on screen | 162 ms |
| Empty window baseline (platform floor): built / presented | 104 ms / 146 ms |
| **bible-rs's own cost on top of the floor** | **≈ 15 ms** |

The first frame always contains the text. While the window and OpenGL context are created
(~100 ms here, almost all of it software GL), the translation being read is decoded on a
background thread (~25 ms; its search corpus is built later, after the first frame); frame 0 then
typesets the visible chapter (2–7 ms). Under software rendering the empty-window
floor alone is 146 ms, so presentation lands just over the target here; the app's own work fits
in ~15 ms.

**Search** — target: under 10 ms. KJV, 31,102 verses, whole Bible unless noted.

| Query | Time |
|---|---|
| `the` (a very common word — 27,435 verses) | 1.79 ms |
| `lov` (word prefix) | 0.20 ms |
| `melchizedek` | 0.15 ms |
| `love one another` | 0.28 ms |
| `"in the beginning"` (phrase) | 0.15 ms |
| `"jesus wept"` (phrase) | 0.16 ms |
| `light -darkness` (exclusion) | 0.28 ms |
| `faith`, New Testament only | 0.055 ms |
| `shepherd`, Psalms only | 0.008 ms |
| Building a translation's search corpus (once, on a background thread after the first frame) | 33 ms |

**Scrolling** — target: 60 fps or better. 900 frames scripted at ~2,200 px/s through 13
consecutive chapters:

| | Mean | p50 | p95 | p99 | Max |
|---|---|---|---|---|---|
| App work per frame (layout, underlays, tessellation input) | 0.18 ms | 0.12 ms | 0.22 ms | 3.1 ms | 4.7 ms |
| Frame interval (software rendering of the whole window) | 6.5 ms | 6.3 ms | 8.4 ms | | |

The p99 frames are the ones where a new chapter scrolls into view and is typeset; even those stay
well inside a 120 Hz frame (8.3 ms). Chapters next to the reading position are typeset while idle.

**Typesetting one chapter** (uncached, default settings):

| Chapter | Time |
|---|---|
| John 3, paragraphs (36 verses) | 1.95 ms |
| Genesis 1 (31 verses) | 2.14 ms |
| Psalm 23 (poetry) | 0.28 ms |
| Psalm 119 (176 verses, the longest chapter) | 8.6 ms |
| John 3, verse per line | 1.91 ms |
| John 3, KJV + WEB in parallel columns | 4.25 ms |

**Everything else**

| | Time |
|---|---|
| Decode the KJV (`.bbl` → in-memory model) | 17.7 ms |
| Read the metadata of all 7 bundled translations | 0.13 ms |
| Parse `1co13:4-7` | 1.3 µs |
| Suggest `revalation 21` (fuzzy book name with a typo) | 92 µs |
| Open the SQLite study store | 0.36 ms |

### On macOS (GPUI / Metal)

The desktop UI renders natively through **GPUI 0.3** (`gpui` + `gpui_platform` with Metal on macOS,
Direct3D 12 on Windows, and Vulkan/Wayland/X11 on Linux). `BibleIndex` virtualizes all 1,189
chapters at paragraph/block granularity via GPUI's `ListState`, with GPU-native `linear_gradient`
top/bottom edge fade masks and background-thread SQLite + `.bbl` initialization while the window
opens.

Measured with `cargo bench -p hephzibah-bible --bench layout` on Apple Silicon:

| Benchmark | Median |
|---|---|
| `BibleIndex::build` across all 1,189 KJV chapters | **182.7 µs** |
| Materialize Psalm 119 blocks (176 verses, single column) | **36.5 µs** |
| Materialize Psalm 119 blocks (176 verses, KJV + WEB parallel) | **71.6 µs** |

Build the release binary before measuring startup, scrolling or sidebar toggles. Keep the window visible during each run.

```sh
cargo test -p bible-core memory_budget -- --nocapture  # local and online buffer sizes
cargo test -p hephzibah-bible --lib sustained_recording -- --ignored  # 173 MB temporary WAV
cargo bench -p bible-core                # search, decoding, references, SQLite
cargo bench -p hephzibah-bible           # GPUI 1,189-chapter BibleIndex & Psalm 119 block build
cargo build --release --locked -p hephzibah-bible
RUNS=3 scripts/bench-startup.sh           # temporary profile and 900 scroll frames
PROFILE=populated RUNS=3 scripts/bench-startup.sh  # 10,000 notes and 200 synthetic recordings
scripts/bench-sidebar.sh                 # sidebar open/close frame pacing probe
hephzibah-bible search "love one another"
```

Changing reader columns releases the library’s inactive local translations and their search indexes. Existing readers can finish using their copies. Inactive online chapters leave RAM and can reload from the provider’s disk cache while valid. The memory tests count translation buffer capacities and search payloads. They exclude metadata, allocator overhead, and GPUI. The online tests use synthetic passages and a local HTTP server.

The startup report separates background database and translation work from elapsed time to the next GPUI frame callback. The callback approximates when the frame is visible. The scroll report measures shell construction, intervals between render starts and process peak resident memory. Layout and painting happen after shell construction. Set `FRAMES=60` for a short smoke test. The default run advances one reader block per frame after layout and counts chapters observed at the top of the viewport. This synthetic workload differs from wheel scrolling. A redraw retry after a 250 ms stall increments `redraw_retries` and leaves the delay in the interval data. It does not traverse the entire Bible.

## Study recovery

With automatic backups enabled, Hephzibah checks at startup and hourly while running. A snapshot is due 24 hours or seven days after the most recent managed backup, depending on the selected frequency. **Backup Now** creates one on demand. The app keeps the latest ten managed JSON snapshots under `backups/` in the data folder. Copy important backups to a separate device for protection against drive loss.

Recovery snapshots include notes, highlights, bookmarks and reading history. Recordings, translations, credentials and preferences are separate. The app verifies each snapshot by importing it into a temporary in-memory database. Erasure stops if that check fails or if the study data changes during backup. Import a snapshot through Data settings to merge its contents into the current library. For a complete recovery check use an empty profile.

## Building

Requires Rust 1.95+ (macOS builds use `gpui_platform`'s `runtime_shaders`, so Command Line Tools
alone suffice without a full Xcode installation).

```sh
# Linux needs: libxkbcommon-dev libwayland-dev libx11-dev libvulkan-dev
cargo build --release -p hephzibah-bible
./target/release/hephzibah-bible
```

On macOS, `scripts/bundle-macos.sh` builds `dist/Hephzibah Bible.app` (`UNIVERSAL=1` for arm64 +
x86_64, `SIGN_IDENTITY=…` to sign), `scripts/package-macos-unsigned.sh` creates a shareable
unsigned zip with a 1-click installer, and `scripts/release-macos.sh` builds the universal
notarized DMG, zip, checksums, and Sparkle appcast ([RELEASING.md](RELEASING.md)).

On Windows, `cargo build --release -p hephzibah-bible` builds `hephzibah-bible.exe` and
`scripts/package-windows.sh` builds the per-user NSIS installer; [WINDOWS.md](WINDOWS.md) covers
building, cross-compiling, and installing.

Other tasks:

| | |
|---|---|
| `cargo test --workspace` | core (model, format, search, references, study, YouVersion API with a mock server) and desktop typesetting/UI tests |
| `cargo run -p xtask -- build-data` | re-download the pinned public-domain sources and regenerate `data/translations/*.bbl` |
| `scripts/screenshots.sh` | regenerate `docs/screenshots/` under Xvfb |
| `BIBLE_RS_HOME=/some/dir bible-rs` | use another data folder |

The binary doubles as a small CLI:

```sh
bible-rs read "jn 3:16-18" --translation web
bible-rs search '"in the beginning"' --scope nt
bible-rs list
bible-rs import path/to/module.zip [--abbrev X --name "…" --key UNLOCK]
bible-rs export --markdown -o notes.md
bible-rs import-notes notes.json
bible-rs open bible://jhn.3.16-18
```

## How it's built

```
crates/core   bible-core: canonical book grid, verse-indexed model, .bbl format,
              search, reference parsing, SQLite study store, speech matching, YouVersion provider
crates/app    hephzibah-bible: GPUI 0.3 desktop app — virtualized ListState reader,
              responsive Taffy Flexbox views, dual-screen Presenter, local STT & sermons,
              sidebar, ⌘K palette, study pages, settings, native menus, CLI
xtask         reproducible bundled-data build from pinned public-domain sources
data          generated .bbl files (public domain only)
```

See [DECISIONS.md](DECISIONS.md) for the GPUI 0.3 architecture, block-level virtualization, data
format, SIMD search, and licensing approach.

## License

Code: MIT ([LICENSE](LICENSE)). Bundled translations: public domain ([LICENSES/](LICENSES/README.md)).
Fonts: Literata and Inter, SIL Open Font License 1.1.
