//! Quick swipes in nested lists, see `vendor/i-slint-core/CHANGES.md`.
#![cfg(not(target_os = "android"))]

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, PhysicalSize, PlatformError};

slint::slint! {
    #[edition = "1.19"]
    export component Page inherits Window {
        width: 400px;
        height: 800px;
        in-out property <int> closed;
        in-out property <int> clicked;
        out property <length> page-y: page.content-y;
        out property <length> row-x: row.content-x;
        SwipeGestureHandler {
            handle-swipe-down: page.content-y >= -1px;
            swiped => { root.closed += 1; }
            page := Flickable {
                content-height: 3000px;
                mouse-drag-pan-enabled: true;
                TouchArea { height: 3000px; clicked => { root.clicked += 1; } }
                row := Flickable {
                    y: 0;
                    height: 200px;
                    // On Windows a swipe goes on much longer than on Linux.
                    content-width: 20000px;
                    mouse-drag-pan-enabled: true;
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
fn quick_swipes_arrive() {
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
    let button = PointerEventButton::Left;
    // Along some points, 10 ms from one to the next.
    let swipe = |points: &[(f32, f32)]| {
        let at = |(x, y): (f32, f32)| LogicalPosition::new(x, y);
        let (first, last) = (at(points[0]), at(points[points.len() - 1]));
        window.dispatch_event(WindowEvent::PointerPressed {
            position: first,
            button,
        });
        for point in &points[1..] {
            wait(10);
            let position = at(*point);
            window.dispatch_event(WindowEvent::PointerMoved { position });
        }
        wait(5);
        window.dispatch_event(WindowEvent::PointerReleased {
            position: last,
            button,
        });
        wait(2000);
    };

    swipe(&[(300., 100.), (260., 100.), (200., 100.), (150., 100.)]);
    assert!(
        page.get_row_x() < -100.,
        "the row stays at {}",
        page.get_row_x()
    );
    assert_eq!(page.get_page_y(), 0.);

    // Fingers move in arcs. The row keeps what is mostly sideways, also when it
    // goes down at the end or back.
    let row = page.get_row_x();
    let arc = [
        (300., 100.),
        (290., 92.),
        (270., 90.),
        (230., 110.),
        (190., 150.),
        (180., 195.),
    ];
    swipe(&arc);
    assert!(page.get_row_x() < row - 90., "the row stays at {row}");
    assert_eq!(page.get_page_y(), 0.);
    let row = page.get_row_x();
    swipe(&[
        (300., 150.),
        (270., 140.),
        (295., 120.),
        (300., 90.),
        (300., 60.),
    ]);
    assert_eq!(page.get_page_y(), 0.);

    // What goes mostly up is for the page, also when it starts in the row.
    let row = page.get_row_x().max(row);
    swipe(&[
        (300., 190.),
        (294., 175.),
        (285., 140.),
        (270., 90.),
        (265., 40.),
    ]);
    assert!(page.get_page_y() < -90., "the page stays");
    assert!(page.get_row_x() <= row + 40.);
    let down = page.get_page_y();
    // Without a row, the page also takes what is not so clear.
    swipe(&[
        (120., 635.),
        (140., 650.),
        (165., 670.),
        (185., 688.),
        (200., 700.),
    ]);
    assert!(page.get_page_y() > down + 20., "the page stays at {down}");
    swipe(&[(200., 700.), (200., 650.), (200., 600.), (200., 550.)]);
    let down = page.get_page_y();
    assert!(down < -100., "the page stays at {down}");

    // Back up, further than to the top.
    let points: Vec<_> = (0..40).map(|i| (200., 20. + 19. * i as f32)).collect();
    for _ in 0..6 {
        swipe(&points);
        if page.get_page_y() >= -1. {
            break;
        }
    }
    assert!(page.get_page_y() >= -1.);
    assert_eq!((page.get_closed(), page.get_clicked()), (0, 0));

    // From the top it closes, and touching it is still a click.
    swipe(&points[..10]);
    assert_eq!((page.get_closed(), page.get_clicked()), (1, 0));
    swipe(&[(200., 600.), (201., 600.)]);
    assert_eq!((page.get_closed(), page.get_clicked()), (1, 1));
}
