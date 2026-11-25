# admiral

A native Twitch chat viewer for GNOME, built with GTK 4 and libadwaita. No account, no login, no embedded browser: admiral reads chat over IRC and draws it itself.

![Screenshot of admiral](resources/admiral_screenshot.png)

## Features

- **Chat, read-only.** Join any channel's chat without signing in; reconnects on its own.
- **Emotes.** Twitch native emotes from the message tags, plus 7TV, BetterTTV (channel, shared and global) and FrankerFaceZ sets. Zero-width overlay emotes stack, clicking one shows its details, and animated emotes move (WebP, decoded in the app).
- **A chat that behaves.** The view follows the newest message only while the reader is at the bottom; scrolling up, switching tabs or refocusing the window never moves the view, and old messages are trimmed without shifting what is on show.
- **The whole stream of a channel.** Badges as chips, `/me` actions in the sender's colour, replies, cheers, first-message markers, subscription and gift notices, raids, announcements, timeouts and bans, and messages a moderator deleted struck through where they stand.
- **Desktop conventions.** System theme colours and fonts, date separators, unread marks on background tabs, favourites with completion in the channel entry, session restore, keyboard shortcuts.

## Build

### With Nix

```sh
nix build          # the binary lands in ./result/bin/admiral
nix develop        # a shell with the toolchain and GTK libraries
```

### With cargo

The development packages of GTK 4 (≥ 4.16) and libadwaita (≥ 1.8) are needed, as is `pkg-config`:

```sh
cargo build --release
```

## Run

Start `admiral`, type a channel name, and press Enter. The channels of the last session reopen on the next start; star a tab to keep the channel around.

## License

GPL-3.0-or-later; see [LICENSE](LICENSE).
