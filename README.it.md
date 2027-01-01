<div align="center">

<img src="docs/images/icon.png" alt="" width="88">

# Ciak

**Un registratore di clip di gioco leggero, per Windows, scritto in Rust.**
Tiene gli ultimi secondi di gioco e li salva quando premi un tasto.

**[Scarica per Windows](https://github.com/Gabrielhulk10/rustclip/releases/latest)** · [Segnala un problema](https://github.com/Gabrielhulk10/rustclip/issues/new/choose) · [Contribuisci](CONTRIBUTING.md) · [English](README.md)

</div>

![La libreria di Ciak, con nove clip di quattro giochi](docs/images/library.webp)

> [!WARNING]
> **Progetto giovane.** La prima versione pubblica è di gennaio 2027 ed è stata provata su pochi PC: può bloccarsi o perdere registrazioni.
> L'app da scaricare per ora è in italiano. L'inglese, come in queste immagini, è [in arrivo](https://github.com/Gabrielhulk10/rustclip/pull/39).

## Cosa fa

- **Replay.** Tiene da 15 secondi a 10 minuti di gioco, su disco o in RAM. `Alt+C` li salva.
- **Registrazioni lunghe**, con segnalibri per ritrovare i momenti.
- **Audio separato.** Il gioco, il tuo microfono e gli amici su Discord hanno tracce diverse: puoi cambiarne il volume anche dopo la partita.
- **Clip automatiche** di uccisioni, vittorie e gol in Counter-Strike 2, Dota 2, League of Legends e Rocket League, e di alcuni momenti in Minecraft Java. È una parte nuova: non tutti i giochi sono stati provati in una partita vera.
- **Copia per Discord.** Un pulsante crea una copia che sta nel limite di dimensione e la mette negli appunti.
- **Editor.** Taglia, unisce le clip, aggiunge testi, musica e transizioni, fa video verticali.
- **Condivisione, se la vuoi.** Accedi con Discord o Steam per mostrare le clip agli amici. La copia online sparisce dopo 7 giorni, l'originale resta sul tuo PC.

| | |
|---|---|
| ![L'editor: una clip durante il taglio, con le tracce di gioco, microfono e amici](docs/images/editor.webp) | ![Le impostazioni delle clip automatiche](docs/images/automatic-clips.webp) |
| **Editor**, con una traccia per ogni voce | **Clip automatiche**, gioco per gioco |
| ![Le clip condivise dagli amici](docs/images/social.webp) | ![Le impostazioni del replay e del video](docs/images/settings.webp) |
| **Social**, facoltativo | **Impostazioni** che valgono subito |

<sub>Le immagini mostrano l'app vera con giochi, clip e persone inventati.</sub>

## Fatta per non disturbare

- **Due programmi.** Un piccolo motore registra. La finestra è un programma a parte e, da chiusa, non usa memoria.
- **Circa 70-77 MB di memoria** per il motore mentre registrava Minecraft, sull'unico PC dove l'abbiamo misurato da vicino. La maggior parte è del driver della scheda grafica. Sul tuo PC il valore sarà diverso.
- **La codifica la fa la scheda grafica**, e le immagini restano lì.
- **Niente viene inserito nei giochi**, e la loro memoria non viene mai letta.
- **Nessun account obbligatorio, niente pubblicità né statistiche.** Da sola l'app chiede a GitHub soltanto se ci sono nuove versioni, e si può disattivare. I dettagli sono nell'[informativa sulla privacy](PRIVACY.md), in inglese.

## Installare

1. Prendi `Ciak-Setup` dall'[ultima versione](https://github.com/Gabrielhulk10/rustclip/releases/latest). Serve Windows 11 a 64 bit, oppure Windows 10 versione 2004 o successiva.
2. Windows ti avvisa, perché il file [non ha una firma per Windows](CODE_SIGNING.md). Se ti fidi, scegli **Ulteriori informazioni** e poi **Esegui comunque**. Dove Smart App Control è attivo, lo blocca senza alternative.
3. Avvia un gioco e premi `Alt+C`.

Si installa solo per il tuo utente e non chiede i permessi di amministratore. Le nuove versioni si installano da sole mentre non giochi.

| Tasto | Cosa fa |
|---|---|
| `Alt+C` | Salva il replay |
| `Alt+D` | Copia l'ultima clip per Discord |
| `Alt+V` | Avvia o ferma una registrazione lunga |
| `Alt+B` | Aggiunge un segnalibro |
| `Alt+M` | Accende o spegne il microfono |

Si cambiano tutti nelle impostazioni.

## Dai una mano

La cosa più utile adesso è **provarla sul tuo PC e [raccontarci com'è andata](https://github.com/Gabrielhulk10/rustclip/issues/new/choose)**, soprattutto con una scheda grafica Intel, che nessuno ha ancora provato. Se l'idea ti piace, una stella aiuta altri giocatori a trovarla.

Per modificare il codice parti da [CONTRIBUTING.md](CONTRIBUTING.md), in inglese. Puoi scrivere anche in italiano.

## Nome e licenza

I nomi «Ciak» e `rustclip` sono provvisori.

GPL-3.0-only, vedi [`LICENSE`](LICENSE). Parti del codice derivano da [Rewind](https://github.com/BioBuch/Rewind) di BioBuch e collaboratori: l'elenco è in [`NOTICE.md`](NOTICE.md).
