mod game;
mod protocol;

use std::{
    error::Error,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use axum::{
    Router,
    extract::{
        State, WebSocketUpgrade,
        ws::{CloseFrame, Message, WebSocket, close_code},
    },
    response::{Html, IntoResponse},
    routing::get,
};
use futures::{SinkExt, StreamExt};
use tokio::{
    sync::{broadcast, mpsc},
    time::{Instant, interval, interval_at, sleep, sleep_until, timeout},
};

use game::{BOARD_SIZE, Game, JoinError, Player};
use protocol::{ClientMsg, ServerMsg};

const HOST: &str = "127.0.0.1:3000";
/// Messages larger than this close the connection (Rule 6).
const MAX_MESSAGE_SIZE: usize = 4 * 1024;
/// How many broadcasts a slow player may fall behind before missing some.
const BROADCAST_CAPACITY: usize = 256;
/// The server pings every player this often...
const PING_EVERY: Duration = Duration::from_secs(20);
/// ...and removes a player it hasn't heard anything from (a message, a Pong) for this long.
const IDLE_TIMEOUT: Duration = Duration::from_secs(45);
/// `move` messages closer together than this are ignored, so a modified page can't flood everyone.
const MOVE_MIN_GAP: Duration = Duration::from_millis(40);
/// How often the game clock ticks (bonus sparks appear and expire on it).
const TICK_EVERY: Duration = Duration::from_millis(250);
/// The chance of a bonus spark appearing on each tick: about one every 8 seconds.
const BONUS_CHANCE_PER_TICK: f64 = 0.03;

// ---------- Shared state ----------

struct AppState {
    game: Mutex<Game>,
    /// Messages for everyone, already serialized to JSON.
    tx: broadcast::Sender<String>,
}

/// What a new player gets besides the broadcasts.
struct Joined {
    player: Player,
    /// The current `spark` (and `bonus`), to send between `welcome` and `players`.
    sparks: Vec<ServerMsg>,
    rx: broadcast::Receiver<String>,
}

impl AppState {
    fn game(&self) -> MutexGuard<'_, Game> {
        self.game.lock().expect("game lock poisoned")
    }

    /// Sends messages to everyone. Call it while holding the game lock, so broadcasts go
    /// out in the same order as the changes they describe.
    fn broadcast(&self, msgs: impl IntoIterator<Item = ServerMsg>) {
        for msg in msgs {
            // An error only means nobody is listening, which is fine.
            let _ = self.tx.send(msg.to_json());
        }
    }

    /// Adds a player and subscribes them to broadcasts.
    ///
    /// Subscribing and copying the sparks happen under the same lock as adding the player,
    /// so the new player receives the `players` message that includes them, and nothing
    /// after it is missed: any later change is broadcast after that `players`.
    fn join(&self, name: &str) -> Result<Joined, JoinError> {
        let mut game = self.game();
        let player = game.add_player(name)?;
        let rx = self.tx.subscribe();
        let sparks = game.sparks_msgs(std::time::Instant::now());
        self.broadcast([game.players_msg()]);
        Ok(Joined { player, sparks, rx })
    }

    /// Removes a player and tells everyone else (Rule 5).
    fn leave(&self, player_id: u64) {
        let mut game = self.game();
        let msg = game.remove_player(player_id);
        self.broadcast([msg]);
    }

    /// Tells everyone, including the sender, where a player's cursor is.
    fn cursor(&self, player_id: u64, x: f64, y: f64) {
        self.broadcast([ServerMsg::Cursor {
            id: player_id,
            x,
            y,
        }]);
    }

    /// Judges a click. When it ends the round, starts the break in its own task, so
    /// moves and joins keep being handled meanwhile, and the round restarts even if
    /// every player leaves during the break.
    fn click(self: &Arc<Self>, player_id: u64, x: f64, y: f64, target: u64) {
        let outcome = {
            let mut game = self.game();
            let outcome = game.click(player_id, x, y, target, std::time::Instant::now());
            self.broadcast(outcome.msgs);
            outcome.round_over
        };
        if outcome {
            let state = Arc::clone(self);
            tokio::spawn(async move {
                sleep(game::BREAK).await;
                let mut game = state.game();
                let msgs = game.start_round(std::time::Instant::now());
                state.broadcast(msgs);
            });
        }
    }

    /// Everything a player needs to catch up after missing broadcasts.
    fn snapshot(&self) -> Vec<String> {
        let game = self.game();
        let mut msgs = game.sparks_msgs(std::time::Instant::now());
        msgs.push(game.players_msg());
        msgs.iter().map(ServerMsg::to_json).collect()
    }
}

