# Changes to Slint's core

This is `i-slint-core` 1.19.1 as published on crates.io, with four changes to
how gestures are recognized. All are marked with `spotidownloader` in the code.

- `input.rs`: A list or a `SwipeGestureHandler` holds back a press for 100 ms to
  find out whether the gesture is its own. A swipe for something inside, like a
  row of covers on a page, was lost if it was quicker, and then even counted as
  a click. Now the press is passed on as soon as the pointer moves too far for a
  click.
- `items/flickable.rs`: A drag goes to the list that scrolls along its main
  direction, and stays there. Before, a page took over a sideways swipe in one of
  its rows as soon as the finger also went a little up or down.
- `items/input_items.rs`: A `SwipeGestureHandler` leaves a gesture alone that
  began in another direction or while it did not look for it. Before, the big
  player closed while scrolling back up in it.
- `input.rs`: A touch that the system takes away, such as the gesture to go back,
  is not a click on whatever was below it.

Slint is licensed as described in `LICENSES`. To update it, publish the new
version here with these changes, or remove the folder and the `patch` section in
the main `Cargo.toml` once Slint does this itself.
