# Parte online delle clip

Account, amici, commenti e condivisione per l'app. **L'originale di una clip resta sul PC di chi l'ha fatta.** Quando la condivide, l'app mette online una copia leggera che scade, così gli amici la vedono anche a PC spento. L'app registra anche senza tutto questo.

**Stato (25 dicembre 2026):** scritto e provato in locale, con finti Discord e Steam, un archivio di prova e il Windows simulato (Wine). Non è online. Restano da provare un accesso vero, i servizi gratuiti e l'app su un PC vero.

| Cartella | Cosa fa |
|---|---|
| `clip-server` | Il servizio online: chi sei, chi sono i tuoi amici, chi può vedere cosa |
| `../crates/clip-online` | La parte dell'app: parla con il servizio, e contiene `clip-upload.exe` |
| `clip-share` | Facoltativo: gli amici scaricano l'originale dal PC del proprietario. Spento se non lo si attiva |

Le chiamate sono in [API.md](API.md).

## Come passa una clip

1. Premi Condividi. Parte `clip-upload.exe`, che fa creare a `clip-export.exe` una copia fino a 20 MB e 3 minuti.
2. La copia va direttamente nell'archivio, con un permesso valido 15 minuti per un solo file di quella dimensione. Il servizio la sposta, controlla che sia un video e poi la mostra.
3. Gli amici la guardano nell'app. Se è condivisa «con link», si apre in qualunque browser.
4. Dopo 7 giorni il file sparisce. Titolo, anteprima, mi piace e commenti restano, e «Condividi di nuovo» la rimette online con lo stesso link.

## Memoria e gioco

- Il motore che registra non contiene niente di tutto questo. Finché non condividi, non parte nessun programma in più.
- `clip-upload.exe` si chiude quando ha finito. Nel Windows simulato ha usato circa 7 MB, e `clip-share.exe` circa 18 MB da fermo. Va rimisurato su un PC vero.
- Durante una partita aspetta. Se una partita comincia a metà, si ferma e ricomincia dopo, a meno che la persona scelga di condividere subito.

## Costo: 0 €

