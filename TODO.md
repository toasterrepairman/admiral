# Admiral — TODO

Roadmap for bringing Admiral back to a native GTK 4 / libadwaita chat viewer.
Written 2026-11-24 from an audit of commit `e33ac89`.

Everything under **Ground truth** was checked live against the services or the
crate sources on that date. Everything else comes from reading the code. Symbol
names refer to `e33ac89`.

**Order of work:** 1, 2, 3.1, 4 (spike, go/no-go), 8, 7, 5, 6, 9, 10.
Sections 5 and 6 can be interleaved with 7.

---

## Ground truth (verified 2026-11-24)

### Services

- **Twitch IRC works anonymously on both transports, with full tags.**
  TCP `irc.chat.twitch.tv:6697` is what the app uses today (`SecureTCPTransport`);
  WebSocket `irc-ws.chat.twitch.tv:443` is the other option.
  In a 45 s sample across 8 live channels: 734 `PRIVMSG`, `emotes` tag set in 19%,
  `badges` in 89%, plus 17 `USERNOTICE` and 5 `CLEARCHAT`. Busiest channel averaged
  about 9 msg/s; the current active-tab cap is 150 msg/s, so throughput is not the problem.
- **A `JOIN` for a channel that doesn't exist gets no reply at all**: no `JOIN` echo,
  no `ROOMSTATE`, no `NOTICE`. Joining a real channel echoes `JOIN` and `ROOMSTATE`
  (which carries `room-id`).
- **7TV v3 is alive by numeric channel ID** (`/v3/users/twitch/{channel_id}`,
  `/v3/emote-sets/global`). Lookup by login returns 404 for every channel tested,
  so always start from the numeric ID that IRC messages already carry.
- **BTTV and FFZ answer anonymously by numeric channel ID.** BTTV returns a JSON 404
  (`user not found`) for channels with no BTTV profile; treat that as "no emotes".
- **`badges.twitch.tv` (the old unauthenticated badge API) no longer resolves.**
  Badge artwork now needs Helix (`GET /chat/badges`, `GET /chat/badges?broadcaster_id=`),
  i.e. a Client ID and a token.

### Crates

- The gtk-rs stack in use is one generation behind: gtk4 0.10, libadwaita 0.8, glib 0.21,
  webkit6 0.5. Current: gtk4 0.11.5, libadwaita 0.9.2, glib 0.22, gio 0.22 (released Feb–Sep 2026).
- The flake's locked nixpkgs provides GTK 4.20.3 and libadwaita 1.8.1.
- `twitch-irc` went 5.0.1 (Aug 2023) to 6.1.3 (Oct 2026). The breaking changes do not
  touch what Admiral uses (anonymous login, `join`, incoming stream, `SecureTCPTransport`).
- `twitch-irc` 6 and `reqwest` 0.13 are the current generation; staying on `reqwest` 0.12
  puts two copies of it in the tree.

### GTK 4, libadwaita and tokio (verified 2026-11-25, during the rewrite)

- **GTK 4 does not show a window that joins an application**; something must call
  `present()`. A `set_default_size` after `present()` is a no-op: the size has to be
  set before the window is shown (the app sets 860×640 in `constructed()`).
- **A `gtk::ListView` materialises only the rows around the anchor** (200 on each
  side, plus 2, per `gtklistview.c`): memory tests cannot assume every row exists.
- **`ListView::scroll_to` is deferred to the next allocation and silently does
  nothing on an unallocated tile**; and a compensation applied right after it lands
  one frame late, after the deferred scroll. The view's follow logic therefore
  requires the scroll to be confirmed by two consecutive `at_end()` passes before
  it rests, and re-arms on later frames otherwise.
- **`Allocating size to GtkListItemWidget … without calling gtk_widget_measure()`
  warnings are GTK-internal noise**: the check sits behind `G_ENABLE_DEBUG` in
  `gtkwidget.c` and fires when list items are re-bound mid layout cycle. Not an
  app-side fault; they appear only in debug builds of GTK.
