//! The slider of the player on a page that scrolls and closes when pulled down.
#![cfg(not(target_os = "android"))]

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, PhysicalSize, PlatformError};

slint::slint! {
    #[edition = "1.19"]
    import { Slider } from "../ui/theme.slint";

    export component Page inherits Window {
        width: 400px;
        height: 800px;
        in-out property <int> closed;
        in-out property <int> changes;
        in-out property <float> value;
        out property <length> page-y: page.content-y;
        SwipeGestureHandler {
            handle-swipe-down: page.content-y >= -1px && !slider.dragging;
            swiped => { root.closed += 1; }
            page := Flickable {
                content-height: 3000px;
                mouse-drag-pan-enabled: true;
                interactive: !slider.dragging;
                slider := Slider {
                    y: 400px;
                    value: root.value;
                    // As in the app, the new place is known at once.
                    changed-to(value) => { root.changes += 1; root.value = value; }
                }
            }
        }
    }
}

struct Clock {
    window: Rc<MinimalSoftwareWindow>,
    now: Rc<Cell<u64>>,
}

impl Platform for Clock {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        Duration::from_millis(self.now.get())
    }
}

#[test]
fn the_slider_keeps_the_finger() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let now = Rc::new(Cell::new(1000));
    slint::platform::set_platform(Box::new(Clock {
        window: window.clone(),
        now: now.clone(),
    }))
    .unwrap();
    let page = Page::new().unwrap();
    window.set_size(PhysicalSize::new(400, 800));
    page.show().unwrap();

    let wait = |ms: u64| {
        for _ in 0..ms / 5 {
            now.set(now.get() + 5);
            slint::platform::update_timers_and_animations();
        }
    };
    // How long the finger rests before it moves.
    let drag = |rest: u64, points: &[(f32, f32)]| {
        let at = |(x, y): (f32, f32)| LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        let position = at(points[0]);
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        wait(rest);
        for point in &points[1..] {
            wait(10);
            let position = at(*point);
            window.dispatch_event(WindowEvent::PointerMoved { position });
        }
        wait(5);
        let position = at(points[points.len() - 1]);
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        wait(2000);
    };

    // Fingers do not move in straight lines.
    for (count, rest) in [(1, 0), (2, 200)] {
        page.set_value(0.0);
        drag(
            rest,
            &[
                (100., 412.),
                (120., 414.),
                (150., 424.),
                (200., 440.),
                (260., 470.),
                (300., 500.),
            ],
        );
        assert_eq!(page.get_changes(), count, "after {rest} ms");
        assert!((page.get_value() - 0.75).abs() < 0.01);
        assert_eq!((page.get_page_y(), page.get_closed()), (0., 0));
    }

    // A bit next to it is close enough.
    drag(0, &[(200., 394.)]);
    assert_eq!(page.get_changes(), 3);
    assert!((page.get_value() - 0.5).abs() < 0.01);

    // The page still scrolls and closes.
    drag(0, &[(200., 700.), (200., 650.), (200., 600.), (200., 550.)]);
    assert!(page.get_page_y() < -100.);
    assert_eq!(page.get_changes(), 3);
}
