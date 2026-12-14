# Design decisions

Why bible-rs is built the way it is, and what was traded away. The brief: a very snappy, extremely
fast native Bible reader for the Mac — nicely formatted text, search, highlights, notes — built on
a headless Linux VPS.

## GUI toolkit: GPUI 0.3 (`gpui` + `gpui_platform`)

The desktop app originally prototyped on `egui`/`eframe` before cutting over cleanly to **GPUI 0.3** (`gpui` + `gpui_platform`) for native Metal/Direct3D 12 GPU rendering, real Taffy Flexbox layout, first-class Core Text / DirectWrite text shaping, and zero third-party window/menu shim crates (`eframe`, `egui`, `egui_kittest`, `muda`, and `winit` are all removed).

| Option | Typography | Layout & Speed | Why chosen / not chosen |
|---|---|---|---|
| **GPUI 0.3** ✔ | Native Core Text (macOS) / DirectWrite (Windows) / cosmic-text (Linux) via `StyledText` + `HighlightStyle` + `TextLayout` | Taffy Flexbox, GPU-accelerated Metal/DX12/Vulkan, variable-height `ListState` virtualization, native `cx.set_menus` / `TitlebarOptions` / `cx.open_window` | Selected: targets smooth scrolling at 120 Hz, GPU-native `linear_gradient` fade masks, crisp responsive layouts down to 620 × 420, and true native multi-window projection without FFI hacks. |
| egui (eframe) *(retired)* | HarfRust + skrifa CPU rasterization | Immediate-mode layout without real Flexbox; needed `muda`, `NSToolbar`/`NoDragView` AppKit workarounds, and secondary viewport shims | Replaced in the GPUI transition to simplify windowing/menus, eliminate manual pixel layout hacks, and unlock GPU-native fade masks and smooth 120 Hz rendering. |
| iced | Good (`cosmic-text`) | Retained Elm tree | Virtualized 31,102-verse rich-text selection and custom multi-window live stage projection are much cleaner in GPUI's entity/view architecture. |
| Tauri / Electron | Browser-grade | WebView start-up & memory | 100+ MB footprint and slow first paint contradict the instant-startup goal. |

Key GPUI architectural choices:

- **Block-level `ListState` virtualization across all 1,189 chapters.** `BibleIndex` builds an O(log 1,189) prefix-sum index across all 1,189 chapters in < 1 ms and caches materialized `ChapterBlocks` in a bounded LRU. Huge chapters like Psalm 119 split into granular paragraph/poetry/verse blocks to target 120 Hz scrolling and window resizes reflow smoothly via Taffy Flexbox without losing reading position.
- **Allocation-light rich text & selection.** Each block caches base runs (verse numbers, red letters, italics, small-caps `LORD`) and merges dynamic study highlight/selection/search overlays at render time via GPUI `StyledText` + `HighlightStyle` + `TextLayout` hit-testing.
- **GPU-native fade masks.** Both the scrolling Scripture reader and the Presenter vertical verse wheel composite `linear_gradient` top and bottom edge masks directly on the GPU so text dissolves cleanly at the viewport edges.
- **Single reusable `TextInput` + design-token codegen.** `crates/app/build.rs` compiles `crates/app/assets/design-tokens.json` directly into GPUI `Rgba`/`Hsla` palettes, `BoxShadow` elevations, and metric constants (`gpui_tokens.rs`). All UI surfaces compose a small set of `RenderOnce` primitives and one IME-ready `EntityInputHandler` `TextInput` entity without third-party UI kits.
- **Native multi-window Presenter.** Dual-screen Presentation Mode opens a chromeless Projector Window via GPUI's native `cx.open_window(...)` sharing a single reactive `Entity<PresenterModel>` with the Operator Desk — zero polling or secondary-viewport workarounds.
- **Runtime Metal shader compilation (`runtime_shaders`).** `gpui_platform` enables `runtime_shaders` so macOS builds work with Command Line Tools alone (no full Xcode install required).

## Typography

- **Literata** (TypeTogether for Google Play Books; SIL OFL) for Scripture: designed for long-form
  screen reading, with roman + italic variable fonts. Weight and optical size are pinned per role
  (body 400 @ 14 pt, headings 600, book titles 300 @ 60 pt optical size).
