use std::convert::Infallible;
use std::error::Error;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::{
    fs::OpenOptions,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{
    Router,
    extract::State,
    response::{
        Html,
        sse::{Event, KeepAlive, Sse},
    },
    routing::get,
};
use futures::StreamExt;
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;

use axum::extract::Query;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use serde::{Deserialize, Serialize};

const DEFAULT_DATA_FILE: &str = "data/messages.jsonl";
/// How many messages `GET /messages` returns.
const LAST_LIMIT: usize = 50;
/// How many messages `GET /messages?after=N` returns at most.
const AFTER_LIMIT: usize = 200;

#[derive(Deserialize)]
struct SendMessageRequest {
    name: String,
    text: String,
}

#[derive(Serialize, Deserialize, Clone)]
struct Message {
    id: u128,
    name: String,
    text: String,
    sent_at: u128,
}

#[derive(Serialize)]
struct GetMessagesResponse {
    has_more: bool,
    messages: Vec<Message>,
}

#[derive(Serialize)]
struct ErrorResponse {
    error: String,
}

#[derive(Deserialize)]
struct QueryParams {
    // u64, not u128: the query string parser (serde_urlencoded) can't parse u128.
    after: Option<u64>,
}

struct Store {
    file: File,
    next_id: u128,
}

#[derive(Clone)]
struct AppState {
    store: Arc<Mutex<Store>>,
    tx: broadcast::Sender<Message>,
    /// Test switch (CHAT_TEST_DROP): close each /stream connection after this many messages.
    test_drop: Option<usize>,
}

enum AppError {
    InvalidInput(String),
    SaveFailed,
    GetFailed,
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            AppError::InvalidInput(msg) => (StatusCode::BAD_REQUEST, msg),
            AppError::SaveFailed => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not save message".to_string(),
            ),
            AppError::GetFailed => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not get messages".to_string(),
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
    for (i, line) in BufReader::new(file).lines().enumerate() {
        match serde_json::from_str::<Message>(&line?) {
            Ok(message) => max_id = max_id.max(message.id),
            Err(e) => eprintln!(
                "warning: skipping line {} in {}: {e}",
                i + 1,
                path.display()
            ),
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

/// Reads up to `max_lines` messages from the end of the file, returned oldest first.
fn read_last_messages(file: &mut File, max_lines: usize) -> Result<Vec<Message>, AppError> {
    if max_lines == 0 {
        return Ok(Vec::new());
    }

    let file_len = file
        .seek(SeekFrom::End(0))
        .map_err(to_internal(AppError::GetFailed, "failed to seek a file"))?;
    if file_len == 0 {
        return Ok(Vec::new());
    }

    const CHUNK_SIZE: usize = 8192;
    let mut cursor_pos = file_len;
    let mut leftover: Vec<u8> = Vec::new();
    let mut msgs: Vec<Message> = Vec::with_capacity(max_lines);

    while cursor_pos > 0 && msgs.len() < max_lines {
        let read_len = (CHUNK_SIZE as u64).min(cursor_pos) as usize;
        cursor_pos -= read_len as u64;

        file.seek(SeekFrom::Start(cursor_pos))
            .map_err(to_internal(AppError::GetFailed, "failed to seek position"))?;
        let mut buf = vec![0u8; read_len];
        file.read_exact(&mut buf)
            .map_err(to_internal(AppError::GetFailed, "failed to read buffer"))?;

        buf.extend_from_slice(&leftover);
        leftover.clear();

        let mut parts: Vec<&[u8]> = buf.split(|&b| b == b'\n').collect();

        if cursor_pos > 0
            && let Some(first) = parts.first().copied()
        {
            leftover.extend_from_slice(first);
            parts.remove(0);
        }

        for part in parts.into_iter().rev() {
            if msgs.len() == max_lines {
                break;
            }
            let mut line = String::from_utf8_lossy(part).into_owned();
            if line.ends_with('\r') {
                line.pop();
            }

            if let Ok(msg) = serde_json::from_str(line.as_str()) {
                msgs.push(msg);
            }
        }
    }

    // Messages were collected from the end of the file backwards (newest first).
    msgs.reverse();
    Ok(msgs)
}

/// Reads up to `max_lines` messages whose id is greater than `after`, returned oldest first.
fn read_messages_after(
    file: &mut File,
    after: u128,
    max_lines: usize,
) -> Result<Vec<Message>, AppError> {
    if max_lines == 0 {
        return Ok(Vec::new());
    }

    file.seek(SeekFrom::Start(0))
        .map_err(to_internal(AppError::GetFailed, "failed to seek start"))?;

    let mut reader = BufReader::new(file);
    let mut raw_line = String::new();
    let mut msgs: Vec<Message> = Vec::with_capacity(max_lines);

    while msgs.len() < max_lines {
        raw_line.clear();
        let bytes = reader.read_line(&mut raw_line).map_err(to_internal(
            AppError::GetFailed,
            "failed while reading lines",
        ))?;
        if bytes == 0 {
            break;
        }

        let trimmed = raw_line.trim_end_matches(&['\r', '\n'][..]);
        if let Ok(msg) = serde_json::from_str::<Message>(trimmed)
            && msg.id > after
        {
            msgs.push(msg);
        }
    }

    Ok(msgs)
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

    let _ = state.tx.send(message.clone());

    Ok((StatusCode::CREATED, Json(message)))
}

async fn get_messages(
    State(state): State<AppState>,
    params: Result<Query<QueryParams>, QueryRejection>,
) -> Result<(StatusCode, Json<GetMessagesResponse>), AppError> {
    let Query(params) = params.map_err(|e| AppError::InvalidInput(e.body_text()))?;
    let mut store = state
        .store
        .lock()
        .map_err(to_internal(AppError::GetFailed, "failed to lock Mutex"))?;

    // Each branch asks for one message more than it returns: if that extra one
    // exists, `has_more` is true. The extra message sits at a different end of
    // the list in each case.
    let (messages, has_more) = match params.after {
        None => {
            // Last 50, oldest first. The extra one is the OLDEST, at the front.
            let mut messages = read_last_messages(&mut store.file, LAST_LIMIT + 1)?;
            let has_more = messages.len() > LAST_LIMIT;
            if has_more {
                messages.remove(0);
            }
            (messages, has_more)
        }
        Some(after) => {
            // First 200 after `after`, oldest first. The extra one is the NEWEST, at the end.
            let mut messages =
                read_messages_after(&mut store.file, u128::from(after), AFTER_LIMIT + 1)?;
            let has_more = messages.len() > AFTER_LIMIT;
            if has_more {
                messages.pop();
            }
            (messages, has_more)
        }
    };

    let response = GetMessagesResponse { messages, has_more };

    Ok((StatusCode::OK, Json(response)))
}

async fn stream_messages(
    State(state): State<AppState>,
) -> Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>> {
    let rx = state.tx.subscribe();

    let retry = futures::stream::once(async {
        Ok(Event::default().retry(std::time::Duration::from_millis(3000)))
    });

    let live = BroadcastStream::new(rx).filter_map(|item| async move {
        let message = item.ok()?; // skip Lagged errors
        let event = Event::default()
            .id(message.id.to_string())
            .json_data(&message) // replaces the manual serde_json::to_string
            .map_err(to_internal(
                AppError::GetFailed,
                "failed to serialize message",
            ))
            .ok()?;
        Some(Ok(event))
    });

    // Normally the live stream never ends. With the test switch on, it ends after
    // `n` messages: the response finishes and the browser has to reconnect.
    let live = live.take(state.test_drop.unwrap_or(usize::MAX));

    Sse::new(retry.chain(live)).keep_alive(KeepAlive::default())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let path_str =
        std::env::var("CHAT_DATA_FILE").unwrap_or_else(|_| DEFAULT_DATA_FILE.to_string());
    let path = Path::new(&path_str);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let host = "127.0.0.1:3000";
    let next_id = load_next_id(path)?;
    let file = OpenOptions::new()
        .read(true)
        .create(true)
        .append(true)
        .open(path)?;
    let (tx, _) = broadcast::channel::<Message>(64);

    let test_drop = match std::env::var("CHAT_TEST_DROP") {
        Err(_) => None,
        Ok(value) => match value.parse::<usize>() {
            Ok(n) if n > 0 => {
                println!("test mode: closing each /stream connection after {n} messages");
                Some(n)
            }
            _ => {
                eprintln!("warning: ignoring CHAT_TEST_DROP={value:?} (expected a positive number)");
                None
            }
        },
    };

    let state = AppState {
        store: Arc::new(Mutex::new(Store { file, next_id })),
        tx,
        test_drop,
    };

    let app = Router::new()
        .route("/", get(index))
        .route("/messages", get(get_messages).post(send_message))
        .route("/stream", get(stream_messages))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(host).await?;

    println!("Listening on http://{host}");

    axum::serve(listener, app).await?;

    Ok(())
}
