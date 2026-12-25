use super::*;

const EDITOR: Field = Field {
    terminal: false,
    quiet: false,
    outspoken: false,
    caret: Some([100., 120.]),
};
const TERMINAL: Field = Field {
    terminal: true,
    ..EDITOR
};
const CALCULATOR: Field = Field {
    quiet: true,
    ..EDITOR
};
/// Below the line of the caret.
const ELSEWHERE: [f64; 2] = [200., 400.];

/// One seat and its clock in milliseconds. Windows are numbers.
struct Seat {
    osk: Osk<u8>,
    start: Instant,
    ms: u64,
}
impl Seat {
    /// Window 1 has the focus.
    fn new() -> Self {
        let mut seat = Self {
            osk: Osk::default(),
            start: Instant::now(),
            ms: 0,
        };
        seat.focus(1);
        seat
    }
    fn now(&self) -> Instant {
        self.start + Duration::from_millis(self.ms)
    }
    fn wait(&mut self, ms: u64) {
        self.ms += ms;
    }
    fn focus(&mut self, root: u8) {
        self.osk.focus(Some(root), self.now());
    }
    fn enable(&mut self, field: Field) {
        self.osk.field(field, true, self.now());
    }
    fn update(&mut self, field: Field) {
        self.osk.field(field, false, self.now());
    }
    fn press(&mut self, root: u8, p: [f64; 2]) {
        self.osk.press(root, p, p[1]);
    }
    fn release(&mut self) {
        self.osk.release(self.now());
    }
    fn tap(&mut self, p: [f64; 2]) {
        self.press(1, p);
        self.wait(60);
        self.release();
    }
    fn shown(&mut self) -> bool {
        self.osk.refresh(self.now());
        self.osk.shown()
    }
    /// The user tapped the field of a GTK application.
    fn typing(&mut self) {
        self.tap(ELSEWHERE);
        self.enable(EDITOR);
        self.wait(200);
        assert!(self.shown());
        self.wait(5000);
    }
}

#[test]
fn a_field_focused_at_start_stays_without_a_keyboard() {
    let mut seat = Seat::new();
    seat.enable(EDITOR);
    seat.update(EDITOR);
    assert!(!seat.shown());
    seat.wait(5000);
    seat.enable(EDITOR);
    assert!(!seat.shown());
}

#[test]
fn a_fresh_terminal_has_a_keyboard_until_it_is_dismissed() {
    let mut seat = Seat::new();
    seat.enable(TERMINAL);
    assert!(seat.shown());
    seat.osk.dismiss();
    seat.focus(2);
    seat.focus(1);
    seat.enable(TERMINAL);
    assert!(!seat.shown());
    // foot says nothing about a tap.
    seat.tap(ELSEWHERE);
    assert!(seat.shown());
}

#[test]
fn an_answer_to_a_tap_opens_when_the_finger_lifts() {
    let mut seat = Seat::new();
    seat.press(1, ELSEWHERE);
    seat.enable(EDITOR);
    seat.update(EDITOR);
    assert!(!seat.shown());
    seat.release();
    assert!(seat.shown());
}

#[test]
fn a_scroll_or_a_second_finger_from_the_field_opens_nothing() {
    for scroll in [true, false] {
        let mut seat = Seat::new();
        seat.press(1, ELSEWHERE);
        seat.enable(EDITOR);
        if scroll {
            seat.osk.motion([200., 405.]);
            seat.osk.motion([200., 440.]);
        } else {
            seat.osk.cancel();
        }
        seat.release();
        assert!(!seat.shown());
    }
}

#[test]
fn a_browser_may_answer_later_but_not_a_page_that_loads() {
    for (late, opens) in [(700, true), (1500, false)] {
        let mut seat = Seat::new();
        seat.tap(ELSEWHERE);
        seat.wait(late);
        seat.enable(EDITOR);
        assert_eq!(seat.shown(), opens);
    }
}

#[test]
fn a_touch_on_another_window_is_no_wish_for_this_one() {
    let mut seat = Seat::new();
    seat.press(2, ELSEWHERE);
    seat.release();
    seat.enable(EDITOR);
    assert!(!seat.shown());
}

#[test]
fn typing_does_not_reopen_a_dismissed_keyboard_but_a_tap_does() {
    let mut seat = Seat::new();
    seat.typing();
    seat.osk.dismiss();
    assert!(!seat.shown());
    seat.update(EDITOR);
    seat.enable(EDITOR);
    assert!(!seat.shown());
    seat.tap(ELSEWHERE);
    seat.enable(EDITOR);
    seat.wait(200);
    assert!(seat.shown());
}

#[test]
fn a_silent_client_reopens_with_a_tap_near_the_caret() {
    let mut seat = Seat::new();
    seat.typing();
    for y in [90., 125., 160.] {
        seat.osk.dismiss();
        seat.tap([300., y]);
        assert!(!seat.shown());
        seat.wait(200);
        assert!(seat.shown());
    }

    // An empty text area has no caret to compare with.
    seat.osk.dismiss();
    seat.update(Field {
        caret: None,
        ..EDITOR
    });
    seat.tap(ELSEWHERE);
    seat.wait(200);
    assert!(seat.shown());

    // The caret follows a tap on another line.
    seat.update(EDITOR);
    seat.osk.dismiss();
    seat.tap(ELSEWHERE);
    assert!(!seat.shown());
    seat.update(Field {
        caret: Some([390., 410.]),
        ..EDITOR
    });
    seat.wait(200);
    assert!(seat.shown());
}