- **Inter** (OFL) for the interface and for verse numbers, which contrast with the serif text.
- Measure capped at ~34 em (≈ 65–75 characters per line), line height 1.62, both adjustable.
- Verse numbers are superscripts followed by a no-break space, so a number never ends a line apart
  from its verse.
- Paragraphs get a first-line indent except after headings (book convention); poetry lines get a
  level indent plus a hanging indent for wrapped lines; stanza breaks add space; `Selah` and
  similar lines are right-aligned.
- The divine name (`\nd`, `<divineName>`) is rendered in small capitals using GPUI `BaseRunKind::SmallCaps` styling on the baseline alongside surrounding Literata body text.
- Words of Christ in red (toggle), KJV translator additions in italics, Psalm superscriptions in
  muted italics, section headings in semibold.
- Light, sepia and dark palettes chosen for long reading (warm paper, not pure white; not pure black).

## Data: one verse-indexed model, many sources

Every translation — bundled, imported or fetched — becomes the same structure: one UTF-8 string of
verse text plus flat arrays of verses, structural *marks* (paragraph, poetry line + level, stanza
break, heading, Psalm title) and character *spans* (words of Christ, additions, divine name, Selah),
all keyed to the canonical **66-book / 1,189-chapter KJV grid**. Using one grid is what makes
verse-aligned parallel columns, the compare view, and translation-independent highlights possible.

`.bbl` files store that model as column arrays compressed with zstd (level 19 for bundled data):
the 4.1 MB KJV is 1.04 MB, all seven bundled translations ≈ 7 MB. The JSON metadata header is
uncompressed, so listing translations never decompresses anything. Decoding is a handful of linear
passes (~18 ms for a whole Bible) and happens on a background thread while the window opens; other
translations decode lazily (or are warmed after the first frame), so switching is instant.

Bundled data is generated by `cargo run -p xtask -- build-data` from eBible.org USFM archives whose
URLs and SHA-256 digests are pinned in the repository, using the same USFM importer users get.

## Translations and licensing

Only public-domain texts are bundled: KJV, WEB, BSB, ASV, YLT, Darby, Webster (provenance and
licence notes in `LICENSES/`). Bible in Basic English was left out because its status outside the
US is unclear. Copyrighted translations — NLT, NASB, LSB, ESV, NIV, … — never appear in the
repository: no text, no derived index, no test fixtures (tests use public-domain words in the
*format* of each source).

The pluggable provider interface (`Library` → bundled / imported / online entries, all answering
`chapter(id, chapter)` without blocking) gives users two routes to licensed texts:

1. **Import a file they own** — USFM (file/folder/zip), OSIS XML, Zefania XML, or a **SWORD
   module** (zText/RawText, KJV/KJVA/NRSV/NRSVA versification, OSIS/ThML/GBF markup, and Sapphire-II-locked
   modules with the user's unlock key — the cipher is verified against SWORD's own C++
   implementation). The converted `.bbl` lives only in the user's data folder.
2. **Fetch from a publisher's API.** The NLT API (Tyndale) and the NET Bible API (bible.org)
   without a key, the ESV API (Crossway) with a free key, and API.Bible (NASB, NKJV, CSB, … where
   the user's plan and the publisher allow) with the user's key. Keys are stored in the macOS
   Keychain (the `keyring` crate; a 0600 file elsewhere). A per-translation background worker
   fetches chapters on demand, rate-limited, and the cache follows each API's terms:
   - NLT: 50 verses a request and 500 requests a day anonymously, 500 and 5,000 with a free key.
     Long chapters are fetched as consecutive ranges, every request is spaced ≥ 1 s, and the day's
     count persists across launches so the limit is never passed. Tyndale's permission statement
     caps quotation at 500 verses and never a complete book; the cache keeps to both.
   - NET: no storage limit in its terms; requests spaced ≥ 1 s, chapters refreshed after 30 days.
     The NET isn't bundled even though it is free to copy: "free means free" forbids bundling it
     with anything sold, and this repository's licence allows selling builds.
   - ESV: never more than 500 verses stored and never more than half of any book (a one-chapter
     book is displayed but not stored); requests spaced ≥ 1 s (limit is 60/min).
   - API.Bible: fewer than 500 consecutive verses cached, refreshed within 14 days; every
     displayed chapter is reported through **FUMS** (Fair Use Management System) with an
     anonymous device id.

   Each online chapter ends with the publisher's notice (the copyright API.Bible returns, plus its
   citation), and the notice is a link to the publisher's site: the ESV, NET and API.Bible terms
   ask for a link as well as the notice. [TRANSLATIONS.md](TRANSLATIONS.md) records which modern
   translations can be had free this way and why the rest can't.

