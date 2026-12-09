use std::error::Error;
use std::fs;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::{
    fs::OpenOptions,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::{
    Json, Router,
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct SendMessageRequest {
    name: String,
    text: String,
}

#[derive(Serialize, Deserialize)]
struct Message {
    id: u128,
    name: String,
    text: String,
    sent_at: u128,
}

#[derive(Serialize)]
struct ErrorResponse {
    error: String,
}

struct Store {
    file: File,
    next_id: u128,
}

#[derive(Clone)]
struct AppState {
    store: Arc<Mutex<Store>>,
}

enum AppError {
    InvalidInput(String),
    SaveFailed,
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            AppError::InvalidInput(msg) => (StatusCode::BAD_REQUEST, msg),
            AppError::SaveFailed => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not save message".to_string(),
            ),
        };

        let body = Json(ErrorResponse { error: message });

        (status, body).into_response()
    }
}

fn to_internal<E: std::fmt::Display>(
    variant: AppError,
    msg: &'static str,
) -> impl FnOnce(E) -> AppError {
    move |err| {
        eprintln!("{msg}: {err}");
        variant
    }
}

fn load_next_id(path: &Path) -> io::Result<u128> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(1),
        Err(e) => return Err(e),
    };

    let mut max_id = 0;
    for line in BufReader::new(file).lines() {
        if let Ok(message) = serde_json::from_str::<Message>(&line?) {
            max_id = max_id.max(message.id);
        }
    }

    Ok(max_id + 1)
}

fn save_message(store: &mut Store, name: String, text: String) -> Result<Message, AppError> {
    let now_ms: u128 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(to_internal(AppError::SaveFailed, "failed to get timestamp"))?
        .as_millis();

    let message = Message {
        id: store.next_id,
        name,
        text,
        sent_at: now_ms,
    };

    let mut line = serde_json::to_string(&message).map_err(to_internal(
        AppError::SaveFailed,
        "failed to serialize message",
    ))?;
    line.push('\n');

    store
        .file
        .write_all(line.as_bytes())
        .map_err(to_internal(AppError::SaveFailed, "failed to write message"))?;

    store.next_id += 1;
    Ok(message)
}

fn verify_input(payload: SendMessageRequest) -> Result<(String, String), AppError> {
    let name = payload.name.trim();
    let text = payload.text.trim();

    if name.is_empty() {
        return Err(AppError::InvalidInput("Please provide name".to_string()));
    }

    if name.chars().count() > 20 {
        return Err(AppError::InvalidInput(
            "name shouldn't be more than 20 characters".to_string(),
        ));
    }

    if text.is_empty() {
        return Err(AppError::InvalidInput("Please provide message".to_string()));
    }

    if text.chars().count() > 500 {
        return Err(AppError::InvalidInput(
            "message shouldn't be more than 500 characters".to_string(),
        ));
    }

    Ok((name.to_string(), text.to_string()))
}

async fn index() -> Html<&'static str> {
    Html(include_str!("../static/index.html"))
}

async fn send_message(
    State(state): State<AppState>,
    payload: Result<Json<SendMessageRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Message>), AppError> {
    let Json(payload) = payload.map_err(|e| AppError::InvalidInput(e.body_text()))?;
    let (name, text) = verify_input(payload)?;
    let mut store = state
        .store
        .lock()
        .map_err(to_internal(AppError::SaveFailed, "failed to lock Mutex"))?;
    let message = save_message(&mut store, name, text)?;

    Ok((StatusCode::CREATED, Json(message)))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let path = Path::new("data/messages.jsonl");
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let host = "127.0.0.1:3000";
    let next_id = load_next_id(path)?;
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    let state = AppState {
        store: Arc::new(Mutex::new(Store { file, next_id })),
    };

    let app = Router::new()
        .route("/", get(index))
        .route("/messages", post(send_message))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(host).await?;

    println!("Listening on http://{host}");

    axum::serve(listener, app).await?;

    Ok(())
}
