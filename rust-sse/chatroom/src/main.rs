use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::{
    Json, Router,
    extract::{
        Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode},
    response::{
        Html, IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::get,
};
use futures::{Stream, StreamExt, stream};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;

const DEFAULT_DATA_FILE: &str = "data/messages.jsonl";
/// How many messages `GET /messages` and `GET /messages?before=N` return.
const LAST_LIMIT: usize = 50;
/// How many messages `GET /messages?after=N` returns at most.
const AFTER_LIMIT: usize = 200;
/// Rate limit: at most this many messages per name...
const RATE_LIMIT_COUNT: usize = 5;
/// ...within this window.
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(10);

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
    before: Option<u64>,
}

/// Query parameters of `GET /stream`.
#[derive(Deserialize)]
struct StreamParams {
    /// `?replay=true`: Last-Event-ID mode. The stream itself sends history and
    /// replays missed messages, instead of the page loading them with GET.
    #[serde(default)]
    replay: bool,
    /// Fallback for `Last-Event-ID` when the page opens a brand-new connection
    /// (the browser only sends the header on its own automatic reconnects).
    last_id: Option<u64>,
}

struct Store {
    file: File,
    next_id: u128,
    /// When each name last sent messages, for the rate limit.
    recent_sends: HashMap<String, VecDeque<Instant>>,
}

/// Everything that goes out over the broadcast channel to the open streams.
#[derive(Clone)]
enum ServerEvent {
    /// A new chat message.
    Message(Message),
    /// The number of open streams changed.
    Presence(usize),
}

#[derive(Clone)]
struct AppState {
    store: Arc<Mutex<Store>>,
    tx: broadcast::Sender<ServerEvent>,
    /// Number of open `/stream` connections.
    online: Arc<Mutex<usize>>,
    /// Test switch (CHAT_TEST_DROP): close each /stream connection after this many messages.
    test_drop: Option<usize>,
}