Highlights, notes and bookmarks are keyed by canonical reference, not by translation, so they
follow the reader across translations.

## Search

No inverted index: each translation lazily builds a normalized corpus (lower-case, diacritics
folded, apostrophes joined, punctuation → spaces) laid out as `" w1 w2 … "` per verse. A term is a
SIMD substring scan (`memchr::memmem`) for `" term"`, a phrase is a longer needle, and because
verses are wrapped in spaces and needles never contain a double space, a match can't straddle two
verses. Mapping a hit to its verse is a binary search, after which the scan jumps to the next
verse. Multi-term queries scan the longest (rarest) term first, then filter candidates. Results:
0.15–1.8 ms on the KJV (see README), comfortably inside the 10 ms budget, with no index to
build at import time or store on disk.

## Storage

One SQLite file (`study.sqlite`, WAL mode) holds highlights, notes, bookmarks and settings; it is
mirrored in memory (hundreds of rows) so the reader can query it per verse every frame. Settings
(including the reading position) are written at most every 1.5 s, so scrolling never waits on
disk. Export to JSON (round-trips via import) and Markdown.

## Highlights: whole verses, words, and stretches across verses

A highlight can cover a whole verse, a few words of one, or a stretch across verses. The store
keeps highlights per verse, and a verse can hold several. Each records the chars it covers in the
verse's text (`start`, and `end`, which is empty when it runs to the verse's end) and, for part of a
verse, the words themselves (`quote`). A stretch across verses is stored as the tail of the first
verse, the middle verses whole, and the head of the last. Keeping everything per verse leaves
lookups as they were (one map read per verse while painting) and lets each verse's highlights be
merged on their own. The range logic is in `bible-core` (`highlight.rs`).

**Offsets and translations.** Highlights are keyed by canonical reference and show in every
translation, but char offsets only mean something in the text they were counted in. A highlight of
part of a verse is placed in another text where its words are (ignoring spacing, the occurrence
nearest its offset). John 3:16's "God so loved the world" lands on the same words in the KJV and
the WEB. When the other translation words it differently, the highlight **falls back to the whole
verse**, so it never disappears. Hiding it was the other choice; a highlight that vanishes on
switching translation looks like lost data. When several fall back at once, the one coloured most
recently is on top.

**Overlaps.** Colouring over a highlight replaces it where they overlap, like a highlighter over a
highlighter: the newest colour is on top, and the rest of the older one stays. Neighbours of one
colour with only spaces between them join, keeping the earlier date. Each highlight keeps when it
was made (what lists show) apart from when it was last coloured (what decides the top colour), so
recolouring an old highlight puts it on top without moving it in the lists. Clearing part of a highlight
leaves the rest. Edits are made against the text being read, so a verse that's edited is stored
again in that text's offsets, exactly as it was shown. A highlight that had fallen back to the whole
verse there becomes whole-verse.

**Choosing words.** Clicking a verse selects it and shift-click extends to
whole verses, as before. Dragging across text chooses words within one chapter, and shift-click
carries that choice on. Keys 1 to 6, 0 and the verse menu act on the chosen words when there are
some, and copying copies just them. Chosen words belong to the translation they were counted in:
switching translation lets go of them and leaves their verses selected.

**Migration.** The SQLite file's `user_version` goes from 0 to 1. The highlights table gains
`char_start`, `char_end`, `quote` and `edited`, and `char_start` joins its key. The old rows are
copied across as whole-verse highlights with their colour and date. JSON exports add `start`,
`end` and `quote` only for parts of verses, and `edited` only when it differs from `created`, so older exports import as
whole verses, and an older app reading a newer export sees whole verses. An older app opening a
migrated file still reads its highlights but can't save new ones.

## macOS integration

