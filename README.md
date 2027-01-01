# ClipManager

Clipboard history for the COSMIC panel. Copy something, click the icon, it's there.

<img src="assets/popup.png" width="360" alt="ClipManager popup">

## Features

- Panel icon shows a preview of your last copy — switch to icon-only in Settings
- Searchable history popup
- Click an entry to copy it back
- Pin entries to keep them forever
- Private mode — stops recording
- Show or hide copy notifications
- Entry-type icons for links, commands/code, files, colors, and emails
- Frost glass popup and panel styling
- Unpinned entries vanish after 48 hours
- Keyboard navigation (see below)

**Pinned = permanent.** They survive the 48h cleanup, the 10,000-entry cap, and Clear All. To delete one, unpin it first.

Images and file copies are **not** recorded, but they're left untouched so pasting still works.

## Keyboard

| Key | Action |
| --- | --- |
| `↑` / `↓` | Move selection |
| `Ctrl+P` / `Ctrl+N` | Move selection |
| `Enter` | Copy the selected entry (or the first result) |
| `Ctrl+F` | Focus the search field |
| `Esc` | Clear search, then close the popup |
| `Super+V` | Open the popup (COSMIC custom shortcut) |

Click the gear in the popup footer to change the panel display mode or toggle
copy notifications.

### Super+V global shortcut

COSMIC global shortcuts are configured by the compositor, not by the applet. To open the popup with `Super+V`, add a custom shortcut in **COSMIC Settings** that runs:

- Shortcut: `Super+V`
- Command: `pkill -USR1 -x clipManager`

The applet listens for `SIGUSR1` and toggles the popup.

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/AceMythos/ClipManager/main/install.sh | bash
```

The installer downloads the latest prebuilt release (SHA-256 checked), installs
`clipManager` to `/usr/bin` and its desktop entry to `/usr/share/applications`,
and installs missing runtime dependencies with `apt`, `dnf`, or `pacman`. If
there is no prebuilt binary for your machine it builds from source instead
(Rust required).

Then add it in **COSMIC Settings → Desktop → Panel**. If ClipManager is not in
the applet list yet, log out and back in, then check again.

### Build and install manually

```bash
cargo build --release
pkexec install -m 755 "$PWD/target/release/clipManager" /usr/bin/clipManager
pkexec install -m 644 "$PWD/clipManager.desktop" /usr/share/applications/clipManager.desktop
```

> Using `pkexec`? It resets the working directory — use absolute paths.

## Needs

- Rust ([rustup.rs](https://rustup.rs)) — only for building from source
- `wl-clipboard` 2.2+ (`wl-paste`)
- `libnotify` (`notify-send`)

The one-command installer installs the last two with `apt`, `dnf`, or `pacman`.

## Notes

History lives in `~/.local/share/com.github.igris.ClipManager/history.json`.
Settings live in `config.json` in the same directory. Delete them to reset.
Private mode resets on restart.

```bash
cargo test    # 21 tests
```