enum AppError {
    InvalidInput(String),
    RateLimited,
    SaveFailed,
    GetFailed,
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            AppError::InvalidInput(msg) => (StatusCode::BAD_REQUEST, msg),
            AppError::RateLimited => (StatusCode::TOO_MANY_REQUESTS, "slow down".to_string()),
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

/// Rate limit check for `name`. Forgets sends older than the window (for every
/// name, so the map doesn't grow forever) and says whether one more is allowed.
fn may_send(
    recent_sends: &mut HashMap<String, VecDeque<Instant>>,
    name: &str,
    now: Instant,
) -> bool {
    recent_sends.retain(|_, times| {
        while times
            .front()
            .is_some_and(|t| now.duration_since(*t) >= RATE_LIMIT_WINDOW)
        {
            times.pop_front();
        }
        !times.is_empty()
    });
    recent_sends
        .get(name)
        .is_none_or(|times| times.len() < RATE_LIMIT_COUNT)
}

/// Reads up to `max_lines` messages from the end of the file, returned oldest first.
/// With `before`, only messages whose id is lower than it count.
fn read_last_messages(
    file: &mut File,
    max_lines: usize,
    before: Option<u128>,
) -> Result<Vec<Message>, AppError> {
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
    let mut msgs: Vec<Message> = Vec::with_capacity(max_lines.min(1024));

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

            if let Ok(msg) = serde_json::from_str::<Message>(line.as_str())
                && before.is_none_or(|before| msg.id < before)
            {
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
    // `max_lines` may be usize::MAX (replay sends everything), so cap the pre-allocation.
    let mut msgs: Vec<Message> = Vec::with_capacity(max_lines.min(1024));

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

    // The check and the record happen under the same lock as the save, so two
    // requests at the same moment can't both slip past the limit.
    let now = Instant::now();
    if !may_send(&mut store.recent_sends, &name, now) {
        return Err(AppError::RateLimited);
    }

    let message = save_message(&mut store, name.clone(), text)?;
    // Only messages that were actually saved count towards the limit.
    store.recent_sends.entry(name).or_default().push_back(now);

    let _ = state.tx.send(ServerEvent::Message(message.clone()));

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
    let (messages, has_more) = match (params.after, params.before) {
        (Some(_), Some(_)) => {
            return Err(AppError::InvalidInput(
                "use either `after` or `before`, not both".to_string(),
            ));
        }
        (None, before) => {
            // Last 50 (before N, if given), oldest first.
            // The extra one is the OLDEST, at the front.
            let mut messages =
                read_last_messages(&mut store.file, LAST_LIMIT + 1, before.map(u128::from))?;
            let has_more = messages.len() > LAST_LIMIT;
            if has_more {
                messages.remove(0);
            }
            (messages, has_more)
        }
        (Some(after), None) => {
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

/// Changes the online count and tells every open stream. The send happens while
/// the lock is held, so the counts go out in the same order they change.
fn update_online(online: &Mutex<usize>, tx: &broadcast::Sender<ServerEvent>, joined: bool) {
    let mut count = online.lock().unwrap_or_else(PoisonError::into_inner);
    if joined {
        *count += 1;
    } else {
        *count = count.saturating_sub(1);
    }
    let _ = tx.send(ServerEvent::Presence(*count));
}

/// Lives exactly as long as one `/stream` connection: counts it as online when
/// created, and as gone when dropped. Axum drops the stream (and this guard with
/// it) when the client disconnects, so no "is the client still there?" check is needed.
struct OnlineGuard {
    online: Arc<Mutex<usize>>,
    tx: broadcast::Sender<ServerEvent>,
}

impl OnlineGuard {
    fn new(state: &AppState) -> Self {
        update_online(&state.online, &state.tx, true);
        Self {
            online: state.online.clone(),
            tx: state.tx.clone(),
        }
    }
}

impl Drop for OnlineGuard {
    fn drop(&mut self) {
        update_online(&self.online, &self.tx, false);
    }
}

/// Turns a server event into an SSE event:
/// - a chat message is an unnamed event with `id:` (so `onmessage` gets it)
/// - a presence update is `event: presence` with no `id:` (it must not move Last-Event-ID)
fn to_sse_event(event: &ServerEvent) -> Event {
    let built = match event {
        ServerEvent::Message(message) => Event::default()
            .id(message.id.to_string())
            .json_data(message),
        ServerEvent::Presence(online) => Event::default()
            .event("presence")
            .json_data(serde_json::json!({ "online": online })),
    };
    built.unwrap_or_else(|err| {
        eprintln!("failed to serialize event: {err}");
        Event::default().comment("serialization failed")
    })
}

async fn stream_messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<StreamParams>, QueryRejection>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, AppError> {
    let Query(params) = params.map_err(|e| AppError::InvalidInput(e.body_text()))?;

    // Replay mode only: where to resume from. The browser sends the header itself
    // on its automatic reconnects; `last_id` covers connections the page opens itself.
    let resume_from: Option<u128> = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse().ok())
        .or(params.last_id.map(u128::from));

    // Subscribe (and, in replay mode, read what to replay) under the store lock.
    // Messages are saved and broadcast under the same lock, so each one is either
    // in `replayed` or arrives through `rx`: never both, never neither.
    let (replayed, rx) = {
        let mut store = state
            .store
            .lock()
            .map_err(to_internal(AppError::GetFailed, "failed to lock Mutex"))?;
        let rx = state.tx.subscribe();
        let replayed = match (params.replay, resume_from) {
            (false, _) => Vec::new(),
            (true, Some(after)) => read_messages_after(&mut store.file, after, usize::MAX)?,
            (true, None) => read_last_messages(&mut store.file, LAST_LIMIT, None)?,
        };
        (replayed, rx)
    };

    // After subscribing, so this connection also receives its own presence update.
    let guard = OnlineGuard::new(&state);

    let retry = stream::once(async {
        Ok::<_, Infallible>(Event::default().retry(Duration::from_millis(3000)))
    });

    let events = stream::iter(replayed.into_iter().map(ServerEvent::Message)).chain(
        BroadcastStream::new(rx).filter_map(|item| async move { item.ok() }), // skip Lagged errors
    );

    // Sends the events one by one. The state carries:
    // - `events`: what's left to send
    // - `sent`: how many chat messages went out (for the test switch)
    // - `guard`: keeps this connection counted as online until the stream is dropped
    // With CHAT_TEST_DROP=n the stream ends right after the n-th chat message
    // (presence updates don't count), and the browser has to reconnect.
    let limit = state.test_drop.unwrap_or(usize::MAX);
    let body = stream::unfold(
        (Box::pin(events), 0usize, guard),
        move |(mut events, sent, guard)| async move {
            if sent >= limit {
                return None;
            }
            let event = events.next().await?;
            let sent = sent + usize::from(matches!(event, ServerEvent::Message(_)));
            Some((Ok(to_sse_event(&event)), (events, sent, guard)))
        },
    );

    Ok(Sse::new(retry.chain(body)).keep_alive(KeepAlive::default()))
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
    let (tx, _) = broadcast::channel::<ServerEvent>(256);

    let test_drop = match std::env::var("CHAT_TEST_DROP") {
        Err(_) => None,
        Ok(value) => match value.parse::<usize>() {
            Ok(n) if n > 0 => {
                println!("test mode: closing each /stream connection after {n} messages");
                Some(n)
            }
            _ => {
                eprintln!(
                    "warning: ignoring CHAT_TEST_DROP={value:?} (expected a positive number)"
                );
                None
            }
        },
    };

    let state = AppState {
        store: Arc::new(Mutex::new(Store {
            file,
            next_id,
            recent_sends: HashMap::new(),
        })),
        tx,
        online: Arc::new(Mutex::new(0)),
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
