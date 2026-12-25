//! Where a window is, from what Accessibility reports about it.

/// The attributes read; `None` where the program gave no answer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Frame {
    /// Whether we have the Accessibility permission.
    pub trusted: bool,
    pub minimised: Option<bool>,
    /// Top-left in points, origin at the top-left of the main display.
    pub position: Option<(f64, f64)>,
    /// Width and height in points.
    pub size: Option<(f64, f64)>,
}

/// `(x, y, width, height)` in points of a window that is on screen.
#[must_use]
#[allow(clippy::cast_possible_truncation)] // screen coordinates fit i32
pub fn rect(frame: Frame) -> Option<(i32, i32, i32, i32)> {
    if !frame.trusted || frame.minimised == Some(true) {
        return None;
    }
    let (x, y) = frame.position?;
    let (w, h) = frame.size?;
    let (w, h) = (w.round() as i32, h.round() as i32);
    (w > 0 && h > 0).then_some((x.round() as i32, y.round() as i32, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window() -> Frame {
        Frame {
            trusted: true,
            minimised: Some(false),
            position: Some((-1440.0, 25.0)),
            size: Some((800.0, 600.4)),
        }
    }

    #[test]
    fn a_window_on_screen_has_its_rectangle() {
        assert_eq!(rect(window()), Some((-1440, 25, 800, 600)));
        // A window that cannot be minimised does not answer about it.
        assert!(rect(Frame {
            minimised: None,
            ..window()
        })
        .is_some());
    }

    #[test]
    fn without_the_permission_there_is_no_rectangle() {
        assert_eq!(
            rect(Frame {
                trusted: false,
                ..window()
            }),
            None
        );
    }

    #[test]
    fn a_minimised_window_has_no_rectangle() {
        assert_eq!(
            rect(Frame {
                minimised: Some(true),
                ..window()
            }),
            None
        );
    }

    #[test]
    fn a_window_that_does_not_say_where_it_is_has_no_rectangle() {
        for frame in [
            Frame {
                position: None,
                ..window()
            },
            Frame {
                size: None,
                ..window()
            },
            Frame {
                size: Some((0.0, 600.0)),
                ..window()
            },
        ] {
            assert_eq!(rect(frame), None, "{frame:?}");
        }
    }
}
