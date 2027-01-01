//! The whole server against a real PostgreSQL and S3 server, with stand-ins for Discord and Steam. Run it with `./test.sh`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use axum::extract::{Form, State as With};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use clip_server::config::{Config, DiscordApp, Limits, StorageConfig};
use clip_server::{App, State, admin, auth, copies, db, jobs, rate, secret, share, storage, web};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool};

const PORT: u16 = 45678;
const DISCORD_A: &str = "80351110224678912";
const DISCORD_B: &str = "80351110224678913";
const STEAM_A: &str = "76561197960287930";
/// The account that reads the reports, and the first one that `authorize` lets in.
const MODERATOR: &str = "11111111-2222-4333-8444-555555555555";
const FIRST_IN: &str = "700000000000000001";

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is missing: use ./test.sh"))
}

struct Server {
    app: App,
    url: String,
    http: reqwest::Client,
    owner: PgPool,
}

/// Stand-in for both providers. The Discord code is the account number, and the
/// Steam signature is good when it says so.
async fn providers() -> String {
    async fn token(headers: HeaderMap, Form(f): Form<HashMap<String, String>>) -> Result<Json<Value>, StatusCode> {
        let known = headers.get("authorization").is_some_and(|v| v.to_str().unwrap().starts_with("Basic "));
        let whole = f.get("code_verifier").is_some_and(|v| v.len() == 43) && f["redirect_uri"].ends_with("/callback");
        if !known || !whole || f["code"] == "bad" {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(Json(json!({ "access_token": f["code"], "token_type": "Bearer" })))
    }
    async fn me(headers: HeaderMap) -> Json<Value> {
        let id = headers["authorization"].to_str().unwrap().trim_start_matches("Bearer ");
        Json(json!({ "id": id, "username": "luca", "global_name": "Luca\u{202e} <b>", "avatar": "abc123" }))
    }
    async fn steam(With(()): With<()>, Form(f): Form<HashMap<String, String>>) -> String {
        let good = f["openid.mode"] == "check_authentication" && f["openid.sig"] == "good";
        format!("ns:http://specs.openid.net/auth/2.0\nis_valid:{good}\n")
    }
    /// Everybody who arrives is a new person who says yes.
    async fn authorize(
        axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
    ) -> axum::response::Redirect {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        let id = format!("7{:017}", NEXT.fetch_add(1, Ordering::Relaxed));
        axum::response::Redirect::to(&format!("{}?state={}&code={id}", q["redirect_uri"], q["state"]))
    }
    let router = Router::new()
        .route("/authorize", get(authorize))
        .route("/api/oauth2/token", post(token))
        .route("/api/oauth2/token/revoke", post(|| async {}))
        .route("/api/users/@me", get(me))
        .route("/steam", post(steam))
        .with_state(());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

impl Server {
    async fn start() -> Self {
        Self::with(Limits::default()).await
    }

    async fn with(limits: Limits) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        Self::on(listener, "https://clip.example".into(), limits).await
    }

    async fn on(listener: tokio::net::TcpListener, public_url: String, limits: Limits) -> Self {
        let base = env("TEST_DATABASE");
        let name = format!("t{}", uuid::Uuid::new_v4().simple());
        let mut admin = PgConnection::connect(&format!("postgres://postgres@{base}/postgres")).await.unwrap();
        sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {name} OWNER clip_owner")))
            .execute(&mut admin)
            .await
            .unwrap();
        let owner_url = format!("postgres://clip_owner@{base}/{name}");
        db::migrate(&owner_url).await.unwrap();

        let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy().build().unwrap();
        let providers = providers().await;
        let storage = StorageConfig {
            endpoint: env("TEST_S3").parse().unwrap(),
            bucket: "clips".into(),
            region: "auto".into(),
            key: "testkey".into(),
            secret: "testsecret".into(),
        };
        let app = Arc::new(State {
            db: db::connect(&format!("postgres://clip_app@{base}/{name}")).await.unwrap(),
            http: http.clone(),
            limiter: rate::Limiter::default(),
            presence: share::Presence::default(),
            storage: storage::Storage::new(&storage, http.clone()).unwrap(),
            views: copies::Views::default(),
            providers: auth::Providers {
                discord_authorize: format!("{providers}/authorize"),
                discord_api: format!("{providers}/api"),
                steam: format!("{providers}/steam"),
            },
            config: Config {
                listen: "127.0.0.1:0".parse().unwrap(),
                public_url,
                proxies: 1,
                discord: Some(DiscordApp { client_id: "123".into(), client_secret: "s3cret".into() }),
                storage,
                limits,
                moderators: vec![MODERATOR.parse().unwrap()],
                insecure: true,
            },
        });
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = web::router(app.clone()).into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { app, url, http, owner: PgPool::connect(&owner_url).await.unwrap() }
    }

    async fn ask(&self, method: Method, path: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut request = self.http.request(method, format!("{}{path}", self.url)).header("x-forwarded-for", ip());
        if !token.is_empty() {
            request = request.bearer_auth(token);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let answer = request.send().await.unwrap();
        let status = answer.status();
        (status, serde_json::from_str(&answer.text().await.unwrap()).unwrap_or(Value::Null))
    }

    async fn get(&self, path: &str, token: &str) -> (StatusCode, Value) {
        self.ask(Method::GET, path, token, None).await
    }

    /// Step one: returns the provider's address, its parameters and the browser cookie.
    async fn begin(&self, provider: &str, verifier: &str) -> (HashMap<String, String>, String) {
        let url = format!("{}/v1/login/{provider}?port={PORT}&challenge={}", self.url, secret::challenge(verifier));
        let answer = self.http.get(url).header("x-forwarded-for", ip()).send().await.unwrap();
        assert_eq!(answer.status(), StatusCode::SEE_OTHER);
        let cookie = answer.headers()["set-cookie"].to_str().unwrap();
        for part in ["__Host-login=", "Secure", "HttpOnly", "SameSite=Lax", "Path=/"] {
            assert!(cookie.contains(part), "{cookie}");
        }
        let cookie = cookie.split(';').next().unwrap().to_owned();
        let to = url::Url::parse(answer.headers()["location"].to_str().unwrap()).unwrap();
        (to.query_pairs().into_owned().collect(), cookie)
    }

    async fn return_from(&self, provider: &str, query: &[(&str, &str)], cookie: &str) -> Result<String, StatusCode> {
        let url = url::Url::parse_with_params(&format!("{}/v1/login/{provider}/callback", self.url), query).unwrap();
        let request = self.http.get(url).header("x-forwarded-for", ip()).header("cookie", cookie);
        let answer = request.send().await.unwrap();
        if answer.status() != StatusCode::SEE_OTHER {
            return Err(answer.status());
        }
        let to = answer.headers()["location"].to_str().unwrap().to_owned();
        Ok(to.strip_prefix(&format!("http://127.0.0.1:{PORT}/callback?code=")).unwrap().to_owned())
    }

    fn steam_answer(&self, return_to: &str, id: &str, sig: &str) -> Vec<(&'static str, String)> {
        let claimed = format!("https://steamcommunity.com/openid/id/{id}");
        vec![
            ("state", return_to.split("state=").nth(1).unwrap().into()),
            ("openid.ns", "http://specs.openid.net/auth/2.0".into()),
            ("openid.mode", "id_res".into()),
            ("openid.op_endpoint", self.app.providers.steam.clone()),
            ("openid.claimed_id", claimed.clone()),
            ("openid.identity", claimed),
            ("openid.return_to", return_to.into()),
            ("openid.response_nonce", "2026-12-25T00:00:00Zx".into()),
            ("openid.assoc_handle", "1".into()),
            ("openid.signed", "signed,op_endpoint,claimed_id,identity,return_to,response_nonce,assoc_handle".into()),
            ("openid.sig", sig.into()),
        ]
    }

    /// The one-time code for a person who signed in at the provider.
    async fn code(&self, provider: &str, id: &str, verifier: &str) -> String {
        let (to, cookie) = self.begin(provider, verifier).await;
        if provider == "discord" {
            self.return_from(provider, &[("state", &to["state"]), ("code", id)], &cookie).await.unwrap()
        } else {
            let answer = self.steam_answer(&to["openid.return_to"], id, "good");
            let answer: Vec<_> = answer.iter().map(|(k, v)| (*k, v.as_str())).collect();
            self.return_from(provider, &answer, &cookie).await.unwrap()
        }
    }

    async fn sign_in(&self, provider: &str, id: &str) -> String {
        let code = self.code(provider, id, "verifier").await;
        let body = json!({ "code": code, "verifier": "verifier", "device": "PC" });
        let (status, answer) = self.ask(Method::POST, "/v1/auth/exchange", "", Some(body)).await;
        assert_eq!(status, 200, "{answer}");
        answer["token"].as_str().unwrap().to_owned()
    }

    /// Signs in and takes a name.
    async fn person(&self, handle: &str) -> String {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let id = format!("9{:017}", NEXT.fetch_add(1, Ordering::Relaxed));
        let token = self.sign_in("discord", &id).await;
        let (status, _) = self.ask(Method::PATCH, "/v1/me", &token, Some(json!({ "handle": handle }))).await;
        assert_eq!(status, 200);
        token
    }

    async fn befriend(&self, a: (&str, &str), b: (&str, &str)) {
        let (_, one) = self.ask(Method::PUT, &format!("/v1/friends/{}", b.0), a.1, None).await;
        let (_, two) = self.ask(Method::PUT, &format!("/v1/friends/{}", a.0), b.1, None).await;
        assert_eq!((&one["relation"], &two["relation"]), (&json!("requested"), &json!("friends")));
    }

    async fn pc(&self, token: &str) -> String {
        let key = secret::random().unwrap();
        let body = json!({ "key": key, "address": "https://relay.example/" });
        let (status, answer) = self.ask(Method::PUT, "/v1/pc", token, Some(body)).await;
        assert_eq!(status, 200, "{answer}");
        key
    }

    /// A card, still without a video.
    async fn card(&self, token: &str, visibility: &str) -> (StatusCode, Value) {
        let body = json!({
            "title": "Ace", "game": "Vespera", "visibility": visibility,
            "duration_ms": 30000, "width": 1920, "height": 1080,
        });
        self.ask(Method::POST, "/v1/clips", token, Some(body)).await
    }

    async fn reserve(&self, token: &str, clip: &str, bytes: usize) -> (StatusCode, Value) {
        self.ask(Method::POST, &format!("/v1/clips/{clip}/copy"), token, Some(json!({ "bytes": bytes }))).await
    }

    async fn send(&self, url: &Value, file: &[u8]) -> StatusCode {
        let put = self.http.put(url.as_str().unwrap()).header("content-type", "video/mp4");
        put.body(file.to_vec()).send().await.unwrap().status()
    }

    async fn done(&self, token: &str, clip: &str) -> (StatusCode, Value) {
        self.ask(Method::POST, &format!("/v1/clips/{clip}/copy/done"), token, None).await
    }

    async fn upload(&self, token: &str, clip: &str, file: &[u8]) -> (StatusCode, Value) {
        let (status, up) = self.reserve(token, clip, file.len()).await;
        if status != 200 {
            return (status, up);
        }
        assert_eq!(self.send(&up["upload_url"], file).await, 200);
        self.done(token, clip).await
    }

    async fn offer(&self, token: &str, pc: &str, clip: &str) -> (StatusCode, Value) {
        let body = json!({ "pc": pc, "sha256": secret::random().unwrap(), "bytes": 5000 });
        self.ask(Method::PUT, &format!("/v1/clips/{clip}/pc"), token, Some(body)).await
    }

    async fn new_card(&self, token: &str, visibility: &str) -> String {
        let (status, card) = self.card(token, visibility).await;
        assert_eq!(status, 200, "{card}");
        card["id"].as_str().unwrap().to_owned()
    }

    /// A clip with a copy online that friends can also download from the PC.
    async fn clip(&self, token: &str, visibility: &str) -> String {
        let id = self.new_card(token, visibility).await;
        let (status, clip) = self.upload(token, &id, &video()).await;
        assert_eq!(status, 200, "{clip}");
        assert_eq!(self.offer(token, &self.pc(token).await, &id).await.0, 200);
        id
    }

    /// Asks as somebody without an account, from always the same address.
    async fn visit(&self, path: &str, from: &str) -> reqwest::Response {
        self.http.get(format!("{}{path}", self.url)).header("x-forwarded-for", from).send().await.unwrap()
    }

    /// The account whose id was in the settings before it existed.
    async fn moderator(&self) -> String {
        let user = "INSERT INTO users (id, handle, display_name) VALUES ($1::uuid, 'gestore', 'Gestore')";
        sqlx::query(user).bind(MODERATOR).execute(&self.owner).await.unwrap();
        let login = "INSERT INTO identities (provider, provider_id, user_id) VALUES ('discord', $2, $1::uuid)";
        sqlx::query(login).bind(MODERATOR).bind(FIRST_IN).execute(&self.owner).await.unwrap();
        self.sign_in("discord", FIRST_IN).await
    }

    async fn report(&self, token: &str, body: Value) -> StatusCode {
        self.ask(Method::POST, "/v1/reports", token, Some(body)).await.0
    }

    async fn judge(&self, token: &str, kind: &str, target: &str, remove: bool) -> StatusCode {
        let body = json!({ "kind": kind, "target": target, "remove": remove });
        self.ask(Method::POST, "/v1/moderation/reports", token, Some(body)).await.0
    }

    async fn sql(&self, sql: &'static str) {
        sqlx::query(sql).execute(&self.owner).await.unwrap();
    }

    async fn ticket(&self, token: &str, clip: &str, key: &str) -> (StatusCode, Value) {
        self.ask(Method::POST, &format!("/v1/clips/{clip}/ticket"), token, Some(json!({ "key": key }))).await
    }

    async fn redeem(&self, token: &str, ticket: &Value, key: &str) -> StatusCode {
        self.ask(Method::POST, "/v1/tickets/redeem", token, Some(json!({ "ticket": ticket, "key": key }))).await.0
    }
}

fn video() -> Vec<u8> {
    std::fs::read(env("TEST_VIDEO")).unwrap()
}

/// A new visitor each time, so that only the test about limits meets them.
fn ip() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    std::net::Ipv4Addr::from(0x0b00_0000 + NEXT.fetch_add(1, Ordering::Relaxed)).to_string()
}

#[tokio::test]
async fn discord_sign_in_and_its_attacks() {
    let s = Server::start().await;
    let (to, cookie) = s.begin("discord", "verifier").await;
    assert_eq!((to["scope"].as_str(), to["code_challenge_method"].as_str()), ("identify", "S256"));
    assert_eq!(to["redirect_uri"], "https://clip.example/v1/login/discord/callback");
    let good = [("state", to["state"].as_str()), ("code", DISCORD_A)];

    // Another browser, no browser, an invented state: all refused, and the real one still works.
    assert!(s.return_from("discord", &good, "__Host-login=other").await.is_err());
    assert!(s.return_from("discord", &good, "").await.is_err());
    assert!(s.return_from("discord", &[("state", "x"), ("code", DISCORD_A)], &cookie).await.is_err());
    assert!(s.return_from("steam", &good, &cookie).await.is_err());
    let code = s.return_from("discord", &good, &cookie).await.unwrap();
    assert!(s.return_from("discord", &good, &cookie).await.is_err(), "the same answer twice");

    // A stolen code without the secret is refused, and burnt.
    for verifier in ["stolen", "verifier"] {
        let body = json!({ "code": code, "verifier": verifier });
        assert_eq!(s.ask(Method::POST, "/v1/auth/exchange", "", Some(body)).await.0, 401);
    }

    // A code works once, even when used many times at the same instant.
    let code = s.code("discord", DISCORD_A, "verifier").await;
    let body = json!({ "code": code, "verifier": "verifier" });
    let (a, b, c) = tokio::join!(
        s.ask(Method::POST, "/v1/auth/exchange", "", Some(body.clone())),
        s.ask(Method::POST, "/v1/auth/exchange", "", Some(body.clone())),
        s.ask(Method::POST, "/v1/auth/exchange", "", Some(body)),
    );
    assert_eq!([&a, &b, &c].iter().filter(|r| r.0 == 200).count(), 1);
    let token = [a, b, c].into_iter().find(|r| r.0 == 200).unwrap().1["token"].as_str().unwrap().to_owned();

    let (_, me) = s.get("/v1/me", &token).await;
    assert_eq!(me["display_name"], "Luca <b>", "the reversing character is gone");
    assert_eq!(me["logins"], json!(["discord"]));

    // Same person, same account. Provider failure: no account.
    let again = s.sign_in("discord", DISCORD_A).await;
    assert_eq!(s.get("/v1/me", &again).await.1["id"], me["id"]);
    let (to, cookie) = s.begin("discord", "verifier").await;
    let refused = s.return_from("discord", &[("state", &to["state"]), ("code", "bad")], &cookie).await;
    assert_eq!(refused.unwrap_err(), 502);

    // Reading the database gives no usable token.
    let dump: Vec<String> = sqlx::query_scalar("SELECT s::text FROM sessions s").fetch_all(&s.owner).await.unwrap();
    assert!(dump.iter().all(|row| !row.contains(&token)));
}

#[tokio::test]
async fn first_sign_in_from_two_places_makes_one_account() {
    let s = Server::start().await;
    let mut codes = Vec::new();
    for _ in 0..4 {
        codes.push(s.code("discord", DISCORD_A, "v").await);
    }
    let ask =
        |i: usize| s.ask(Method::POST, "/v1/auth/exchange", "", Some(json!({ "code": codes[i], "verifier": "v" })));
    let (a, b, c, d) = tokio::join!(ask(0), ask(1), ask(2), ask(3));
    assert!([a, b, c, d].iter().all(|r| r.0 == 200));
    let users: i64 = sqlx::query_scalar("SELECT count(*) FROM users").fetch_one(&s.owner).await.unwrap();
    assert_eq!(users, 1);
}

#[tokio::test]
async fn steam_sign_in_and_its_attacks() {
    let s = Server::start().await;
    let token = s.sign_in("steam", STEAM_A).await;
    assert_eq!(s.get("/v1/me", &token).await.1["logins"], json!(["steam"]));

    let attempt = async |change: &dyn Fn(&mut Vec<(&'static str, String)>), sig: &str| {
        let (to, cookie) = s.begin("steam", "v").await;
        let mut answer = s.steam_answer(&to["openid.return_to"], STEAM_A, sig);
        change(&mut answer);
        let answer: Vec<_> = answer.iter().map(|(k, v)| (*k, v.as_str())).collect();
        s.return_from("steam", &answer, &cookie).await
    };
    assert!(attempt(&|_| {}, "good").await.is_ok());
    assert!(attempt(&|_| {}, "forged").await.is_err(), "Steam does not recognise the signature");
    assert!(attempt(&|a| a.push(("openid.claimed_id", "x".into())), "good").await.is_err(), "repeated field");
    assert!(attempt(&|a| a[3].1 = "https://evil.example/login".into(), "good").await.is_err());
    assert!(attempt(&|a| a[6].1 = "https://evil.example/?state=x".into(), "good").await.is_err());
}

#[tokio::test]
async fn linking_cannot_steal_an_account() {
    let s = Server::start().await;
    let a = s.sign_in("discord", DISCORD_A).await;
    let b = s.sign_in("discord", DISCORD_B).await;

    let last = s.ask(Method::DELETE, "/v1/auth/link/discord", &a, None).await;
    assert_eq!((last.0, last.1["error"].as_str()), (StatusCode::CONFLICT, Some("last_login")));

    let link = async |token: &str| {
        let code = s.code("steam", STEAM_A, "v").await;
        s.ask(Method::POST, "/v1/auth/link", token, Some(json!({ "code": code, "verifier": "v" }))).await
    };
    assert_eq!(link(&a).await.0, 200);
    assert_eq!(link(&b).await.1["error"], "already_linked");
    let steam = s.sign_in("steam", STEAM_A).await;
    assert_eq!(s.get("/v1/me", &steam).await.1["id"], s.get("/v1/me", &a).await.1["id"]);

    // An old session, perhaps stolen, cannot change sign-ins or close the account.
    sqlx::query("UPDATE sessions SET created_at = now() - interval '11 minutes'").execute(&s.owner).await.unwrap();
    assert_eq!(link(&a).await.1["error"], "login_again");
    assert_eq!(s.ask(Method::DELETE, "/v1/auth/link/steam", &a, None).await.1["error"], "login_again");
    assert_eq!(s.ask(Method::DELETE, "/v1/me", &a, None).await.1["error"], "login_again");

    // Two removals together must leave one way in.
    let a = s.sign_in("discord", DISCORD_A).await;
    let (x, y) = tokio::join!(
        s.ask(Method::DELETE, "/v1/auth/link/steam", &a, None),
        s.ask(Method::DELETE, "/v1/auth/link/discord", &a, None)
    );
    assert_eq!([x.0, y.0].iter().filter(|c| **c == 200).count(), 1);
}

#[tokio::test]
async fn sessions_end_when_they_should() {
    let s = Server::start().await;
    let (a, b) = (s.sign_in("discord", DISCORD_A).await, s.sign_in("discord", DISCORD_A).await);
    let stranger = s.sign_in("discord", DISCORD_B).await;
    let list = s.get("/v1/sessions", &a).await.1;
    assert_eq!(list.as_array().unwrap().len(), 2);
    let other = list.as_array().unwrap().iter().find(|d| d["current"] == false).unwrap()["id"].as_str().unwrap();
    assert_eq!(s.ask(Method::DELETE, &format!("/v1/sessions/{other}"), &stranger, None).await.0, 404);
    assert_eq!(s.ask(Method::DELETE, "/v1/sessions", &a, None).await.0, 200);
    assert_eq!(s.get("/v1/me", &b).await.0, 401);
    assert_eq!(s.ask(Method::POST, "/v1/logout", &a, None).await.0, 200);
    assert_eq!(s.get("/v1/me", &a).await.0, 401);
    sqlx::query("UPDATE sessions SET expires_at = now()").execute(&s.owner).await.unwrap();
    assert_eq!(s.get("/v1/me", &stranger).await.0, 401);
    for token in ["", "x", "' OR 1=1 --"] {
        assert_eq!(s.get("/v1/me", token).await.0, 401);
    }
}

#[tokio::test]
async fn everybody_sees_only_what_they_may() {
    let s = Server::start().await;
    let owner = s.person("owner").await;
    let friend = s.person("friend").await;
    let asked = s.person("asked").await;
    let stranger = s.person("stranger").await;
    let blocked = s.person("blocked").await;
    s.befriend(("owner", &owner), ("friend", &friend)).await;
    s.befriend(("owner", &owner), ("blocked", &blocked)).await;
    s.ask(Method::PUT, "/v1/friends/owner", &asked, None).await;
    assert_eq!(s.ask(Method::PUT, "/v1/blocks/blocked", &owner, None).await.0, 200);

    let nobody = String::new();
    let people = [
        ("owner", &owner),
        ("friend", &friend),
        ("asked", &asked),
        ("stranger", &stranger),
        ("blocked", &blocked),
        ("", &nobody),
    ];
    let all = [
        ("private", vec!["owner"]),
        ("friends", vec!["owner", "friend"]),
        ("link", vec!["owner", "friend", "asked", "stranger"]),
    ];
    for (visibility, may) in all {
        let id = s.clip(&owner, visibility).await;
        let picture = s.http.put(format!("{}/v1/clips/{id}/thumbnail", s.url)).bearer_auth(&owner);
        let jpeg = std::fs::read(env("TEST_PICTURE")).unwrap();
        assert_eq!(picture.body(jpeg).send().await.unwrap().status(), 200);
        for (name, token) in people {
            let what = format!("{visibility} for {name:?}");
            let expected = match name {
                "" => 401,
                name if may.contains(&name) => 200,
                _ => 404,
            };
            let path = format!("/v1/clips/{id}");
            for part in ["", "/thumbnail", "/comments", "/watch"] {
                assert_eq!(s.get(&format!("{path}{part}"), token).await.0, expected, "{what} {part}");
            }
            let key = secret::random().unwrap();
            assert_eq!(s.ticket(token, &id, &key).await.0, expected, "{what} ticket");
            assert_eq!(s.ask(Method::PUT, &format!("{path}/like"), token, None).await.0, expected, "{what}");
            let comment = Some(json!({ "body": "ciao" }));
            assert_eq!(s.ask(Method::POST, &format!("{path}/comments"), token, comment).await.0, expected, "{what}");
            let report = Some(json!({ "clip": id, "reason": "spam" }));
            assert_eq!(s.ask(Method::POST, "/v1/reports", token, report).await.0, expected, "{what}");
            for list in ["/v1/users/owner/clips", "/v1/feed"] {
                let listed = s.get(list, token).await.1["items"].to_string().contains(&id);
                // A link is for whoever has it: strangers do not find the clip in a list.
                let finds = may.contains(&name) && ["owner", "friend"].contains(&name);
                assert_eq!(listed, finds, "{what} in {list}");
            }
            if name != "owner" && !name.is_empty() {
                // Nobody touches somebody else's clip.
                assert_eq!(s.ask(Method::DELETE, &path, token, None).await.0, 404);
                assert_eq!(s.reserve(token, &id, 5000).await.0, 404);
                assert_eq!(s.done(token, &id).await.0, 404);
                assert_eq!(s.offer(token, &s.pc(token).await, &id).await.0, 404);
                assert_eq!(s.ask(Method::DELETE, &format!("{path}/pc"), token, None).await.0, 404);
                assert_eq!(s.ask(Method::PATCH, &path, token, Some(json!({ "title": "x" }))).await.0, 404);
                assert_eq!(s.ask(Method::PUT, &format!("{path}/thumbnail"), token, None).await.0, 404);
            }
        }
    }
    for (visibility, status) in [("private", 404), ("friends", 404), ("link", 200)] {
        let id = s.clip(&owner, visibility).await;
        assert_eq!(s.visit(&format!("/c/{id}"), "1.1.1.1").await.status(), status, "{visibility}");
        assert_eq!(s.visit(&format!("/c/{id}/video"), "1.1.1.1").await.status(), if status == 200 { 307 } else { 404 });
        assert_eq!(s.visit(&format!("/c/{id}/thumbnail"), "1.1.1.1").await.status(), 404, "no picture, or not for you");
    }
    // Before it has a video a card is only its owner's, and in no list.
    let id = s.new_card(&owner, "link").await;
    assert_eq!(s.get(&format!("/v1/clips/{id}"), &friend).await.0, 404);
    assert_eq!(s.visit(&format!("/c/{id}"), "1.1.1.1").await.status(), 404);
    assert!(!s.get("/v1/feed", &owner).await.1.to_string().contains(&id));

    assert_eq!(s.get("/v1/users/owner", &blocked).await.0, 404);
    assert_eq!(s.ask(Method::PUT, "/v1/friends/owner", &blocked, None).await.0, 404);
    assert_eq!(s.get("/v1/users/owner", &friend).await.1["relation"], "friends");
}

#[tokio::test]
async fn friendship_needs_both() {
    let s = Server::start().await;
    let (a, b) = (s.person("anna").await, s.person("bruno").await);
    for _ in 0..2 {
        let (_, answer) = s.ask(Method::PUT, "/v1/friends/bruno", &a, None).await;
        assert_eq!(answer["relation"], "requested", "asking twice does not accept for the other");
    }
    assert_eq!(s.get("/v1/friends", &b).await.1[0]["relation"], "incoming");
    s.ask(Method::DELETE, "/v1/friends/anna", &b, None).await;
    assert_eq!(s.get("/v1/friends", &a).await.1, json!([]));
    assert_eq!(s.ask(Method::PUT, "/v1/friends/anna", &a, None).await.1["error"], "yourself");
    assert_eq!(s.ask(Method::PATCH, "/v1/me", &b, Some(json!({ "handle": "anna" }))).await.1["error"], "handle_taken");
}

#[tokio::test]
async fn a_ticket_works_only_for_its_pc_its_owner_and_its_friend() {
    let s = Server::start().await;
    let (owner, friend, other) = (s.person("owner").await, s.person("friend").await, s.person("other").await);
    s.befriend(("owner", &owner), ("friend", &friend)).await;
    let pc = s.pc(&owner).await;
    let id = s.new_card(&owner, "friends").await;
    assert_eq!(s.offer(&owner, &pc, &id).await.0, 200);
    let key = secret::random().unwrap();
    let (status, t) = s.ticket(&friend, &id, &key).await;
    assert_eq!((status, &t["key"], &t["address"]), (StatusCode::OK, &json!(pc), &json!("https://relay.example/")));
    let ticket = t["ticket"].clone();

    assert_eq!(s.redeem(&owner, &ticket, &key).await, 200);
    assert_eq!(s.redeem(&owner, &ticket, &key).await, 200, "a broken download can go on");
    assert_eq!(s.redeem(&owner, &ticket, &secret::random().unwrap()).await, 404, "another PC with a stolen ticket");
    assert_eq!(s.redeem(&other, &ticket, &key).await, 404, "not the owner");
    assert_eq!(s.redeem(&owner, &json!("x"), &key).await, 404);

    // Ending the friendship, or making the clip private, ends tickets already given.
    s.ask(Method::DELETE, "/v1/friends/friend", &owner, None).await;
    assert_eq!(s.redeem(&owner, &ticket, &key).await, 404);
    s.befriend(("owner", &owner), ("friend", &friend)).await;
    assert_eq!(s.redeem(&owner, &ticket, &key).await, 200);
    let path = format!("/v1/clips/{id}");
    s.ask(Method::PATCH, &path, &owner, Some(json!({ "visibility": "private" }))).await;
    assert_eq!(s.redeem(&owner, &ticket, &key).await, 404);
    s.ask(Method::PATCH, &path, &owner, Some(json!({ "visibility": "friends" }))).await;
    sqlx::query("UPDATE tickets SET expires_at = now()").execute(&s.owner).await.unwrap();
    assert_eq!(s.redeem(&owner, &ticket, &key).await, 404);

    // Off means off, at once, and the card stays.
    assert_eq!(s.get(&path, &friend).await.1["on_pc"], true);
    assert_eq!(s.ask(Method::DELETE, "/v1/pc", &owner, None).await.0, 200);
    assert_eq!(s.get(&path, &friend).await.1["on_pc"], false);
    assert_eq!(s.ticket(&friend, &id, &key).await.1["error"], "pc_is_off");

    // Nobody can pretend to be somebody else's PC.
    let body = json!({ "key": pc, "address": "https://evil.example/" });
    assert_eq!(s.ask(Method::PUT, "/v1/pc", &other, Some(body.clone())).await.1["error"], "other_account");
    let card = s.new_card(&other, "friends").await;
    assert_eq!(s.offer(&other, &pc, &card).await.1["error"], "unknown_pc");
    let pass = s.ask(Method::PUT, "/v1/pc", &owner, Some(body)).await.1["pass"].clone();
    let alive =
        async |pass: Value| s.ask(Method::POST, "/v1/pc/alive", "", Some(json!({ "key": pc, "pass": pass }))).await.0;
    assert_eq!(alive(pass).await, 200);
    assert_eq!(alive(json!("guess")).await, 404);
}

#[tokio::test]
async fn a_closed_account_leaves_nothing() {
    let s = Server::start().await;
    let (me, friend) = (s.person("anna").await, s.person("bruno").await);
    s.befriend(("anna", &me), ("bruno", &friend)).await;
    let id = s.clip(&me, "friends").await;
    s.ticket(&friend, &id, &secret::random().unwrap()).await;
    s.ask(Method::PUT, &format!("/v1/clips/{id}/like"), &friend, None).await;
    let keys: Vec<String> = sqlx::query_scalar("SELECT unnest(ARRAY[object_key, upload_key]) FROM copies")
        .fetch_all(&s.owner)
        .await
        .unwrap();
    assert_eq!(keys.len(), 2);
    assert_eq!(s.ask(Method::DELETE, "/v1/me", &me, None).await.0, 200);
    assert_eq!(s.ask(Method::DELETE, "/v1/me", &friend, None).await.0, 200);
    assert_eq!(s.get("/v1/me", &me).await.0, 401);
    s.sql("UPDATE deleted_files SET not_before = now()").await;
    jobs::clean(&s.app).await.unwrap();
    for key in keys {
        assert_eq!(s.app.storage.size(&key).await.unwrap(), None, "{key}");
    }
    let mine: i64 =
        sqlx::query_scalar("SELECT count(*) FROM daily WHERE who <> 'all'").fetch_one(&s.owner).await.unwrap();
    assert_eq!(mine, 0);
    let everything = [
        "users",
        "identities",
        "sessions",
        "friendships",
        "pcs",
        "clips",
        "copies",
        "deleted_files",
        "tickets",
        "likes",
    ];
    for table in everything {
        let sql = AssertSqlSafe(format!("SELECT count(*) FROM {table}"));
        assert_eq!(sqlx::query_scalar::<_, i64>(sql).fetch_one(&s.owner).await.unwrap(), 0, "{table}");
    }
}

#[tokio::test]
async fn limits_hold_under_parallel_requests() {
    let s = Server::with(Limits { user_clips: 2, total_clips: 3, ..Limits::default() }).await;
    let (a, b) = (s.person("anna").await, s.person("bruno").await);
    let r = || s.card(&a, "private");
    let answers: [_; 5] = tokio::join!(r(), r(), r(), r(), r()).into();
    assert_eq!(answers.iter().filter(|x| x.0 == 200).count(), 2);
    let id = s.new_card(&b, "private").await;
    assert_eq!(s.card(&b, "private").await.1["error"], "server_is_full");
    let pc = s.pc(&b).await;
    for bytes in [json!(-1), json!(0), json!(1e30)] {
        let body = Some(json!({ "pc": pc, "sha256": pc, "bytes": bytes }));
        assert_eq!(s.ask(Method::PUT, &format!("/v1/clips/{id}/pc"), &b, body).await.0, 400);
        assert_eq!(
            s.ask(Method::POST, &format!("/v1/clips/{id}/copy"), &b, Some(json!({ "bytes": bytes }))).await.0,
            400
        );
    }
    let mut stopped = 0;
    for _ in 0..12 {
        let body = json!({ "key": secret::random().unwrap(), "address": "https://relay.example/" });
        stopped += i32::from(s.ask(Method::PUT, "/v1/pc", &b, Some(body)).await.1["error"] == "too_many_pcs");
    }
    assert_eq!(stopped, 3);
}

#[tokio::test]
async fn uploads_are_checked() {
    let s = Server::start().await;
    let me = s.person("anna").await;
    let file = video();
    let id = s.new_card(&me, "link").await;
    let (status, clip) = s.upload(&me, &id, &file).await;
    assert_eq!(status, 200, "{clip}");
    let left = clip["expires_at"].as_i64().unwrap() - clip["created_at"].as_i64().unwrap();
    assert!((7 * 86400 - 5..=7 * 86400 + 5).contains(&left), "{left}");
    assert_eq!(clip["share_url"], format!("https://clip.example/c/{id}"));
    let watch = format!("/v1/clips/{id}/watch");
    let link = s.get(&watch, &me).await.1["url"].as_str().unwrap().to_owned();
    let answer = s.http.get(&link).send().await.unwrap();
    assert_eq!(answer.headers()["content-type"], "video/mp4");
    assert_eq!(answer.bytes().await.unwrap(), file);
    let bare = link.split('?').next().unwrap();
    assert!(s.http.get(bare).send().await.unwrap().status().is_client_error(), "no file without a signature");

    // Not a clip, whatever it is called. The good copy from before stays.
    let mut page = b"<html><script>alert(1)</script>".to_vec();
    page.resize(4096, b' ');
    let mut hidden = file.clone();
    hidden[4..8].copy_from_slice(b"html");
    for bad in [page, hidden, file[..file.len() - 100].to_vec()] {
        assert_eq!(s.upload(&me, &id, &bad).await.1["error"], "not_a_clip");
    }
    assert_eq!(s.get(&watch, &me).await.1["url"], link);

    // More bytes than declared are refused by the storage itself.
    let (_, up) = s.reserve(&me, &id, file.len()).await;
    let longer = [&file[..], &[0]].concat();
    assert!(s.send(&up["upload_url"], &longer).await.is_client_error());
    assert_eq!(s.done(&me, &id).await.1["error"], "not_uploaded");
    assert_eq!(s.send(&up["upload_url"], &file).await, 200);
    let (a, b) = tokio::join!(s.done(&me, &id), s.done(&me, &id));
    assert!(a.0 == 200 || b.0 == 200);

    // The upload link still works for some minutes: it must not change the published clip.
    let mut other = file.clone();
    *other.last_mut().unwrap() ^= 0xff;
    assert_eq!(s.send(&up["upload_url"], &other).await, 200);
    let link = s.get(&watch, &me).await.1["url"].as_str().unwrap().to_owned();
    assert_eq!(s.http.get(link).send().await.unwrap().bytes().await.unwrap(), file);
    let copies: i64 = sqlx::query_scalar("SELECT count(*) FROM copies").fetch_one(&s.owner).await.unwrap();
    assert_eq!(copies, 1, "a new copy takes the place of the old one");

    let s = Server::with(Limits { copy_ms: 500, copy_bytes: file.len() as i64, ..Limits::default() }).await;
    let me = s.person("anna").await;
    let id = s.new_card(&me, "friends").await;
    assert_eq!(s.upload(&me, &id, &file).await.1["error"], "too_long");
    assert_eq!(s.reserve(&me, &id, file.len() + 1).await.1["error"], "copy_too_large");
}

#[tokio::test]
async fn an_expired_clip_keeps_its_card() {
    let s = Server::start().await;
    let (me, friend) = (s.person("anna").await, s.person("bruno").await);
    s.befriend(("anna", &me), ("bruno", &friend)).await;
    let id = s.new_card(&me, "link").await;
    assert_eq!(s.upload(&me, &id, &video()).await.0, 200);
    s.ask(Method::PUT, &format!("/v1/clips/{id}/like"), &friend, None).await;
    s.sql("UPDATE copies SET expires_at = now() - interval '1 second'").await;
    for cleaned in [false, true] {
        let (_, clip) = s.get(&format!("/v1/clips/{id}"), &friend).await;
        assert!(clip["expires_at"].is_null() && clip["likes"] == 1, "{clip}");
        assert_eq!(s.get(&format!("/v1/clips/{id}/watch"), &friend).await.1["error"], "expired", "{cleaned}");
        let page = s.visit(&format!("/c/{id}"), "1.1.1.1").await;
        assert_eq!(page.status(), 410);
        assert!(page.text().await.unwrap().contains("scaduta"));
        jobs::clean(&s.app).await.unwrap();
    }
    let object: Vec<String> =
        sqlx::query_scalar("SELECT key FROM deleted_files WHERE key LIKE 'clips/%'").fetch_all(&s.owner).await.unwrap();
    assert!(object.is_empty(), "the file went at once");
    let (status, clip) = s.upload(&me, &id, &video()).await;
    assert!(status == 200 && clip["likes"] == 1 && clip["expires_at"].is_i64(), "{clip}");
    assert_eq!(s.get(&format!("/v1/clips/{id}/watch"), &friend).await.0, 200);
}

#[tokio::test]
async fn the_free_storage_never_overflows() {
    let file = video();
    let size = file.len() as i64;
    // Room for four copies, two for each person.
    let limits = Limits { user_bytes: 2 * size, total_bytes: 4 * size, ..Limits::default() };
    let s = Server::with(limits).await;
    let (a, b) = (s.person("anna").await, s.person("bruno").await);
    let mut cards = Vec::new();
    for token in [&a, &a, &a, &b, &b] {
        cards.push(s.new_card(token, "link").await);
    }
    let free = "UPDATE deleted_files SET not_before = now()";
    let up = async |token: &str, card: &str| s.upload(token, card, &file).await.1["error"].clone();
    for card in &cards[..2] {
        assert_eq!(up(&a, card).await, Value::Null);
        // The upload itself still counts for twenty minutes.
        s.sql(free).await;
        jobs::clean(&s.app).await.unwrap();
    }
    assert_eq!(up(&a, &cards[2]).await, "your_space_is_full");
    assert_eq!(up(&b, &cards[3]).await, Value::Null);
    s.sql(free).await;
    jobs::clean(&s.app).await.unwrap();

    // Three copies of today and room for one: nobody loses theirs.
    assert_eq!(up(&b, &cards[4]).await, "server_is_full");
    // From tomorrow the oldest one goes, and only that one.
    s.sql("UPDATE copies SET created_at = created_at - interval '2 days'").await;
    assert_eq!(up(&b, &cards[4]).await, Value::Null);
    let watch = async |card: &str| s.get(&format!("/v1/clips/{card}/watch"), &b).await.0;
    assert_eq!(watch(&cards[0]).await, 409);
    for card in [&cards[1], &cards[3], &cards[4]] {
        assert_eq!(watch(card).await, 200);
    }
}

#[tokio::test]
async fn the_daily_allowances_hold() {
    let limits =
        Limits { user_uploads: 2, total_uploads: 3, user_views: 2, link_views: 1, total_views: 4, ..Limits::default() };
    let s = Server::with(limits).await;
    let (a, b) = (s.person("anna").await, s.person("bruno").await);
    let mut cards = Vec::new();
    for _ in 0..3 {
        cards.push(s.new_card(&a, "link").await);
    }
    let file = video();
    let up = async |token: &str, card: &str| s.upload(token, card, &file).await.1["error"].clone();
    assert_eq!(up(&a, &cards[0]).await, Value::Null);
    assert_eq!(up(&a, &cards[1]).await, Value::Null);
    assert_eq!(up(&a, &cards[2]).await, "too_many_uploads_today");
    let (c, d) = (s.new_card(&b, "link").await, s.new_card(&b, "link").await);
    assert_eq!(up(&b, &c).await, Value::Null);
    assert_eq!(up(&b, &d).await, "server_uploads_finished_today");

    let watch =
        async |token: &str, card: &str| s.get(&format!("/v1/clips/{card}/watch"), token).await.1["error"].clone();
    for _ in 0..5 {
        assert_eq!(watch(&a, &cards[0]).await, Value::Null, "again is not one more");
    }
    assert_eq!(watch(&a, &cards[1]).await, Value::Null);
    assert_eq!(watch(&a, &c).await, "too_many_views_today");
    let visit = async |from: &str| s.visit(&format!("/c/{c}/video"), from).await.status();
    assert_eq!(visit("1.1.1.1").await, 307);
    assert_eq!(visit("1.1.1.1").await, 307);
    assert_eq!(visit("2.2.2.2").await, 507);
    assert_eq!(watch(&b, &cards[0]).await, Value::Null);
    assert_eq!(watch(&b, &cards[1]).await, "server_views_finished_today");
    s.sql("UPDATE daily SET day = day - 1").await;
    assert_eq!(watch(&b, &cards[1]).await, Value::Null, "tomorrow");
}

#[tokio::test]
async fn pages_and_input_resist_injection() {
    let s = Server::start().await;
    let me = s.person("anna").await;
    let id = s.clip(&me, "link").await;
    let evil = "\"><script>alert(1)</script>'; DROP TABLE users; --";
    let path = format!("/v1/clips/{id}");
    assert_eq!(s.ask(Method::PATCH, &path, &me, Some(json!({ "title": evil, "game": evil }))).await.0, 200);
    assert_eq!(s.get(&path, &me).await.1["title"], evil, "kept as plain text");
    for page in [format!("/c/{id}"), format!("/c/{id}/report"), "/v1/login/discord/callback".into()] {
        let answer = s.visit(&page, "1.1.1.1").await;
        let policy = answer.headers()["content-security-policy"].to_str().unwrap().to_owned();
        assert!(policy.contains("default-src 'none'") && !policy.contains("script-src"));
        let text = answer.text().await.unwrap();
        assert!(!text.contains("<script"), "{text}");
    }
    let answer = s.http.get(format!("{}/v1/login/discord/callback", s.url)).send().await.unwrap();
    assert_eq!(answer.headers()["x-content-type-options"], "nosniff");
    assert!(answer.headers().contains_key("strict-transport-security"));

    for path in ["/v1/users/'%20OR%201=1--", "/v1/clips/1", "/c/1", "/v1/clips/..%2f..%2fetc", "/v1/admin", "/.env"] {
        assert_eq!(s.get(path, &me).await.0, 404, "{path}");
    }
    for query in ["after=x", "after=9999999999999999999_x", "limit=9"] {
        assert_eq!(s.get(&format!("/v1/feed?{query}"), &me).await.0, 400, "{query}");
    }
    // Fields that must not be settable, and too much data.
    for body in [json!({ "banned_at": null }), json!({ "id": 1 }), json!({ "bio": "x".repeat(20_000) })] {
        assert_eq!(s.ask(Method::PATCH, "/v1/me", &me, Some(body)).await.0, 400);
    }
    let steal = format!("{}/v1/me", s.url);
    let answer = s.http.get(steal).bearer_auth(&me).header("origin", "https://evil.example").send().await.unwrap();
    assert!(!answer.headers().contains_key("access-control-allow-origin"), "other sites cannot read answers");
}

#[tokio::test]
async fn thumbnails_are_redrawn() {
    let s = Server::start().await;
    let me = s.person("anna").await;
    let id = s.clip(&me, "friends").await;
    let send = async |bytes: Vec<u8>| {
        let put = s.http.put(format!("{}/v1/clips/{id}/thumbnail", s.url)).bearer_auth(&me).body(bytes);
        put.send().await.unwrap().status()
    };
    let mut picture = std::fs::read(env("TEST_PICTURE")).unwrap();
    picture.extend(b"<?php secret position 45.46");
    assert_eq!(send(picture).await, 200);
    let saved = s.http.get(format!("{}/v1/clips/{id}/thumbnail", s.url)).bearer_auth(&me).send().await.unwrap();
    assert_eq!(saved.headers()["content-type"], "image/jpeg");
    let saved = saved.bytes().await.unwrap();
    assert!(saved.starts_with(&[0xff, 0xd8]) && !saved.windows(5).any(|w| w == b"<?php"));
    assert_eq!(send(b"GIF89a".to_vec()).await, 400);
    assert!(send(vec![0; 2 << 20]).await.is_client_error());
}

#[tokio::test]
async fn moderation() {
    let s = Server::start().await;
    let (bad, good) = (s.person("cattivo").await, s.person("buona").await);
    s.befriend(("cattivo", &bad), ("buona", &good)).await;
    let id = s.clip(&bad, "friends").await;
    let report = Some(json!({ "clip": id, "reason": "illegal", "note": "guarda\u{1b}[2J" }));
    assert_eq!(s.ask(Method::POST, "/v1/reports", &good, report.clone()).await.0, 400, "terminal codes");
    let report = Some(json!({ "clip": id, "reason": "illegal", "note": "guarda" }));
    assert_eq!(s.ask(Method::POST, "/v1/reports", &good, report).await.0, 200);
    assert!(admin::run(&s.app.db, &["reports"]).await.unwrap().contains(&id));
    assert!(admin::run(&s.app.db, &["show", "clip", &id]).await.unwrap().contains("cattivo"));

    admin::run(&s.app.db, &["ban", "cattivo"]).await.unwrap();
    assert_eq!(s.get("/v1/me", &bad).await.0, 401);
    assert_eq!(s.get(&format!("/v1/clips/{id}"), &good).await.0, 404);
    assert_eq!(s.get("/v1/users/cattivo", &good).await.0, 404);
    let banned: String = sqlx::query_scalar(
        "SELECT provider_id FROM identities i JOIN users u ON u.id = i.user_id WHERE u.handle = 'cattivo'",
    )
    .fetch_one(&s.owner)
    .await
    .unwrap();
    let code = s.code("discord", &banned, "v").await;
    let body = Some(json!({ "code": code, "verifier": "v" }));
    assert_eq!(s.ask(Method::POST, "/v1/auth/exchange", "", body).await.1["error"], "banned");
    admin::run(&s.app.db, &["remove-clip", &id]).await.unwrap();
    assert!(admin::run(&s.app.db, &["remove-clip", &id]).await.is_err());

    let (_, all) = s.get("/v1/me/export", &good).await;
    assert_eq!(all["account"][0]["handle"], "buona");
    assert_eq!(all["reports"].as_array().unwrap().len(), 1);
    assert!(!all.to_string().contains("token_hash"));
}

#[tokio::test]
async fn reports_are_read_and_decided_in_the_app() {
    let s = Server::start().await;
    let (boss, anna, bruno) = (s.moderator().await, s.person("anna").await, s.person("bruno").await);
    s.befriend(("anna", &anna), ("bruno", &bruno)).await;
    let (clip, other) = (s.clip(&anna, "friends").await, s.clip(&anna, "friends").await);
    let picture = s.http.put(format!("{}/v1/clips/{clip}/thumbnail", s.url)).bearer_auth(&anna);
    assert_eq!(picture.body(std::fs::read(env("TEST_PICTURE")).unwrap()).send().await.unwrap().status(), 200);
    let say = Some(json!({ "body": "parolacce" }));
    let (_, said) = s.ask(Method::POST, &format!("/v1/clips/{other}/comments"), &anna, say).await;
    let comment = said["id"].as_str().unwrap();

    // Nothing to see before somebody reports it, not even for who runs the service.
    for part in ["thumbnail", "watch"] {
        assert_eq!(s.get(&format!("/v1/moderation/clips/{clip}/{part}"), &boss).await.0, 404);
    }
    assert_eq!(s.judge(&boss, "clip", &clip, true).await, 404);
    assert_eq!(s.report(&bruno, json!({ "comment": comment, "reason": "harassment", "note": "offende" })).await, 200);
    assert_eq!(s.report(&bruno, json!({ "clip": clip, "reason": "minor_safety" })).await, 200);
    assert_eq!(s.report(&bruno, json!({ "clip": clip, "reason": "spam" })).await, 200, "twice is once");

    // For everybody else these addresses do not exist.
    for (who, status) in [(&anna, 404), (&bruno, 404), (&String::new(), 401)] {
        assert_eq!(s.get("/v1/moderation/reports", who).await.0, status);
        assert_eq!(s.get(&format!("/v1/moderation/clips/{clip}/watch"), who).await.0, status);
        assert_eq!(s.get(&format!("/v1/moderation/clips/{clip}/thumbnail"), who).await.0, status);
        assert_eq!(s.judge(who, "clip", &clip, true).await, status);
    }
    let (_, me) = s.get("/v1/me", &bruno).await;
    assert_eq!((&me["moderator"], &me["open_reports"]), (&json!(false), &json!(0)));
    let (_, me) = s.get("/v1/me", &boss).await;
    assert_eq!((&me["moderator"], &me["open_reports"]), (&json!(true), &json!(2)));

    let (_, list) = s.get("/v1/moderation/reports", &boss).await;
    assert_eq!(list[0]["target"], clip, "the most serious first: {list}");
    assert_eq!((&list[0]["handle"], &list[0]["title"]), (&json!("anna"), &json!("Ace")));
    assert_eq!((&list[0]["has_thumbnail"], &list[0]["online"]), (&json!(true), &json!(true)));
    assert_eq!(list[0]["reports"].as_array().unwrap().len(), 1);
    assert_eq!((&list[1]["text"], &list[1]["reports"][0]["note"]), (&json!("parolacce"), &json!("offende")));
    assert!(!list.to_string().contains("bruno"), "who reported stays unknown");
    // A clip among friends, which this account could not open otherwise.
    assert_eq!(s.get(&format!("/v1/clips/{clip}"), &boss).await.0, 404);
    assert_eq!(s.get(&format!("/v1/moderation/clips/{clip}/thumbnail"), &boss).await.0, 200);
    let (_, link) = s.get(&format!("/v1/moderation/clips/{clip}/watch"), &boss).await;
    let video = async || s.http.get(link["url"].as_str().unwrap()).send().await.unwrap().status();
    assert_eq!(video().await, 200);

    // Nothing wrong: it stays, and it can be reported again later.
    assert_eq!(s.judge(&boss, "clip", &clip, false).await, 200);
    assert_eq!(s.get(&format!("/v1/clips/{clip}"), &bruno).await.0, 200);
    assert_eq!(s.get(&format!("/v1/moderation/clips/{clip}/watch"), &boss).await.0, 404, "closed");
    assert_eq!(s.report(&bruno, json!({ "clip": clip, "reason": "illegal" })).await, 200);
    let (_, list) = s.get("/v1/moderation/reports", &boss).await;
    assert_eq!(list[0]["reports"][0]["reason"], "illegal");

    // Taken down: the file goes at once, also for who had the link already.
    assert_eq!(s.judge(&boss, "clip", &clip, true).await, 200);
    assert_eq!(s.get(&format!("/v1/clips/{clip}"), &anna).await.0, 404);
    for _ in 0..50 {
        if video().await == 404 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(video().await, 404);
    assert_eq!(s.judge(&boss, "comment", comment, true).await, 200);
    assert_eq!(s.get(&format!("/v1/clips/{other}/comments"), &bruno).await.1["items"], json!([]));
    assert_eq!(s.get(&format!("/v1/clips/{other}"), &bruno).await.0, 200, "only the comment");
    assert_eq!(s.report(&bruno, json!({ "user": "anna", "reason": "other" })).await, 200);
    let (_, me) = s.get("/v1/me", &anna).await;
    let anna_id = me["id"].as_str().unwrap();
    assert_eq!(s.judge(&boss, "user", anna_id, true).await, 400, "people are not deleted from here");
    assert_eq!(s.judge(&boss, "user", anna_id, false).await, 200);

    // What its owner removed needs no decision.
    assert_eq!(s.report(&bruno, json!({ "clip": other, "reason": "spam" })).await, 200);
    assert_eq!(s.ask(Method::DELETE, &format!("/v1/clips/{other}"), &anna, None).await.0, 200);
    assert_eq!(s.get("/v1/moderation/reports", &boss).await.1, json!([]));
    jobs::clean(&s.app).await.unwrap();
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM reports WHERE resolved_at IS NULL").fetch_one(&s.owner).await.unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn a_clip_with_a_link_can_be_reported_without_an_account() {
    let s = Server::start().await;
    let (boss, anna) = (s.moderator().await, s.person("anna").await);
    let (link, friends) = (s.clip(&anna, "link").await, s.clip(&anna, "friends").await);
    let page = async |path: String, language: &str| {
        let ask = s.http.get(format!("{}{path}", s.url)).header("x-forwarded-for", ip());
        let answer = ask.header("accept-language", language).send().await.unwrap();
        (answer.status().as_u16(), answer.text().await.unwrap())
    };
    assert!(page(format!("/c/{link}"), "it-IT,it;q=0.9").await.1.contains("Segnala questa clip"));
    assert!(page(format!("/c/{link}"), "de-DE,it;q=0.5").await.1.contains("Report this clip"));
    assert!(page(format!("/c/{link}/report"), "en").await.1.contains("Send report"));
    assert_eq!(page(format!("/c/{friends}/report"), "en").await.0, 404);

    let send = async |clip: &str, from: &str, form: &[(&str, &str)]| {
        let post = s.http.post(format!("{}/c/{clip}/report", s.url)).header("x-forwarded-for", from).form(form);
        post.send().await.unwrap().status().as_u16()
    };
    assert_eq!(send(&friends, "3.3.3.3", &[("reason", "spam")]).await, 404);
    for form in [vec![], vec![("reason", "boh")], vec![("reason", "spam"), ("note", "\u{1b}[2J")]] {
        assert_eq!(send(&link, "3.3.3.4", &form).await, 400);
    }
    for n in 0..8 {
        let note = [("reason", "copyright"), ("note", "è mia\r\ndavvero")];
        assert_eq!(send(&link, &format!("3.3.4.{n}"), &note).await, 200);
    }
    let (_, list) = s.get("/v1/moderation/reports", &boss).await;
    assert_eq!(list[0]["reports"].as_array().unwrap().len(), 5, "a crowd does not fill the database");
    assert_eq!(list[0]["reports"][0]["note"], "è mia\ndavvero");
    let mut last = 200;
    for _ in 0..=10 {
        last = send(&link, "3.3.3.5", &[("reason", "spam")]).await;
    }
    assert_eq!(last, 429);
}

#[tokio::test]
async fn lists_continue_without_gaps_or_repeats() {
    let s = Server::start().await;
    let me = s.person("anna").await;
    let id = s.clip(&me, "friends").await;
    sqlx::query(
        "INSERT INTO clips (id, owner, title, visibility, duration_ms, width, height, shown, created_at)
         SELECT gen_random_uuid(), owner, 't', 'friends', 1, 99, 99, true, now() - n / 3 * interval '1 second'
         FROM clips, generate_series(1, 59) n WHERE id = $1::uuid",
    )
    .bind(&id)
    .execute(&s.owner)
    .await
    .unwrap();
    for list in ["/v1/feed?", "/v1/users/anna/clips?"] {
        let (mut seen, mut path) = (Vec::new(), list.to_owned());
        loop {
            let (_, page) = s.get(&path, &me).await;
            seen.extend(page["items"].as_array().unwrap().iter().map(|c| c["id"].to_string()));
            let Some(next) = page["next"].as_str() else { break };
            path = format!("{list}after={next}");
        }
        assert_eq!(seen.len(), 60);
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 60);
    }
}

#[tokio::test]
async fn too_many_attempts_are_stopped() {
    let s = Server::start().await;
    let mut stopped = 0;
    for _ in 0..30 {
        let body = json!({ "code": "x", "verifier": "x" });
        let ask = s.http.post(format!("{}/v1/auth/exchange", s.url)).header("x-forwarded-for", "9.9.9.9").json(&body);
        stopped += i32::from(ask.send().await.unwrap().status() == 429);
    }
    assert!(stopped >= 9, "{stopped}");
}

/// Even with a hole in the server, the database role cannot do more than edit rows.
#[tokio::test]
async fn the_server_role_is_limited() {
    let s = Server::start().await;
    for sql in [
        "CREATE TABLE x (a int)",
        "DROP TABLE users",
        "ALTER TABLE users ADD x int",
        "TRUNCATE users",
        "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1'",
        "COPY users TO PROGRAM 'id'",
        "SELECT pg_read_file('/etc/passwd')",
        "SELECT * FROM pg_authid",
        "SELECT * FROM _sqlx_migrations",
        "SET ROLE clip_owner",
    ] {
        assert!(sqlx::raw_sql(sql).execute(&s.app.db).await.is_err(), "{sql}");
    }
    let name: String = sqlx::query_scalar("SELECT current_database()").fetch_one(&s.owner).await.unwrap();
    let owner = format!("postgres://clip_owner@{}/{name}", env("TEST_DATABASE"));
    assert!(db::connect(&owner).await.is_err(), "the server refuses to run as the owner");
}

/// Not a test: a server for the tests of the programs that talk to it.
#[tokio::test]
#[ignore]
async fn stay_up() {
    let listener = tokio::net::TcpListener::bind(env("STAY_UP")).await.unwrap();
    let url = format!("http://{}", env("STAY_UP"));
    let server = Server::on(listener, url, Limits::default()).await;
    // With MODERATOR set, the first person who signs in finds an account that reads the reports.
    if std::env::var_os("MODERATOR").is_some() {
        server.moderator().await;
    }
    std::future::pending::<()>().await;
}