- **`Handle::block_on` cannot drive a `current_thread` runtime's IO and timer
  drivers — only `Runtime::block_on` can** (tokio's own docs). The runtime is
  therefore built on and owned by the `admiral-io` thread, which sits inside
  `Runtime::block_on` for the connection's life; a oneshot gate releases it.
  A runtime that nothing blocks on runs no task at all, silently.
- **libadwaita 1.8.1 has neither `AdwSpinner` nor `AdwShortcutsDialog`** (both
  arrive with 1.9): the app uses `gtk::Spinner`, and the shortcuts dialog is an
  `AdwPreferencesDialog` with `gtk::ShortcutLabel` rows.
- **This Nix excludes untracked files from a dirty flake tree**: a `nix build`
  of fresh modules fails with `file not found for module` until they are
  `git add`-ed (staging is enough; no commit needed).

### History

- Badges, sub/raid notices, timeouts, `/me` styling and bits have **never** been in this
  repo (no commit in any version references them). Section 6 is new work, not restoration.
- The pre-WebKit renderer (commit `ec7a5cd`, 2025-10-06) was a `gtk::ListBox` with
  `Texture`/`Picture` emotes and a click `Popover`. It does not recycle rows. It is a
  useful reference for emote loading and the popover.

---

## 1. Version bump

- [x] Confirm the tree builds before touching anything (`nix build`, and `cargo check` inside `nix develop`). This was not done during the audit. (Verified during the rewrite, 2026-11-25: both green.)
- [x] Bump the toolkit generation:

  | Crate | Now | Target | Notes |
  |---|---|---|---|
  | `gtk` (gtk4) | 0.10, `v4_12` | 0.11.5, at least `v4_14` | features exist up to `v4_24`; enable up to what the flake's GTK provides (4.20 today) |
  | `adw` (libadwaita) | 0.8, `v1_6` | 0.9.2, `v1_7` or `v1_8` | `v1_7` adds `AdwWrapBox`, `AdwToggleGroup`; `v1_8` adds `AdwShortcutsDialog` |
  | `glib` | 0.21 | 0.22 | |
  | `twitch-irc` | 5.0.1 | 6.1.3 | see below |
  | `reqwest` | 0.12 | 0.13.5 | matches `twitch-irc` 6 |
  | `tokio` | `full` | slim features | `twitch-irc` needs `rt`, `time`, `sync`, `macros` (plus `net`, `io-util` for TCP) |
  | `webkit6` | 0.5 | 0.6.1 for now | keeps WebKit compiling until section 7 removes it |

- [x] Adapt to `twitch-irc` 6:
  - `PrivmsgMessage` gains `reply_parent` (typed replies).
  - `UserNoticeEvent` variants are now `SubOrResub`, `Raid`, `SubGift`, `SubMysteryGift`,
    `AnonSubMysteryGift`, `GiftPaidUpgrade`, `AnonGiftPaidUpgrade`, `Ritual`,
    `BitsBadgeTier`, `Announcement`, `Unknown`.
  - `RoomStateMessage.followers_only` spelling fixed; IRC tags are now `HashMap<String, String>`.
- [x] Remove the `[toolchain]` table from `Cargo.toml` (not a Cargo key; the flake uses stable).
- [x] Decide on edition 2024 (optional; not required). (Taken.)
- [x] `cargo update` for the remaining crates (`serde`, `serde_json`, `url`, `toml`). (serde 1.0.228 and toml were already latest; serde_json 1.0.154, url 2.5.9, form_urlencoded 1.2.3 on 2026-11-25.)

Widgets the new generation unlocks, relevant here:

| Widget | Needs | Use |
|---|---|---|
| `AdwWrapBox` | libadwaita 1.7 | wraps children line by line: the candidate for text plus inline emotes |
| `AdwSpinner` | 1.6 | "Connecting…" state |
| `AdwBanner` | 1.3 | inline connection status / errors |
| `AdwPreferencesDialog`, `AdwAboutDialog`, `AdwAlertDialog` | 1.5 | settings, About, confirmations |
| `AdwBreakpoint` | 1.4 | narrow-window layout (hide timestamps, etc.) |
| `AdwShortcutsDialog` | 1.8 | keyboard shortcuts |
| `AdwStatusPage`, `AdwToast`, `AdwToastOverlay` | 1.0 | empty / error states, transient messages |
| `AdwTabPage::set_needs_attention` | 1.0 | unread attention on background tabs |
| `gtk::ListView`, `gtk::SectionModel` | GTK 4.10, 4.12 | recycling message list, date separators |
| `gtk::UriLauncher` | GTK 4.10 | opening links (replaces the `open` crate) |

---

## 2. Dead code and dependency cleanup

- [x] Delete `src/auth.rs` and `mod auth;` (never called; placeholder `CLIENT_ID`). See decision D1.
- [x] Remove unused crates: `dirs`, `regex`, `libsecret` (no reference anywhere), `keyring` and `open` (only the dead auth module).
- [x] Remove the direct `gio = "0.20.9"` dependency: unused, and the wrong generation. Code uses `adw::gio`.
- [x] Remove `shellexpand`; use `glib::user_config_dir()`.
- [x] Remove `once_cell`; use `std::sync::LazyLock`.
- [x] Remove `rlimit` and the file-descriptor code in `main()` (a WebKit workaround; it also prints to stdout at startup).
- [x] Remove `TabData.error_tx` / `error_rx`: sent once in `start_connection_for_tab`, never read.
- [x] Remove `TabData.pending_messages`: pushed, popped and cleared, never read for content.
- [x] Goes away with WebKit:
  - the `WebContext` created in `build_ui` (never attached to a WebView; `_web_context` parameter unused), so its cache-model and spell-check settings never applied.
  - `get_chat_html_template_with_color`: two of its three `replace()` targets are not in the template.
  - `MESSAGE_CSS` loaded as GTK CSS (`css_provider.load_from_string`) — HTML-oriented rules that override `.dim-label` app-wide.
  - `cleanup_media_file_cache` (logs a line, does nothing).
  - the six `WEBKIT_*` environment variables in `main()`; five are not referenced in WebKit's UI-process library and the sixth is set to its default.
  - JS cleanup for things that do not exist (`frameCount`, `window.gc`, `keepRendering`).
- [x] `ClientState::disconnect`: remove `thread::current().unpark()` (unparks the UI thread itself, a no-op) and the `shutdown_flag` (checked only when a message arrives, reset immediately).
- [x] Remove the 30 ms `last_js_execution` guard inside the 200 ms tick (cannot trigger).
- [x] Replace diagnostic `println!`/`eprintln!` with `tracing` (already in the tree through `twitch-irc`).

---

## 3. Real bugs

### 3.1 Independent of the renderer — fix these

- [x] **No connection feedback.** A typo'd channel shows as connected. `start_connection_for_tab`
  sets `Connected` as soon as `client.join()` returns, which never fails; the Connect button
  never changes; the error channel is never read. Fix in section 8.
- [x] **A stale connection thread can mark a fresh connection `Disconnected`.** The thread's
  exit block in `start_connection_for_tab` rewrites state whenever the channel name matches,
  so a quick reconnect to the same channel gets clobbered.
- [x] **One multi-threaded tokio runtime per tab**, created in `ClientState::new` when the tab
  is created (one worker thread per core), and recreated after every disconnect.
- [x] **Disconnect blocks the UI thread for up to 500 ms per tab** (`ClientState::disconnect`),
  so quitting with several tabs can freeze for half a second each.
- [x] **The favourites file can panic at launch.** `load_favorites` / `save_favorites` use
  `.expect()` on open, read, serialize and write. A parse failure silently falls back to an
  empty list, and the next save overwrites the user's file.
- [x] **7TV global emotes are never loaded.** `download_emote_urls` reads only the channel's
  own `emote_set`. The global set (45 emotes, including zero-width `PETPET`, `RainTime`,
  `SteerR`) renders as plain text unless the channel also added it. Fix in section 5.
- [x] **Clicking a favourite always opens a new tab**, and finds it again through a 50 ms
  timeout plus "whichever page is selected" (`create_favorite_row`). Return the tab from
  `create_new_tab` instead, and reuse an existing tab for that channel.
- [x] Window size is set twice: 700×600 in the builder, then 200×450 (`build_ui`). Confirm
  which is intended and keep one.

### 3.2 WebKit-layer bugs — disappear with the migration; kept as requirements for section 7

- [x] Scroll position is discarded on every tab switch and every window refocus: both
  handlers call `replaceAllMessages` on the whole buffer and jump to the bottom.
  **Requirement:** switching tabs or refocusing never moves the user's scroll position.
- [x] Scroll-pause expires after 3 s of stillness, then the next message jumps to the bottom.
  **Requirement:** following resumes only when the user returns to the bottom or asks for it.
- [x] After a re-inject, up to 2,000 messages sit in a view meant to cap at 300; the next
  message removes the surplus and repositions scroll by ratio, which jumps.
  **Requirement:** trimming old messages never shifts what is on screen.
- [x] Blank view after suspend or unfocus, worked around by re-injecting on focus.
  **Requirement:** the view is correct after suspend/resume with no workarounds.
- [x] A custom background colour does not adjust text colour (unreadable when it mismatches
  the light/dark theme). **Requirement:** colours always follow the system theme by default.
- [x] Emotes are rendered once, eagerly. Messages that arrive before the emote map loads keep
  emote names as text forever, and again each hour when `cleanup_emote_cache` evicts an
  active channel. **Requirement:** rows resolve emotes at display time against the current map.
- [x] Emotes match only whole whitespace-delimited words (`parse_message_html`), so `KEKW,`
  does not render. **Requirement:** match on word boundaries.
- [x] 200 ms polling (`timeout_add_local`) is always awake and adds up to 200 ms latency.
  **Requirement:** event-driven updates.

---

## 4. Spike: the native message row (go / no-go)

This is the only genuinely unknown piece. Build it against a recording of real
messages before committing to the rest.

**Result (2026-11-24): go.** The spike was built and measured in a scratch
project; its decoder and layout code are the starting point for sections 5 and 7.
Every number below comes from the release build on Xvfb with the cairo renderer,
that is software rendering (llvmpipe), on a machine busy with other things (load
average 3 to 4 of 20 cores; paint-only phases vary by about a third between runs).
A GPU can only be faster. The emotes are real 7TV, BTTV and FFZ files.

- [x] **Inline emotes inside wrapped text.** Candidates, in order:
  1. `AdwWrapBox` per message body: one `gtk::Label` per text run, one `gtk::Picture`
     per emote. Check baseline alignment, breaking of very long tokens, and cost per row.
  2. A custom `LayoutManager` doing inline flow with Pango layouts.
  3. `gtk::TextView` + `insert_paintable` (not virtualised).
  Avoid drawing text by hand in `snapshot()` unless 1–3 fail: it loses accessible text.
  Chosen: one `gtk::Label` holds the whole message, every emote is a U+FFFC placeholder
  with a `pango::AttrShape` the size of the emote, and a `LayoutManager` subclass puts
  a `gtk::Picture` over each placeholder. The label keeps the text accessible and does
  the wrapping; nothing is drawn by hand. (1) can only put boxes next to each other,
  not an emote inside a sentence; (3) is not virtualised. Verified with dumps of
  twelve rows and a script over the placement trace: emotes sit exactly in their
  gaps, across a line break, in right-to-left text and in stacks.
- [x] **Zero-width overlays.** A custom `gdk::Paintable` that draws a base emote with its
  overlays stacked on top, shown in one `Picture`.
  Built, with one placeholder per stack. Rule found the hard way: the paintable may
  claim static contents only when every layer is static, otherwise GTK asserts on
  every animation tick.
- [x] **Animated emotes.** Candidates:
  1. Decode frames once per emote into shared textures; advance visible rows from one
     tick source. Measure decoded memory in a busy channel (a 112×112 emote with 30 frames
     is about 1.5 MB).
  2. `gtk::Picture` + `gtk::MediaFile` (GStreamer; one pipeline per instance, likely too heavy).
  3. Frames decoded on demand per loop (less memory, more CPU).
  Chosen 1. Frames are decoded once per emote and shared by every row that shows it.
  A single clock runs a timer for the next frame change anywhere on screen (clamped
  to 5 ms up to 1 s, removed while no animated emote is visible) and repaints only
  the emotes whose frame changed. No frame-clock callback: a view without
  animations never repaints. GStreamer is not needed (see section 10).
- [x] **Image decoding.** Candidates:
  1. Pure-Rust `image` crate (PNG, GIF, animated WebP; no system loader setup; gives frames).
     AVIF would need a native dependency; request WebP from the CDNs instead.
  2. `gdk::Texture::from_stream` (needs gdk-pixbuf loaders for WebP/AVIF, so extra
     packaging on every distro).
  7TV serves `1x.webp` for static emotes today, so WebP decoding is required either way.
  Chosen 1. GTK cannot stand in for the crate: `GtkPicture` and `GdkTexture` hold one
  still each, GTK's own loaders are PNG, JPEG and TIFF, and gdk-pixbuf only returns
  single images (on this machine it opens WebP through an optional system module
  that the dev shell lacks). The crate's frame iterator is wrong for animated WebP
  (a disposed frame is not cleared), so the spike's decoder walks the file itself
  and uses the crate for the single frames. Checked against libwebp 1.6.0 on the
  real files: lossless bit for bit, lossy at most 2 of 255 apart on 0.01% of the
  pixels, frame delays equal to the file's. GIF checked against ffmpeg. Decoding is
  GTK-free (about 400 lines) and moves into the app as it is. 7TV also serves
  one-frame animated files for some static emotes: accept them, treat them as stills.
- [x] **Targets to agree on.** Proposal: smooth scrolling at 20 msg/s; near-zero CPU when
  idle with static emotes; no main-loop stall longer than one frame per batch; stable
  memory over hours with five tabs.
  Measured, final run:
  - 20 messages per second, following the bottom: a message is on screen 15 ms after
    it arrives (p95 22 ms, worst 26 ms); frames 3.4 ms on average, 18 ms worst; the
    main loop is at worst 16 ms late, with no stall; a quarter of one core.
  - 200 messages per second, 20 per batch: a batch is on screen 22 ms after it arrives
    (p95 34 ms, worst 39 ms); layout takes 18 ms per batch, about one frame, and the
    worst frame of the run is 34 ms.
  - Idle with only still emotes: 0.4% of one core, no timer running.
  - One animated emote on screen: 2.3% of one core. About two per row: 13%. Rows of
    14 animated emotes (1,530 on screen): 72% of one core in this run (52 to 82%
    across runs), 7 ms per frame, 41 ms worst.
  - Decoded memory: the 73 emotes of the sample come to 4.0 MB at 1x and 16 MB at 2x;
    the heaviest one (SourPls, 492 frames of 35×35) alone is 2.4 MB.
  - Scrolling: a jump to a random row binds about 185 rows and is on screen in 17 ms
    (p95 21 ms); the first jumps of a session take about 150 ms (fonts and emotes
    that nobody had asked for yet).
  - Memory: flat within every phase of the minute-long run (at most 1.5 MB growth,
    108 to 117 MB in total). Hours with five tabs are not measured here; the soak
    test is in section 9.
  Not measured: GPU rendering (this machine renders in software) and the NGL and GL
  renderers.
- [x] Record the result here: chosen approach, measured numbers, and any feature given up.
  Nothing given up; AVIF stays out because the CDNs are asked for WebP. What the app
  must keep from the spike, each learned by getting it wrong first:
  - Measuring (the costliest): for a known width the body measures its label once per
    message and width and remembers the height; for "how wide" it answers no minimum
    and its current width; for "how tall" without a width it estimates one line or
    the remembered height. GTK asks the width before every height question, so an
    honest answer there costs 0.1 ms per bound row (17 ms per jump), and answering
    "as wide as you like" made 20-message bursts produce 65 to 68 ms frames instead
    of about 30 ms.
  - The body keeps GTK's default alignment (fill). With start, end or centre GTK cuts
    its allocation down to the natural size.
  - `hscroll-policy = minimum` on the `ListView` (the default), otherwise the list
    grows to the widest unwrapped row.
  - The height cache is dropped when the font or the scale factor changes.
  - Name, badges and timestamp stay out of the body label: Pango takes the paragraph
    direction from the first strong character of the text, and GTK does not pass a
    widget's direction down to its children. Placeholder edges come from the
    placeholder itself (`index_to_x` of both), so they are right in either direction.
  - U+2060 (word joiner) on both sides of an emote keeps it with its word when the
    line wraps.
  - Factory signals are connected before the view gets its model. `gtk::ListItem` is
    not a widget: the row finds its body through a registry of live list items.
    `scroll_to(position, NONE, None)` moves the list no further than asked.
  - Snapshots (screenshots, drag images) only from a frame-clock `after-paint`
    handler after `queue_draw()`: in GTK 4.20 a `WidgetPaintable` is empty in between.
  - `R8g8b8a8` memory textures are read with straight alpha.
  - Runs on GTK 4.20.3 only; nothing older was tried, so 4.20 is the floor until
    tested.

---

## 5. Emotes: Twitch, 7TV, BTTV, FFZ

| Provider | Channel emotes | Global | Zero-width flag | Image URL |
|---|---|---|---|---|
| Twitch native | none needed: `PrivmsgMessage.emotes` (`id`, `code`, `char_range` in unicode scalars) | n/a | n/a | `https://static-cdn.jtvnw.net/emoticons/v2/{id}/default/{dark\|light}/{1.0\|2.0\|3.0}` |
| 7TV | `GET https://7tv.io/v3/users/twitch/{channel_id}` (existing code) | `GET https://7tv.io/v3/emote-sets/global` | `data.flags & 256` | `https://{host.url without scheme}/{file}` (webp, avif, gif) |
| BTTV | `GET https://api.betterttv.net/3/cached/users/twitch/{channel_id}`, `channelEmotes` + `sharedEmotes` | `GET https://api.betterttv.net/3/cached/emotes/global` | not provided by the API | `https://cdn.betterttv.net/emote/{id}/{1x\|2x\|3x}` (also `.webp`) |
| FFZ | `GET https://api.frankerfacez.com/v1/room/id/{channel_id}`, `sets[*].emoticons` | `GET https://api.frankerfacez.com/v1/set/global`, use `default_sets` only | `modifier: true` | `urls["1"\|"2"\|"4"]` |

- [x] One emote map per channel behind a common interface, keyed by numeric channel ID,
  with a documented precedence for duplicate names (decision D5). Proposed:
  Twitch native, 7TV channel, BTTV channel, BTTV shared, FFZ channel, then the globals.
- [x] **Twitch-native emotes** from the `emotes` tag, replaced by character range rather
  than by word matching. Present in 19% of sampled messages and ignored today.
- [x] **7TV:** add the global set; keep the existing channel fetch; add request timeouts
  (a hung request currently leaves the channel marked as downloading for the session).
- [x] **BTTV:** global, channel and shared emotes; treat the 404 as an empty set.
- [x] **FFZ:** channel set plus the global default sets.
- [x] **Zero-width:** 7TV flag, FFZ `modifier`, BTTV by a small static list of known overlay
  codes (`cvHazmat`, `cvMask`, `SoSnowy`, `IceCold`, …), since BTTV's list endpoints carry
  no flag and the single-emote route does not exist.
- [x] **Refresh:** re-fetch active channels on a short interval (about 15 min) instead of
  the one-hour eviction with its blank gap. Rows resolve at display time, so a refresh
  takes effect without re-rendering anything.
- [x] **Image pipeline:** in-memory cache of encoded bytes and decoded textures (bounded),
  fetched asynchronously on the shared runtime; 1x/2x/3x chosen by `scale_factor()`.
- [x] **Theme-aware Twitch emotes** (`dark` / `light` path), re-resolved when `AdwStyleManager` changes.
- [x] **Animated Twitch emotes:** verified 2026-11-24 with DinoDance
  (`emotesv2_dcd06b30a5c24f6eb871e8f5edbd44f7`, a global animated emote). The `default` URL serves an
  animated GIF, not APNG: 25 full-canvas frames at 30 ms, infinite loop, disposal "restore to
  previous", 30 / 53 / 114 KB at 1x / 2x / 3x. No APNG compositor is needed, and the decoder
  already covers the file: all three sizes decode to 25 frames identical to ffmpeg (section 4
  harness). `static` in place of `default` serves a still PNG of 1.2 / 2.0 / 3.8 KB, and it also
  answers for a still emote (Kappa), so request `static` when animations are off. Dark and light
  are byte-identical for this emote. One emote sampled; a real APNG has not been run through the
  decoder (by the code it takes the `still` path, so its first frame).
- [x] **Emote details popover** on click (`gtk::Popover`), replacing the HTML one.
- [x] Decide between animated WebP and GIF for 7TV/BTTV; the current `find_best_image_file` prefers GIF, which is much larger.

---

## 6. Native UI: badges, message styling, system messages

All of this arrives as parsed types from `twitch-irc` and is dropped today by the
`if let ServerMessage::Privmsg` in `start_connection_for_tab`.

- [x] Handle every `ServerMessage` variant; no silent drops.
- [x] **Badges** from `PrivmsgMessage.badges` and `badge_info` (`Badge { name, version }`).
  Real artwork needs Helix (see Ground truth), so decide D4:
  - Native, no login: symbolic icons or short labels for known names (`broadcaster`,
    `moderator`, `vip`, `subscriber` with months, `founder`, `sub-gifter`, `bits` tiers,
    `hypesquad`, `no_video`, `no_audio`, `clip-champ`, `artist`, `partner`, …), with tooltips.
  - Helix artwork later, if auth is added.
  Unknown badge names degrade to nothing or to a tooltip.
- [x] **`/me` actions** (`is_action`): italic body in the sender's colour, no separator.
- [x] **Replies** (`reply_parent` in `twitch-irc` 6): a dim "replying to X" line.
- [x] **Cheers** (`bits`): highlight the cheer tokens and show the amount. Cheermote images need Helix; optional.
- [x] **First-time chatters** (`first-msg` tag on `message.source.tags`): optional marker.
- [x] **Default name colour** for users without a `color` tag: consistent per user, readable on the theme. Keep the current readability adjustment in `rgb_to_hex`.
- [x] **Sub, gift and raid notices** (`USERNOTICE`): one system row per event, styled
  distinctly, with `system_message` plus the optional user text:
  `SubOrResub`, `SubGift`, `SubMysteryGift`, `AnonSubMysteryGift`, `GiftPaidUpgrade`,
  `AnonGiftPaidUpgrade`, `Raid`, `Ritual`, `BitsBadgeTier`, `Announcement`.
- [x] **Announcements:** highlighted row with the announcement's accent colour.
- [x] **Timeouts and bans** (`CLEARCHAT`, `ClearChatAction::UserTimedOut` / `UserBanned`):
  dim system row; optionally strike that user's earlier messages. Check how twitch-irc
  surfaces a full-chat clear.
- [x] **Deleted messages** (`CLEARMSG`): mark the row in place ("message deleted") instead of removing it.
- [x] **Notices** (`NOTICE`): system row (slow mode enabled, channel suspended, …).
- [x] **Chat state** from `ROOMSTATE` (slow, follower-only, subs-only, r9k, emote-only): optional indicator.
- [x] **Clickable links** in messages, opened with `gtk::UriLauncher`.
- [x] **Date separators** between days (`gtk::SectionModel`).
- [x] Settings toggles for each of: badges, sub/gift notices, raids, timeouts/bans, deleted messages, notices.

---

## 7. Chat view migration: WebKit to GTK

- [x] **Message model:** a `GListModel` over a capped deque (1,000 messages or so, configurable),
  trimmed from the front in batches. Message items are `glib::Object`s that resolve their
  text/emote segments lazily at bind time.
- [x] **View:** `gtk::ListView` with `SignalListItemFactory` (or `BuilderListItemFactory`),
  rows recycled, only visible rows instantiated.
- [x] **Row:** header (badges, coloured name, timestamp) plus body from the spike.
- [x] **Scroll behaviour** per section 3.2: follow the bottom only while the user is at the
  bottom; a "jump to latest" affordance when paused; never move on tab switch or refocus;
  never shift when trimming. (A follow is only trusted after two consecutive `at_end()`
  passes, because a deferred `scroll_to` can silently no-op on an unallocated tile;
  see the ground truth above.)
- [x] **Event-driven updates:** the IRC task hands messages to the main loop through a
  channel (`glib::MainContext::spawn_local` or a custom source); model changes are
  coalesced once per frame. Remove the 200 ms `timeout_add_local`.
- [x] **Per-channel states** in the tab: idle (`AdwStatusPage`), connecting (`AdwSpinner`),
  connected, failed (`AdwStatusPage` with the reason), reconnecting (`AdwBanner`).
- [x] **Unread attention** on background tabs (`AdwTabPage::set_needs_attention`), cleared on view.
- [x] Delete the WebKit code: `get_chat_html_template*`, `WebView` setup and settings,
  `evaluate_javascript` paths, `cleanup_webview`, the focus and selection re-inject handlers.
- [x] Emote size and font size follow the GTK font setting; custom colours via a scoped
  `CssProvider` on the chat widget if the background-colour setting is kept (decision D7).

---

## 8. Connection layer

- [x] **One runtime owned by the application** (a small or current-thread runtime), not one per tab. (One current-thread
  runtime, `admiral-io`, on a thread of its own that sits in `Runtime::block_on`;
  see the ground truth above for why `Handle::block_on` cannot drive it.)
- [x] **State machine per channel:** disconnected, connecting, connected, failed, reconnecting.
  "Connected" only on `ROOMSTATE` (or the `JOIN` echo) for that channel; "failed" when
  neither arrives within a timeout, or on a `NOTICE` (this is the only way to catch a
  typo'd channel; the server is otherwise silent).
- [x] **UI reflects state:** button toggles Connect/Disconnect, spinner while connecting,
  error surface for failures (`AdwToast`, `AdwBanner` or `AdwStatusPage`).
- [x] **Non-blocking disconnect:** no waiting on the UI thread; quit does not block per tab.
- [x] **Generation counter per connection** so an old task can never write state for a newer one.
- [x] Decide transport (D2): keep TCP, or switch to WebSocket with rustls so OpenSSL can
  leave the dependency tree entirely.
- [x] Consider one shared `TwitchIRCClient` for all channels (twitch-irc multiplexes), split
  by `channel_id` on the way in, instead of one connection per tab.
- [x] Keep relying on `twitch-irc` for automatic reconnect and rejoin (it handles `RECONNECT`
  and ping timeouts); surface "reconnecting" from it if possible.

---

## 9. Settings, session, polish

- [x] **Robust config I/O:** no `expect()`; write atomically (temp file, rename); keep a
  backup on parse failure instead of overwriting; `#[serde(default)]` for new fields;
  `glib::user_config_dir()` for the path. Decide format (D6).
- [x] **Settings dialog** (`AdwPreferencesDialog`): font size, emote size, timestamp
  format and visibility (the current format is hard-coded 12-hour), animations
  (always / never), message cap, the section 6 toggles, background colour (colour picker if kept). (The background-colour setting was dropped, decision D7.)
- [x] **Session restore:** reopen the channels from the last run.
- [x] **Channel completion** from favourites and history in the channel entry.
- [x] Star/unstar the current channel from its tab.
- [x] **About dialog** (`AdwAboutDialog`) and keyboard shortcuts dialog (`AdwShortcutsDialog`).
- [x] Review the tiny default window size once the row design is known. (860×640;
  note that `set_default_size` only works before the window is presented.)
- [ ] **Soak test:** five tabs, one of them busy, left open for a few hours: memory
  flat, no growth in timers or textures (the spike in section 4 ran for a minute).
  Not run yet; it needs a live connection.

---

## 10. Packaging and repo hygiene

- [x] Commit a `.gitignore` containing `/target`, `/result` (today it holds only `.aider*` and is untracked). Remove the empty `.config/` directory.
- [x] Trim `flake.nix` to what the native build needs, then verify with a clean `nix build`:
  WebKit, the GStreamer plugin set, VAAPI drivers, X11 libs, `bubblewrap`/`xdg-dbus-proxy`
  (the WebKit sandbox), and the hard-coded Intel `LIBVA_DRIVER_NAME=iHD` were all for WebKit.
  The native app needs no GStreamer either: animated emotes are decoded by `image` and drawn as
  textures (section 4), so the plugin set goes for good.
  `gtk3.dev`, `gtksourceview5`, `pandoc`, `meson`, `polkit` look like template leftovers; confirm each.
- [x] Drop `openssl.dev` if D2 goes to rustls.
- [x] `README.md`: build and run instructions (Nix and plain cargo), features, screenshot.
- [x] Add a `LICENSE` (the flake's `meta` claims `gpl3`; nothing in the repo says so).
- [x] `Cargo.toml` metadata: `description`, `license`, `repository`.
- [x] Desktop file: drop the stale `X-GNOME-UsesNotifications`, install the icon under
  `share/icons/hicolor/<size>/apps/` (ideally a scalable SVG), add `StartupWMClass`.

---

## 11. First bugfix pass (2026-11-25 live feedback)

- [x] **Completion took the keyboard.** When the list came up, the popover took
  the key focus: every letter went to the list and Enter activated the row it
  had picked. (GTK 4.20 no longer has a `modal` property on popovers — the old
  fix idea is moot.) Now the popover and its rows can take no key focus at all,
  and Escape closes the list from the entry. Where the keys go cannot be
  watched on Xvfb (no window manager); confirmed by use.
- [x] **Tabs did not fill the headerbar.** The tab bar sat in the title widget,
  cramped and right-aligned. It now lives in the toolbar view under the header,
  takes the whole width, and with at most one tab open it hides, leaving the
  plain "Admiral" title.
- [x] **Animated emotes barely played.** The slot paintable that the picture
  actually shows never passed on the inner paintable's invalidations, so no
  frame after the first was drawn, the shared clock saw nothing on screen and
  went idle. The slot forwards them now.
- [x] **The Connect/Disconnect button is gone.** Opening a channel and closing
  its tab did the same job; the banner and status pages still say what the
  channel is doing.
- [x] **Messages read as chat now.** Every message sits in its own padded,
  rounded container, and the metadata is one flush-left line (time, badges,
  name — the name used to sit centred in its stretched label).

---

## 12. Second bugfix pass (2026-11-25 live feedback, round two)

- [x] **The sub chip hangs unevenly.** The pill had no top/bottom padding of
  its own and sat on the text's baseline; it pads symmetrically now and rides
  centred on the line.
- [x] **A little more room around messages**, a few pixels extra on the left
  and right of every container.
- [x] **The timestamp is quieter and right-aligned**, at the line's end, where
  it does not break the feed.
- [x] **Completion is gone altogether.** Making the popover unfocusable did
  not keep the keyboard with the entry on a real desktop, and the feature is
  not worth its own bugs: the favourites popover opens a channel in a click,
  and typing a name still works.

---

## 13. Third bugfix pass (2026-11-25 live feedback, round three)

- [x] **Messages have their container back — the css never reached the rows.**
  Two selectors were dead on arrival: `.chat-list > chat-row` asked the row to
  be a direct child of the list, but a `ListView` wraps every item in its own
  `row` widget (`listview.chat-list > row > chat-row.message`, read off the
  css node tree), and `.chat-row …` is a class selector, while the row carries
  `chat-row` only as its css *name*. Every row rule now uses the bare name
  (`chat-row`, `chat-row.note`, `chat-row.announcement` …), which matches by
  name wherever the row sits.
- [x] **The timestamp was never dim at all**, for the same reason: the
  `.chat-row .time` rules matched nothing, so the time printed at full
  contrast. It takes `alpha(@view_fg_color, 0.55)` now (the reply line keeps
  0.62) — quieter than the text, theme-aware on both themes, verified on a
  dark render.
- [x] **The tops of tall glyphs (`@`) are no longer cut off.** Some fonts
  (Inter among them) draw the `@` over the font's ascent, and GTK clips a
  widget at its own bounds, so ink above the logical line top lost its first
  pixels. The body now measures the ink headroom of the text (per line, ink
  against logical extents; the maximum over the lines does not depend on the
  width the layout wrapped at), asks the row for it, and bottom-aligns the
  label so the room sits above the text, inside the widget's bounds; the
  baselines keep step, and inline emotes already reserved their height.
- [x] **The display tests render with the app's stylesheet from now on.**
  `style::init` lived only in `main.rs`'s `activate`, so every test window
  before this pass was styled by the theme alone, and nothing the harness
  seemed to show about the css was real. The tests attach it now (and one
  window grew to 800px so all four test days stay on show with the taller
  cards).

---

## 14. Fourth bugfix pass (2026-11-25 live feedback, round four)

- [x] **The bottom of the list keeps the same air as the sides.** The cards
  carry `margin: 4px 10px`, so the sides showed 10px of gap but the bottom
  only the 4px under a card — at scroll's end the last card all but touched
  the window's edge. The list pads itself by 6px now, and 6 + 4 makes the
  same 10px below as beside (measured 12px rendered on both edges of the
  harness shot, the extra 2px being the card's shadow).

---

## 15. Fifth bugfix pass (2026-11-25 live feedback, round five)

- [x] **The `@` keeps a constant 2px over its line, whatever the measurement
  says.** The row reserves 2px above every line before the ink measurement of
  section 13 adds what tall glyphs ask for. It was meant for a cut the harness
  could not show; what that cut really was is in section 16, and the reserve
  stays as cheap insurance.

---

## 16. Sixth bugfix pass (2026-11-25 live feedback, round six)

- [x] **Noto Sans comes along, in the dev shell and in the package.** The
  desktop's interface font is set to Noto Sans 10, but nothing on the system
  carries that family, so fontconfig substitutes DejaVu Sans without a word —
  and the harness had been rendering in other fonts again (Adwaita Sans 11,
  Inter 11), none of them the reader's. The flake adds `pkgs.noto-fonts`: among
  a dev shell's `packages`, and on the package's data path through
  `gappsWrapperArgs` (the hook finds GIO modules and a package's own `share`,
  not fonts). With the font in place the reader confirms the `@` is whole.
  It is the whole Noto set (229 files, 50 MB, +49 MB in the closure), because
  the binary cache serves that as is and a trimmed one has to be built from
  the upstream source.
- [x] **What the cutoff was — and what it was not.** Section 15 guessed: the
  fonts it named were never the reader's, and at true scale the harness
  cannot show the cut with either font. A reply row in Noto Sans 10 and in
  DejaVu Sans 10 (slight hinting, as the desktop asks) draws its `@` pixel
  for pixel as a plain `GtkLabel` does, whole. DejaVu's `@` rises to 3px
  under its line top where Noto's keeps 4.7px: the one difference that
  tracks what the reader saw — cut in DejaVu, whole in Noto, and whole in a
  line an emote made taller. What shaved DejaVu's `@` in the live session,
  whose renderers the Xvfb harness cannot bring up (no EGL there), was not
  reproduced.
- [x] **A capture is taken at the frame's own size.** A `WidgetPaintable`
  hands out the frame the widget last recorded (a window's includes its 5px
  shadow margin) and scales it to whatever size it is asked for. Asked for
  the window's own content size, it shrank the picture by 1.4%, and text
  rasterized under a scale loses the top of an `@` exactly as the screenshots
  did — a cut that existed only in the capture, and cost most of this round.

---

## 17. Seventh pass: memory (2026-11-25 live feedback, round seven)

- [x] **The culling limit exists already; the default is 500 now.** The reader
  asked for a configurable cap of 500 messages per channel; the app has had
  one all along — `message_cap` in the settings ("Messages kept", 50 to
  50 000), default 1000, applied live (`LineModel::set_cap`). The cap is taken
  off the front in batches, the one change a `ListView` takes without moving
  what is on show, so culling is never seen (a display test of it passes).
  The default is lowered to 500 as asked.
- [x] **A probe shows the bounded parts holding.** The scratch probe (kept at
  `/tmp/opencode/admiral-audit/scratch_memory.rs`) fed one
  channel 2500 text messages and then 500 distinct emote files of 1.5 MB
  decoded each — 750 MB through a 96 MB budget. Resident memory settles at
  169 MB (window up) + 60 MB (the culled model and the list) + the 96 MB
  budget with 6 on-screen emotes pinned past it: ~355 MB, flat while the
  emotes keep coming. So a 3-hour session at 1.4 GB is not message
  retention; what the harness cannot reproduce is what to look at next:
  real animated emote files are bigger (the decoder accepts up to 32 Mpx —
  128 MB of RGBA — per file, and everything on show is pinned past the
  budget), the renderer's texture cache under a real GPU, and allocator
  retention after hours of churn.

---

## 18. Eighth pass: message styles (2026-12-23 live feedback, round eight)

- [x] **Three message styles and a darkening.** `message_style` in the
  settings (Modern, Classic, Compact; written lowercase, and a name that is
  not known is Modern) and `row_darkening` (0 to 50 %, 10 by default), under
  "Formatting" in the preferences, after "Text". Modern is the bubbles as
  they were. Classic keeps the line with the name and the time, drops the
  bubble and tints every second message; the others get half the darkening,
  so the two hues stay similar. Compact lays a message out as the web chat
  does: no time, `Name: message` on the badges' line, the name bold in the
  chatter's colour and the colon in the theme's text colour, so that a light
  theme stays readable. The line about a reply stays over the message in all
  three; a notice keeps its own lines.
- [x] **The tint of a row is its message's, not its widget's.** Live testing
  showed the stripes flicker at 250 messages and more. The first sheet chose
  the tint by `:nth-child` among the list's items, and a `ListView` has
  items only for what is in and around the view: past a window full, the
  first one changed with every arrival, and the whole chat swapped tints at
  once. Now `LineModel::push` gives each message its tint as it arrives (the
  `shaded` property of a `Line`; the first is light, the next dark), a row
  shows it as a class, and it stays with the message through trimming, reuse
  and scrolling. Only a message taken out of the middle (`CLEARMSG` with
  deleted messages hidden) makes the ones after it trade: the model flips
  them and each bound row follows `notify::shaded`.
- [x] **A row that showed Compact kept its body over the header.** Live
  testing: in Classic the name and the time stood under many a message. In
  Compact the line about a reply is first in the row and the body is in the
  header; bound again as Classic, the body came back right after that line —
  over the header — and stayed there, since later binds asked only its
  parent. `place_body` puts the reply line in its place first and asks the
  body's previous sibling as well as its parent. (`GtkBox::insert_child_after`
  takes only a child without a parent: `unparent()` first.)
- [x] **Boxy takes the theme's margin too.** Adwaita keeps 2px around every
  item of a list (`listview > row { padding: 2px }`, read from the gresource
  of libadwaita): the striped styles zero it for their items, and a date
  header keeps its margins above and below only. Verified on GTK 4.20: a
  custom property holding `alpha(@view_fg_color, …)` set on `.chat-list`
  and read through `var()` further down, also from another custom property.
- [x] **A setting's sheet comes after the base sheet.** The darkening is a
  sheet of its own, with defaults in the base one; providers of one priority
  are read in the order they were added, and in the test suite the
  darkening's came first. Both setting sheets (`SCALE`, `DARKEN`) are added
  at `STYLE_PROVIDER_PRIORITY_APPLICATION + 1`.
- [x] **The display tests read pixels.** `Frame` takes a frame from an
  after-paint handler (a `WidgetPaintable` is empty in between): the node of
  the snapshot is rendered by a `CairoRenderer`, since this Xvfb has no EGL
  for the GL one, and read back with `TextureDownloader`. `ADMIRAL_SHOTS=dir`
  keeps each frame as a png. A row is sampled only when it lies wholly in
  the list: the top row is cut by a scroll, the toast about the channel list
  (which a test's core cannot save) covers the last 60px, and a row the list
  keeps around without showing it has no height.
- [x] **IRC lines written by hand in tests.** The tags end at the first
  space (`\s` inside a value); a `\` at the end of a Rust line also takes
  the next line's indentation, so the space before the prefix is written
  before it; a reply is built only from the complete set of
  `reply-parent-*` tags.
- [x] **A light theme in the harness.** libadwaita asks the portal for the
  colour scheme, so the keyfile backend alone is not enough:
  `ADW_DISABLE_PORTAL=1 GSETTINGS_BACKEND=keyfile XDG_CONFIG_HOME=<dir>`
  with `glib-2.0/settings/keyfile` holding `color-scheme='default'`. The
  styles were looked at in both themes.
- [x] **Left as found.** The `Gtk-WARNING … without calling
  gtk_widget_measure()` of `only_the_emotes_on_show_are_held` is older than
  this round (the same count without these changes), and clippy is not run
  by the repo (it stops at a range written backwards on purpose in
  `emotes/text.rs`).

---

## Open decisions

| # | Decision | Recommendation |
|---|---|---|
| D1 | Auth: delete the dead scaffolding, or finish it | Delete now. Re-add as a real feature (device-code flow, token in the Secret Service) only if Helix-backed features are wanted: badge artwork, live status, login lookups. Reading chat needs no login. |
| D2 | Transport: TCP (current) or WebSocket | WebSocket with rustls, for both `twitch-irc` and `reqwest`, to drop OpenSSL. Both transports verified working today. |
| D3 | Inline emote layout and animated emote mechanism | Decided in the spike: one `Label` with U+FFFC placeholders and a `LayoutManager` that places `Picture`s over them; frames decoded once per emote, advanced by one timer-driven clock (section 4). |
| D4 | Badges: native icons or Helix artwork | Native icons first; artwork later if auth is added. |
| D5 | Emote precedence for duplicate names | Channel-specific before global; proposal in section 5. |
| D6 | Config format | Keep TOML (`favorites.toml`) to avoid migrating an existing file; make it robust. `gio::Settings` is the alternative if settings grow. |
| D7 | Keep a custom background colour | Follow the system theme only; re-add as a scoped style if still wanted. |
| D8 | BTTV zero-width detection | Static list of known overlay codes (API gives no flag). |

---

## Later / out of scope

- Live status, stream title and viewer counts (Helix; needs D1).
- 7TV EventAPI for instant emote-set updates.
- User popovers on name click, local mute list, message search or filtering.
- Emoji images, cheermote images, custom subscriber badge artwork (all Helix).
- A second window or detached tabs.
