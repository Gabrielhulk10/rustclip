# Compilare su Windows senza Visual Studio

Rust sta in `strumenti/` (toolchain `x86_64-pc-windows-gnullvm`) e usa il proprio linker, vedi `.cargo/config.toml`.
Per aprire l'app con l'aggiornamento dal vivo: `dal-vivo.ps1`.

La toolchain non contiene le librerie di collegamento di `shell32`, `gdi32` e `advapi32`. Sono copie di
`libwindows.0.52.0.a`, dal pacchetto `windows_x86_64_gnullvm` 0.52.6, messe in
`strumenti/rustup/toolchains/<toolchain>/lib/rustlib/x86_64-pc-windows-gnullvm/lib/self-contained` con i nomi
`libshell32.a`, `libgdi32.a` e `libadvapi32.a`. Dopo un aggiornamento di Rust vanno ricopiate.

Servono anche, dalla stessa copia, `libole32.a` e `liboleaut32.a`.

SQLite è quello di Windows, così non serve un compilatore C: `strumenti/sqlite/sqlite3.dll` è una copia di
`C:\Windows\System32\winsqlite3.dll`, usata solo per collegare. Il resto lo fa `.cargo/config.toml`.

Per provare la finestra con file veri, senza motore: `crates/clip-ui/examples/finto_motore.rs`.
Con `CIAK_ESEMPI=1` la finestra usa clip di esempio e non tocca impostazioni e libreria.
