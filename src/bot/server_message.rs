//! Optional notices the inference server attaches to its responses.
//!
//! Any JSON body the server returns — success or error, on every `/v3/*`,
//! `/healthz`, `/paypal/*` and `/creem/*` route — may carry a `message` object:
//!
//! ```text
//! "message": {"level": "warning", "code": "usage_near_limit",
//!             "text": "You have used 6400 of your 8000 requests today (80%)."}
//! ```
//!
//! [`ServerMessages`] shows it to the user as a toast, at most once per `code`
//! per game ([`ServerMessages::reset_each_game`]). The field is advisory: a
//! missing or malformed `message` never affects the response it rides on.

use crate::event_bus::NotifyBus;
use crate::schema::{MjaiEvent, Notification};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::broadcast::{self, error::RecvError};

/// Toast title; the server supplies the body text.
const TITLE: &str = "Online API";
/// Toast id prefix, so a repeated code replaces its toast instead of stacking.
const ID_PREFIX: &str = "server-message:";

/// One `message` object from a server response.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ServerMessage {
    /// `info` / `success` / `warning` / `error`; anything else shows as info.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub level: String,
    /// Stable identifier the client dedupes on (e.g. `usage_near_limit`).
    /// Messages without one share a single slot.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub code: String,
    /// User-facing text, shown verbatim.
    pub text: String,
}

impl ServerMessage {
    /// The usable `message` in a response body, if any. Bodies that aren't a
    /// JSON object, and messages without text, yield `None`.
    pub fn from_body(body: &[u8]) -> Option<Self> {
        #[derive(Deserialize)]
        struct Envelope {
            #[serde(default)]
            message: Option<Value>,
        }
        let envelope: Envelope = serde_json::from_slice(body).ok()?;
        let msg: Self = serde_json::from_value(envelope.message?).ok()?;
        let msg = Self {
            level: msg.level.trim().to_ascii_lowercase(),
            code: msg.code.trim().to_string(),
            text: msg.text.trim().to_string(),
        };
        (!msg.text.is_empty()).then_some(msg)
    }

    fn to_notification(&self) -> Notification {
        match self.level.as_str() {
            "success" => Notification::success(TITLE),
            "warning" | "warn" => Notification::warn(TITLE),
            "error" => Notification::error(TITLE),
            _ => Notification::info(TITLE),
        }
        .body(self.text.as_str())
        .id(format!("{ID_PREFIX}{}", self.code))
    }
}

/// `null` reads as `""`, like an absent key.
fn null_as_empty<'de, D: Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(de)?.unwrap_or_default())
}

/// Shared sink that toasts server messages, each `code` at most once per game.
///
/// Clones share one seen-set, so a code shown from any endpoint is not shown
/// again until [`Self::new_game`]. `Default` drops every message.
#[derive(Clone, Default)]
pub struct ServerMessages {
    inner: Option<Arc<Inner>>,
}

struct Inner {
    tx: NotifyBus,
    seen: Mutex<HashSet<String>>,
}

impl ServerMessages {
    pub fn new(tx: NotifyBus) -> Self {
        Self {
            inner: Some(Arc::new(Inner {
                tx,
                seen: Mutex::new(HashSet::new()),
            })),
        }
    }

    /// Forget which codes were shown, so the next game shows them again.
    pub fn new_game(&self) {
        if let Some(inner) = &self.inner {
            inner
                .seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
        }
    }

    /// Toast the `message` carried by a response body, if any.
    pub fn publish_body(&self, body: &[u8]) {
        if let Some(msg) = ServerMessage::from_body(body) {
            self.publish(&msg);
        }
    }

    /// Toast `msg` unless its code was already shown this game.
    pub fn publish(&self, msg: &ServerMessage) {
        let Some(inner) = &self.inner else {
            return;
        };
        let fresh = inner
            .seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(msg.code.clone());
        if fresh {
            let _ = inner.tx.send(msg.to_notification());
        }
    }