/// The game clock: bonus sparks appear and expire on it.
async fn run_ticker(state: Arc<AppState>) {
    let mut ticks = interval(TICK_EVERY);
    loop {
        ticks.tick().await;
        let spawn_bonus = rand::random_bool(BONUS_CHANCE_PER_TICK);
        let mut game = state.game();
        let msgs = game.tick(std::time::Instant::now(), spawn_bonus);
        state.broadcast(msgs);
    }
}

// ---------- HTTP ----------

async fn index() -> Html<&'static str> {
    Html(include_str!("../templates/index.html"))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let spark_test = std::env::var("SPARK_TEST").is_ok_and(|v| v == "1");
    let (tx, _rx) = broadcast::channel(BROADCAST_CAPACITY);
    let state = Arc::new(AppState {
        game: Mutex::new(Game::new(spark_test, std::time::Instant::now())),
        tx,
    });
    tokio::spawn(run_ticker(Arc::clone(&state)));

    let app = Router::new()
        .route("/", get(index))
        .route("/ws", get(ws_handler))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(HOST).await?;
    println!("listening on http://{HOST}");
    if spark_test {
        println!("SPARK_TEST=1: every spark appears at 300, 300, and there are no bonus sparks");
    }
    axum::serve(listener, app).await?;
    Ok(())
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<Arc<AppState>>) -> impl IntoResponse {
    ws.max_message_size(MAX_MESSAGE_SIZE)
        .on_upgrade(|socket| handle_socket(socket, state))
}

// ---------- WebSocket ----------

/// One connection goes through three phases: waiting for `join`, playing, and leaving.
async fn handle_socket(mut socket: WebSocket, state: Arc<AppState>) {
    let Some((player, rx)) = wait_for_join(&mut socket, &state).await else {
        return; // Disconnected or turned away before joining: there's nothing to clean up.
    };
    play(socket, &state, player.id, rx).await;
    state.leave(player.id);
}

/// Phase 1: the connection is not a player yet. It receives nothing except
/// errors until it sends a valid `join`.
///
/// On success the new player has been sent `welcome` and the current sparks;
/// the `players` message that includes them is waiting in their broadcast receiver.
async fn wait_for_join(
    socket: &mut WebSocket,
    state: &AppState,
) -> Option<(Player, broadcast::Receiver<String>)> {
    loop {
        let reply = match next_client_msg(socket).await? {
            Ok(ClientMsg::Join { name }) => match state.join(&name) {
                Ok(Joined { player, sparks, rx }) => {
                    let welcome = ServerMsg::Welcome {
                        id: player.id,
                        color: player.color,
                    };
                    let mut sent = true;
                    for msg in std::iter::once(&welcome).chain(&sparks) {
                        sent = sent && send(socket, msg).await;
                    }
                    if !sent {
                        // Gone right after joining: the player was added, so remove them.
                        state.leave(player.id);
                        return None;
                    }
                    return Some((player, rx));
                }
                Err(JoinError::Full) => {
                    let message = JoinError::Full.message();
                    send(
                        socket,
                        &ServerMsg::Error {
                            message: message.clone(),
                        },
                    )
                    .await;
                    let close = CloseFrame {
                        code: close_code::POLICY,
                        reason: message.into(),
                    };
                    let _ = socket.send(Message::Close(Some(close))).await;
                    return None;
                }
                Err(e) => ServerMsg::Error {
                    message: e.message(),
                },
            },
            Ok(_) => ServerMsg::Error {
                message: "join first".to_string(),
            },
            Err(message) => ServerMsg::Error { message },
        };
        if !send(socket, &reply).await {
            return None;
        }
    }
}

