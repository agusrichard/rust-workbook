//! The game rules. Everything here is plain data and logic, with no networking:
//! every method takes the current time and returns the messages to broadcast,
//! so the server stays the single source of truth and the rules can be unit tested.

use std::time::{Duration, Instant};

use serde::Serialize;

use crate::protocol::{BonusView, ServerMsg, SparkView, Winner};

/// Board size in pixels. Coordinates go from 0 to this value on both axes.
pub const BOARD_SIZE: f64 = 600.0;
pub const MAX_NAME_CHARS: usize = 16;
/// A 9th player is turned away.
pub const MAX_PLAYERS: usize = 8;
/// The first player to reach this score wins the round.
pub const WIN_SCORE: u32 = 10;
/// The break between rounds.
pub const BREAK: Duration = Duration::from_secs(3);

/// A spark starts with this radius...
pub const SPARK_R_START: f64 = 30.0;
/// ...and shrinks to this one...
pub const SPARK_R_END: f64 = 10.0;
/// ...over this long.
pub const SPARK_SHRINK: Duration = Duration::from_secs(5);

pub const BONUS_R: f64 = 10.0;
pub const BONUS_POINTS: u32 = 3;
/// A bonus spark disappears this long after it appears.
pub const BONUS_TTL: Duration = Duration::from_secs(2);

/// Player colours, handed out in order and starting over after the last one.
const COLORS: [&str; 8] = [
    "#e4572e", "#17bebb", "#ffc914", "#76b041", "#2e86ab", "#a23b72", "#f18f01", "#6a4c93",
];

#[derive(Debug, Clone, Serialize)]
pub struct Player {
    pub id: u64,
    pub name: String,
    pub color: &'static str,
    pub score: u32,
}

/// The spark everyone is chasing. Worth 1 point.
#[derive(Debug)]
struct Spark {
    id: u64,
    x: u32,
    y: u32,
    born: Instant,
}

impl Spark {
    /// The radius at `now`, from the server's own clock.
    fn radius(&self, now: Instant) -> f64 {
        let age = now.saturating_duration_since(self.born);
        let progress = (age.as_secs_f64() / SPARK_SHRINK.as_secs_f64()).min(1.0);
        SPARK_R_START - (SPARK_R_START - SPARK_R_END) * progress
    }

    fn view(&self, now: Instant) -> SparkView {
        let age = now.saturating_duration_since(self.born);
        SparkView {
            id: self.id,
            x: self.x,
            y: self.y,
            r: round2(self.radius(now)),
            r_min: SPARK_R_END,
            shrink_ms: millis(SPARK_SHRINK.saturating_sub(age)),
        }
    }
}

/// A short-lived, smaller spark worth more points.
#[derive(Debug)]
struct Bonus {
    id: u64,
    x: u32,
    y: u32,
    born: Instant,
}