    /// Call [`Self::new_game`] on every `start_game` until `events` closes.
    /// Runs for the whole app, independent of whether a bot is enabled.
    pub async fn reset_each_game(self, mut events: broadcast::Receiver<MjaiEvent>) {
        loop {
            match events.recv().await {
                Ok(MjaiEvent::StartGame { .. }) => self.new_game(),
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event_bus::notify_bus;
    use crate::schema::NotifyLevel;
    use tokio::sync::broadcast::error::TryRecvError;

    const EXAMPLE: &str = r#"{"reaction":null,"message":{"level":"warning","code":"usage_near_limit","text":"You have used 6400 of your 8000 requests today (80%). The limit resets in 5h 12m."}}"#;

    #[test]
    fn parses_the_documented_shape() {
        let msg = ServerMessage::from_body(EXAMPLE.as_bytes()).unwrap();
        assert_eq!(msg.level, "warning");
        assert_eq!(msg.code, "usage_near_limit");
        assert!(msg.text.starts_with("You have used 6400"));
    }

    #[test]
    fn unusable_messages_are_ignored() {
        for body in [
            r#"{"reaction":null}"#,
            r#"{"message":null}"#,
            r#"{"message":"plain string"}"#,
            r#"{"message":{"level":"warning","code":"x"}}"#,
            r#"{"message":{"code":"x","text":"   "}}"#,
            r#"{"message":{"code":"x","text":42}}"#,
            r#"[{"message":{"text":"in an array"}}]"#,
            "not json",
            "",
        ] {
            assert_eq!(ServerMessage::from_body(body.as_bytes()), None, "{body}");
        }
    }

    #[test]
    fn levels_map_to_toast_levels() {
        let level_of = |level: &str| {
            let body = format!(r#"{{"message":{{"level":"{level}","code":"c","text":"t"}}}}"#);
            ServerMessage::from_body(body.as_bytes())
                .unwrap()
                .to_notification()
                .level
        };
        assert_eq!(level_of("warning"), NotifyLevel::Warn);
        assert_eq!(level_of("WARN"), NotifyLevel::Warn);
        assert_eq!(level_of(" Error "), NotifyLevel::Error);
        assert_eq!(level_of("success"), NotifyLevel::Success);
        assert_eq!(level_of("info"), NotifyLevel::Info);
        assert_eq!(level_of(""), NotifyLevel::Info);
        assert_eq!(level_of("critical"), NotifyLevel::Info);
    }

    /// Servers that serialize unset optionals as `null` still get their notice
    /// shown; whitespace around fields is not significant.
    #[test]
    fn null_fields_and_padding_are_normalized() {
        let msg = ServerMessage::from_body(
            br#"{"message":{"level":null,"code":null,"text":"  Maintenance at 03:00 UTC.  "}}"#,
        )
        .unwrap();
        assert_eq!((msg.level.as_str(), msg.code.as_str()), ("", ""));
        assert_eq!(msg.text, "Maintenance at 03:00 UTC.");

        let msg = ServerMessage::from_body(
            br#"{"message":{"level":" warning ","code":"  usage_near_limit ","text":"t"}}"#,
        )
        .unwrap();
        assert_eq!(msg.level, "warning");
        assert_eq!(
            msg.to_notification().id.as_deref(),
            Some("server-message:usage_near_limit")
        );
    }

    #[test]
    fn toast_carries_the_text_and_a_code_keyed_id() {
        let note = ServerMessage::from_body(EXAMPLE.as_bytes())
            .unwrap()
            .to_notification();
        assert_eq!(note.title, TITLE);
        assert!(note.body.unwrap().starts_with("You have used 6400"));
        assert_eq!(note.id.as_deref(), Some("server-message:usage_near_limit"));
        assert!(!note.sticky);
    }

    #[test]
    fn each_code_shows_once_per_game() {
        let tx = notify_bus();
        let mut rx = tx.subscribe();
        let messages = ServerMessages::new(tx);
        let clone = messages.clone();

        messages.publish_body(EXAMPLE.as_bytes());
        // Same code, new numbers, through a clone (another endpoint): suppressed.
        clone.publish_body(
            br#"{"message":{"level":"warning","code":"usage_near_limit","text":"6500 of 8000"}}"#,
        );
        // A different code still shows.
        clone.publish_body(
            br#"{"message":{"level":"error","code":"usage_limit_reached","text":"8000 of 8000"}}"#,
        );

        assert_eq!(rx.try_recv().unwrap().level, NotifyLevel::Warn);
        assert_eq!(rx.try_recv().unwrap().level, NotifyLevel::Error);
        assert_eq!(rx.try_recv().unwrap_err(), TryRecvError::Empty);

        messages.new_game();
        clone.publish_body(EXAMPLE.as_bytes());
        assert_eq!(
            rx.try_recv().unwrap().id.as_deref(),
            Some("server-message:usage_near_limit")
        );
    }

    /// Without a code there is nothing stable to dedupe on — text with a live
    /// counter would toast on every decision — so codeless messages share one
    /// slot.
    #[test]
    fn codeless_messages_share_one_slot() {
        let tx = notify_bus();
        let mut rx = tx.subscribe();
        let messages = ServerMessages::new(tx);

        messages.publish_body(br#"{"message":{"text":"6400 of 8000 used."}}"#);
        messages.publish_body(br#"{"message":{"text":"6401 of 8000 used."}}"#);

        let note = rx.try_recv().unwrap();
        assert_eq!(note.level, NotifyLevel::Info);
        assert_eq!(note.id.as_deref(), Some("server-message:"));
        assert_eq!(rx.try_recv().unwrap_err(), TryRecvError::Empty);
    }

    /// `start_game` starts a new dedup window; other events don't.
    #[tokio::test]
    async fn every_start_game_resets_the_seen_codes() {
        let notify = notify_bus();
        let mut rx = notify.subscribe();
        let messages = ServerMessages::new(notify);
        let events = crate::event_bus::mjai_bus();
        let task = tokio::spawn(messages.clone().reset_each_game(events.subscribe()));

        messages.publish_body(EXAMPLE.as_bytes());
        events.send(MjaiEvent::EndKyoku).unwrap();
        events
            .send(MjaiEvent::StartGame {
                names: vec!["a".into(), "b".into(), "c".into(), "d".into()],
                kyoku_first: None,
                aka_flag: None,
                id: Some(0),
                num_players: 4,
                game_meta: None,
            })
            .unwrap();
        // Closing the bus ends the loop once it has drained both events.
        drop(events);
        task.await.unwrap();
        messages.publish_body(EXAMPLE.as_bytes());

        let shown = std::iter::from_fn(|| rx.try_recv().ok()).count();
        assert_eq!(shown, 2, "once before and once after start_game");
    }

    #[test]
    fn default_sink_drops_messages() {
        let messages = ServerMessages::default();
        messages.publish_body(EXAMPLE.as_bytes());
        messages.new_game();
    }
}
