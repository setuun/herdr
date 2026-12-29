//! sirmedia: leave a machine that went away instead of showing its frozen screen.
//!
//! The phone app on term always opens herdr on the machine used last. With the laptop off that
//! was a frozen page, both at startup and when the laptop went to sleep in the middle of a
//! session (2026-12-29). The client now moves to another machine by itself and returns when the
//! preferred one is back, unless the user has started working in the meantime. Automatic moves
//! never touch the stored selection.

use std::time::{Duration, Instant};

use super::ClientEndpointId;

/// Counted from the moment the connection is known to be lost, so a short network blip
/// reconnects without a visible change of machine.
const OUTAGE_GRACE: Duration = Duration::from_secs(5);

/// A machine that has not been connected yet answered the probe at startup, but SSH can take
/// a while (7 s seen on a busy laptop). Moving away and back at once would only flicker.
const FIRST_CONNECT_GRACE: Duration = Duration::from_secs(15);

#[derive(Debug, Default)]
pub(crate) struct SelectionFallback {
    /// The machine the user chose, while the client shows another one on its own account.
    preferred: Option<ClientEndpointId>,
    /// The user typed or clicked since the automatic move.
    touched: bool,
    outage_since: Option<Instant>,
    /// The selected machine has been online since it was selected.
    connected: bool,
}

impl SelectionFallback {
    /// The client did not even start on `preferred`.
    pub(crate) fn started_away_from(preferred: Option<ClientEndpointId>) -> Self {
        Self {
            preferred,
            ..Self::default()
        }
    }

    pub(crate) fn user_input(&mut self) {
        self.touched = true;
    }

    /// Called for every activation. Returns whether the selection may be stored: activating the
    /// machine an automatic move already selected is not a decision of the user.
    pub(crate) fn activation_is_user_choice(
        &mut self,
        selected: &ClientEndpointId,
        activated: &ClientEndpointId,
    ) -> bool {
        if self.preferred.is_some() && selected == activated {
            return false;
        }
        *self = Self::default();
        true
    }

    /// The machine to move to now, if any. `candidates` are in order of preference.
    pub(crate) fn next_move(
        &mut self,
        now: Instant,
        selected: &ClientEndpointId,
        candidates: &[ClientEndpointId],
        online: impl Fn(&ClientEndpointId) -> bool,
    ) -> Option<ClientEndpointId> {
        let returning = self
            .preferred
            .clone()
            .filter(|preferred| preferred != selected && online(preferred));
        if online(selected) {
            self.outage_since = None;
            self.connected = true;
            if self.touched || returning.is_none() {
                return None;
            }
            self.preferred = None;
            return returning;
        }

        let since = *self.outage_since.get_or_insert(now);
        let grace = if self.connected {
            OUTAGE_GRACE
        } else {
            FIRST_CONNECT_GRACE
        };
        if now.saturating_duration_since(since) < grace {
            return None;
        }
        if returning.is_some() {
            *self = Self::default();
            return returning;
        }
        let next = candidates
            .iter()
            .find(|candidate| *candidate != selected && online(candidate))?
            .clone();
        self.preferred.get_or_insert_with(|| selected.clone());
        self.touched = false;
        self.outage_since = None;
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::endpoint::ProfileId;

    fn machine(digit: char) -> ClientEndpointId {
        ClientEndpointId::Ssh(ProfileId::parse(digit.to_string().repeat(32)).unwrap())
    }

    struct Fixture {
        fallback: SelectionFallback,
        dev: ClientEndpointId,
        laptop: ClientEndpointId,
        start: Instant,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                fallback: SelectionFallback {
                    connected: true,
                    ..SelectionFallback::default()
                },
                dev: machine('a'),
                laptop: machine('b'),
                start: Instant::now(),
            }
        }