/// Phase 2: the player is in the game.
///
/// The socket is split in two halves, driven together by `tokio::select!`:
/// - the **writer** forwards every broadcast, plus this player's own errors and Pings;
/// - the **reader** handles this player's messages, pings them, and gives up on them
///   when they go quiet.
///
/// When either half ends, `select!` drops the other, and the connection is over.
/// The halves never wait on each other: if this player stops reading and their socket
/// fills up, the writer blocks, but the reader still notices the silence and ends it.
async fn play(
    socket: WebSocket,
    state: &Arc<AppState>,
    player_id: u64,
    mut rx: broadcast::Receiver<String>,
) {
    let (mut sink, mut stream) = socket.split();
    // Messages for this player only. The reader never waits on it (`try_send`).
    let (direct_tx, mut direct_rx) = mpsc::channel::<Message>(32);

    let writer = async {
        loop {
            let msg = tokio::select! {
                Some(msg) = direct_rx.recv() => msg,
                outgoing = rx.recv() => match outgoing {
                    Ok(json) => Message::Text(json.into()),
                    // This player fell behind and missed some broadcasts: send the current
                    // state so they see the same game as everyone else again (Rule 4).
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        for json in state.snapshot() {
                            if sink.send(Message::Text(json.into())).await.is_err() {
                                return;
                            }
                        }
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                },
            };
            if sink.send(msg).await.is_err() {
                return; // Failed to send: the client disconnected.
            }
        }
    };

    let reader = async {
        let mut last_heard = Instant::now();
        let mut last_move: Option<Instant> = None;
        let mut pings = interval_at(Instant::now() + PING_EVERY, PING_EVERY);
        loop {
            tokio::select! {
                frame = stream.next() => {
                    last_heard = Instant::now();
                    let msg = match read_frame(frame) {
                        Frame::Closed => return,
                        Frame::Control => continue,
                        Frame::Msg(msg) => msg,
                    };
                    if let Some(message) = handle_msg(state, player_id, msg, &mut last_move) {
                        let json = ServerMsg::Error { message }.to_json();
                        let _ = direct_tx.try_send(Message::Text(json.into()));
                    }
                }
                _ = pings.tick() => {
                    let _ = direct_tx.try_send(Message::Ping(Default::default()));
                }
                _ = sleep_until(last_heard + IDLE_TIMEOUT) => return,
            }
        }
    };

    tokio::select! {
        _ = writer => {}
        _ = reader => {}
    }
    // Say goodbye properly if the client is still there, but don't wait long for it.
    let _ = timeout(Duration::from_secs(1), sink.close()).await;
}

/// Handles one message from a player who has joined. Returns an error for that player,
/// if the message was invalid (Rule 6).
fn handle_msg(
    state: &Arc<AppState>,
    player_id: u64,
    msg: Result<ClientMsg, String>,
    last_move: &mut Option<Instant>,
) -> Option<String> {
    match msg {
        Err(message) => Some(message),
        Ok(ClientMsg::Join { .. }) => Some("already joined".to_string()),
        Ok(ClientMsg::Move { x, y }) => {
            if let Err(message) = check_on_board(x, y) {
                return Some(message);
            }
            let now = Instant::now();
            if last_move.is_none_or(|t| now.duration_since(t) >= MOVE_MIN_GAP) {
                *last_move = Some(now);
                // `+ 0.0` turns `-0` into `0`, so nobody is sent a negative zero.
                state.cursor(player_id, x + 0.0, y + 0.0);
            }
            None
        }
        Ok(ClientMsg::Click { x, y, spark }) => {
            if let Err(message) = check_on_board(x, y) {
                return Some(message);
            }
            state.click(player_id, x, y, spark);
            None
        }
    }
}

// ---------- Helpers ----------

enum Frame {
    /// A text or binary message: a well-formed `ClientMsg`, or why it isn't one.
    Msg(Result<ClientMsg, String>),
    /// Ping or Pong. tungstenite answers pings by itself.
    Control,
    /// The connection is closed: a Close frame, a network error, or a message over the size limit.
    Closed,
}

fn read_frame(frame: Option<Result<Message, axum::Error>>) -> Frame {
    match frame {
        Some(Ok(Message::Text(text))) => Frame::Msg(
            serde_json::from_str(text.as_str()).map_err(|e| format!("invalid message: {e}")),
        ),
        Some(Ok(Message::Binary(_))) => Frame::Msg(Err("expected a text message".to_string())),
        Some(Ok(Message::Ping(_) | Message::Pong(_))) => Frame::Control,
        Some(Ok(Message::Close(_)) | Err(_)) | None => Frame::Closed,
    }
}

/// Waits for the next message from a connection that hasn't joined yet.
/// `None` means the connection is closed.
async fn next_client_msg(socket: &mut WebSocket) -> Option<Result<ClientMsg, String>> {
    loop {
        match read_frame(socket.recv().await) {
            Frame::Msg(msg) => return Some(msg),
            Frame::Control => {}
            Frame::Closed => return None,
        }
    }
}

/// Sends a message to this connection only. Returns `false` if the connection is gone.
async fn send(socket: &mut WebSocket, msg: &ServerMsg) -> bool {
    socket
        .send(Message::Text(msg.to_json().into()))
        .await
        .is_ok()
}

fn check_on_board(x: f64, y: f64) -> Result<(), String> {
    let on_board = |v: f64| (0.0..=BOARD_SIZE).contains(&v);
    if on_board(x) && on_board(y) {
        Ok(())
    } else {
        Err(format!(
            "position must be inside the board (0-{BOARD_SIZE})"
        ))
    }
}
