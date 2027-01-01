//! Cards of the shared clips: title, picture, likes and comments. The video is a light
//! copy online (`copies`), and if its owner wants also the original, from their PC (`share`).

use std::io::Cursor;

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use image::{ImageDecoder, ImageEncoder, ImageReader, Limits};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::auth::session::Me;
use crate::error::{Error, Result};
use crate::rate::{self, Who};
use crate::web::{Body, Path, Query};
use crate::{App, text};

pub const MAX_THUMBNAIL: usize = 256 * 1024;
const PAGE: i64 = 24;
const MAX_MS: i64 = 12 * 60 * 60 * 1000;

#[derive(sqlx::FromRow)]
pub struct Row {
    pub id: Uuid,
    pub title: String,
    pub game: String,
    pub visibility: String,
    pub duration_ms: i64,
    pub width: i32,
    pub height: i32,
    pub created_us: i64,
    pub pc: Option<Vec<u8>>,
    pub expires_at: Option<i64>,
    pub has_thumbnail: bool,
    pub handle: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub likes: i64,
    pub comments: i64,
    pub liked: bool,
}

#[derive(Serialize)]
pub struct Clip {
    id: Uuid,
    title: String,
    game: String,
    visibility: String,
    duration_ms: i64,
    width: i32,
    height: i32,
    created_at: i64,
    owner: Owner,
    likes: i64,
    comments: i64,
    liked: bool,
    /// `GET /v1/clips/{id}/thumbnail` has a picture.
    has_thumbnail: bool,
    /// When the copy online goes, at the latest. Missing: it already went.
    expires_at: Option<i64>,
    /// The original can be downloaded now from its owner's PC.
    on_pc: bool,
    /// Works in a browser without an account. Only for clips shared with a link.
    share_url: Option<String>,
}

#[derive(Serialize)]
struct Owner {
    handle: String,
    display_name: String,
    avatar_url: Option<String>,
}

pub fn present(app: &App, row: Row) -> Clip {
    Clip {
        id: row.id,
        has_thumbnail: row.has_thumbnail,
        expires_at: row.expires_at,
        on_pc: row.pc.is_some_and(|pc| app.presence.address(&pc).is_some()),
        share_url: (row.visibility == "link").then(|| format!("{}/c/{}", app.config.public_url, row.id)),
        title: row.title,
        game: row.game,
        visibility: row.visibility,
        duration_ms: row.duration_ms,
        width: row.width,
        height: row.height,
        created_at: row.created_us / 1_000_000,
        owner: Owner { handle: row.handle, display_name: row.display_name, avatar_url: row.avatar_url },
        likes: row.likes,
        comments: row.comments,
        liked: row.liked,
    }
}

/// `$1` is always the viewer. Every way to read clips starts here, so none can
/// forget `can_see`.
macro_rules! visible_clips {
    ($rest:literal) => {
        concat!(
            "SELECT c.id, c.title, c.game, c.visibility, c.duration_ms, c.width, c.height,
                    (extract(epoch FROM c.created_at) * 1000000)::bigint AS created_us,
                    c.pc,
                    (SELECT extract(epoch FROM p.expires_at)::bigint FROM copies p
                     WHERE p.clip_id = c.id AND p.status = 'ready' AND p.expires_at > now()) AS expires_at,
                    c.thumbnail IS NOT NULL AS has_thumbnail, u.handle, u.display_name, u.avatar_url,
                    (SELECT count(*) FROM likes l WHERE l.clip_id = c.id) AS likes,
                    (SELECT count(*) FROM comments m WHERE m.clip_id = c.id) AS comments,
                    EXISTS (SELECT 1 FROM likes l WHERE l.clip_id = c.id AND l.user_id = $1) AS liked
             FROM clips c JOIN users u ON u.id = c.owner
             WHERE can_see($1, c) ",
            $rest
        )
    };
}

pub async fn find(app: &App, viewer: Option<Uuid>, id: Uuid) -> Result<Row> {
    Ok(sqlx::query_as(visible_clips!("AND c.id = $2")).bind(viewer).bind(id).fetch_one(&app.db).await?)
}

#[derive(Serialize)]
pub struct Page<T> {
    items: Vec<T>,
    /// Pass it as `after` for the next page. Missing on the last one.
    next: Option<String>,
}

