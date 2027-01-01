<div align="center">

<img src="docs/images/icon.png" alt="The symbol of Ciak" width="128">

<img src="docs/images/banner.webp" alt="Ciak: a light game clip recorder for Windows, written in Rust. Alt+C saves the last 60 seconds. Below, the sound of the game, the microphone and the friends on separate tracks">

**A light game clip recorder for Windows, written in Rust.**
It keeps the last seconds of play, and saves them when you press a key.

[![Latest version](https://img.shields.io/github/v/release/Gabrielhulk10/rustclip?label=version&color=3bd686)](https://github.com/Gabrielhulk10/rustclip/releases/latest)
[![Installer downloads](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2FGabrielhulk10%2Frustclip%2Fbadges%2Fdownloads.json)](https://github.com/Gabrielhulk10/rustclip/releases)
[![Check](https://github.com/Gabrielhulk10/rustclip/actions/workflows/check.yml/badge.svg?branch=main)](https://github.com/Gabrielhulk10/rustclip/actions/workflows/check.yml)
[![License: GPL-3.0](https://img.shields.io/github/license/Gabrielhulk10/rustclip?color=3bd686)](LICENSE)

**[Download for Windows](https://github.com/Gabrielhulk10/rustclip/releases/latest)** · [Report a problem](https://github.com/Gabrielhulk10/rustclip/issues/new/choose) · [Discord](https://discord.gg/QKrm5BJqSC) · [Contribute](CONTRIBUTING.md) · [Italiano](README.it.md)

</div>

> [!WARNING]
> **A young project.** The first public version is from January 2027 and was tried on few PCs: it may crash or lose recordings.
> The app is in English and Italian. It starts in the language of Windows, and you can change it in the settings.

## What it does

- **Instant replay.** Keeps the last 15 seconds to 10 minutes, on disk or in RAM. `Alt+C` saves them.
- **Long recordings**, with bookmarks for the moments you want to find again.
- **Separate sound.** The game, your microphone and your friends on Discord are on tracks of their own, so you can change their volume after the match.
- **Automatic clips** of kills, wins and goals in Counter-Strike 2, Dota 2, League of Legends and Rocket League, and of some moments in Minecraft Java. This part is new: not every game was tried in a real match yet.
- **Copy for Discord.** One button makes a copy that fits the size limit and puts it on the clipboard.
- **Editor.** Cut, join clips, add text, music and transitions, make a vertical video.
- **Sharing, if you want it.** Sign in with Discord or Steam to show clips to your friends. The online copy disappears after 7 days, the original stays on your PC.

| **Automatic clips**, game by game | **Replay and video**, changes apply right away |
|---|---|
| ![The settings of the automatic clips](docs/images/automatic-clips.webp) | ![The settings of the replay and of the video](docs/images/settings.webp) |

## Made to stay out of the way

- **Two programs.** A small engine records. The window is a separate program, and uses no memory while it is closed.
- **About 70 to 77 MB of memory** for the engine while it recorded Minecraft, on the one PC where we measured it closely. Most of it belongs to the graphics driver. Yours will differ.
- **The graphics card does the encoding**, and the pictures stay on it.
- **Nothing is injected into games**, and their memory is never read.
- **No account needed, no ads, no analytics.** By itself the app only asks GitHub for new versions, and you can turn that off. Details in the [privacy policy](PRIVACY.md).

## Install

1. Get `Ciak-Setup` from the [latest release](https://github.com/Gabrielhulk10/rustclip/releases/latest). You need 64-bit Windows 11, or Windows 10 version 2004 or later.
2. Windows will warn you, because the file [has no Windows signature](CODE_SIGNING.md). If you trust it, choose **More info**, then **Run anyway**. Smart App Control, where it is on, blocks it with no way around.
3. Start a game and press `Alt+C`.

It installs for your user only and doesn't ask for administrator rights. New versions install themselves while you are not playing.

| Key | What it does |
|---|---|
| `Alt+C` | Save the replay |
| `Alt+D` | Copy the last clip for Discord |
| `Alt+V` | Start or stop a long recording |
| `Alt+B` | Add a bookmark to it |
| `Alt+M` | Turn the microphone on or off |

You can change them all in the settings.

## Help the project

The most useful thing right now is to **try it on your PC and [tell us what happened](https://github.com/Gabrielhulk10/rustclip/issues/new/choose)**, above all with an Intel graphics card, which nobody has tried yet. If you like the idea, a star helps other players find it.

Ciak is free and stays free. If you want to support it, there is a [Ko-fi page](https://ko-fi.com/gabrielhulk10): donations are optional and unlock nothing.

To change the code, start from [CONTRIBUTING.md](CONTRIBUTING.md): how to build it, where things are, and some ideas.

## Name and license

The names "Ciak" and `rustclip` are provisional.

GPL-3.0-only, see [`LICENSE`](LICENSE). Parts of the code come from [Rewind](https://github.com/BioBuch/Rewind) by BioBuch and contributors: the list is in [`NOTICE.md`](NOTICE.md).