- **Native menu bar via GPUI (`cx.set_menus` + `actions!`).** All menu commands, keybindings, and
  live checked states (theme, reading mode, parallel columns, red letters, sidebar, active study
  page) route directly through GPUI's typed action system — replacing `muda` and platform-specific
  AppKit menu code completely.
- **Unified transparent titlebar via GPUI `TitlebarOptions`.** `TitlebarOptions { appears_transparent: true, traffic_light_position }` positions macOS traffic lights directly on the 52 pt titlebar centerline (`y = 26`, derived from `design-tokens.json`) without custom `NSToolbar` or `NoDragView` AppKit shims.
- **Dual-screen Presenter via `cx.open_window`.** Opening the Projector Window spawns a native
  chromeless GPUI window observing the same `Entity<PresenterModel>` as the Operator Desk.
- **Native deep links (`Application::on_open_urls`).** GPUI's built-in URL handler receives
  platform `bible://` deep links, queues them, and wakes the GPUI shell via an event-driven channel
  (no custom Objective-C `NSAppleEventManager` shims or polling).
- **Packaging & updates.** `scripts/bundle-macos.sh` builds `Hephzibah Bible.app` (icon,
  `Info.plist`, optional Sparkle, ad-hoc or Developer ID signature), `scripts/package-macos-unsigned.sh`
  produces a shareable unsigned zip with a 1-click installer, and `scripts/release-macos.sh` builds
  universal notarized DMGs and appcasts. Minimum deployment target is macOS 11.0.

## Visual design: the Paper designs

The interface follows the high-fidelity designs in the Paper file "Bible" (Screens 01–09, Flows
10–34 and the Design System page). How they map onto the app:

- **Tokens are compiled in.** `crates/app/assets/design-tokens.json` is the design's token file,
  copied verbatim. `build.rs` turns it into Rust constants: one `Palette` per theme whose fields
  are the design's colour roles (`paper`, `ink`, `ink_2`, `accent_soft`, `fill`, …), the six
  highlight fills and swatches, the shadows as ring + drop `Elevation`s, the type scale
  (`text::BODY`, `text::LABEL`, …) and the metric groups (`space`, `radius`, `titlebar`,
  `reading`, …). Nothing is parsed at startup; a changed token is a rebuild.
- **Baseline alignment & Flexbox rhythm.** GPUI's Core Text / DirectWrite text engine and Taffy
  Flexbox lay out every view (reader, sidebar, toolbar, study pages, presenter console, settings,
  and compact 620 × 420 windows) without manual pixel layout hacks.
- **The reader runs under the toolbar.** The toolbar is a row of glass capsules over the top of
  the reader; at rest it is transparent over the page, and once text scrolls beneath it takes the
  translucent toolbar material and a hairline. Each chapter ends with 80 pt of space, more than
  the toolbar plus the page's top margin, so a chapter scrolled to its start shows nothing of the
  previous one above it.
- **Floating source list.** The sidebar is a 256 pt panel inset 8 pt from the window's edges,
  holding the traffic lights and its own toggle in its header, then Study (bookmarks, highlights,
  notes, expandable in place) and Books (testaments → books → a chapter grid with activity dots).
  Search moved to the toolbar's field; while it has a query the sidebar shows the results.
- **First launch** opens a 960 × 680 window with the onboarding steps (translation, then theme and
  reading size); finishing them grows it to the reader's 1280 × 800. Settings saved before
  onboarding existed count as onboarded, and the startup/scroll probes skip it. The design's
  third step ("Ready") isn't drawn, so the second step's Continue opens the reader.
- **Pages take the reader's place.** The Flows frames add full pages (the translation library,
  then the study collections, history and plans). The sidebar's rows open them; the toolbar
  keeps back/forward (Back returns to the reader) and swaps the pickers and view tools for a
  200 pt field that filters the page. Rows show the real data: sizes are each text's decoded
  size from its file header, descriptions and years of the bundled texts are a small table in
  `bundled.rs`.
- **The reader's top stays at the reader screens' 40 pt.** Frames 01–03 pad the page 40 pt above
  the chapter heading; the later Flows frames (22, 23, 32, 34) draw the same reader with 24. The
  reader keeps 40 so the reader screens match, and those frames sit 16 pt lower than drawn.