/// Position in a list: time in microseconds and id.
fn parse_cursor(text: Option<&str>) -> Result<(Option<i64>, Option<Uuid>)> {
    let Some(text) = text else { return Ok((None, None)) };
    let parsed = text.split_once('_').and_then(|(t, id)| Some((t.parse().ok()?, id.parse().ok()?)));
    let (time, id): (i64, Uuid) = parsed.ok_or(Error::Bad("bad_cursor"))?;
    if !(0..=10_000_000_000_000_000).contains(&time) {
        return Err(Error::Bad("bad_cursor"));
    }
    Ok((Some(time), Some(id)))
}

fn page(app: &App, mut rows: Vec<Row>) -> Json<Page<Clip>> {
    let more = rows.len() as i64 > PAGE;
    rows.truncate(PAGE as usize);
    let next = rows.last().filter(|_| more).map(|r| format!("{}_{}", r.created_us, r.id));
    Json(Page { items: rows.into_iter().map(|r| present(app, r)).collect(), next })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct After {
    after: Option<String>,
}

/// Newest clips of friends and one's own.
pub async fn feed(State(app): State<App>, Me(me): Me, Query(after): Query<After>) -> Result<Json<Page<Clip>>> {
    let (time, id) = parse_cursor(after.after.as_deref())?;
    let rows = sqlx::query_as(visible_clips!(
        "AND c.shown AND (c.owner = $1 OR c.owner IN (
                 SELECT CASE WHEN low = $1 THEN high ELSE low END FROM friendships
                 WHERE (low = $1 OR high = $1) AND accepted_at IS NOT NULL))
         AND ($2::bigint IS NULL OR (c.created_at, c.id) < (timestamptz 'epoch' + $2 * interval '1 microsecond', $3))
         ORDER BY c.created_at DESC, c.id DESC LIMIT $4"
    ))
    .bind(me)
    .bind(time)
    .bind(id)
    .bind(PAGE + 1)
    .fetch_all(&app.db)
    .await?;
    Ok(page(&app, rows))
}

pub async fn of_user(
    State(app): State<App>,
    Me(me): Me,
    Path(handle): Path<String>,
    Query(after): Query<After>,
) -> Result<Json<Page<Clip>>> {
    let (time, id) = parse_cursor(after.after.as_deref())?;
    let rows = sqlx::query_as(visible_clips!(
        "AND c.shown AND u.handle = $5
         -- Others find a clip shared with a link only through the link.
         AND (c.visibility <> 'link' OR c.owner = $1 OR are_friends($1, c.owner))
         AND ($2::bigint IS NULL OR (c.created_at, c.id) < (timestamptz 'epoch' + $2 * interval '1 microsecond', $3))
         ORDER BY c.created_at DESC, c.id DESC LIMIT $4"
    ))
    .bind(me)
    .bind(time)
    .bind(id)
    .bind(PAGE + 1)
    .bind(handle)
    .fetch_all(&app.db)
    .await?;
    Ok(page(&app, rows))
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    /// Only its owner: the way to stop sharing without losing likes and comments.
    Private,
    Friends,
    /// Whoever has the link, and friends.
    Link,
}

impl Visibility {
    fn name(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Friends => "friends",
            Self::Link => "link",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Create {
    title: String,
    #[serde(default)]
    game: String,
    visibility: Visibility,
    duration_ms: i64,
    width: i32,
    height: i32,
}

/// The card stays hidden until it has a video: see `copies::start` and `share::offer`.
pub async fn create(State(app): State<App>, Me(me): Me, Body(clip): Body<Create>) -> Result<Json<Clip>> {
    app.limiter.check(Who::User(me), rate::UPLOAD)?;
    let title = text::clean(&clip.title, 1, 100, false, "bad_title")?;
    let game = text::clean(&clip.game, 0, 100, false, "bad_game")?;
    if !(1..=MAX_MS).contains(&clip.duration_ms)
        || !(16..=8192).contains(&clip.width)
        || !(16..=8192).contains(&clip.height)
    {
        return Err(Error::Bad("bad_size"));
    }

    let mut tx = app.db.begin().await?;
    // One at a time, so that parallel requests cannot pass the limits together.
    sqlx::query("SELECT pg_advisory_xact_lock(7301)").execute(&mut *tx).await?;
    let (mine, total): (i64, i64) = sqlx::query_as("SELECT count(*) FILTER (WHERE owner = $1), count(*) FROM clips")
        .bind(me)
        .fetch_one(&mut *tx)
        .await?;
    if mine >= app.config.limits.user_clips {
        return Err(Error::Quota("too_many_clips"));
    }
    if total >= app.config.limits.total_clips {
        tracing::error!("MAX_TOTAL_CLIPS reached: new clips are refused");
        return Err(Error::Quota("server_is_full"));
    }
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO clips (id, owner, title, game, visibility, duration_ms, width, height)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(id)
    .bind(me)
    .bind(title)
    .bind(game)
    .bind(clip.visibility.name())
    .bind(clip.duration_ms)
    .bind(clip.width)
    .bind(clip.height)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(present(&app, find(&app, Some(me), id).await?)))
}

/// The clip has a video now. The first time, it takes its place at the top of the feed.
pub async fn show_first(tx: &mut Transaction<'_, Postgres>, clip: Uuid) -> Result<()> {
    sqlx::query("UPDATE clips SET shown = true, created_at = now() WHERE id = $1 AND NOT shown")
        .bind(clip)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Decodes the picture and writes a new one, so nothing hidden in the original survives.
fn redraw(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Jpeg);
    let mut limits = Limits::default();
    limits.max_image_width = Some(1280);
    limits.max_image_height = Some(1280);
    limits.max_alloc = Some(16 * 1024 * 1024);
    reader.limits(limits);
    let decoder = reader.into_decoder().ok()?;
    let (w, h) = decoder.dimensions();
    if w < 16 || h < 16 {
        return None;
    }
    let picture = image::DynamicImage::from_decoder(decoder).ok()?.thumbnail(480, 480).into_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 70)
        .write_image(&picture, picture.width(), picture.height(), image::ExtendedColorType::Rgb8)
        .ok()?;
    Some(out)
}

