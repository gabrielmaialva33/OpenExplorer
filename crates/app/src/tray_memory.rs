//! Tray and minimized idle memory release policy (`R1.1`).
//!
//! Tracks how long the main window has been hidden in the system tray or minimized, and after
//! [`TRAY_GPU_RELEASE_TIMEOUT`] (30 s, matching Rune's `release_gpu_when_minimized`) trims
//! non-essential decoded image caches (`thumbs`, `posters`, active `preview`, unused shell icons)
//! while preserving `State::tabs` and `State::panes` intact.

use std::time::{Duration, Instant};

use crate::State;

/// Timeout before GPU/CPU image caches are released while minimized or hidden in the tray.
pub const TRAY_GPU_RELEASE_TIMEOUT: Duration = Duration::from_secs(30);

/// Pure state machine tracking hidden/minimized idle duration before trimming caches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayMemoryState {
    hidden_or_minimized_since: Option<Instant>,
    caches_trimmed: bool,
    needs_icon_resync: bool,
}

impl TrayMemoryState {
    pub const fn new() -> Self {
        Self {
            hidden_or_minimized_since: None,
            caches_trimmed: false,
            needs_icon_resync: false,
        }
    }

    /// Marks the window as hidden in tray or minimized at `now`. Preserves the original start
    /// timestamp if already hidden/minimized so repeated events do not reset the countdown.
    pub fn on_hidden_or_minimized(&mut self, now: Instant) {
        if self.hidden_or_minimized_since.is_none() {
            self.hidden_or_minimized_since = Some(now);
            self.caches_trimmed = false;
        }
    }

    /// Resets the idle timer and trimmed flag when the window is restored or focused.
    pub fn on_restored(&mut self) {
        self.hidden_or_minimized_since = None;
        self.caches_trimmed = false;
        self.needs_icon_resync = false;
    }

    /// Returns `true` once the window has remained hidden/minimized for at least
    /// [`TRAY_GPU_RELEASE_TIMEOUT`] and caches have not yet been trimmed for this idle period.
    pub fn should_trim(&self, now: Instant) -> bool {
        if self.caches_trimmed {
            return false;
        }
        self.hidden_or_minimized_since
            .is_some_and(|since| now.saturating_duration_since(since) >= TRAY_GPU_RELEASE_TIMEOUT)
    }

    /// Records that caches were trimmed for the current hidden/minimized period and flags icon
    /// resync for the next active frame.
    pub fn mark_trimmed(&mut self) {
        if self.hidden_or_minimized_since.is_some() {
            self.caches_trimmed = true;
            self.needs_icon_resync = true;
        }
    }

    /// Consumes the pending icon-resync flag set by [`Self::mark_trimmed`].
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn take_icon_resync(&mut self) -> bool {
        std::mem::take(&mut self.needs_icon_resync)
    }

    /// Returns the remaining duration until the next trim check, `Some(Duration::ZERO)` if
    /// already due, or `None` when restored or already trimmed.
    pub fn next_poll_delay(&self, now: Instant) -> Option<Duration> {
        if self.caches_trimmed {
            return None;
        }
        let since = self.hidden_or_minimized_since?;
        let elapsed = now.saturating_duration_since(since);
        Some(TRAY_GPU_RELEASE_TIMEOUT.saturating_sub(elapsed))
    }

    #[cfg(test)]
    pub fn is_hidden_or_minimized(&self) -> bool {
        self.hidden_or_minimized_since.is_some()
    }

    #[cfg(test)]
    pub fn is_trimmed(&self) -> bool {
        self.caches_trimmed
    }
}

