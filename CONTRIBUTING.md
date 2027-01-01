# Contributing to Ciak

Thanks for having a look. You don't need to write code to help, and you can write in English or Italian.

## Ways to help

- **Try it and tell us.** Ciak ran on few PCs so far. [Open an issue](https://github.com/Gabrielhulk10/rustclip/issues/new/choose) with your graphics card, your version of Windows and the game. "It works" is useful too.
- **Try what nobody has tried yet:** Intel graphics cards, laptops with two graphics cards, Windows accounts without administrator rights, automatic clips in a real match.
- **Propose an idea**, before you write the code for it. For anything larger than a small fix, an issue first saves you work that may not fit.
- **Fix something.** Small pull requests, one subject each, are the easiest to accept.

Issues are public. Before you attach a log or a clip, check that it doesn't show names, folders or voices that you'd rather keep private.

## Build it

You need Rust 1.92 or later and a MinGW-w64 C compiler. It builds on Windows, and from Linux too.

```
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```

The programs end up in `target/x86_64-pc-windows-gnu/release`. Start `clip-engine.exe`: its icon near the clock opens the window.
From Linux you can build it and see the window with Wine, but recording needs a real Windows PC.

> [!NOTE]
> Your build uses the same settings and library as an installed Ciak. Quit the installed one first.

[`COMPILARE.md`](crates/clip-ui/COMPILARE.md) is about one particular setup, with files that are not in this repository. You normally don't need it.

## Find your way around

| Folder | Content |
|---|---|
| `crates/clip-engine` | The program that records. It joins the other modules |
| `crates/clip-video`, `clip-audio` | Capture and encoding of pictures and sound |
| `crates/clip-storage` | The replay on disk, and the MP4 files |
| `crates/clip-system` | Games, shortcuts, the icon near the clock, notifications |
| `crates/clip-highlights` | Automatic clips |
| `crates/clip-ui` | The window, made with [Slint](https://slint.dev) |
| `crates/clip-media` | Preview, editor and export |
| `crates/clip-online` | The app's side of sign-in, friends and sharing |
| `crates/clip-update` | Automatic updates |
| `crates/clip-core`, `clip-shared` | What the others have in common |
| `server/` | The online service and the exchange of clips between PCs, both built separately: see [`server/README.md`](server/README.md) |

[`ARCHITETTURA.md`](ARCHITETTURA.md) explains the choices behind this. It is in Italian, like the document of the server.

To work on the window without recording anything, `crates/clip-ui/examples/finto_motore.rs` stands in for the engine. The comment at its top says how to start it.

## Rules of the code

These keep the app light and safe to use while playing. A change that breaks one needs a good reason.

- Never inject anything into a game, and never read its memory. Anti-cheats would be right to complain.
- `clip-engine` never uses the network, and never waits for a slow disk or program while it records: it drops frames and says so in the log.
- No function loads a whole clip into memory.
- Nothing new leaves the PC, or is kept by the server, without a change to [`PRIVACY.md`](PRIVACY.md).
- No new library when a few lines are enough. If a change touches memory or speed, say what you measured and where.
- Code taken from another project needs a compatible licence and a line in [`NOTICE.md`](NOTICE.md).

Names and comments in the code are in English. The texts of the app start in Italian: if you don't write Italian, put them in English and say so in the pull request.

## Before you open a pull request

On Windows:

```
cargo test --workspace --target x86_64-pc-windows-gnu
```

If you changed `server/`, run its tests on Linux with `server/clip-server/test.sh`. It needs PostgreSQL 16, ffmpeg and `s3s-fs`, and the top of the file says how to get them.

`rustfmt.toml` has the style of the code. Some older files don't follow it yet, so format only what you change.

Then open the pull request against `main` and say what changes for the player, and how you tried it. The same tests run on GitHub, and the maintainer, [Gabrielhulk10](https://github.com/Gabrielhulk10), decides what goes in. Your work is published under the licence of the project, [GPL-3.0-only](LICENSE).

## For the maintainer: installer and new versions

**Installer.** With [Inno Setup](https://jrsoftware.org/isinfo.php) 6.7 or later and Python, after the build: `python installer/build.py`. The file ends up in `target/installer`.

**New version.** Raise `version` in `Cargo.toml`, bring the change to `main`, then start the [Release](.github/workflows/release.yml) workflow by hand. It tries the installer, waits for the owner's approval, then signs it for the automatic updates and publishes it. The installed app looks for it every 6 hours, checks that signature with `crates/clip-update/key.pub`, and installs it when there is no game, no replay and no open window. While `key.pub` is empty it looks for nothing.

**Key.** The secret key is made by `cargo run -p clip-update --example sign -- new <file>`. It lives only in the `release` environment of GitHub, as `UPDATE_KEY`, and in a backup: without it, the apps already installed no longer update.
