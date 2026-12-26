//! The Windows and macOS target against a pretend desktop.
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use clipmonger_platform::chord::parse;
use clipmonger_platform::types::{AppId, Error};

use super::super::NotedWindow;

use super::*;
use crate::tests::fresh_state;

#[derive(Default)]
struct World {
    /// Another window of the same program has the keys after so many.
    window_after: Option<usize>,
    other_window: bool,
    note_error: Option<Error>,
    window_note: NotedWindow<u64>,
    /// What is in front at each look; the last one stays.
    fronts: Vec<Option<PasteTarget>>,
    focus: Option<u64>,
    /// Keys after which another window takes the focus.
    moves_after: Option<usize>,
    /// Activating a window brings it to the front.
    obeys: bool,
    blocker: Option<Blocker>,
    unsendable: Option<&'static str>,
    method: Option<PasteMethod>,
    log: Vec<String>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<World>>);

impl Fake {
    fn world(&self) -> MutexGuard<'_, World> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn note(&self, entry: impl Into<String>) {
        self.world().log.push(entry.into());
    }
}

fn handle(window: u64) -> PlatformHandle {
    PlatformHandle::WinHwnd(i64::try_from(window).unwrap())
}

fn window(number: u64, exe: &str) -> PasteTarget {
    PasteTarget {
        app: AppId {
            exe: exe.into(),
            title_hash: 0,
        },
        window_title_hash: 0,
        handle: handle(number),
        captured_ms: 0,
    }
}

impl Desktop for Fake {
    fn dwell(&self) -> Duration {
        Duration::ZERO
    }

    fn front(&self) -> Option<PasteTarget> {
        let mut world = self.world();
        if world.fronts.len() > 1 {
            world.fronts.remove(0)
        } else {
            world.fronts.first().cloned().flatten()
        }
    }

    fn focus(&self) -> Option<PlatformHandle> {
        self.world().focus.map(handle)
    }

    fn note_window(&mut self, _: &PasteTarget) {
        let mut world = self.world();
        let answer = world.note_error.take().map_or(Ok(Some(1)), Err);
        world.window_note.note(answer);
    }

    fn same_window(&self, _: &PasteTarget) -> bool {
        let world = self.world();
        !world.other_window && world.window_note.kept(|| Ok(Some(1)))
    }

    fn target(&self, number: u64) -> Option<PasteTarget> {
        Some(window(number, "picked.exe"))
    }

    fn usable(&self, window: &PasteTarget) -> bool {
        window.app.exe != "panel"
    }

    fn blocker(&self, _: &PasteTarget) -> Option<Blocker> {
        self.world().blocker
    }

    fn can_send(&self, _: &PasteTarget, key: &str) -> bool {
        self.world().unsendable != Some(key)
    }

    fn activate(&self, window: &PasteTarget) {
        self.note("activate");
        let mut world = self.world();
        if world.obeys {
            let PlatformHandle::WinHwnd(number) = window.handle else {
                unreachable!()
            };
            world.focus = u64::try_from(number).ok();
            world.fronts = vec![Some(window.clone())];
        }
    }

    fn modifiers_released(&self, _: Duration) -> bool {
        true
    }

    fn send(
        &self,
        _: &PasteTarget,
        strokes: &[KeyStroke],
        keep_going: &mut dyn FnMut() -> bool,
    ) -> Option<usize> {
        for (sent, stroke) in strokes.iter().enumerate() {
            if !keep_going() {
                return Some(sent);
            }
            self.note(format!("key {}", stroke.key));
            let mut world = self.world();
            if world.moves_after == Some(sent + 1) {
                world.focus = Some(99);
            }
            if world.window_after == Some(sent + 1) {
                world.other_window = true;
            }
        }
        Some(strokes.len())
    }

    fn method(&self, _: &DaemonState, _: &PasteTarget) -> PasteMethod {
        self.world().method.unwrap_or(PasteMethod::CtrlV)
    }

    fn save(&mut self, _: &DaemonState) -> bool {
        self.note("save");
        true
    }