#[test]
fn a_button_opens_nothing_even_if_it_types_or_takes_the_focus() {
    let mut seat = Seat::new();
    seat.typing();
    seat.osk.dismiss();
    seat.tap(ELSEWHERE);
    seat.update(EDITOR);
    seat.wait(200);
    assert!(!seat.shown());
    // Firefox enables its field again for every tap in the window.
    for enable in [false, true] {
        seat.wait(2000);
        seat.enable(EDITOR);
        seat.tap([350., 110.]);
        if enable {
            seat.enable(EDITOR);
        }
        assert!(!seat.shown());
        seat.wait(50);
        seat.osk.no_field(seat.now());
        assert!(!seat.shown());
        seat.wait(500);
        assert!(!seat.shown());
    }
}

#[test]
fn the_next_field_takes_over_and_no_field_closes() {
    let mut seat = Seat::new();
    seat.typing();
    seat.osk.no_field(seat.now());
    seat.wait(20);
    assert!(seat.shown());
    seat.enable(EDITOR);
    seat.wait(1000);
    assert!(seat.shown());
    seat.osk.no_field(seat.now());
    assert_eq!(seat.osk.timeout(seat.now()), Some(GAP));
    seat.wait(300);
    assert!(!seat.shown());
    // The application focuses another one by itself.
    seat.wait(2000);
    seat.enable(EDITOR);
    assert!(!seat.shown());
}

#[test]
fn each_window_gets_its_keyboard_back() {
    let mut seat = Seat::new();
    seat.typing();
    // The shade, or a window that never had one.
    seat.osk.focus(None, seat.now());
    assert!(!seat.shown());
    seat.wait(10_000);
    seat.focus(2);
    seat.enable(EDITOR);
    assert!(!seat.shown());
    seat.focus(1);
    assert!(seat.shown());
    seat.enable(EDITOR);
    seat.wait(1000);
    assert!(seat.shown());
    seat.osk.forget(&1);
    assert!(!seat.shown());
    seat.focus(1);
    seat.enable(EDITOR);
    assert!(!seat.shown());
}

#[test]
fn a_requested_keyboard_needs_no_field_and_leaves_with_its_dismissal() {
    let mut seat = Seat::new();
    seat.wait(1000);
    assert!(!seat.shown());
    seat.osk.ask();
    assert!(seat.shown() && seat.osk.without_field());
    seat.wait(60_000);
    assert!(seat.shown());
    seat.osk.dismiss();
    assert!(!seat.shown());
    // Nothing to type into.
    seat.osk.focus(None, seat.now());
    seat.osk.ask();
    assert!(!seat.shown());
}

#[test]
fn an_application_with_keys_of_its_own_opens_only_by_request() {
    let mut seat = Seat::new();
    seat.enable(CALCULATOR);
    seat.tap([200., 110.]);
    seat.enable(CALCULATOR);
    seat.wait(500);
    assert!(!seat.shown());
    seat.osk.ask();
    assert!(seat.shown());
    seat.update(CALCULATOR);
    assert!(seat.shown());
    // It can put its keys away and back.
    seat.osk.dismiss();
    seat.update(EDITOR);
    seat.typing();
    seat.update(CALCULATOR);
    assert!(!seat.shown());
}

/// GTK 4 and Qt with the second version of text-input-v3.
#[test]
fn an_outspoken_client_opens_with_its_request_and_not_near_the_caret() {
    const FIELD: Field = Field {
        outspoken: true,
        ..EDITOR
    };
    let mut seat = Seat::new();
    seat.enable(FIELD);
    // Qt Quick asks for every field with focus.
    seat.osk.wanted(seat.now());
    assert!(!seat.shown());
    seat.tap([300., 110.]);
    seat.update(FIELD);
    seat.wait(500);
    assert!(!seat.shown());
    seat.osk.wanted(seat.now());
    assert!(seat.shown());
    seat.osk.unwanted();
    assert!(!seat.shown());
    // GTK focuses at the press and asks at the release.
    seat.press(1, ELSEWHERE);
    seat.osk.wanted(seat.now());
    assert!(!seat.shown());
    seat.release();
    assert!(seat.shown());
}

#[test]
fn real_keys_leave_the_screen_to_the_window_unless_asked() {
    let mut seat = Seat::new();
    seat.typing();
    seat.osk.hardware(true);
    assert!(!seat.shown() && seat.osk.offered());
    seat.tap(ELSEWHERE);
    seat.enable(EDITOR);
    seat.wait(500);
    assert!(!seat.shown());
    seat.osk.ask();
    seat.update(EDITOR);
    assert!(seat.shown() && !seat.osk.offered());
    seat.osk.dismiss();
    assert!(!seat.shown());
    seat.osk.hardware(false);
    assert!(!seat.shown());
    seat.typing();
    seat.osk.hardware(true);
    assert!(!seat.shown());
    seat.osk.hardware(false);
    assert!(seat.shown());
}