- **A search that finds nothing suggests a spelling that does.** Each query word is compared
  with the translation's vocabulary (edit distance up to 1–3 by length); one word is swapped at
  a time and the nearest relative to the word's length that finds verses wins.
- **An online chapter that can't load gets a page, not a line.** When the reading translation is
  online and the chapter fails, the reader's place shows why (no connection, or the provider's
  own reason), Retry, a local translation instead (the KJV when installed) and the chapters the
  disk cache still holds, as the design's frame 33. Its error toast stays until clicked away or
  the chapter loads. Parallel columns keep their one-line message.
- **Toasts are the design's inverse capsules** at the bottom centre of the main area, 4 s for
  messages; errors stay. On the Mac a message fades out over its last 0.2 s and the toasts above
  slide down into its place, each keeping to the centre line. Toggling a bookmark replaces the
  verse's toast still showing, so a few quick toggles show one toast with the latest state.
- **Menus and popovers share design-token surfaces.** Native app menus are driven by
  `cx.set_menus` + `actions!`, while in-window popovers (Book Picker, Translation Picker, Text
  Format, Verse Action Bar, Compare, and Note editor) share GPUI's `design-tokens.json` surface,
  border, elevation, and spacing tokens. The Book Picker guards reader chapter keys while open,
  keeps `⌘C`/`⇧⌘C` copy working, and closes on Escape before clearing verse selections.
- **Empty and error states share one widget and one axis.** Notes, Bookmarks, Highlights,
  History, finished plans, the offline error and a search that found nothing all draw
  `pages::Empty`. Each sits optically centred in the space it fills, with 45 % of the leftover
  height above it, where frames 32 and 33 anchor theirs near the top. Buttons centre on what
  shows: a ghost button's padding is invisible at rest, and centring its box would pull the row
  7 pt left, as the design does. Hints that don't fit the width wrap into centred rows.
- **Compact windows fold the toolbar, not the sidebar.** Below a 760 pt toolbar the view tools
  and the search field become one Search + More capsule (frame 34), book names shorten ("Rom 8")
  and the reader keeps 80 pt margins (a 560 pt measure at 720). The sidebar stays where the user
  left it; More can show or hide it. While searching, the 136 pt field takes the capsule's place.
  ⌘T (Text & Layout) is a menu command rather than a row in Settings › Shortcuts, which keeps the
  designed list.
- Static Inter 500/600 instances and Literata roman/italic fonts are bundled and registered with
  GPUI via `cx.text_system().add_fonts(...)` at startup so typography is identical across macOS,
  Windows, and Linux.

## Deep links

- **`bible://jhn.3.16-18`: route.bible's reference format.** Lower-case USFM book codes, dots
  between chapter and verse, `-18` for a same-chapter range. The codes are the ones every
  translation is already keyed by (`BookInfo::code`), and a web page that links to route.bible
  can link to the app by swapping the host. OSIS names and ⌘K's free-form references are
  accepted as well; only the dotted form is parsed strictly, so `jhn.3-5` (a chapter range) is
  refused rather than guessed.
- **One chapter at a time.** The reader's selection never crosses a chapter, so a range that
  does (`jhn.3.16-jhn.4.2`) opens at its first verse.
- **macOS: GPUI's native `Application::on_open_urls`.** Registered on the GPUI `Application`
  before `run()`, so links that launch the app and links arriving while running both wake the
  shell via the async wakeup channel and select/center the target passage cleanly.
- **Linux and the CLI:** `bible-rs bible://…` and `bible-rs open …` start the app at the link.
  There is no Linux package to carry a `.desktop` handler yet, and no single-instance handoff,
  so a second link opens a second window.

## Windows

The Windows app runs the same GPUI 0.3 desktop codebase (`gpui_platform` Direct3D 12 + DirectWrite)
with Windows-specific OS integration (`cfg(windows)`). [WINDOWS.md](WINDOWS.md) is the user-facing
guide.

- **Direct3D 12 via `gpui_platform`.** Renders natively on Direct3D 12 (falling back to Windows'
  software renderer if no hardware adapter is available) with DirectWrite text shaping.
- **Shortcuts & menus.** Menus and keyboard shortcuts map through GPUI's native action/keybinding
  system (`secondary` -> `Ctrl` on Windows, `Cmd` on macOS), with `F11` for full-screen focus mode.