impl Bonus {
    fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.born) >= BONUS_TTL
    }

    fn view(&self, now: Instant) -> BonusView {
        let age = now.saturating_duration_since(self.born);
        BonusView {
            id: self.id,
            x: self.x,
            y: self.y,
            r: BONUS_R,
            points: BONUS_POINTS,
            ttl_ms: millis(BONUS_TTL.saturating_sub(age)),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum JoinError {
    BadName,
    Full,
}

impl JoinError {
    pub fn message(&self) -> String {
        match self {
            JoinError::BadName => format!("name must be 1-{MAX_NAME_CHARS} characters"),
            JoinError::Full => "game is full".to_string(),
        }
    }
}

/// What a click did.
#[derive(Debug, Default)]
pub struct ClickOutcome {
    /// Messages for everyone, in order. Empty for a miss.
    pub msgs: Vec<ServerMsg>,
    /// The click ended the round: the caller must start the break.
    pub round_over: bool,
}

#[derive(Debug)]
pub struct Game {
    /// Always kept sorted by score (highest first), then by id.
    players: Vec<Player>,
    next_player_id: u64,
    /// `None` during the break between rounds.
    spark: Option<Spark>,
    bonus: Option<Bonus>,
    /// Sparks and bonus sparks share one id sequence, so a click's `spark` field
    /// names exactly one of them.
    next_spark_id: u64,
    /// `SPARK_TEST=1`: every spark appears at the centre of the board and there are no
    /// bonus sparks, so tests are repeatable.
    spark_test: bool,
}

impl Game {
    /// A game with no players and spark 1 already on the board.
    pub fn new(spark_test: bool, now: Instant) -> Self {
        let mut game = Game {
            players: Vec::new(),
            next_player_id: 1,
            spark: None,
            bonus: None,
            next_spark_id: 1,
            spark_test,
        };
        game.new_spark(now);
        game
    }

    pub fn players_msg(&self) -> ServerMsg {
        ServerMsg::Players {
            players: self.players.clone(),
        }
    }

    /// The `spark` and `bonus` messages that describe the board right now.
    /// Empty during the break.
    pub fn sparks_msgs(&self, now: Instant) -> Vec<ServerMsg> {
        let spark = self.spark.as_ref().map(|s| ServerMsg::Spark(s.view(now)));
        let bonus = self.bonus.as_ref().map(|b| ServerMsg::Bonus(b.view(now)));
        spark.into_iter().chain(bonus).collect()
    }

    /// Adds a player with a trimmed name. The caller broadcasts `players_msg` afterwards.
    pub fn add_player(&mut self, name: &str) -> Result<Player, JoinError> {
        let name = name.trim();
        let chars = name.chars().count();
        if chars == 0 || chars > MAX_NAME_CHARS {
            return Err(JoinError::BadName);
        }
        if self.players.len() >= MAX_PLAYERS {
            return Err(JoinError::Full);
        }
        let id = self.next_player_id;
        self.next_player_id += 1;
        let player = Player {
            id,
            name: name.to_string(),
            color: COLORS[(id as usize - 1) % COLORS.len()],
            score: 0,
        };
        self.players.push(player.clone());
        self.sort_players();
        Ok(player)
    }

    /// Removes a player and returns the `players` message for everyone (Rule 5).
    pub fn remove_player(&mut self, player_id: u64) -> ServerMsg {
        self.players.retain(|p| p.id != player_id);
        self.players_msg()
    }

    /// Checks a click against the Scoring rules and applies it.
    ///
    /// The check and the update happen in one call on `&mut self`, which the server only
    /// makes while holding the game lock, so two clicks on the same spark can't both
    /// score (Rule 2). A click aimed at a spark that is gone, or outside its radius,
    /// does nothing (Rule 3).
    pub fn click(
        &mut self,
        player_id: u64,
        x: f64,
        y: f64,
        target: u64,
        now: Instant,
    ) -> ClickOutcome {
        let hit_spark = self
            .spark
            .as_ref()
            .is_some_and(|s| s.id == target && within(x, y, s.x, s.y, s.radius(now)));
        let hit_bonus = self
            .bonus
            .as_ref()
            .is_some_and(|b| b.id == target && !b.expired(now) && within(x, y, b.x, b.y, BONUS_R));
        if !hit_spark && !hit_bonus {
            return ClickOutcome::default();
        }
        let Some(player) = self.players.iter_mut().find(|p| p.id == player_id) else {
            return ClickOutcome::default();
        };

        player.score += if hit_spark { 1 } else { BONUS_POINTS };
        let score = player.score;
        let winner = Winner {
            id: player.id,
            name: player.name.clone(),
        };
        self.sort_players();

        let mut msgs = vec![self.players_msg()];
        if hit_bonus && let Some(bonus) = self.bonus.take() {
            msgs.push(ServerMsg::BonusGone { id: bonus.id });
        }

        if score >= WIN_SCORE {
            self.spark = None;
            if let Some(bonus) = self.bonus.take() {
                msgs.push(ServerMsg::BonusGone { id: bonus.id });
            }
            msgs.push(ServerMsg::RoundOver {
                winner,
                next_round_in_ms: millis(BREAK),
            });
            return ClickOutcome {
                msgs,
                round_over: true,
            };
        }

        if hit_spark {
            msgs.push(ServerMsg::Spark(self.new_spark(now)));
        }
        ClickOutcome {
            msgs,
            round_over: false,
        }
    }

    /// Ends the break: every score goes back to 0 and a new spark appears.
    pub fn start_round(&mut self, now: Instant) -> Vec<ServerMsg> {
        for player in &mut self.players {
            player.score = 0;
        }
        self.sort_players();
        vec![self.players_msg(), ServerMsg::Spark(self.new_spark(now))]
    }

    /// Called a few times per second. Removes a bonus spark whose time is up, and adds a
    /// new one when `spawn_bonus` is true (the caller rolls the dice) and there is a round
    /// in progress with no bonus yet.
    pub fn tick(&mut self, now: Instant, spawn_bonus: bool) -> Vec<ServerMsg> {
        let mut msgs = Vec::new();
        if self.bonus.as_ref().is_some_and(|b| b.expired(now))
            && let Some(bonus) = self.bonus.take()
        {
            msgs.push(ServerMsg::BonusGone { id: bonus.id });
        }
        if spawn_bonus && !self.spark_test && self.spark.is_some() && self.bonus.is_none() {
            msgs.push(ServerMsg::Bonus(self.new_bonus(now)));
        }
        msgs
    }

    fn new_spark(&mut self, now: Instant) -> SparkView {
        let (x, y) = if self.spark_test {
            (300, 300)
        } else {
            random_position(SPARK_R_START)
        };
        let id = self.next_id();
        self.spark
            .insert(Spark {
                id,
                x,
                y,
                born: now,
            })
            .view(now)
    }

    fn new_bonus(&mut self, now: Instant) -> BonusView {
        // Keep it clear of the main spark, so the two never overlap.
        let min_gap = SPARK_R_START + BONUS_R + 10.0;
        let mut position = random_position(BONUS_R);
        for _ in 0..20 {
            let clear = self.spark.as_ref().is_none_or(|s| {
                !within(
                    f64::from(position.0),
                    f64::from(position.1),
                    s.x,
                    s.y,
                    min_gap,
                )
            });
            if clear {
                break;
            }
            position = random_position(BONUS_R);
        }
        let id = self.next_id();
        let (x, y) = position;
        self.bonus
            .insert(Bonus {
                id,
                x,
                y,
                born: now,
            })
            .view(now)
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next_spark_id;
        self.next_spark_id += 1;
        id
    }

    fn sort_players(&mut self) {
        self.players
            .sort_by(|a, b| b.score.cmp(&a.score).then(a.id.cmp(&b.id)));
    }
}

/// Whether `(x, y)` is at most `r` away from the centre `(cx, cy)`.
fn within(x: f64, y: f64, cx: u32, cy: u32, r: f64) -> bool {
    let dx = x - f64::from(cx);
    let dy = y - f64::from(cy);
    dx * dx + dy * dy <= r * r
}

/// A random centre that keeps a circle of radius `r` entirely on the board.
fn random_position(r: f64) -> (u32, u32) {
    let min = r.ceil() as u32;
    let max = (BOARD_SIZE - r).floor() as u32;
    (rand::random_range(min..=max), rand::random_range(min..=max))
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// A test game (spark 1 at 300, 300) with ana (id 1) and budi (id 2).
    fn game() -> (Game, Instant) {
        let now = Instant::now();
        let mut game = Game::new(true, now);
        game.add_player("ana").unwrap();
        game.add_player("budi").unwrap();
        (game, now)
    }

    fn score(game: &Game, id: u64) -> u32 {
        game.players.iter().find(|p| p.id == id).unwrap().score
    }

    fn spark_id(game: &Game) -> Option<u64> {
        game.spark.as_ref().map(|s| s.id)
    }

    #[test]
    fn names_are_trimmed_and_counted_in_characters() {
        let (mut game, _) = game();
        assert_eq!(game.add_player("  cici  ").unwrap().name, "cici");
        assert_eq!(game.add_player("   ").unwrap_err(), JoinError::BadName);
        assert_eq!(
            game.add_player(&"a".repeat(17)).unwrap_err(),
            JoinError::BadName
        );
        // 16 characters, but 48 bytes.
        assert!(game.add_player(&"日".repeat(16)).is_ok());
    }

    #[test]
    fn a_ninth_player_is_turned_away() {
        let (mut game, _) = game();
        for i in 3..=8 {
            game.add_player(&format!("p{i}")).unwrap();
        }
        assert_eq!(game.add_player("ninth").unwrap_err(), JoinError::Full);
        game.remove_player(3);
        assert!(game.add_player("ninth").is_ok());
    }

    #[test]
    fn a_hit_scores_once_and_moves_the_spark() {
        let (mut game, now) = game();
        let outcome = game.click(1, 310.0, 300.0, 1, now);
        assert_eq!(score(&game, 1), 1);
        assert_eq!(spark_id(&game), Some(2));
        assert!(matches!(outcome.msgs[0], ServerMsg::Players { .. }));
        assert!(matches!(
            outcome.msgs[1],
            ServerMsg::Spark(SparkView { id: 2, .. })
        ));

        // budi's click on the same spark arrives a moment later: it misses (Rules 2 and 3).
        let late = game.click(2, 300.0, 300.0, 1, now);
        assert!(late.msgs.is_empty());
        assert_eq!(score(&game, 2), 0);
    }

    #[test]
    fn players_are_sorted_by_score_then_id() {
        let (mut game, now) = game();
        game.click(2, 300.0, 300.0, 1, now);
        let ids: Vec<u64> = game.players.iter().map(|p| p.id).collect();
        assert_eq!(ids, [2, 1]);
    }

    #[test]
    fn a_click_outside_the_radius_misses() {
        let (mut game, now) = game();
        assert!(game.click(1, 331.0, 300.0, 1, now).msgs.is_empty());
        assert!(game.click(1, 300.0, 300.0, 999, now).msgs.is_empty());
        assert_eq!(score(&game, 1), 0);
        assert_eq!(spark_id(&game), Some(1));
    }

    #[test]
    fn the_spark_shrinks_on_the_servers_clock() {
        let (mut game, now) = game();
        let spark = game.spark.as_ref().unwrap();
        assert_eq!(spark.radius(now), 30.0);
        assert_eq!(spark.radius(now + 2500 * MS), 20.0);
        assert_eq!(spark.radius(now + 9000 * MS), 10.0);
        assert_eq!(spark.view(now + 2000 * MS).shrink_ms, 3000);

        // 15 px from the centre: a hit at first, a miss once the spark has shrunk.
        assert!(
            game.click(1, 315.0, 300.0, 1, now + 6000 * MS)
                .msgs
                .is_empty()
        );
        assert!(
            !game
                .click(1, 315.0, 300.0, 1, now + 1000 * MS)
                .msgs
                .is_empty()
        );
    }

    #[test]
    fn reaching_the_winning_score_ends_the_round() {
        let (mut game, now) = game();
        for _ in 0..WIN_SCORE - 1 {
            let id = spark_id(&game).unwrap();
            assert!(!game.click(1, 300.0, 300.0, id, now).round_over);
        }
        let outcome = game.click(1, 300.0, 300.0, spark_id(&game).unwrap(), now);
        assert!(outcome.round_over);
        assert_eq!(spark_id(&game), None);
        assert!(matches!(outcome.msgs[0], ServerMsg::Players { .. }));
        assert!(
            matches!(&outcome.msgs[1], ServerMsg::RoundOver { winner, next_round_in_ms: 3000 } if winner.id == 1)
        );
        assert!(game.sparks_msgs(now).is_empty());

        // During the break every click misses.
        assert!(game.click(2, 300.0, 300.0, 10, now).msgs.is_empty());

        let msgs = game.start_round(now);
        assert!(matches!(msgs[0], ServerMsg::Players { .. }));
        assert!(matches!(
            msgs[1],
            ServerMsg::Spark(SparkView { id: 11, .. })
        ));
        assert_eq!(score(&game, 1), 0);
    }

    #[test]
    fn a_bonus_is_worth_three_points_and_expires() {
        let (mut game, now) = game();
        game.bonus = Some(Bonus {
            id: 2,
            x: 100,
            y: 100,
            born: now,
        });
        game.next_spark_id = 3;

        let outcome = game.click(2, 105.0, 100.0, 2, now + 500 * MS);
        assert_eq!(score(&game, 2), 3);
        assert!(matches!(outcome.msgs[1], ServerMsg::BonusGone { id: 2 }));
        // The main spark is untouched.
        assert_eq!(spark_id(&game), Some(1));
        assert_eq!(outcome.msgs.len(), 2);

        game.bonus = Some(Bonus {
            id: 3,
            x: 100,
            y: 100,
            born: now,
        });
        assert!(
            game.click(1, 100.0, 100.0, 3, now + 2000 * MS)
                .msgs
                .is_empty()
        );
        let msgs = game.tick(now + 2000 * MS, false);
        assert!(matches!(msgs[..], [ServerMsg::BonusGone { id: 3 }]));
        assert!(game.bonus.is_none());
    }

    #[test]
    fn test_mode_has_no_bonus_sparks() {
        let (mut game, now) = game();
        assert!(game.tick(now, true).is_empty());

        let mut random = Game::new(false, now);
        assert!(matches!(random.tick(now, true)[..], [ServerMsg::Bonus(_)]));
        // At most one at a time.
        assert!(random.tick(now, true).is_empty());
    }

    #[test]
    fn random_sparks_stay_on_the_board() {
        let now = Instant::now();
        let mut game = Game::new(false, now);
        for _ in 0..1000 {
            let s = game.new_spark(now);
            for v in [s.x, s.y] {
                assert!((30..=570).contains(&v), "{v}");
            }
            let b = game.new_bonus(now);
            for v in [b.x, b.y] {
                assert!((10..=590).contains(&v), "{v}");
            }
        }
    }
}