| Servizio | A cosa serve | Limite gratuito |
|---|---|---|
| [Render](https://render.com) | Il programma | Dopo 15 minuti senza visite si addormenta, e si risveglia in circa un minuto |
| [Neon](https://neon.com) | Il database | Account, amici, commenti e anteprime |
| [Tigris](https://www.tigrisdata.com/pricing/) | Le copie delle clip | 5 GB, 10.000 scritture e 100.000 letture al mese, download senza limite dichiarato |

**Non aggiungere mai una carta** a questi servizi. I limiti vengono da ricerche sul web: vanno ricontrollati quando si creano gli account, insieme a cosa fa Tigris quando si superano.

Perché Tigris e non [Backblaze B2](https://www.backblaze.com/pricing.md), che dà 10 GB: B2 limita anche i download gratuiti, circa 1 GB al giorno secondo le fonti trovate, cioè una cinquantina di visioni. Il servizio funziona con entrambi: si cambiano solo le variabili `S3_...` e `TOTAL_MB`.

Il servizio si ferma da solo prima di quei limiti:

| Variabile | Valore | Cosa limita |
|---|---|---|
| `COPY_MB`, `COPY_SECONDS`, `COPY_DAYS` | 20, 180, 7 | Una copia |
| `USER_MB`, `TOTAL_MB` | 300, 4800 | Copie online di una persona e di tutti, circa 240 in totale |
| `USER_UPLOADS_A_DAY`, `TOTAL_UPLOADS_A_DAY` | 10, 120 | Caricamenti al giorno |
| `USER_VIEWS_A_DAY`, `LINK_VIEWS_A_DAY`, `TOTAL_VIEWS_A_DAY` | 80, 150, 400 | Visioni al giorno: una persona, tutti i link insieme, tutti |

Quando lo spazio è pieno spariscono le copie più vecchie, mai nelle prime 24 ore. Se non basta, il caricamento viene rifiutato.

## Sicurezza

Nessun sistema è impossibile da violare. Questo è costruito perché sia difficile entrare, e perché chi entrasse trovi poco.

| Rischio | Difesa |
|---|---|
| Furto di password | Non ne esistono. Nessuna e-mail salvata, e il permesso di Discord viene restituito subito |
| Database rubato | Sessioni e biglietti sono salvati solo come impronta. I video sono in un archivio a parte |
| Accesso falsificato | Tentativo legato al browser e usabile una volta, PKCE, risposta di Steam sempre verificata con Steam |
| Sessione rubata | Non basta per eliminare l'account o cambiare gli accessi: serve un accesso fatto da meno di 10 minuti. Sul PC è nel Gestore credenziali di Windows |
| Clip vista da chi non può | Una sola regola decide per tutte le pagine. L'archivio è chiuso: si apre solo con link firmati che durano un'ora |
| File pericoloso caricato | Dimensione fissata prima, struttura del video controllata su una copia che nessuno può più cambiare. Il servizio non apre mai il video |
| Spazio gratuito consumato apposta | Limiti per persona, per link e per tutti, che reggono anche a richieste contemporanee |
| Estraneo che chiama un PC | Riceve sempre e solo «no». Il biglietto di un altro non funziona, perché è legato alla chiave del suo PC |
| Altri file del PC | Si può mandare solo ciò che è nell'elenco delle clip condivise, e solo se il file non è cambiato. I percorsi non escono dal PC |
| Amico con il PC infetto | Dimensione e impronta devono coincidere, e il file deve avere la struttura di una nostra clip |
| Amicizia finita o blocco | I biglietti già dati non aprono altri download |
| SQL injection | Query fisse. Il server usa un ruolo che può solo leggere e scrivere righe, e si rifiuta di partire con uno più potente |
| Abusi | Limiti di richieste, di clip, di download insieme e di velocità di invio |

**Limiti da conoscere**

- Con lo scambio tra PC attivo, chi scarica l'originale può vedere il tuo indirizzo IP. Per questo è spento finché non lo scegli.
- Chi crea molti account può consumare lo spazio e le visioni del giorno. Il servizio allora si ferma, ma non costa nulla.
- Un link già aperto funziona fino a un'ora, anche se intanto rendi privata la clip.
- Chi ha visto una clip può tenerne una copia.
- Il database gratuito si raggiunge da internet: lo proteggono password lunga e connessione cifrata e verificata, che il server pretende.
- La libreria iroh è grande (oltre 400 pacchetti). `cargo audit` non segnala falle, solo un pacchetto non più mantenuto (`chrono`).
- Prima di aprirlo a molte persone servono una verifica fatta da qualcuno che non ha scritto il codice, una privacy policy e un contatto per le segnalazioni.

## Metterlo online

1. **Neon:** crea un progetto. Nell'editor SQL, come proprietario, esegui `CREATE ROLE clip_app LOGIN PASSWORD '...'` con una password lunga e casuale.
2. **Discord:** nel [portale sviluppatori](https://discord.com/developers/applications) crea un'app e in OAuth2 aggiungi `https://NOME.onrender.com/v1/login/discord/callback`. Steam non richiede chiavi.
3. **Tabelle:** una volta, da un PC fidato: `DATABASE_OWNER_URL='...?sslmode=verify-full' clip-server migrate`. Questo indirizzo non va mai messo su Render.
4. **Tigris:** crea un bucket privato e una chiave che possa leggere e scrivere solo lì.
5. **Render:** crea un Web Service gratuito dal repository, con il `Dockerfile` di `clip-server` e queste variabili: `PUBLIC_URL`, `DATABASE_URL` (ruolo `clip_app`, con `?sslmode=verify-full`), `DISCORD_CLIENT_ID`, `DISCORD_CLIENT_SECRET`, `S3_ENDPOINT`, `S3_BUCKET`, `S3_ACCESS_KEY`, `S3_SECRET_KEY`, `PROXIES`.
6. **`PROXIES`** dice quanti passaggi di Render stanno davanti al server. Va misurato quando è online: se è sbagliato, i limiti per indirizzo contano male.

7. Scrivi l'indirizzo del servizio in `clip_online::SERVER`.

Moderazione, da un PC fidato con `DATABASE_URL`: `clip-server admin reports`.

## Prove

- `clip-server/test.sh`: il servizio con database e archivio veri e attacchi simulati.
- `COMMAND="cd ../clip-share && cargo test" clip-server/test.sh`: caricamento, visione, attesa durante il gioco e scambio tra due PC.
- `clip-share/examples/prova.rs`: programma a riga di comando per provare lo scambio tra due PC veri.