        fn step(
            &mut self,
            seconds: u64,
            selected: &ClientEndpointId,
            online: &[&ClientEndpointId],
        ) -> Option<ClientEndpointId> {
            let candidates = [
                self.dev.clone(),
                self.laptop.clone(),
                ClientEndpointId::Local,
            ];
            self.fallback.next_move(
                self.start + Duration::from_secs(seconds),
                selected,
                &candidates,
                |endpoint| online.contains(&endpoint),
            )
        }
    }

    const LOCAL: ClientEndpointId = ClientEndpointId::Local;

    #[test]
    fn lost_machine_is_left_after_the_grace_and_resumed_when_untouched() {
        let mut f = Fixture::new();
        let (dev, laptop) = (f.dev.clone(), f.laptop.clone());
        assert_eq!(f.step(0, &laptop, &[&dev, &laptop, &LOCAL]), None);
        assert_eq!(f.step(1, &laptop, &[&dev, &LOCAL]), None);
        assert_eq!(f.step(5, &laptop, &[&dev, &LOCAL]), None);
        assert_eq!(f.step(6, &laptop, &[&dev, &LOCAL]), Some(dev.clone()));
        assert!(!f.fallback.activation_is_user_choice(&dev, &dev));
        assert_eq!(f.step(60, &dev, &[&dev, &LOCAL]), None);
        assert_eq!(
            f.step(61, &dev, &[&dev, &laptop, &LOCAL]),
            Some(laptop.clone())
        );
        assert!(f.fallback.activation_is_user_choice(&laptop, &laptop));
        assert_eq!(f.step(62, &laptop, &[&dev, &laptop, &LOCAL]), None);
    }

    #[test]
    fn slow_first_connection_gets_more_time() {
        let mut f = Fixture::new();
        f.fallback = SelectionFallback::default();
        let (dev, laptop) = (f.dev.clone(), f.laptop.clone());
        assert_eq!(f.step(0, &laptop, &[&dev]), None);
        assert_eq!(f.step(14, &laptop, &[&dev]), None);
        assert_eq!(f.step(15, &laptop, &[&dev]), Some(dev));
    }

    #[test]
    fn short_blip_does_not_move() {
        let mut f = Fixture::new();
        let (dev, laptop) = (f.dev.clone(), f.laptop.clone());
        assert_eq!(f.step(0, &laptop, &[&dev]), None);
        assert_eq!(f.step(4, &laptop, &[&dev, &laptop]), None);
        assert_eq!(f.step(8, &laptop, &[&dev]), None, "the grace starts again");
    }

    #[test]
    fn user_input_keeps_the_fallback_machine() {
        let mut f = Fixture::new();
        let (dev, laptop) = (f.dev.clone(), f.laptop.clone());
        f.step(0, &laptop, &[&dev]);
        assert_eq!(f.step(5, &laptop, &[&dev]), Some(dev.clone()));
        f.fallback.user_input();
        assert_eq!(f.step(20, &dev, &[&dev, &laptop]), None);
        // Losing the fallback machine as well returns to the preferred one.
        assert_eq!(f.step(30, &dev, &[&laptop]), None);
        assert_eq!(f.step(35, &dev, &[&laptop]), Some(laptop));
    }

    #[test]
    fn local_is_the_last_resort() {
        let mut f = Fixture::new();
        let laptop = f.laptop.clone();
        f.step(0, &laptop, &[&LOCAL]);
        assert_eq!(f.step(5, &laptop, &[&LOCAL]), Some(LOCAL));
        assert_eq!(f.step(9, &LOCAL, &[&LOCAL]), None);
    }

    #[test]
    fn nothing_online_keeps_waiting() {
        let mut f = Fixture::new();
        let (dev, laptop) = (f.dev.clone(), f.laptop.clone());
        f.step(0, &laptop, &[]);
        assert_eq!(f.step(50, &laptop, &[]), None);
        assert_eq!(f.step(51, &laptop, &[&dev]), Some(dev));
    }

    #[test]
    fn choosing_another_machine_ends_the_fallback() {
        let mut f = Fixture::new();
        let (dev, laptop) = (f.dev.clone(), f.laptop.clone());
        f.fallback = SelectionFallback::started_away_from(Some(laptop.clone()));
        assert!(!f.fallback.activation_is_user_choice(&dev, &dev));
        assert!(f.fallback.activation_is_user_choice(&dev, &LOCAL));
        assert_eq!(f.step(1, &LOCAL, &[&dev, &laptop, &LOCAL]), None);
    }
}
