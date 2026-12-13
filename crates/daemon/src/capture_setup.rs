/// Decide and register native capture before an X11 watcher can read a snapshot.
pub(super) fn setup_capture_routes(setup_wayland: impl FnOnce(), setup_x11: impl FnOnce()) {
    setup_wayland();
    setup_x11();
}

#[cfg(test)]
mod tests {
    use super::setup_capture_routes;
    use std::cell::RefCell;

    #[test]
    fn wayland_route_is_registered_before_the_first_x11_snapshot() {
        let observations = RefCell::new(Vec::new());
        setup_capture_routes(
            || observations.borrow_mut().push("wayland registered"),
            || {
                assert_eq!(observations.borrow().as_slice(), ["wayland registered"]);
                observations.borrow_mut().push("x11 snapshot");
            },
        );
        assert_eq!(
            observations.into_inner(),
            ["wayland registered", "x11 snapshot"]
        );
    }
}