pub async fn thumbnail(State(app): State<App>, Me(me): Me, Path(id): Path<Uuid>, bytes: Bytes) -> Result<()> {
    app.limiter.check(Who::User(me), rate::UPLOAD)?;
    sqlx::query("SELECT 1 FROM clips WHERE id = $1 AND owner = $2").bind(id).bind(me).fetch_one(&app.db).await?;
    let picture = tokio::task::spawn_blocking(move || redraw(&bytes))
        .await
        .map_err(|e| Error::Internal(format!("thumbnail: {e}")))?
        .filter(|p| p.len() <= 65536)
        .ok_or(Error::Bad("not_a_jpeg"))?;
    sqlx::query("UPDATE clips SET thumbnail = $3 WHERE id = $1 AND owner = $2")
        .bind(id)
        .bind(me)
        .bind(picture)
        .execute(&app.db)
        .await?;
    Ok(())
}

pub async fn show_thumbnail(State(app): State<App>, Me(me): Me, Path(id): Path<Uuid>) -> Result<Response> {
    picture(&app, Some(me), id).await
}

pub async fn picture(app: &App, viewer: Option<Uuid>, id: Uuid) -> Result<Response> {
    let picture: Option<Vec<u8>> = sqlx::query_scalar("SELECT thumbnail FROM clips c WHERE id = $2 AND can_see($1, c)")
        .bind(viewer)
        .bind(id)
        .fetch_one(&app.db)
        .await?;
    jpeg(picture)
}

pub fn jpeg(picture: Option<Vec<u8>>) -> Result<Response> {
    let picture = picture.ok_or(Error::NotFound)?;
    // Whoever asks keeps it: the free plan has little traffic.
    let headers = [(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "private, max-age=86400")];
    Ok((headers, picture).into_response())
}

