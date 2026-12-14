//! Which of the two tracks the picture shows (the View > Original track / Second track toggles).
//! Pure rules, so they can be tested without a window. Nothing here is saved.

/// The tracks that are really drawn: a track that is hidden but whose only companion is missing
/// (or hidden too) is drawn anyway, so a loaded track is never left without a picture.
pub fn visible(shown: [bool; 2], loaded: [bool; 2]) -> [bool; 2] {
    let mut v = [0, 1].map(|i| shown[i] || !loaded[1 - i]);
    if loaded[0] && loaded[1] && !v[0] && !v[1] {
        v = [true, true];
    }
    v
}

/// Hiding `track` is allowed: it is loaded and shown, and the other track is loaded and shown.
pub fn can_hide(shown: [bool; 2], loaded: [bool; 2], track: usize) -> bool {
    let v = visible(shown, loaded);
    loaded[track] && v[track] && loaded[1 - track] && v[1 - track]
}

/// Flips `track`: shows it when hidden, hides it when allowed. Returns whether anything changed.
pub fn toggle(shown: &mut [bool; 2], loaded: [bool; 2], track: usize) -> bool {
    if !loaded[track] {
        return false;
    }
    if !visible(*shown, loaded)[track] {
        shown[track] = true;
        true
    } else if can_hide(*shown, loaded, track) {
        shown[track] = false;
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hide_and_show() {
        let loaded = [true, true];
        let mut s = [true, true];
        assert!(toggle(&mut s, loaded, 0));
        assert_eq!(s, [false, true]);
        assert!(toggle(&mut s, loaded, 0));
        assert_eq!(s, [true, true]);
    }

    #[test]
    fn last_visible_track_stays() {
        let loaded = [true, true];
        let mut s = [false, true];
        assert!(!can_hide(s, loaded, 1));
        assert!(!toggle(&mut s, loaded, 1));
        assert_eq!(s, [false, true]);
        // Showing the other one makes hiding this one possible.
        assert!(toggle(&mut s, loaded, 0));
        assert!(toggle(&mut s, loaded, 1));
        assert_eq!(s, [true, false]);
    }

    #[test]
    fn single_loaded_track_cannot_be_hidden() {
        for loaded in [[true, false], [false, true]] {
            let t = if loaded[0] { 0 } else { 1 };
            let mut s = [true, true];
            assert!(!can_hide(s, loaded, t));
            assert!(!toggle(&mut s, loaded, t));
            assert_eq!(s, [true, true]);
            // An unloaded track is never toggled.
            assert!(!toggle(&mut s, loaded, 1 - t));
        }
    }

    #[test]
    fn stale_hidden_flag_does_not_hide_the_only_track() {
        // The original was hidden, then the second track went away: the original is drawn.
        assert_eq!(visible([false, true], [true, false]), [true, true]);
        // The second track opened again: it shows, the original stays hidden only if it was.
        assert_eq!(visible([false, true], [true, true]), [false, true]);
        // Both flags false with both loaded can't happen, but never gives an empty picture.
        assert_eq!(visible([false, false], [true, true]), [true, true]);
    }
}
