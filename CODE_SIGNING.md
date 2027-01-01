# Code signing policy

**The released files have no Windows signature.** Windows warns whoever opens them, because it does not know who made them.

## How the files are made

The installer on the [releases page](https://github.com/Gabrielhulk10/rustclip/releases) is built by
[GitHub Actions](.github/workflows/release.yml) from the source code on the `main` branch of this repository, never on somebody's PC.
Every release needs the manual approval of the maintainer, [Gabrielhulk10](https://github.com/Gabrielhulk10).

Automatic updates have a signature of their own, which is not the one that Windows looks for: the installed app checks it with
[`key.pub`](crates/clip-update/key.pub), and installs nothing without it.

## Reporting a problem

If a released file looks wrong, open an [issue](https://github.com/Gabrielhulk10/rustclip/issues).
