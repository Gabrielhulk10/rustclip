# rustclip

[Italiano](#italiano) · [English](#english)

## Italiano

**[Scarica l'ultima versione](https://github.com/Gabrielhulk10/rustclip/releases/latest)** per Windows 10 (2004 o successivo) e Windows 11, a 64 bit.

> **Progetto giovane.** La prima versione pubblica è di gennaio 2027 ed è stata provata su pochi PC: può bloccarsi o perdere registrazioni.

Un registratore di clip di gioco per Windows, scritto in Rust e pensato per usare poca memoria. Tiene gli ultimi secondi di gioco e li salva quando premi un tasto. Il nome `rustclip` e il nome «Ciak» che si vede nell'app sono provvisori.

**Cosa c'è nel codice**

- Replay con salvataggio rapido e registrazioni lunghe con segnalibri
- Audio del PC, del gioco e del microfono su tracce separate
- Riconoscimento dei giochi e clip automatiche in alcuni di essi
- Libreria, editor ed esportazione
- Accesso con Discord o Steam, amici e condivisione delle clip, facoltativi

**Com'è organizzato**

| Cartella | Contenuto |
|---|---|
| `crates/` | L'app: il motore che registra (`clip-engine`), la finestra (`clip-ui`) e i loro moduli |
| `server/` | Il servizio online, facoltativo, e lo scambio di clip tra PC. Si compilano a parte |
| [`ARCHITETTURA.md`](ARCHITETTURA.md) | Come sono divisi i moduli e le regole comuni |

**Compilare**

Servono Rust 1.92 o più recente e un compilatore C per MinGW-w64.

```
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```

I programmi si trovano in `target/x86_64-pc-windows-gnu/release`. Per il servizio online vedi [`server/README.md`](server/README.md). [`COMPILARE.md`](crates/clip-ui/COMPILARE.md) descrive una configurazione particolare senza compilatore C, con file che non sono in questo repository: di norma non serve.

**Installer**

Con [Inno Setup](https://jrsoftware.org/isinfo.php) 6.7 o più recente e Python, dopo la compilazione: `python installer/build.py`. Il file finisce in
`target/installer`. Non è firmato, quindi Windows avvisa chi lo apre.

**Nuove versioni**

Alza `version` in `Cargo.toml`, porta la modifica su `main`, poi avvia a mano il workflow [Release](.github/workflows/release.yml).
Prova l'installer, aspetta l'approvazione del proprietario, poi lo firma e lo pubblica. L'app installata lo cerca ogni 6 ore, controlla la firma con `crates/clip-update/key.pub` e
lo installa quando non c'è un gioco, un replay o la finestra aperta. Finché `key.pub` è vuoto non cerca niente. La chiave segreta si crea con
`cargo run -p clip-update --example sign -- new <file>` e sta solo nell'ambiente `release` di GitHub, come `UPDATE_KEY`, e in una copia di
riserva: se si perde, le app già installate non si aggiornano più.

**Firma e privacy**

Le regole di firma sono in [Code signing policy](CODE_SIGNING.md), in inglese: firma gratuita fornita da SignPath.io, certificato di SignPath Foundation. La richiesta è in corso, per ora i file non sono firmati. Cosa esce dal PC e cosa no: [informativa sulla privacy](PRIVACY.md), in inglese.

**Licenza**

GPL-3.0-only, vedi [`LICENSE`](LICENSE). Parti del codice derivano da [Rewind](https://github.com/BioBuch/Rewind) di BioBuch e collaboratori: l'elenco è in [`NOTICE.md`](NOTICE.md).

## English

**[Download the latest version](https://github.com/Gabrielhulk10/rustclip/releases/latest)** for Windows 10 (2004 or later) and Windows 11, 64-bit. The app is in English and Italian: you choose in the settings.

> **A young project.** The first public version is from January 2027 and was tried on few PCs: it may crash or lose recordings.

A game clip recorder for Windows, written in Rust and meant to use little memory. It keeps the last seconds of play and saves them when you press a key. The name `rustclip`, and the name "Ciak" shown in the app, are provisional.

**What the code contains**

- Instant replay, and long recordings with bookmarks
- PC, game and microphone sound on separate tracks
- Game detection, and automatic clips in some games
- Library, editor and export
- Sign-in with Discord or Steam, friends and clip sharing, all optional

**Layout**

| Folder | Content |
|---|---|
| `crates/` | The app: the engine that records (`clip-engine`), the window (`clip-ui`) and their modules |
| `server/` | The optional online service, and clip exchange between PCs. Built separately |
| [`ARCHITETTURA.md`](ARCHITETTURA.md) | How the modules are split and the shared rules (in Italian) |

**Building**

You need Rust 1.92 or newer and a MinGW-w64 C compiler.

```
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```

The programs end up in `target/x86_64-pc-windows-gnu/release`. For the online service see [`server/README.md`](server/README.md) (in Italian). [`COMPILARE.md`](crates/clip-ui/COMPILARE.md) describes one particular setup without a C compiler, which relies on files that are not in this repository: you normally don't need it.

**Installer**

With [Inno Setup](https://jrsoftware.org/isinfo.php) 6.7 or newer and Python, after building: `python installer/build.py`. The file ends up in
`target/installer`. It is not signed, so Windows warns whoever opens it.

**New versions**

Raise `version` in `Cargo.toml`, bring the change to `main`, then start the [Release](.github/workflows/release.yml) workflow by hand.
It tries the installer, waits for the owner's approval, then signs it and publishes it. The installed app looks for it every 6 hours, checks the signature with
`crates/clip-update/key.pub` and installs it when there is no game, no replay and no open window. While `key.pub` is empty it looks for
nothing. The secret key is made by `cargo run -p clip-update --example sign -- new <file>` and lives only in the `release` environment of
GitHub, as `UPDATE_KEY`, and in a backup: without it, the apps already installed no longer update.

**Code signing policy**

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by [SignPath Foundation](https://signpath.org). The application is in progress: for now the files are not signed. Team roles and rules are in the [code signing policy](CODE_SIGNING.md). What leaves your PC and what does not is in the [privacy policy](PRIVACY.md).

**License**

GPL-3.0-only, see [`LICENSE`](LICENSE). Parts of the code come from [Rewind](https://github.com/BioBuch/Rewind) by BioBuch and contributors: the list is in [`NOTICE.md`](NOTICE.md).
