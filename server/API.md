# Chiamate per l'app

L'app non deve usarle a mano: `clip-online` ha già una funzione per quasi tutte.

JSON in entrata e in uscita. Date in secondi dal 1970, UTC. Errori: `{"error":"codice"}`. Autenticazione: `Authorization: Bearer TOKEN`.

## Accesso

1. L'app crea un `verifier` casuale (32 byte, base64url senza `=`) e calcola `challenge = base64url(SHA-256(verifier))`, 43 caratteri.
2. Apre una porta libera su `127.0.0.1` e poi il browser su `/v1/login/discord?port=PORTA&challenge=CHALLENGE` (oppure `steam`).
3. Riceve sulla porta `GET /callback?code=CODICE`, risponde con una pagina «Puoi tornare all'app» e chiude la porta.
4. `POST /v1/auth/exchange` con `{"code","verifier","device":"nome del PC"}` → `{"token","new_account"}`.

Il token dura 30 giorni dall'ultimo uso, 180 al massimo. Va salvato con DPAPI o nel Gestore credenziali di Windows, mai in chiaro nelle impostazioni. Con `401` si torna all'accesso.

`POST /v1/auth/link` con `{"code","verifier"}` collega il secondo servizio. `DELETE /v1/auth/link/{discord|steam}` lo scollega. Entrambi, come `DELETE /v1/me`, rispondono `login_again` se l'accesso ha più di 10 minuti.

## Account e persone

| | |
|---|---|
| `GET /v1/me` | Profilo, accessi collegati, numero di clip e massimo. `moderator` e `open_reports` per chi gestisce il servizio |
| `PATCH /v1/me` | `handle`, `display_name`, `bio` |
| `DELETE /v1/me` | Elimina tutto |
| `GET /v1/me/export` | Tutti i propri dati |
| `GET /v1/sessions`, `DELETE /v1/sessions` | Dispositivi. Il secondo chiude tutti gli altri |
| `DELETE /v1/sessions/{id}`, `POST /v1/logout` | Chiude uno, chiude questo |
| `GET /v1/users/{handle}` | Profilo e `relation`: `self`, `friends`, `requested`, `incoming`, `none` |
| `GET /v1/friends` | Amici e richieste |
| `PUT /v1/friends/{handle}` | Manda la richiesta, o accetta quella ricevuta |
| `DELETE /v1/friends/{handle}` | Rifiuta, annulla o toglie |
| `GET /v1/blocks`, `PUT` e `DELETE /v1/blocks/{handle}` | Persone bloccate |

## Clip

Tutto richiede l'accesso, tranne le pagine `/c/`. Si vedono le proprie clip, quelle degli amici confermati e quelle di cui si ha il link.

| | |
|---|---|
| `POST /v1/clips` | Crea la scheda: `title`, `game`, `visibility` (`private`, `friends`, `link`), `duration_ms`, `width`, `height`. Resta nascosta finché non ha un video |
| `POST /v1/clips/{id}/copy` con `{"bytes"}` | Risponde `upload_url`, `content_type`, `content_length`: il file si manda lì con `PUT` e quei due header, entro 15 minuti |
| `POST /v1/clips/{id}/copy/done` | Controlla il file e lo mostra. Sostituisce la copia precedente |
| `GET /v1/clips/{id}/watch` | `{"url"}`, valido un'ora. `expired` se la copia non c'è più |
| `GET /v1/feed?after=` | Clip proprie e degli amici, 24 per volta. `next` va passato come `after` |
| `GET /v1/users/{handle}/clips?after=` | Clip di una persona. Quelle «con link» compaiono solo a lei e agli amici |
| `GET`, `PATCH`, `DELETE /v1/clips/{id}` | Legge, cambia `title`, `game`, `visibility`, elimina |
| `GET`, `PUT /v1/clips/{id}/thumbnail` | JPEG fino a 256 KB e 1280 pixel di lato. Viene ridotto a 480 |
| `PUT`, `DELETE /v1/clips/{id}/like` | Mi piace |
| `GET /v1/clips/{id}/comments?after=`, `POST` con `{"body"}` | Commenti, dal più vecchio |
| `DELETE /v1/comments/{id}` | Chi l'ha scritto o il proprietario della clip |
| `POST /v1/reports` | Uno tra `clip`, `comment` e `user`, più `reason` (`illegal`, `minor_safety`, `harassment`, `copyright`, `spam`, `other`) e `note`. Una seconda segnalazione uguale vale solo se la prima è stata chiusa |
| `GET /c/{id}` | Pagina per il browser, solo per le clip «con link» |
| `GET`, `POST /c/{id}/report` | Modulo per segnalarla senza account |

In una clip, `expires_at` manca se la copia è scaduta, `on_pc` dice se l'originale si può scaricare adesso dal PC del proprietario, `share_url` c'è solo «con link».

Rifiuti da spiegare alla persona: `copy_too_large`, `too_long`, `not_a_clip`, `your_space_is_full`, `server_is_full`, `too_many_uploads`, `upload_in_progress`, `too_many_uploads_today`, `server_uploads_finished_today`, `too_many_views_today`, `server_views_finished_today`, `expired`.

## Segnalazioni

Solo per gli account scritti in `MODERATORS`. Per tutti gli altri rispondono `not_found`.

| | |
|---|---|
| `GET /v1/moderation/reports` | Le cose segnalate e ancora da decidere, le più gravi prima: `kind`, `target`, di chi è, testo o titolo, e per ogni segnalazione `reason`, `note`, `created_at`. Mai chi l'ha mandata |
| `POST /v1/moderation/reports` con `{"kind","target","remove"}` | Chiude le segnalazioni su quella cosa. Con `remove` elimina la clip o il commento |
| `GET /v1/moderation/clips/{id}/watch`, `/thumbnail` | Video e anteprima di una clip, solo finché ha una segnalazione aperta |

## Scambio tra PC

Facoltativo, lo usa `clip-share`. Chiavi e impronte sono 32 byte in base64url, 43 caratteri.

| | |
|---|---|
| `PUT`, `DELETE /v1/clips/{id}/pc` con `{"pc","sha256","bytes"}` | Offre o ritira l'originale di una clip |
| `PUT /v1/pc` con `{"key","address"}` | Questo PC sta condividendo, e si trova presso questo ponte. Risponde `{"pass","again_in"}` |
| `POST /v1/pc/alive` con `{"key","pass"}` | Ancora acceso, ogni 2 minuti. Con `not_found` si ripete `PUT /v1/pc` |
| `DELETE /v1/pc` | Condivisione spenta |
| `POST /v1/clips/{id}/ticket` con `{"key"}` | Biglietto per quel PC: `{"ticket","key","address","bytes","sha256"}`. `pc_is_off` se il proprietario non c'è |
| `POST /v1/tickets/redeem` con `{"ticket","key"}` | Lo chiede il PC che manda. `{"clip"}` se è valido adesso |

Tra i due PC, protocollo `clip-share/1`: chi scarica manda il biglietto (43 byte) e la posizione di partenza (8 byte). Riceve `0` se rifiutato, `2` se il proprietario sta giocando, oppure `1` e il resto del file.
