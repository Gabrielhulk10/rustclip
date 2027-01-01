# Architettura

Base scelta il 25 dicembre 2026: **struttura nuova, con il motore di Rewind**. L'app è GPL-3.0.

## Cosa abbiamo trovato

Letti Rewind v1.7.3 (`02d9de7`) ed EchoClip (`2ff3099`). Sono conclusioni tratte dal codice: nessuna delle due app è stata eseguita su un PC Windows.

| | Rewind | EchoClip |
|---|---|---|
| Licenza | GPL-3.0-only | GPL-3.0-or-later |
| Righe di Rust | circa 66.500 | circa 117.400 |
| Cattura e codifica | Fotogrammi sempre sulla GPU, encoder tramite Media Foundation | Uguale, con molte alternative se l'encoder non parte |
| Audio e file | Codice proprio | Processo `ffmpeg` sempre attivo |
| Interfaccia | Processo separato (egui), 0 MB quando è chiusa | Stesso processo (Slint e mpv) |
| RAM dichiarata | circa 78 MB, replay di 30 secondi | circa 64 MB, senza contare il replay se tenuto in RAM |

I due valori di RAM non sono confrontabili: Rewind indica il working set totale, EchoClip quello privato.

**Perché il motore di Rewind.** Non dipende da ffmpeg, tiene i fotogrammi sulla GPU e separa già motore e finestra. EchoClip gestisce più casi difficili, ma è costruito intorno a ffmpeg e ai propri servizi cloud. Resta utile come riferimento per gli encoder che falliscono.

**Punti deboli di Rewind da non portare con noi**

1. **Registrazioni lunghe.** Alla fine rilegge l'intero file in RAM (`recorder.rs`, `finish`). Un'ora a 20 Mbps sono circa 9 GB.
2. **Audio non compresso nel replay.** Sono circa 11,5 MB al minuto per traccia. In AAC a 160 kbps diventano 1,2 MB.
3. **Salvataggio di una clip.** Ricrea in RAM tutto l'audio di ogni traccia, più il mix.
4. **Replay solo in RAM**, fino a 5 minuti, con un limite che può arrivare a 4 GB.
5. **Un solo blocco condiviso.** `DaemonCore` contiene impostazioni, libreria e stato dietro un unico mutex. La cattura copia tutta la configurazione ogni 200 ms.
6. **Ogni richiesta di stato invia tutta la libreria** in JSON alla finestra.
7. **File enormi.** `ui.rs` ha 22.855 righe e `rewind_daemon.rs` 4.495: più agenti non possono lavorarci insieme.
8. **Attesa attiva.** A 60 FPS il thread di cattura gira a vuoto fino a circa 0,2 ms per fotogramma.

Windows 10 non è dichiarato supportato da Rewind. Nel codice non c'è un blocco esplicito, quindi va provato.

## Struttura

Due processi. `clip-engine` resta attivo mentre giochi, `clip-ui` esiste solo quando la finestra è aperta.

```
clip-video  ─┐ pacchetti compressi            ┌─ ReplayStore ── snapshot ─┐
             ├──────────────► clip-engine ────┤                           ├─► ClipWriter ─► MP4
clip-audio  ─┘                     ▲          └─ registrazione lunga ─────┘
                                   │ comandi
                clip-system (tasti, giochi) e clip-ui (tramite clip-shared)
```

| Crate | Compito | Implementa | Parte da questi file di Rewind | Agente |
|---|---|---|---|---|
| `clip-core` | Tipi e contratti, senza Windows né dipendenze | `RamReplay` | nessuno | Architettura |
| `clip-video` | Cattura ed encoder | `VideoPipeline` | `capture.rs`, `enhance.rs`, parte di `win_ffi.rs` | Cattura |
| `clip-audio` | Tracce, mix, AAC | `AudioCapture` | `audio.rs`, codifica AAC di `remuxer.rs` | Audio |
| `clip-storage` | Replay su disco, scrittura MP4 | `ReplayStore`, `ClipWriter` | parte MP4 di `remuxer.rs` | Codifica e replay |
| `clip-system` | Giochi, tasti, icona, notifiche | `GameWatcher`, `HotkeySource` | `game_detector.rs`, `overlay/`, tasti di `rewind_daemon.rs` | Giochi e scorciatoie |
| `clip-lang` | Lingue: i testi del codice sono in italiano, le traduzioni in `po/` | nessuno | nuovo | Architettura |
| `clip-shared` | Impostazioni, libreria SQLite, pipe | nessuno | idee di `library.rs`, `ipc.rs` | Architettura |
| `clip-engine` | Unisce i moduli | `PacketSink`, `EngineEvents` | nessuno | Architettura |
| `clip-ui` | Finestra | nessuno | nessuno | Interfaccia |
| `clip-media` | Anteprime e riproduzione per la finestra; `clip-export.exe` | nessuno | nessuno | Replay e MP4 |
| `clip-highlights` | Clip automatiche: riconosce uccisioni, vittorie e gol da ciò che i giochi pubblicano | `clip_highlights::watch` | rilevatori di Rewind | Clip automatiche |
| `clip-online` | Accesso, amici, feed e copie temporanee (client del server); `clip-upload.exe` prepara e carica la copia leggera | nessuno | nessuno | Server |
| `clip-share` | Facoltativo, spento di norma. Scambio diretto delle clip tra amici. Fuori dal workspace (`server/clip-share`): `iroh` richiede un compilatore C, quindi si compila nel cloud e diventa un programma a parte | nessuno | nessuno | Server |

