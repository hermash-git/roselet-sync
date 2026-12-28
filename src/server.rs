//! API HTTP. Tout demande un jeton, sauf `/v1/health`, et le jeton dit dans quel espace on
//! est : une demande ne voit jamais que le sien. Rien de ce qui est journalisé ne
//! contient un jeton ou un contenu.
//!
//! | Demande | Réponse |
//! |---|---|
//! | `GET /v1/health` | `ok` |
//! | `GET /v1/versions` | versions gardées (JSON), la courante d'abord |
//! | `GET /v1/data` | contenu courant, numéro dans `roselet-version` ; 204 si rien |
//! | `GET /v1/data/{n}` | contenu de la version `n` |
//! | `PUT /v1/data` | nouvelle version ; `roselet-base` = numéro dont elle part ; 409 sinon |

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tokio::sync::Semaphore;
use tokio::task::spawn_blocking;

use crate::access::{Access, Machine};
use crate::store::{MAX_SIZE, PutError, Store};

pub const VERSION: &str = "roselet-version";
pub const BASE: &str = "roselet-base";
/// Demandes avec jeton traitées en même temps ; borne la mémoire prise par les envois.
const MAX_BUSY: usize = 32;
/// Pour un même espace : personne ne peut prendre toutes les places.
const MAX_BUSY_SPACE: usize = 3;
/// Attente d'une place avant de répondre 503.
const BUSY_WAIT: Duration = Duration::from_secs(10);
/// Refus de jeton en attente à la fois ; au-delà, réponse 429 immédiate.
const MAX_REFUSALS: usize = 16;
const REFUSAL_DELAY: Duration = Duration::from_secs(1);
/// Temps laissé à un envoi : une connexion abandonnée ne garde pas sa place.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

struct Shared {
    store: Store,
    access: Access,
    busy: Semaphore,
    /// Seulement des espaces dont un jeton a été reconnu.
    busy_spaces: Mutex<HashMap<String, Arc<Semaphore>>>,
    refusals: Semaphore,
    /// Dernier refus journalisé : une ligne par minute au plus.
    logged: Mutex<Option<Instant>>,
}

type App = State<Arc<Shared>>;

fn text(status: StatusCode, text: &'static str) -> Response {
    (status, text).into_response()
}

fn failure(what: &str, error: &dyn std::fmt::Display) -> Response {
    // Le détail (chemins du serveur) reste dans le journal.
    eprintln!("{what}: {error}");
    text(StatusCode::INTERNAL_SERVER_ERROR, "server error\n")
}

fn with_version(status: StatusCode, version: u64, body: impl Into<Body>) -> Response {
    let mut response = (status, body.into()).into_response();
    let headers = response.headers_mut();
    headers.insert(VERSION, HeaderValue::from(version));
    if status == StatusCode::OK {
        let kind = HeaderValue::from_static("application/octet-stream");
        headers.insert(header::CONTENT_TYPE, kind);
    }
    response
}

/// Travail sur le disque, hors du fil qui répond aux autres machines.
async fn on_disk<T: Send + 'static>(
    shared: &Arc<Shared>,
    work: impl FnOnce(&Shared) -> T + Send + 'static,
) -> Result<T, Response> {
    let shared = Arc::clone(shared);
    spawn_blocking(move || work(&shared))
        .await
        .map_err(|e| failure("task", &e))
}

pub fn router(store: Store, access: Access) -> Router {
    let shared = Arc::new(Shared {
        store,
        access,
        busy: Semaphore::new(MAX_BUSY),
        busy_spaces: Mutex::default(),
        refusals: Semaphore::new(MAX_REFUSALS),
        logged: Mutex::default(),
    });
    Router::new()
        .route("/v1/versions", get(versions))
        .route("/v1/data", get(current).put(put))
        .route("/v1/data/{version}", get(old))
        .fallback(|| async { text(StatusCode::NOT_FOUND, "not found\n") })
        .layer(middleware::from_fn_with_state(
            Arc::clone(&shared),
            authorize,
        ))
        .route("/v1/health", get(|| async { "ok\n" }))
        .with_state(shared)
}

fn token(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer") && token.len() <= 256).then(|| token.trim().to_owned())
}

/// Le jeton est vérifié AVANT de lire le corps : un inconnu ne fait rien stocker.
async fn authorize(State(shared): App, mut request: Request, next: Next) -> Response {
    let machine = match token(request.headers()) {
        None => None,
        Some(token) => match on_disk(&shared, move |s| s.access.find(&token)).await {
            Ok(Ok(found)) => found,
            Ok(Err(e)) => return failure("access", &e),
            Err(response) => return response,
        },
    };
    let Some(machine) = machine else {
        return refuse(&shared).await;
    };
    let space = {
        let mut spaces = shared
            .busy_spaces
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let new = || Arc::new(Semaphore::new(MAX_BUSY_SPACE));
        Arc::clone(spaces.entry(machine.space.clone()).or_insert_with(new))
    };
    // La place dans l'espace d'abord : attendre ici ne prend rien aux autres.
    let places = async { (space.acquire().await, shared.busy.acquire().await) };
    let Ok(_places) = tokio::time::timeout(BUSY_WAIT, places).await else {
        return text(StatusCode::SERVICE_UNAVAILABLE, "busy, try again\n");
    };
    request.extensions_mut().insert(machine);
    let mut response = next.run(request).await;
    let no_store = HeaderValue::from_static("no-store");
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, no_store);
    response
}