pub async fn show(State(app): State<App>, Me(me): Me, Path(id): Path<Uuid>) -> Result<Json<Clip>> {
    Ok(Json(present(&app, find(&app, Some(me), id).await?)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    title: Option<String>,
    game: Option<String>,
    visibility: Option<Visibility>,
}

pub async fn edit(
    State(app): State<App>,
    Me(me): Me,
    Path(id): Path<Uuid>,
    Body(edit): Body<Edit>,
) -> Result<Json<Clip>> {
    app.limiter.check(Who::User(me), rate::WRITE)?;
    let title = edit.title.as_deref().map(|t| text::clean(t, 1, 100, false, "bad_title")).transpose()?;
    let game = edit.game.as_deref().map(|g| text::clean(g, 0, 100, false, "bad_game")).transpose()?;
    let done = sqlx::query(
        "UPDATE clips SET title = coalesce($3, title), game = coalesce($4, game),
                visibility = coalesce($5, visibility) WHERE id = $1 AND owner = $2",
    )
    .bind(id)
    .bind(me)
    .bind(title)
    .bind(game)
    .bind(edit.visibility.map(Visibility::name))
    .execute(&app.db)
    .await?;
    if done.rows_affected() == 0 {
        return Err(Error::NotFound);
    }
    Ok(Json(present(&app, find(&app, Some(me), id).await?)))
}

pub async fn delete(State(app): State<App>, Me(me): Me, Path(id): Path<Uuid>) -> Result<()> {
    let done = sqlx::query("DELETE FROM clips WHERE id = $1 AND owner = $2").bind(id).bind(me).execute(&app.db).await?;
    if done.rows_affected() == 0 { Err(Error::NotFound) } else { Ok(()) }
}

pub async fn like(State(app): State<App>, Me(me): Me, Path(id): Path<Uuid>) -> Result<()> {
    app.limiter.check(Who::User(me), rate::WRITE)?;
    find(&app, Some(me), id).await?;
    sqlx::query("INSERT INTO likes (clip_id, user_id) SELECT id, $2 FROM clips WHERE id = $1 ON CONFLICT DO NOTHING")
        .bind(id)
        .bind(me)
        .execute(&app.db)
        .await?;
    Ok(())
}

pub async fn unlike(State(app): State<App>, Me(me): Me, Path(id): Path<Uuid>) -> Result<()> {
    sqlx::query("DELETE FROM likes WHERE clip_id = $1 AND user_id = $2").bind(id).bind(me).execute(&app.db).await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow)]
pub struct Comment {
    id: Uuid,
    body: String,
    created_at: i64,
    handle: String,
    display_name: String,
    avatar_url: Option<String>,
    /// The viewer wrote it, or owns the clip.
    can_delete: bool,
    #[serde(skip)]
    created_us: i64,
}

pub async fn comments(
    State(app): State<App>,
    Me(me): Me,
    Path(id): Path<Uuid>,
    Query(after): Query<After>,
) -> Result<Json<Page<Comment>>> {
    find(&app, Some(me), id).await?;
    let (time, last) = parse_cursor(after.after.as_deref())?;
    let mut items: Vec<Comment> = sqlx::query_as(
        "SELECT m.id, m.body, extract(epoch FROM m.created_at)::bigint AS created_at,
                (extract(epoch FROM m.created_at) * 1000000)::bigint AS created_us,
                u.handle, u.display_name, u.avatar_url,
                coalesce(m.author = $1 OR c.owner = $1, false) AS can_delete
         FROM comments m JOIN users u ON u.id = m.author JOIN clips c ON c.id = m.clip_id
         WHERE m.clip_id = $2 AND u.banned_at IS NULL AND NOT is_blocked($1, m.author)
           AND ($3::bigint IS NULL OR (m.created_at, m.id) > (timestamptz 'epoch' + $3 * interval '1 microsecond', $4))
         ORDER BY m.created_at, m.id LIMIT $5",
    )
    .bind(me)
    .bind(id)
    .bind(time)
    .bind(last)
    .bind(PAGE + 1)
    .fetch_all(&app.db)
    .await?;
    let more = items.len() as i64 > PAGE;
    items.truncate(PAGE as usize);
    let next = items.last().filter(|_| more).map(|c| format!("{}_{}", c.created_us, c.id));
    Ok(Json(Page { items, next }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewComment {
    body: String,
}

pub async fn comment(
    State(app): State<App>,
    Me(me): Me,
    Path(id): Path<Uuid>,
    Body(new): Body<NewComment>,
) -> Result<Json<Value>> {
    app.limiter.check(Who::User(me), rate::WRITE)?;
    let body = text::clean(&new.body, 1, 500, true, "bad_comment")?;
    find(&app, Some(me), id).await?;
    let comment = Uuid::new_v4();
    let done =
        sqlx::query("INSERT INTO comments (id, clip_id, author, body) SELECT $1, id, $3, $4 FROM clips WHERE id = $2")
            .bind(comment)
            .bind(id)
            .bind(me)
            .bind(body)
            .execute(&app.db)
            .await?;
    if done.rows_affected() == 0 { Err(Error::NotFound) } else { Ok(Json(json!({ "id": comment }))) }
}

pub async fn delete_comment(State(app): State<App>, Me(me): Me, Path(id): Path<Uuid>) -> Result<()> {
    let done = sqlx::query(
        "DELETE FROM comments m USING clips c
         WHERE m.id = $1 AND c.id = m.clip_id AND (m.author = $2 OR c.owner = $2)",
    )
    .bind(id)
    .bind(me)
    .execute(&app.db)
    .await?;
    if done.rows_affected() == 0 { Err(Error::NotFound) } else { Ok(()) }
}
