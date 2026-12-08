use axum::handler::Handler as _;
mod auth;
mod config;
mod rooms;
#[cfg(test)]
mod tests;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use config::Config;
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use std::{sync::Arc, time::Duration};
use tracing_subscriber::EnvFilter;

#[derive(Clone)]
struct AppState {
    config: Arc<Config>,
    db: SqlitePool,
    http: reqwest::Client,
    mail_ready: Arc<tokio::sync::Notify>,
    pokes: rooms::Pokes,
}
impl AppState {
    async fn new(config: Config) -> anyhow::Result<Self> {
        let opts: SqliteConnectOptions = config.database_url.parse()?;
        let path = opts.get_filename();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        // Keep the alpha pool small; claims use explicit write transactions and
        // checked conditional updates independently of the pool size.
        let db = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(
                opts.create_if_missing(true)
                    .journal_mode(SqliteJournalMode::Wal)
                    .foreign_keys(true)
                    .busy_timeout(Duration::from_secs(5)),
            )
            .await?;
        sqlx::migrate!().run(&db).await?;
        Ok(Self {
            config: Arc::new(config),
            mail_ready: Arc::new(tokio::sync::Notify::new()),
            pokes: Default::default(),
            db,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()?,
        })
    }
}
fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/health", get(|| async { "ok" }))
        .route("/api/auth/me", get(auth::me).patch(auth::profile))
        .route("/api/auth/guest", post(auth::guest))
        .route("/api/auth/request", post(auth::request_link))
        .route("/api/auth/verify", post(auth::verify_link))
        .route("/api/auth/invite", post(auth::accept_email_invite))
        .route("/api/auth/logout", post(auth::logout))
        .route("/api/auth/invites", post(auth::invite_account))
        .route("/api/auth/desktop/start", post(auth::desktop_start))
        .route("/api/auth/desktop/approve", post(auth::desktop_approve))
        .route("/api/auth/desktop/poll", post(auth::desktop_poll))
        .route("/api/rooms", get(rooms::list).post(rooms::create))
        .route("/api/rooms/live", get(rooms::live))
        .route(
            "/api/rooms/{id}",
            get(rooms::detail)
                .patch(rooms::settings.layer(DefaultBodyLimit::max(96_000)))
                .delete(rooms::close),
        )
        .route("/api/rooms/{id}/invites", post(rooms::invite))
        .route("/api/rooms/{id}/keep", post(rooms::keep))
        .route("/api/rooms/{id}/poke", post(rooms::poke))
        .route(
            "/api/rooms/{id}/invites/{hash}",
            delete(rooms::revoke_invite),
        )
        .route("/api/rooms/{id}/members/{principal}", delete(rooms::remove))
        .route("/api/invites/redeem", post(rooms::redeem))
        .route("/api/entry", post(rooms::entry))
        .route("/api/join", post(rooms::join))
        .route("/api/media/check", get(rooms::media_check))
        .layer(DefaultBodyLimit::max(8192))
        // An address book's worth of hashes needs more room than the rest.
        .route(
            "/api/contacts/match",
            post(auth::match_contacts).layer(DefaultBodyLimit::max(auth::CONTACT_LOOKUP_MAX * 70)),
        )
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}
async fn guard(State(s): State<AppState>, req: Request, next: Next) -> Response {
    if !matches!(
        *req.method(),
        axum::http::Method::GET | axum::http::Method::HEAD
    ) {
        let h = req.headers();
        // Older installed clients send the original custom header.
        let marked = ["x-cubie", "x-quipcall"]
            .iter()
            .any(|key| h.get(*key).and_then(|value| value.to_str().ok()) == Some("1"));
        if !marked
            || h.get(header::ORIGIN).is_some_and(|v| {
                !v.to_str()
                    .is_ok_and(|origin| s.config.trusts_origin(origin))
            })
        {
            return AppError::forbidden("Untrusted request origin").into_response();
        }
    }
    if req.uri().path().starts_with("/api/auth/") && req.method() != axum::http::Method::GET {
        let ip = auth::client_ip(req.headers());
        let (bucket, limit) = if req.uri().path() == "/api/auth/desktop/poll" {
            ("desktop-poll-ip", 1800)
        } else {
            ("auth-ip", 120)
        };
        if let Err(e) = auth::rate(&s, &format!("{bucket}:{ip}"), limit, 60).await {
            return e.into_response();
        }
    }
    let cookie_token = (!req.headers().contains_key(header::AUTHORIZATION))
        .then(|| auth::credential(req.headers()).map(str::to_owned))
        .flatten();
    let mut res = next.run(req).await;
    if !res.headers().contains_key(header::SET_COOKIE)
        && let Some(token) = cookie_token
        && let Ok(Some(cookie)) = auth::renewed_cookie(&s, &token).await
    {
        res.headers_mut()
            .insert(header::SET_COOKIE, cookie.parse().expect("session cookie"));
    }
    res.headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    res.headers_mut()
        .insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    res
}
/// Independent loops prevent slow LiveKit timeouts from delaying auth purges.
fn start_cleanup(state: AppState) -> [tokio::task::JoinHandle<()>; 2] {
    let auth_state = state.clone();
    let auth = tokio::spawn(async move {
        loop {
            if let Err(e) = auth::cleanup(&auth_state).await {
                tracing::warn!("auth cleanup: {}", e.message);
            }
            tokio::time::sleep(Duration::from_secs(600)).await;
        }
    });
    let rooms = tokio::spawn(async move {
        loop {
            if let Err(e) = rooms::cleanup_quick_calls(&state).await {
                tracing::warn!("quick call cleanup: {}", e.message);
            }
            tokio::time::sleep(Duration::from_secs(600)).await;
        }
    });
    [auth, rooms]
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| "cubie_server=info".into()),
        )
        .init();
    let state = AppState::new(Config::from_env()?).await?;
    let listener = tokio::net::TcpListener::bind(&state.config.bind).await?;
    let workers = state.clone();
    tokio::spawn(async move {
        // During the first cutover this DB is an unpublished copy. Sending
        // mail or cleaning live rooms now would leak effects across rollback.
        if let Some(path) = std::env::var_os("CUBIE_WORKER_HOLD") {
            let path = std::path::Path::new(&path);
            while path.try_exists().unwrap_or(true) {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        let _cleanup = start_cleanup(workers.clone());
        auth::mail_worker(workers).await;
    });
    tracing::info!("listening on {}", listener.local_addr()?);
    axum::serve(listener, router(state)).await?;
    Ok(())
}
#[derive(Debug)]
struct AppError {
    status: StatusCode,
    message: String,
}
type Result<T> = std::result::Result<T, AppError>;
impl AppError {
    fn new(status: StatusCode, msg: impl Into<String>) -> Self {
        Self {
            status,
            message: msg.into(),
        }
    }
    fn bad(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, msg)
    }
    fn forbidden(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, msg)
    }
    fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "Sign in to continue")
    }
    fn missing() -> Self {
        Self::new(StatusCode::NOT_FOUND, "Not found or no access")
    }
}
impl<E: Into<anyhow::Error>> From<E> for AppError {
    fn from(e: E) -> Self {
        tracing::error!(error = %e.into(), "request failed");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Something went wrong; please retry",
        )
    }
}
impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(cubie_protocol::ApiError {
                error: self.message,
            }),
        )
            .into_response()
    }
}
