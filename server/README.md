# Parte online delle clip

Account, amici, commenti e condivisione per l'app. **L'originale di una clip resta sul PC di chi l'ha fatta.** Quando la condivide, l'app mette online una copia leggera che scade, così gli amici la vedono anche a PC spento. L'app registra anche senza tutto questo.

**Stato (25 dicembre 2026):** scritto e provato in locale, con finti Discord e Steam, un archivio di prova e il Windows simulato (Wine). Dal 27 dicembre 2026 il servizio è online su `https://ciak-clip.onrender.com`. Restano da provare un accesso vero, un caricamento vero e l'app su un PC vero.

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
| [Backblaze B2](https://www.backblaze.com/cloud-storage) | Le copie delle clip | 10 GB, e 1 GB di download al giorno: circa 50 visioni delle copie più grandi |

**Non aggiungere mai una carta** a questi servizi. I limiti vengono da ricerche sul web (27 dicembre 2026) e vanno ricontrollati quando si creano gli account. Render concede anche 5 GB di traffico al mese: i video non passano da lì.

Perché non Tigris: la sua console chiede un metodo di pagamento «per evitare interruzioni». Perché non l'archivio di Neon: 5 GB di download al mese, in comune con il database.

Il servizio si ferma da solo prima di quei limiti:

| Variabile | Valore | Cosa limita |
|---|---|---|
| `COPY_MB`, `COPY_SECONDS`, `COPY_DAYS` | 20, 180, 7 | Una copia |
| `USER_MB`, `TOTAL_MB` | 300, 7000 | Copie online di una persona e di tutti, circa 350 in totale |
| `USER_UPLOADS_A_DAY`, `TOTAL_UPLOADS_A_DAY` | 10, 80 | Caricamenti al giorno |
| `USER_VIEWS_A_DAY`, `LINK_VIEWS_A_DAY`, `TOTAL_VIEWS_A_DAY` | 25, 25, 60 | Visioni al giorno: una persona, tutti i link insieme, tutti |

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
| Sessione rubata a chi legge le segnalazioni | Si può vedere e togliere solo ciò che qualcuno ha segnalato. Sospendere persone si fa solo dal database |
| Abusi | Limiti di richieste, di clip, di download insieme e di velocità di invio |

**Limiti da conoscere**

- Con lo scambio tra PC attivo, chi scarica l'originale può vedere il tuo indirizzo IP. Per questo è spento finché non lo scegli.
- Chi crea molti account può consumare lo spazio e le visioni del giorno. Il servizio allora si ferma, ma non costa nulla.
- Un link già aperto funziona fino a un'ora, anche se intanto rendi privata la clip.
- Chi ha visto una clip può tenerne una copia.
- Il database gratuito si raggiunge da internet: lo proteggono password lunga e connessione cifrata e verificata, che il server pretende.
- La libreria iroh è grande (oltre 400 pacchetti). `cargo audit` non segnala falle, solo un pacchetto non più mantenuto (`chrono`).
- Prima di aprirlo a molte persone servono una verifica fatta da qualcuno che non ha scritto il codice, una privacy policy e qualcuno che legga le segnalazioni.

## Metterlo online

1. **Neon:** crea un progetto. Nell'SQL Editor, come proprietario, esegui [neon.sql](clip-server/neon.sql). Poi, da sola, la riga `SELECT clip_app_url('...')` con l'indirizzo che Neon mostra in Connect: risponde con il `DATABASE_URL` da mettere su Render. In alternativa, da un PC fidato: `DATABASE_OWNER_URL='...?sslmode=verify-full' clip-server migrate`. L'indirizzo del proprietario non va mai messo su Render.
2. **Backblaze B2:** scegli la regione EU Central alla registrazione, poi crea un bucket privato che conservi solo l'ultima versione dei file, e una chiave che possa leggere e scrivere solo lì.
3. **Discord:** nel [portale sviluppatori](https://discord.com/developers/applications) crea un'app e in OAuth2 aggiungi `https://NOME.onrender.com/v1/login/discord/callback`. Steam non richiede chiavi.
4. **Render:** crea un Web Service gratuito dal ramo `main`, con Root Directory `server/clip-server`, linguaggio Docker, Health Check Path `/health` e queste variabili: `PUBLIC_URL`, `DATABASE_URL`, `DISCORD_CLIENT_ID`, `DISCORD_CLIENT_SECRET`, `S3_ENDPOINT`, `S3_REGION`, `S3_BUCKET`, `S3_ACCESS_KEY`, `S3_SECRET_KEY`, `PROXIES`.
5. **`PROXIES`** dice quanti passaggi di Render stanno davanti al server. Si parte da 3. Per misurarlo apri `/health` da un browser e leggi nel log la riga `x-forwarded-for entries=N`: N è il valore giusto. Se è sbagliato, i limiti per indirizzo contano male.
6. Scrivi l'indirizzo del servizio in `clip_online::SERVER`. Per provare l'accesso su Windows: `cargo run -p clip-online --example prova_accesso`.

7. **Segnalazioni:** in `MODERATORS` scrivi l'identificativo dell'account di chi le legge, o più di uno separati da virgole. È il campo `id` di `account` nel file che l'app salva con «Scarica i miei dati». Quell'account vede «Segnalazioni» nella parte social dell'app: può guardare ciò che è stato segnalato, lasciarlo o toglierlo. Se la variabile manca, nessuno le vede nell'app.

Da un PC fidato con `DATABASE_URL` si può anche sospendere una persona: `clip-server admin` elenca i comandi.

## Prove

- `clip-server/test.sh`: il servizio con database e archivio veri e attacchi simulati.
- `COMMAND="cd ../clip-share && cargo test" clip-server/test.sh`: caricamento, visione, attesa durante il gioco e scambio tra due PC.
- `clip-share/examples/prova.rs`: programma a riga di comando per provare lo scambio tra due PC veri.