/// Un jeton de 256 bits ne se devine pas ; l'attente évite surtout qu'un robot occupe le
/// serveur. Les machines autorisées ne passent jamais par ici : personne ne peut les bloquer.
async fn refuse(shared: &Shared) -> Response {
    let Ok(_place) = shared.refusals.try_acquire() else {
        return text(StatusCode::TOO_MANY_REQUESTS, "too many attempts\n");
    };
    {
        let mut logged = shared.logged.lock().unwrap_or_else(PoisonError::into_inner);
        if logged.is_none_or(|at| at.elapsed() >= Duration::from_secs(60)) {
            *logged = Some(Instant::now());
            eprintln!("refused: missing, unknown or revoked token (logged once a minute)");
        }
    }
    tokio::time::sleep(REFUSAL_DELAY).await;
    let mut response = text(StatusCode::UNAUTHORIZED, "unknown token\n");
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

async fn versions(State(shared): App, Extension(caller): Extension<Machine>) -> Response {
    match on_disk(&shared, move |s| s.store.versions(&caller.space)).await {
        Ok(Ok(versions)) => match serde_json::to_vec(&versions) {
            Ok(json) => {
                let kind = (header::CONTENT_TYPE, "application/json");
                ([kind], json).into_response()
            }
            Err(e) => failure("versions", &e),
        },
        Ok(Err(e)) => failure("versions", &e),
        Err(response) => response,
    }
}

async fn current(State(shared): App, Extension(caller): Extension<Machine>) -> Response {
    match on_disk(&shared, move |s| s.store.get(&caller.space, None)).await {
        Ok(Ok(Some((version, bytes)))) => with_version(StatusCode::OK, version, bytes),
        Ok(Ok(None)) => with_version(StatusCode::NO_CONTENT, 0, Body::empty()),
        Ok(Err(e)) => failure("read", &e),
        Err(response) => response,
    }
}

async fn old(
    State(shared): App,
    Extension(caller): Extension<Machine>,
    Path(version): Path<String>,
) -> Response {
    let Ok(version) = version.parse::<u64>() else {
        return text(StatusCode::NOT_FOUND, "not found\n");
    };
    match on_disk(&shared, move |s| s.store.get(&caller.space, Some(version))).await {
        Ok(Ok(Some((version, bytes)))) => with_version(StatusCode::OK, version, bytes),
        Ok(Ok(None)) => text(StatusCode::NOT_FOUND, "this version is no longer kept\n"),
        Ok(Err(e)) => failure("read", &e),
        Err(response) => response,
    }
}

async fn put(
    State(shared): App,
    Extension(caller): Extension<Machine>,
    request: Request,
) -> Response {
    let headers = request.headers();
    let Some(base) = headers
        .get(BASE)
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
    else {
        return text(
            StatusCode::PRECONDITION_REQUIRED,
            "roselet-base header needed\n",
        );
    };
    let announced = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
    let too_big = || text(StatusCode::PAYLOAD_TOO_LARGE, "file too big\n");
    if announced.is_some_and(|size| size > MAX_SIZE) {
        return too_big();
    }
    let body = to_bytes(request.into_body(), MAX_SIZE);
    let bytes = match tokio::time::timeout(UPLOAD_TIMEOUT, body).await {
        Ok(Ok(bytes)) => bytes,
        // Envoi coupé, ou plus long qu'annoncé.
        Ok(Err(e)) => {
            use std::error::Error;
            let limit = e.source().is_some_and(|e| e.to_string().contains("limit"));
            return if limit {
                too_big()
            } else {
                text(StatusCode::BAD_REQUEST, "upload interrupted\n")
            };
        }
        Err(_) => return text(StatusCode::REQUEST_TIMEOUT, "upload too slow\n"),
    };
    let size = bytes.len();
    let name = format!("{}/{}", caller.space, caller.name);
    let work = move |s: &Shared| s.store.put(&caller.space, &caller.name, base, &bytes);
    match on_disk(&shared, work).await {
        Ok(Ok(version)) => {
            eprintln!("version {version} from {name} ({size} bytes)");
            with_version(StatusCode::NO_CONTENT, version, Body::empty())
        }
        Ok(Err(PutError::Conflict(current))) => with_version(
            StatusCode::CONFLICT,
            current,
            "another version came first\n",
        ),
        Ok(Err(PutError::NotEncrypted)) => {
            text(StatusCode::UNPROCESSABLE_ENTITY, "not an age file\n")
        }
        Ok(Err(PutError::TooBig)) => too_big(),
        Ok(Err(PutError::Io(e))) => failure("write", &e),
        Err(response) => response,
    }
}
