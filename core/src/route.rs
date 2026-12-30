//! Whether pages may load yet: only once the engine has the route's
//! settings (the proxy, Tor's among them) exactly as Wisp asked for them.
//! A setting the engine refused, or that reads back as something else,
//! leaves the gate shut: a page is never loaded around the route.

use std::collections::BTreeMap;

/// Settings by name, with their values as text.
pub type Settings = BTreeMap<String, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    /// The engine hasn't confirmed the route's settings yet.
    Waiting,
    /// It has them all.
    Open,
    /// It doesn't have them, and said so.
    Failed,
}

pub struct RouteGate {
    state: Gate,
    /// Counts the times settings were given, so only the newest one's
    /// outcome counts.
    turn: u64,
    wanted: Settings,
}

impl Default for RouteGate {
    fn default() -> Self {
        RouteGate { state: Gate::Waiting, turn: 0, wanted: Settings::new() }
    }
}

impl RouteGate {
    pub fn state(&self) -> Gate {
        self.state
    }

    /// The route is about to change: nothing loads until the new one's
    /// settings are confirmed, and outcomes still on their way don't count.
    pub fn shut(&mut self) {
        self.turn += 1;
        self.state = Gate::Waiting;
    }

    /// The engine is being given `wanted`. The gate stays open only if those
    /// are the settings already confirmed. What comes back goes to `settle`,
    /// with the number returned here.
    pub fn begin(&mut self, wanted: Settings) -> u64 {
        self.turn += 1;
        if self.state != Gate::Open || self.wanted != wanted {
            self.state = Gate::Waiting;
        }
        self.wanted = wanted;
        self.turn
    }

    /// The settings as the engine has them now (`None`: it didn't say).
    /// Returns the names of those that aren't as asked for.
    pub fn settle(&mut self, turn: u64, now: Option<&Settings>) -> Vec<String> {
        if turn != self.turn {
            return Vec::new();
        }
        let wrong: Vec<String> =
            self.wanted.iter().filter(|(name, value)| now.and_then(|n| n.get(*name)) != Some(value)).map(|(name, _)| name.clone()).collect();
        self.state = if wrong.is_empty() && !self.wanted.is_empty() { Gate::Open } else { Gate::Failed };
        wrong
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(list: &[(&str, &str)]) -> Settings {
        list.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn opens_only_once_every_setting_is_confirmed() {
        let tor = settings(&[("proxy.type", "1"), ("proxy.failover_direct", "false")]);
        let mut gate = RouteGate::default();
        assert_eq!(gate.state(), Gate::Waiting);
        let turn = gate.begin(tor.clone());
        assert_eq!(gate.state(), Gate::Waiting);
        assert!(gate.settle(turn, Some(&tor)).is_empty());
        assert_eq!(gate.state(), Gate::Open);
    }

    #[test]
    fn a_refused_missing_or_unanswered_setting_keeps_it_shut() {
        let tor = settings(&[("proxy.type", "1"), ("proxy.failover_direct", "false")]);
        for (now, wrong) in [
            (Some(settings(&[("proxy.type", "5"), ("proxy.failover_direct", "false")])), vec!["proxy.type"]),
            (Some(settings(&[("proxy.type", "1")])), vec!["proxy.failover_direct"]),
            (None, vec!["proxy.failover_direct", "proxy.type"]),
        ] {
            let mut gate = RouteGate::default();
            let turn = gate.begin(tor.clone());
            assert_eq!(gate.settle(turn, now.as_ref()), wrong);
            assert_eq!(gate.state(), Gate::Failed);
            // Trying again can still open it.
            let turn = gate.begin(tor.clone());
            assert_eq!(gate.state(), Gate::Waiting);
            gate.settle(turn, Some(&tor));
            assert_eq!(gate.state(), Gate::Open);
        }
        // Nothing asked for is nothing confirmed.
        let mut gate = RouteGate::default();
        let turn = gate.begin(Settings::new());
        gate.settle(turn, Some(&tor));
        assert_eq!(gate.state(), Gate::Failed);
    }

    #[test]
    fn an_older_outcome_never_opens_it() {
        let (direct, tor) = (settings(&[("proxy.type", "5")]), settings(&[("proxy.type", "1")]));
        let mut gate = RouteGate::default();
        let first = gate.begin(direct.clone());
        let second = gate.begin(tor.clone());
        gate.settle(first, Some(&direct));
        assert_eq!(gate.state(), Gate::Waiting);
        gate.settle(second, Some(&tor));
        assert_eq!(gate.state(), Gate::Open);
        // The same settings again (another setting changed) don't shut it...
        let again = gate.begin(tor.clone());
        assert_eq!(gate.state(), Gate::Open);
        // ...a change of route does, whatever is still on its way.
        gate.shut();
        gate.settle(again, Some(&tor));
        assert_eq!(gate.state(), Gate::Waiting);
    }

    #[test]
    fn settings_lost_later_shut_it_again() {
        let tor = settings(&[("proxy.type", "1")]);
        let mut gate = RouteGate::default();
        let turn = gate.begin(tor.clone());
        gate.settle(turn, Some(&tor));
        let turn = gate.begin(tor);
        gate.settle(turn, Some(&settings(&[("proxy.type", "5")])));
        assert_eq!(gate.state(), Gate::Failed);
    }
}
