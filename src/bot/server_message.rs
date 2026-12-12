//! Optional notices the inference server attaches to its responses.
//!
//! Any JSON body the server returns — success or error, on every `/v3/*`,
//! `/healthz` and `/paypal/*` route — may carry a `message` object:
//!
//! ```text
//! "message": {"level": "warning", "code": "usage_near_limit",
//!             "text": "You have used 6400 of your 8000 requests today (80%)."}
//! ```
//!
//! [`ServerMessages`] shows it to the user as a toast, at most once per `code`
//! per game. The field is advisory: a missing or malformed `message` never
//! affects the response it rides on.

use crate::event_bus::NotifyBus;
use crate::schema::Notification;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

/// Toast title; the server supplies the body text.
const TITLE: &str = "Online API";
/// Toast id prefix, so a repeated code replaces its toast instead of stacking.
const ID_PREFIX: &str = "server-message:";

/// One `message` object from a server response.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ServerMessage {
    /// `info` / `success` / `warning` / `error`; anything else shows as info.
    #[serde(default)]
    pub level: String,
    /// Stable identifier the client dedupes on (e.g. `usage_near_limit`).
    #[serde(default)]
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
        (!msg.text.trim().is_empty()).then_some(msg)
    }

    fn dedup_key(&self) -> &str {
        if self.code.is_empty() {
            &self.text
        } else {
            &self.code
        }
    }

    fn to_notification(&self) -> Notification {
        let note = match self.level.trim().to_ascii_lowercase().as_str() {
            "success" => Notification::success(TITLE),
            "warning" | "warn" => Notification::warn(TITLE),
            "error" => Notification::error(TITLE),
            _ => Notification::info(TITLE),
        }
        .body(self.text.trim());
        if self.code.is_empty() {
            note
        } else {
            note.id(format!("{ID_PREFIX}{}", self.code))
        }
    }
}

/// Shared sink that toasts server messages, each `code` at most once per game
/// (a message without a code dedupes on its text).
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
            .insert(msg.dedup_key().to_string());
        if fresh {
            let _ = inner.tx.send(msg.to_notification());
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
            ServerMessage {
                level: level.into(),
                code: "c".into(),
                text: "t".into(),
            }
            .to_notification()
            .level
        };
        assert_eq!(level_of("warning"), NotifyLevel::Warn);
        assert_eq!(level_of("WARN"), NotifyLevel::Warn);
        assert_eq!(level_of("error"), NotifyLevel::Error);
        assert_eq!(level_of("success"), NotifyLevel::Success);
        assert_eq!(level_of("info"), NotifyLevel::Info);
        assert_eq!(level_of(""), NotifyLevel::Info);
        assert_eq!(level_of("critical"), NotifyLevel::Info);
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

    #[test]
    fn codeless_messages_dedupe_on_text_and_carry_no_id() {
        let tx = notify_bus();
        let mut rx = tx.subscribe();
        let messages = ServerMessages::new(tx);
        let body = br#"{"message":{"text":"Scheduled maintenance at 03:00 UTC."}}"#;

        messages.publish_body(body);
        messages.publish_body(body);

        let note = rx.try_recv().unwrap();
        assert_eq!(note.level, NotifyLevel::Info);
        assert_eq!(note.id, None);
        assert_eq!(rx.try_recv().unwrap_err(), TryRecvError::Empty);
    }

    #[test]
    fn default_sink_drops_messages() {
        let messages = ServerMessages::default();
        messages.publish_body(EXAMPLE.as_bytes());
        messages.new_game();
    }
}
