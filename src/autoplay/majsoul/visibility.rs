//! Whether the page autoplay acts on is hidden, and when to tell the user.
//!
//! A minimized window or a background tab renders almost no frames, so the
//! client's per-kyoku count of frames with cursor movement collapses while
//! autoplay keeps acting. The pointer recorder reports `document.hidden`;
//! [`HiddenWatch`] turns that into one OS notification per hidden spell.

/// A spell shorter than this is a glance away.
pub const ALERT_AFTER_MS: f64 = 3_000.0;

#[derive(Debug, Default)]
pub struct HiddenWatch {
    since: Option<f64>,
    alerted: bool,
    /// The bound tab the current spell belongs to.
    tab: Option<String>,
}

impl HiddenWatch {
    pub fn on_state(&mut self, hidden: bool, now_ms: f64) {
        if hidden {
            self.since.get_or_insert(now_ms);
        } else {
            self.since = None;
            self.alerted = false;
            self.tab = None;
        }
    }

    /// The tab autoplay is bound to now. A spell ends when that tab is gone
    /// (closed while hidden, it never reports visible) or another took its
    /// place (whose own next report starts a new spell).
    pub fn on_bound(&mut self, bound: Option<&str>, now_ms: f64) {
        if self.since.is_none() {
            return;
        }
        match (bound, self.tab.as_deref()) {
            (None, _) => self.on_state(false, now_ms),
            (Some(b), Some(t)) if b != t => self.on_state(false, now_ms),
            (Some(b), None) => self.tab = Some(b.to_string()),
            (Some(_), Some(_)) => {}
        }
    }

    pub fn hidden(&self) -> bool {
        self.since.is_some()
    }

    /// Hidden long enough and not yet alerted: worth checking whether
    /// autoplay is acting.
    pub fn due(&self, now_ms: f64) -> bool {
        !self.alerted && self.since.is_some_and(|t| now_ms - t >= ALERT_AFTER_MS)
    }

    /// `true` once per hidden spell: the first time it is [`due`](Self::due)
    /// while `armed`.
    pub fn take_alert(&mut self, armed: bool, now_ms: f64) -> bool {
        if armed && self.due(now_ms) {
            self.alerted = true;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alerts_once_per_spell_after_the_grace() {
        let mut w = HiddenWatch::default();
        w.on_state(true, 0.0);
        w.on_state(true, 1_000.0);
        assert!(!w.take_alert(true, 2_999.0));
        assert!(w.take_alert(true, 3_000.0));
        assert!(!w.take_alert(true, 60_000.0));
        w.on_state(false, 61_000.0);
        w.on_state(true, 62_000.0);
        assert!(!w.take_alert(true, 64_000.0));
        assert!(w.take_alert(true, 65_000.0));
    }

    #[test]
    fn waits_until_autoplay_is_acting() {
        let mut w = HiddenWatch::default();
        w.on_state(true, 0.0);
        assert!(w.due(10_000.0));
        assert!(!w.take_alert(false, 10_000.0));
        assert!(w.take_alert(true, 20_000.0));
        assert!(!w.due(20_000.0));
    }

    #[test]
    fn a_closed_or_replaced_tab_ends_the_spell() {
        let mut w = HiddenWatch::default();
        w.on_state(true, 0.0);
        w.on_bound(Some("a"), 0.0);
        assert!(w.take_alert(true, 3_000.0));
        // Rebound to another hidden tab: it gets its own alert.
        w.on_bound(Some("b"), 4_000.0);
        assert!(!w.hidden());
        w.on_state(true, 4_500.0);
        w.on_bound(Some("b"), 4_500.0);
        assert!(w.take_alert(true, 7_500.0));
        // Closed while hidden: no alert carries over to the next tab.
        w.on_bound(None, 8_000.0);
        assert!(!w.hidden());
        w.on_state(true, 9_000.0);
        assert!(!w.take_alert(true, 10_000.0));
    }

    #[test]
    fn a_short_glance_is_ignored() {
        let mut w = HiddenWatch::default();
        w.on_state(true, 0.0);
        w.on_state(false, 2_000.0);
        assert!(!w.take_alert(true, 10_000.0));
    }
}