    fn write(&mut self, _: &DaemonState, _: &[(String, Vec<u8>)]) -> bool {
        self.note("write");
        true
    }

    fn paste(
        &mut self,
        _: &DaemonState,
        _: &PasteTarget,
        _: PasteMethod,
        _: &[(String, Vec<u8>)],
    ) -> bool {
        self.note("paste");
        true
    }

    fn copied(&mut self, _: &DaemonState, _: &[(String, Vec<u8>)]) {
        self.note("copied");
    }

    fn restore(&mut self, _: &DaemonState, _: Option<Payloads>) {
        self.note("restore");
    }
}

/// A target captured while window 1 of an editor is in front.
fn target() -> (NativeTarget<Fake>, Fake) {
    let fake = Fake::default();
    {
        let mut world = fake.world();
        world.fronts = vec![Some(window(1, "editor.exe"))];
        world.focus = Some(1);
    }
    (NativeTarget::new(fake.clone(), None), fake)
}

fn demands(keys: &[KeyStroke]) -> Demands<'_> {
    Demands {
        input: true,
        paste: true,
        keys,
        copy: false,
    }
}

fn strokes(chords: &[&str]) -> Vec<KeyStroke> {
    chords
        .iter()
        .map(|chord| KeyStroke::from(&parse(chord).unwrap()))
        .collect()
}

#[test]
fn a_target_that_cannot_be_typed_into_is_refused() {
    let (_dir, state) = fresh_state("native-refuse");
    let keys = strokes(&["shift+Tab"]);
    let refused = |change: fn(&mut World)| {
        let (mut target, fake) = target();
        change(&mut fake.world());
        target
            .check(&state, &demands(&keys))
            .map_err(|fail| fail.code)
    };
    assert_eq!(refused(|_| {}), Ok(()));
    assert_eq!(
        refused(|w| w.blocker = Some(Blocker::Elevated)),
        Err("elevated")
    );
    assert_eq!(
        refused(|w| w.blocker = Some(Blocker::SecureInput)),
        Err("secure_input")
    );
    assert_eq!(
        refused(|w| w.blocker = Some(Blocker::Accessibility)),
        Err("accessibility")
    );
    assert_eq!(refused(|w| w.unsendable = Some("shift")), Err("bad_key"));
    assert_eq!(refused(|w| w.unsendable = Some("Tab")), Err("bad_key"));
    assert_eq!(
        refused(|w| w.method = Some(PasteMethod::None)),
        Err("paste_off")
    );

    for front in [None, Some(window(4, "panel"))] {
        let fake = Fake::default();
        fake.world().fronts = vec![front];
        let mut target = NativeTarget::new(fake, None);
        let check = target.check(&state, &demands(&[]));
        assert_eq!(check, Err(NO_TARGET));
        // Only the clipboard is written: no window is needed.
        let none = Demands {
            input: false,
            ..demands(&[])
        };
        assert_eq!(target.check(&state, &none), Ok(()));
    }
}

#[test]
fn a_window_of_ours_still_closing_is_not_the_macros() {
    for own in ["Clipmonger.exe", "com.martinambrus.clipmonger"] {
        let mut seen = [
            Some(window(9, own)),
            None,
            Some(window(3, "panel")),
            Some(window(2, "editor")),
        ]
        .into_iter();
        let found = window_behind_ours(
            || seen.next().flatten(),
            |window| window.app.exe != "panel",
            Duration::from_secs(5),
        );
        assert_eq!(found.map(|w| w.handle), Some(handle(2)));
    }
    let kept = window_behind_ours(
        || Some(window(9, "clipmonger")),
        |_| true,
        Duration::from_millis(50),
    );
    assert_eq!(kept.map(|w| w.handle), Some(handle(9)));
}

#[test]
fn keys_stop_when_another_window_takes_the_focus() {
    let (_dir, state) = fresh_state("native-focus");
    let (mut target, fake) = target();
    fake.world().moves_after = Some(2);
    let sent = target.send(&state, &strokes(&["a", "b", "c"]), &mut || true);
    assert_eq!(sent, Ok(2));
    assert!(!target.focused(&state));
    assert_eq!(target.paste(&state, &[], &|| true), Err(StepError::Focus));
    assert_eq!(fake.world().log, ["key a", "key b", "save"]);
}