- **NSIS per-user installer.** `scripts/package-windows.sh` builds a per-user NSIS installer
  (bundling `DirectML.dll` alongside `hephzibah-bible.exe`), requiring no administrator prompt.
  It links against the dynamic MSVC runtime (`/MD`) to match `ort-sys`'s prebuilt ONNX Runtime.
- **Updates & Share Verse.** GitHub release updates check daily and on demand; Share Verse renders
  verse cards to PNG and copies/saves them cleanly; API keys live in Windows Credential Manager via
  `keyring`.

## What was traded away

- Highlights of part of a verse fall back to the whole verse in a translation that words it
  differently.
- No footnotes or cross-references from the source texts (dropped at import).
- SWORD modules in versifications other than KJV(A)/NRSV(A) (e.g. Vulgate, Synodal) aren't supported yet;
  deuterocanonical books are skipped everywhere to keep the 66-book grid.
- Search covers locally available text; online translations are searched via their own sites.

## Post-migration reliability and performance

The [hardening tracker](https://linear.app/ruchs/issue/RUC-272/harden-hephzibah-after-the-gpui-migration) records the implementation and verification work.

- The shell owns navigation, window composition and actions. Modules under `gpui_ui/shell/` handle application lifecycle, backup and recovery, study events, preferences, search, recordings and presentation. The reader and projector retain their native GPUI rendering paths.
- Multi-row changes run in SQLite transactions. A staged copy isolates the in-memory cache during imports and multi-verse edits. This trades temporary memory for rollback safety. Single-verse operations avoid copying the entire store.
- Recovery uses a detached study snapshot. Serialization, file sync and a full restore comparison run on the background executor. A generation check prevents erasing newer changes. The generation belongs to this process, so avoid concurrent external writers.
- Reading time accrues while the reader is active. Scrolling replaces a pending 500 ms position save. Focus loss and shutdown flush position, and session checkpoints run every 20 seconds.
- Replacing a GPUI task cancels delivery of outdated search, catalog and transcript results. Search keeps indices and builds visible snippets lazily. Study lists virtualize rows from 16 items upward. Filtering and preparing row data can still scale with collection size.
- The reader cache revisits pending columns on demand and updates recency on hits. The online generation advances once per notification. A wakeup can still refresh the shell.
- The stage advances transitions on GPUI frame callbacks. Background polling continues for active speech, recording and download work. Telemetry alone does not explicitly notify the projector. Full capture queues count missing samples separately for speech and recording so the UI can report loss.
- Performance reports distinguish shell construction from frame intervals. Sidebar counters measure reader block renders. Qualify 120 Hz independently on a suitable display, with a second screen for projector latency, a real microphone for recording reliability and an extended run for memory stability.

### Memory use on smaller computers

- The reader keeps up to 12 chapters on machines with 4 GiB RAM or less or an unknown capacity, 24 below 8 GiB, and 48 otherwise. Divide that count by the number of translation columns, with a minimum of six chapters.
- Settings › Present lists speech models from smallest to largest. Downloads are manual so users can prepare for offline use while other apps are running. The recommendation considers the machine and recent available RAM. A model that cannot start now can still be downloaded for later.
- Live and staged transcription check available memory before selecting an installed model and again before loading ONNX. The provisional launch budgets are 512 MiB for Moonshine Tiny, 1536 MiB for Moonshine Medium and 2560 MiB for Parakeet. These are estimates including headroom. They need validation on low-memory machines. Unknown memory allows a load attempt. Memory changes after launch can still cause failures.
- If the preferred model cannot start, try installed models from smallest to largest. Audio capture can run alone. The optional semantic index waits for active listening and at least 1024 MiB available when known.
- Run `cargo test -p hephzibah-bible --lib sustained_recording -- --ignored` with 173 MB of scratch space to exercise the recording queue, WAV writer and readback with 30 minutes of accelerated synthetic audio. The sender waits for capacity. Repeat with real-time capture, concurrent inference and slow storage before qualifying live use.
- Sidebar toggles with zero interval samples provide block counts and shell construction times only. Use `RUNS=3 bash scripts/bench-startup.sh` to capture scroll intervals. Repeat with `PROFILE=populated` and record display refresh rate and peak RSS.