/// Drops non-essential decoded image caches while keeping `s.tabs` and `s.panes` (locations,
/// entries, history, and scroll anchors) intact.
pub fn trim_caches(s: &mut State) {
    s.thumbs.trim(&[]);
    s.thumbs.clear_remote();
    s.thumbs.invalidate_sync();
    s.previews.trim_scrub_memory();
    if !s.batch_rename_shown && s.batch_rename.is_none() {
        s.posters.clear();
    }
    crate::preview::end(s);
    s.icons.trim_memory(Vec::new());
    s.icons_for = [u64::MAX; crate::layout::MAX_PANES];
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Entry, Location, Pane};
    use crate::tabs;

    #[test]
    fn timeout_transitions_from_0s_through_29s_to_30s_and_resets_on_restore() {
        let t0 = Instant::now();
        let mut st = TrayMemoryState::new();
        assert!(!st.is_hidden_or_minimized());
        assert!(!st.should_trim(t0));
        assert_eq!(st.next_poll_delay(t0), None);

        st.on_hidden_or_minimized(t0);
        assert!(st.is_hidden_or_minimized());
        assert!(!st.is_trimmed());
        assert!(!st.should_trim(t0));
        assert_eq!(st.next_poll_delay(t0), Some(TRAY_GPU_RELEASE_TIMEOUT));

        // 29 seconds: still waiting, 1 second left. Repeated hide events keep original t0.
        let t29 = t0 + Duration::from_secs(29);
        st.on_hidden_or_minimized(t29);
        assert!(!st.should_trim(t29));
        assert_eq!(st.next_poll_delay(t29), Some(Duration::from_secs(1)));

        // 30 seconds: trim is due.
        let t30 = t0 + Duration::from_secs(30);
        assert!(st.should_trim(t30));
        assert_eq!(st.next_poll_delay(t30), Some(Duration::ZERO));

        st.mark_trimmed();
        assert!(st.is_trimmed());
        assert!(st.take_icon_resync());
        assert!(!st.take_icon_resync());
        assert!(!st.should_trim(t30 + Duration::from_secs(60)));
        assert_eq!(st.next_poll_delay(t30), None);

        // Restoring resets both timer and trimmed flag.
        st.on_restored();
        assert!(!st.is_hidden_or_minimized());
        assert!(!st.is_trimmed());
        assert!(!st.take_icon_resync());
        assert!(!st.should_trim(t30 + Duration::from_secs(120)));
        assert_eq!(st.next_poll_delay(t30), None);
    }

    #[test]
    fn trim_caches_drops_media_caches_while_keeping_tabs_and_panes_intact() {
        let mut s = crate::init();
        s.posters.start(rune::ImageCache::new(std::sync::Arc::new(|| {})));
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#000"/></svg>"##;
        assert!(s.posters.want("https://example.invalid/poster.jpg"));
        s.posters
            .arrived("https://example.invalid/poster.jpg".into(), Some(svg.to_vec()));

        let folder_a = Location::Mock(vec!["FolderA".into()]);
        let folder_b = Location::Mock(vec!["FolderB".into()]);
        s.panes[0] = Pane::new(folder_a.clone());
        s.panes[0].entries = vec![Entry {
            id: "keep.txt".into(),
            name: "keep.txt".into(),
            is_dir: false,
            size: Some(42),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }];
        s.panes[0].scroll_anchors = vec![rune::ScrollAnchor::new("r:keep.txt", 8.0)];
        s.panes[0].pending_scroll_restore = true;
        s.icons_for[0] = 12;
        tabs::open_new_tab(&mut s, 0, folder_b.clone());
        tabs::select_tab(&mut s, 0, 0);

        let thumb_ver_before = s.thumbs.version();
        trim_caches(&mut s);

        // Closed batch-rename posters were cleared, thumbnail sync invalidated, icons_for reset.
        assert!(s.posters.want("https://example.invalid/poster.jpg"));
        assert!(s.thumbs.version() > thumb_ver_before);
        assert_eq!(s.icons_for, [u64::MAX; crate::layout::MAX_PANES]);

        // Open batch-rename posters are preserved when batch_rename_shown is true.
        s.batch_rename_shown = true;
        assert!(s.posters.want("https://example.invalid/open.jpg"));
        trim_caches(&mut s);
        assert!(!s.posters.want("https://example.invalid/open.jpg"));

        // Preview is closed.
        assert!(s.preview.is_none());
        // Tabs, panes, entries, and scroll anchors remain completely intact.
        assert_eq!(s.tabs[0].items.len(), 2);
        assert_eq!(s.panes[0].loc, folder_a);
        assert_eq!(s.panes[0].entries.len(), 1);
        assert_eq!(s.panes[0].entries[0].id, "keep.txt");
        assert_eq!(
            s.panes[0].scroll_anchors,
            vec![rune::ScrollAnchor::new("r:keep.txt", 8.0)]
        );
        assert!(s.panes[0].pending_scroll_restore);
        assert_eq!(
            s.tabs[0].items[1].pane.as_ref().map(|p| &p.loc),
            Some(&folder_b)
        );
    }
}
