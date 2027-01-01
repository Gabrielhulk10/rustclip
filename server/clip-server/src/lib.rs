//! Accounts, friends and shared clips for the clip app.

pub mod account;
pub mod admin;
pub mod auth;
pub mod clips;
pub mod config;
pub mod copies;
pub mod db;
pub mod error;
pub mod jobs;
pub mod moderation;
pub mod mp4;
pub mod page;
pub mod rate;
pub mod reports;
pub mod secret;
pub mod share;
pub mod social;
pub mod storage;
pub mod text;
pub mod web;

use std::sync::Arc;

use sqlx::PgPool;

pub type App = Arc<State>;

pub struct State {
    pub config: config::Config,
    pub db: PgPool,
    pub http: reqwest::Client,
    pub limiter: rate::Limiter,
    pub presence: share::Presence,
    pub storage: storage::Storage,
    pub views: copies::Views,
    pub providers: auth::Providers,
}