L'encoder sta con la cattura, non con il replay: i fotogrammi devono restare sullo stesso dispositivo GPU. L'agente «Codifica e replay» si occupa quindi di replay e MP4.

## Regole comuni

- Ogni testo che vede la persona passa da `t("...")` o `say!("...")` in Rust e da `@tr("...")` nei file `.slint`, scritto in
  italiano e tradotto in `crates/clip-lang/po`. Un test si ferma se manca una traduzione.
- Ogni modulo dipende solo da `clip-core` (e da `clip-lang` per i testi). Solo `clip-engine` li conosce tutti. `clip-ui` usa anche `clip-shared`,
  `clip-media` e `clip-online`. `clip-engine` non dipende mai da `clip-online`: chi registra non usa la rete.
- Un agente modifica solo il proprio crate. Se serve cambiare `clip-core`, lo chiede all'agente Architettura.
- **Un solo orologio**: tempi in unità da 100 ns di `QueryPerformanceCounter`, per audio e video.
- **`push` ed `emit` non aspettano mai.** Il motore usa una coda limitata. Se si riempie, scarta fino al prossimo keyframe, ne chiede uno e segnala i fotogrammi persi.
- **Avvio di una sessione**: il motore avvia video e audio, unisce i `TrackInfo` in ordine di `TrackId` e poi chiama `begin`. I pacchetti arrivati prima di `begin` vengono scartati.
- Una clip non mescola due formati: se cambiano la risoluzione del desktop, le impostazioni o il codec, inizia una nuova sessione e il replay riparte da zero. Se cambia solo la finestra del gioco, il replay continua: il video ha sempre la forma del monitor, con bande nere se la finestra ha un'altra forma.
- Se si passa a un altro gioco mentre il primo è ancora aperto, si continua a registrare il primo per 10 secondi. Così un cambio breve non svuota il replay. Dopo si registra l'altro, da zero: tenere due replay raddoppierebbe la memoria. Se il primo si chiude, o se si avvia una registrazione, il cambio è immediato.
- **Audio**: nel replay su disco resta non compresso (PCM a 16 bit, `header` vuoto nel `TrackInfo`) e `clip_audio::clip_writer` lo comprime in AAC mentre scrive il file. Ogni codificatore AAC di Windows occupa quasi 10 MB (misurato), quindi esistono solo durante un salvataggio o una registrazione lunga. Nel replay in RAM l'audio è già AAC, perché lì peserebbe dieci volte tanto. La traccia `Mix` è la prima, così ogni player la riproduce.
- `ClipWriter` scrive un pacchetto alla volta. Usa un file provvisorio e lo rinomina solo alla fine.
- Replay e registrazione lunga usano lo stesso `ClipWriter`. Nessuna funzione carica una clip intera in RAM.
- La finestra legge la libreria da SQLite. Sulla pipe passano solo comandi, stato ed eventi.
- `CopyLastClip` funziona anche a finestra chiusa. Se la clip supera il limite, la riduce un processo separato che poi termina, così la RAM del motore non cresce.
- Niente iniezione nei giochi e niente lettura della loro memoria, per non creare problemi con gli anti-cheat.
- Il codice preso da Rewind va segnato in `NOTICE.md`.

## Punti di ingresso

`clip-engine` usa i moduli solo tramite queste funzioni.

```rust
clip_video::pipeline() -> Box<dyn VideoPipeline>
clip_audio::capture() -> Box<dyn AudioCapture>
clip_storage::disk_replay(dir: &Path) -> Result<Box<dyn ReplayStore>>
clip_storage::mp4_writer(path: &Path, info: &StreamInfo) -> Result<Box<dyn ClipWriter>>
clip_system::game_watcher() -> Box<dyn GameWatcher>
clip_system::hotkeys() -> Box<dyn HotkeySource>
clip_system::copy_file(path: &Path) -> Result<()>          // file negli appunti
```

Le versioni delle librerie comuni (`windows`, `serde`...) stanno nel `Cargo.toml` principale: usate `windows = { workspace = true, features = [...] }`.

## Obiettivi di consumo

Sono obiettivi da verificare, non misure.

| Situazione | Obiettivo |
|---|---|
| Motore fermo, finestra chiusa | sotto 15 MB privati |
| Replay attivo a 1080p60, senza contare i dati del replay | sotto 60 MB privati |
| Dati del replay in RAM, modalità disco | massimo 16 MB, a qualunque durata |
| Registrazione di un'ora | RAM costante |
| CPU in replay | sotto l'1% del PC |

A 20 Mbps, 60 secondi di replay sono circa 150 MB. In modalità disco sono scritture continue di circa 9 GB l'ora, più 0,7 GB per ogni traccia audio che ha suono, quindi la modalità RAM resta disponibile per chi vuole risparmiare l'SSD.

Misuriamo sempre memoria privata e working set, sommando tutti i processi e senza svuotare la memoria prima della misura. Rewind ed EchoClip la svuotano, e questo abbassa i numeri che mostrano.

## Ordine di lavoro

1. In parallelo: `clip-video`, `clip-audio`, `clip-storage`, `clip-system`. Ognuno include un piccolo programma di prova in `examples/`.
2. Architettura: `clip-shared` e `clip-engine`. Prima prova completa: un tasto salva un MP4 con video e audio.
3. `clip-ui`, seguendo il progetto grafico.
4. Prove su PC reali con NVIDIA, AMD e Intel, Windows 10 e 11. Poi la riduzione dei consumi.

Da Linux si controlla che il codice Windows compili (`cargo check --target x86_64-pc-windows-gnu`). Cattura, encoder e audio vanno provati su un PC Windows.
