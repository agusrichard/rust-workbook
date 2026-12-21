use std::{error::Error, sync::Arc};

use axum::{
    Router,
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    response::{Html, IntoResponse},
    routing::get,
};
use tokio::sync::broadcast;

struct AppState {
    tx: broadcast::Sender<String>,
}

async fn index() -> Html<&'static str> {
    Html(include_str!("../templates/index.html"))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let host = "127.0.0.1:3000";
    let (tx, _rx) = broadcast::channel(100);
    let app_state = Arc::new(AppState { tx });
    let app = Router::new()
        .route("/", get(index))
        .route("/ws", get(ws_handler))
        .with_state(app_state);

    let listener = tokio::net::TcpListener::bind(host).await?;

    println!("listening on http://{host}");
    axum::serve(listener, app).await?;
    Ok(())
}

async fn ws_handler(ws: WebSocketUpgrade, State(state): State<Arc<AppState>>) -> impl IntoResponse {
    ws.on_upgrade(|socket| handle_socket(socket, state))
}

async fn handle_socket(mut socket: WebSocket, state: Arc<AppState>) {
    let mut rx = state.tx.subscribe();

    loop {
        tokio::select! {
            // Branch 1: Incoming message from this client
            result = socket.recv() => {
                match result {
                    Some(Ok(Message::Text(text))) => {
                        let _ = state.tx.send(format!("echo: {text}"));
                    }
                    Some(Ok(Message::Close(_))) | None => break, // Client disconnected
                    Some(Err(_)) => break, // Connection error
                    _ => {} // Ignore Binary, Ping, Pong
                }
            }

            // Branch 2: Outgoing broadcast message from the server
            result = rx.recv() => {
                match result {
                    Ok(msg) => {
                        if socket.send(Message::Text(msg.into())).await.is_err() {
                            break; // Failed to send, client disconnected
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // Client fell behind on messages; skip missed ones and keep going
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}
