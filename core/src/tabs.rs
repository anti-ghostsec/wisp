//! When a tab in the background is unloaded to save memory.

use std::time::Duration;

/// Whether a tab goes, left `idle` ago (or since it stopped playing, if
/// that was later), with `suspend_tabs_after_minutes` at `minutes` (0 =
/// never). The tab being shown stays, and so does one that's `busy`:
/// playing something.
pub fn should_unload(minutes: u32, idle: Duration, shown: bool, busy: bool) -> bool {
    minutes > 0 && !shown && !busy && idle > Duration::from_secs(u64::from(minutes) * 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tabs_left_long_enough_ago_go() {
        let min = |n: u64| Duration::from_secs(n * 60);
        assert!(should_unload(15, min(16), false, false));
        assert!(!should_unload(15, min(1), false, false));
        assert!(!should_unload(15, min(15), false, false));
        // Shown, playing, or never to be unloaded.
        assert!(!should_unload(15, min(600), true, false));
        assert!(!should_unload(15, min(600), false, true));
        assert!(!should_unload(0, min(600), false, false));
    }
}
