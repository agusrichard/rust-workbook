use std::{
    error::Error,
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    response::{Html, IntoResponse},
    routing::get,
};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

/// Board size in pixels. Coordinates go from 0 to this value on both axes.
const BOARD_SIZE: f64 = 600.0;
/// Messages larger than this close the connection (Rule 6).
const MAX_MESSAGE_SIZE: usize = 4 * 1024;
const MAX_NAME_CHARS: usize = 16;
/// Every spark has this radius.
const SPARK_RADIUS: f64 = 18.0;
/// Player colours, handed out in order and starting over after the last one.
const COLORS: [&str; 8] = [
    "#e4572e", "#17bebb", "#ffc914", "#76b041", "#2e86ab", "#a23b72", "#f18f01", "#6a4c93",
];

// ---------- Protocol ----------

/// Messages from the browser to the server.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientMsg {
    Join {
        name: String,
    },
    Move {
        x: f64,
        y: f64,
    },
    Click {
        x: f64,
        y: f64,
        #[allow(dead_code)] // compared with the current spark in Step 6
        spark: u64,
    },
}

/// Messages from the server to the browser.
/// `round_over` arrives in a later step.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ServerMsg<'a> {
    Welcome { id: u64, color: &'static str },
    /// Serializes as `{"type":"spark","id":..,"x":..,"y":..,"r":..}`.
    Spark(&'a Spark),
    Players { players: &'a [Player] },
    Cursor { id: u64, x: f64, y: f64 },
    Error { message: String },
}

impl ServerMsg<'_> {
    fn to_json(&self) -> String {
        serde_json::to_string(self).expect("server messages always serialize")
    }
}

// ---------- Game state ----------

#[derive(Debug, Clone, Serialize)]
struct Player {
    id: u64,
    name: String,
    color: &'static str,
    score: u32,
}

#[derive(Debug, Clone, Serialize)]
struct Spark {
    id: u64,
    x: f64,
    y: f64,
    r: f64,
}

#[derive(Debug)]
struct Game {
    /// Always kept sorted by score (highest first), then by id.
    players: Vec<Player>,
    next_player_id: u64,
    /// The spark players are chasing. `None` during the break between rounds.
    spark: Option<Spark>,
    next_spark_id: u64,
    /// `SPARK_TEST=1`: every spark appears at the centre of the board, for repeatable tests.
    spark_test: bool,
}

impl Game {
    fn new(spark_test: bool) -> Self {
        let mut game = Game {
            players: Vec::new(),
            next_player_id: 1,
            spark: None,
            next_spark_id: 1,
            spark_test,
        };
        game.new_spark();
        game
    }

    /// Replaces the current spark with a new one, placed so the whole spark is on the board.
    fn new_spark(&mut self) -> &Spark {
        let r = SPARK_RADIUS;
        let (x, y) = if self.spark_test {
            (BOARD_SIZE / 2.0, BOARD_SIZE / 2.0)
        } else {
            (
                rand::random_range(r..=BOARD_SIZE - r).round(),
                rand::random_range(r..=BOARD_SIZE - r).round(),
            )
        };
        let id = self.next_spark_id;
        self.next_spark_id += 1;
        self.spark.insert(Spark { id, x, y, r })
    }
}

struct AppState {
    game: Mutex<Game>,
    /// Messages for everyone, already serialized to JSON.
    tx: broadcast::Sender<String>,
}

/// What a new player needs besides the broadcasts: who they are, and the current spark.
struct Joined {
    player: Player,
    spark: Option<Spark>,
    rx: broadcast::Receiver<String>,
}

impl AppState {
    /// Broadcasts the full player list. Call it while holding the game lock,
    /// so `players` messages go out in the same order as the changes they describe.
    fn broadcast_players(&self, game: &Game) {
        let msg = ServerMsg::Players {
            players: &game.players,
        };
        // An error only means nobody is listening, which is fine.
        let _ = self.tx.send(msg.to_json());
    }

    /// Adds a player and subscribes them to broadcasts.
    /// Subscribing and copying the spark happen under the same lock as adding the player,
    /// so the new player receives the `players` message that includes them, and nothing
    /// after it is missed: any later spark change is broadcast after that `players`.
    fn join(&self, name: &str) -> Result<Joined, String> {
        let name = name.trim();
        let chars = name.chars().count();
        if chars == 0 || chars > MAX_NAME_CHARS {
            return Err(format!("name must be 1-{MAX_NAME_CHARS} characters"));
        }

        let mut game = self.game.lock().expect("game lock poisoned");
        let id = game.next_player_id;
        game.next_player_id += 1;
        let player = Player {
            id,
            name: name.to_string(),
            color: COLORS[(id as usize - 1) % COLORS.len()],
            score: 0,
        };
        game.players.push(player.clone());
        game.players
            .sort_by(|a, b| b.score.cmp(&a.score).then(a.id.cmp(&b.id)));

        let rx = self.tx.subscribe();
        let spark = game.spark.clone();
        self.broadcast_players(&game);
        Ok(Joined { player, spark, rx })
    }

    /// Tells everyone, including the sender, where a player's cursor is.
    fn broadcast_cursor(&self, player_id: u64, x: f64, y: f64) {
        let msg = ServerMsg::Cursor {
            id: player_id,
            x,
            y,
        };
        let _ = self.tx.send(msg.to_json());
    }

    /// Removes a player and tells everyone else (Rule 5).
    fn leave(&self, player_id: u64) {
        let mut game = self.game.lock().expect("game lock poisoned");
        game.players.retain(|p| p.id != player_id);
        self.broadcast_players(&game);
    }
}

// ---------- HTTP ----------

async fn index() -> Html<&'static str> {
    Html(include_str!("../templates/index.html"))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let host = "127.0.0.1:3000";
    let spark_test = std::env::var("SPARK_TEST").is_ok_and(|v| v == "1");
    let (tx, _rx) = broadcast::channel(100);
    let app_state = Arc::new(AppState {
        game: Mutex::new(Game::new(spark_test)),
        tx,
    });
    let app = Router::new()
        .route("/", get(index))
        .route("/ws", get(ws_handler))
        .with_state(app_state);

    let listener = tokio::net::TcpListener::bind(host).await?;

    println!("listening on http://{host}");
    if spark_test {
        println!("SPARK_TEST=1: every spark appears at 300, 300");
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
    let Some((player, mut rx)) = wait_for_join(&mut socket, &state).await else {
        return; // Disconnected before joining: there's nothing to clean up.
    };
    play(&mut socket, &state, player.id, &mut rx).await;
    state.leave(player.id);
}

/// Phase 1: the connection is not a player yet. It receives nothing except
/// errors until it sends a valid `join`.
///
/// On success the new player has been sent `welcome` and the current `spark`;
/// the `players` message that includes them is waiting in their broadcast receiver.
async fn wait_for_join(
    socket: &mut WebSocket,
    state: &AppState,
) -> Option<(Player, broadcast::Receiver<String>)> {
    loop {
        let reply = match next_client_msg(socket).await? {
            Ok(ClientMsg::Join { name }) => match state.join(&name) {
                Ok(Joined { player, spark, rx }) => {
                    let welcome = ServerMsg::Welcome {
                        id: player.id,
                        color: player.color,
                    };
                    let mut sent = send(socket, &welcome).await;
                    if let Some(spark) = &spark {
                        sent = sent && send(socket, &ServerMsg::Spark(spark)).await;
                    }
                    if !sent {
                        // Gone right after joining: the player was added, so remove them.
                        state.leave(player.id);
                        return None;
                    }
                    return Some((player, rx));
                }
                Err(message) => ServerMsg::Error { message },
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

/// Phase 2: the player is in the game. Handle their messages and forward every broadcast.
async fn play(
    socket: &mut WebSocket,
    state: &AppState,
    player_id: u64,
    rx: &mut broadcast::Receiver<String>,
) {
    loop {
        tokio::select! {
            // Branch 1: a message from this player
            incoming = next_client_msg(socket) => {
                let Some(incoming) = incoming else {
                    break; // Disconnected
                };
                let problem = match incoming {
                    Ok(ClientMsg::Join { .. }) => Some("already joined".to_string()),
                    Ok(ClientMsg::Move { x, y }) => match check_on_board(x, y) {
                        Ok(()) => {
                            state.broadcast_cursor(player_id, x, y);
                            None
                        }
                        Err(message) => Some(message),
                    },
                    // Step 6 checks the click against the spark.
                    Ok(ClientMsg::Click { x, y, .. }) => check_on_board(x, y).err(),
                    Err(message) => Some(message),
                };
                if let Some(message) = problem
                    && !send(socket, &ServerMsg::Error { message }).await
                {
                    break;
                }
            }

            // Branch 2: a broadcast for everyone, already serialized
            outgoing = rx.recv() => {
                match outgoing {
                    Ok(json) => {
                        if socket.send(Message::Text(json.into())).await.is_err() {
                            break; // Failed to send, client disconnected
                        }
                    }
                    // This player fell behind and missed some broadcasts; skip ahead.
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

// ---------- Helpers ----------

/// Waits for the next message from the browser.
/// - `None`: the connection is closed (Close frame, network error, or a message over the size limit)
/// - `Some(Err(reason))`: the message was invalid; the connection stays open (Rule 6)
/// - `Some(Ok(msg))`: a well-formed message
///
/// Ping and Pong frames are skipped; tungstenite answers pings by itself.
async fn next_client_msg(socket: &mut WebSocket) -> Option<Result<ClientMsg, String>> {
    loop {
        match socket.recv().await? {
            Ok(Message::Text(text)) => {
                return Some(
                    serde_json::from_str(text.as_str())
                        .map_err(|e| format!("invalid message: {e}")),
                );
            }
            Ok(Message::Binary(_)) => {
                return Some(Err("expected a text message".to_string()));
            }
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(Message::Ping(_) | Message::Pong(_)) => {}
        }
    }
}

/// Sends a message to this connection only. Returns `false` if the connection is gone.
async fn send(socket: &mut WebSocket, msg: &ServerMsg<'_>) -> bool {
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
