//! The JSON messages that travel over the WebSocket, in both directions.
//! Every message is one text frame holding one JSON object with a `type` field.

use serde::{Deserialize, Serialize};

use crate::game::Player;

/// Messages from the browser to the server. These are requests, never facts (Rule 1).
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    /// Must be the first message on a connection, sent once.
    Join { name: String },
    /// The player's cursor moved on the board.
    Move { x: f64, y: f64 },
    /// The player clicked on the board. `spark` is the id of the spark (or bonus spark)
    /// they were aiming at.
    Click { x: f64, y: f64, spark: u64 },
}

/// Messages from the server to the browser.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    /// Only to the new player, right after a valid `join`.
    Welcome { id: u64, color: &'static str },
    /// A new spark appeared. Serializes as `{"type":"spark","id":..,"x":..,...}`.
    Spark(SparkView),
    /// A bonus spark appeared.
    Bonus(BonusView),
    /// A bonus spark was taken or timed out.
    BonusGone { id: u64 },
    /// The full player list, sorted by score (highest first), then by id.
    Players { players: Vec<Player> },
    /// Where a player's cursor is. Sent to everyone, including that player.
    Cursor { id: u64, x: f64, y: f64 },
    /// Someone reached the winning score. The next round starts after the break.
    RoundOver {
        winner: Winner,
        next_round_in_ms: u64,
    },
    /// Only to the player whose message was invalid.
    Error { message: String },
}

impl ServerMsg {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("server messages always serialize")
    }
}

/// The spark as the browser sees it at the moment the message is sent.
///
/// The spark shrinks from `r` to `r_min` in a straight line over the next `shrink_ms`
/// milliseconds, then stays at `r_min`. The page animates that; the server works out
/// the radius from its own clock when a click arrives.
#[derive(Debug, Serialize)]
pub struct SparkView {
    pub id: u64,
    pub x: u32,
    pub y: u32,
    /// The radius right now.
    pub r: f64,
    pub r_min: f64,
    /// Milliseconds until the radius reaches `r_min`. `0` once it has.
    pub shrink_ms: u64,
}

/// A bonus spark as the browser sees it at the moment the message is sent.
#[derive(Debug, Serialize)]
pub struct BonusView {
    pub id: u64,
    pub x: u32,
    pub y: u32,
    pub r: f64,
    pub points: u32,
    /// Milliseconds until it disappears.
    pub ttl_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Winner {
    pub id: u64,
    pub name: String,
}