#[test]
fn keys_stop_when_another_window_of_the_program_takes_them() {
    let (_dir, state) = fresh_state("native-window");
    let (mut target, fake) = target();
    fake.world().window_after = Some(1);
    let sent = target.send(&state, &strokes(&["a", "b"]), &mut || true);
    assert_eq!(sent, Ok(1));
    assert!(!target.focused(&state));
    assert_eq!(target.paste(&state, &[], &|| true), Err(StepError::Focus));
    assert_eq!(fake.world().log, ["key a", "save"]);
}

#[test]
fn a_stopped_paste_neither_writes_nor_presses() {
    let (_dir, state) = fresh_state("native-stopped");
    let (mut target, fake) = target();
    assert_eq!(target.paste(&state, &[], &|| false), Err(StepError::Failed));
    assert_eq!(fake.world().log, ["save"]);
}

#[test]
fn ready_brings_the_window_back_or_fails() {
    let (_dir, state) = fresh_state("native-ready");
    let (mut target, fake) = target();
    assert_eq!(target.ready(&state), Ok(()));
    assert_eq!(fake.world().log, [""; 0]);
    fake.world().focus = Some(5);
    assert_eq!(target.ready(&state), Err(StepError::Focus));
    fake.world().obeys = true;
    assert_eq!(target.ready(&state), Ok(()));
    assert_eq!(fake.world().log, ["activate", "activate"]);
}

#[test]
fn after_a_question_the_window_is_waited_for_then_activated() {
    let (_dir, state) = fresh_state("native-returned");
    let question = Some(window(9, "clipmonger.exe"));
    let editor = Some(window(1, "editor.exe"));

    // It closes by itself.
    let (mut target_a, fake) = target();
    fake.world().fronts = vec![question.clone(), None, editor];
    assert_eq!(target_a.returned(&state, &mut || true), Ok(()));
    assert_eq!(fake.world().log, [""; 0]);

    // Our program stays in front with nothing to show.
    let (mut target_b, fake) = target();
    fake.world().fronts = vec![question.clone()];
    fake.world().obeys = true;
    assert_eq!(target_b.returned(&state, &mut || true), Ok(()));
    assert_eq!(fake.world().log, ["activate"]);

    // Stop ends the wait at once.
    let (mut target_c, fake) = target();
    fake.world().fronts = vec![question];
    assert_eq!(target_c.returned(&state, &mut || false), Ok(()));
    assert_eq!(fake.world().log, [""; 0]);
}

#[test]
fn the_clipboard_is_saved_once_and_restored_once() {
    let (_dir, state) = fresh_state("native-clipboard");
    let (mut target, fake) = target();
    target.restore(&state, None);
    target.save(&state).unwrap();
    target.write(&state, &[]).unwrap();
    target.paste(&state, &[], &|| true).unwrap();
    target.copied(&state, &[]);
    target.restore(&state, None);
    target.restore(&state, None);
    assert_eq!(
        fake.world().log,
        ["save", "write", "paste", "copied", "restore"]
    );
}

#[test]
fn a_note_time_window_error_stops_input_unless_the_window_cannot_be_named() {
    let (_dir, state) = fresh_state("native-note-error");
    for (error, allowed) in [
        (Error::Denied("permission".into()), false),
        (Error::Internal("no answer".into()), true),
    ] {
        let (mut target, fake) = target();
        fake.world().note_error = Some(error);
        let keys = strokes(&["a"]);
        assert_eq!(target.check(&state, &demands(&keys)), Ok(()));
        assert_eq!(
            target.ready(&state),
            if allowed {
                Ok(())
            } else {
                Err(StepError::Focus)
            }
        );
        assert_eq!(
            target.send(&state, &keys, &mut || true),
            Ok(usize::from(allowed))
        );
        assert_eq!(
            fake.world().log.iter().any(|entry| entry == "key a"),
            allowed
        );
    }
}
