//! Compile the production modules that do not depend on the desktop shell.
//! Workspace, Terminal and their integration tests belong to ptsr-desktop.
#![cfg(test)]
#![forbid(unsafe_code)]
#![allow(dead_code)] // Some members are used only by the UI.

use ptsr_model::{Language, terminal_replies::TerminalReplies};

#[path = "../../src/state/forwards.rs"]
mod forwards;
#[path = "../../src/state/history.rs"]
mod history;
#[path = "../../src/state/keys.rs"]
mod keys;
#[path = "../../src/state/pins.rs"]
mod pins;
#[path = "../../src/state/selection.rs"]
mod selection;
#[path = "../../src/state/share.rs"]
mod share;

#[test]
fn interleaved_terminals_keep_partial_text_and_replies_separate() {
    let parser = || {
        vt100::Parser::new_with_callbacks(
            vt100::Parser::DEFAULT_ROWS,
            vt100::Parser::DEFAULT_COLS,
            0,
            TerminalReplies::default(),
        )
    };
    let mut a = parser();
    let mut b = parser();
    a.process(b"\x1b[2;4H\xd0");
    b.process(b"\x1b[5;7H\xd1");
    a.process(b"\x90\x1b[6");
    b.process(b"\x8f\x1b[");
    assert_eq!(a.screen().cell(1, 3).unwrap().contents(), "А");
    assert_eq!(b.screen().cell(4, 6).unwrap().contents(), "я");
    assert!(a.callbacks_mut().take().is_empty());
    assert!(b.callbacks_mut().take().is_empty());

    b.process(b"6n");
    assert!(a.callbacks_mut().take().is_empty());
    assert_eq!(b.callbacks_mut().take(), b"\x1b[5;8R");
    a.process(b"n");
    assert_eq!(a.callbacks_mut().take(), b"\x1b[2;5R");
    assert!(b.callbacks_mut().take().is_empty());
    assert!(a.callbacks_mut().take().is_empty());
}
