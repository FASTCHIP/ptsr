//! ANSI reports returned by an interactive terminal. No remote clipboard/window side effects.

const MAX_REPLY_BYTES: usize = 1024;

#[derive(Default)]
pub struct TerminalReplies {
    bytes: Vec<u8>,
    full: bool,
}
impl TerminalReplies {
    fn reply(&mut self, data: &[u8]) {
        if self.bytes.len() + data.len() > MAX_REPLY_BYTES {
            // Stop at the first missed reply to preserve request order.
            self.full = true;
        } else {
            self.bytes.extend_from_slice(data);
        }
    }

    pub fn take(&mut self) -> Vec<u8> {
        self.full = false;
        std::mem::take(&mut self.bytes)
    }
}
impl vt100::Callbacks for TerminalReplies {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        if i1.is_some() || i2.is_some() || self.full || self.bytes.len() == MAX_REPLY_BYTES {
            return;
        }
        match (c, params) {
            // Primary device attributes (DA1): VT100 without optional capabilities.
            // ConPTY can send this before the first prompt. Never answer reports.
            ('c', [] | [[0]]) => self.reply(b"\x1b[?1;0c"),
            ('n', [[5]]) => self.reply(b"\x1b[0n"),
            ('n', [[6]]) => {
                let (y, x) = screen.cursor_position();
                self.reply(format!("\x1b[{};{}R", u32::from(y) + 1, u32::from(x) + 1).as_bytes());
            }
            _ => (),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn primary_device_attributes_reply_only_to_a_query() {
        let mut p = vt100::Parser::new_with_callbacks(
            vt100::Parser::DEFAULT_ROWS,
            vt100::Parser::DEFAULT_COLS,
            0,
            TerminalReplies::default(),
        );
        p.process(b"\x1b[");
        assert!(p.callbacks_mut().take().is_empty());
        p.process(b"c\x1b[0c");
        assert_eq!(p.callbacks_mut().take(), b"\x1b[?1;0c\x1b[?1;0c");
        // A report, a secondary query, or a malformed primary query is not DA1.
        p.process(b"\x1b[?1;0c\x1b[>0c\x1b[1c\x1b[0;0c");
        assert!(p.callbacks_mut().take().is_empty());
        p.process(&b"\x1b[c".repeat(500));
        let replies = p.callbacks_mut().take();
        assert_eq!(
            replies,
            b"\x1b[?1;0c".repeat(MAX_REPLY_BYTES / b"\x1b[?1;0c".len())
        );
    }

    #[test]
    fn fragmented_cursor_query_reports_rendered_position() {
        let mut p = vt100::Parser::new_with_callbacks(
            vt100::Parser::DEFAULT_ROWS,
            vt100::Parser::DEFAULT_COLS,
            0,
            TerminalReplies::default(),
        );
        p.process(b"\x1b[3;9H\x1b[6");
        assert!(p.callbacks_mut().take().is_empty());
        p.process(b"n\x1b[5n");
        assert_eq!(p.callbacks_mut().take(), b"\x1b[3;9R\x1b[0n");
        p.process(b"\x1b]52;c;?\x07");
        assert!(p.callbacks_mut().take().is_empty());
    }

    #[test]
    fn drain_keeps_only_a_complete_prefix_and_resets_the_budget() {
        let mut p = vt100::Parser::new_with_callbacks(
            vt100::Parser::DEFAULT_ROWS,
            vt100::Parser::DEFAULT_COLS,
            0,
            TerminalReplies::default(),
        );
        // Four bytes remain. A cursor report does not fit; a later status
        // must not overtake it. Splitting the input does not reset the cap.
        p.process(&b"\x1b[5n".repeat(255));
        p.process(b"\x1b[7;13H\x1b[6n\x1b[5n");
        let replies = p.callbacks_mut().take();
        assert_eq!(replies.len(), 1020);
        assert_eq!(replies, b"\x1b[0n".repeat(255));

        // A short status reply can also cross the limit.
        p.process(&b"\x1b[5n".repeat(254));
        p.process(b"\x1b[6n\x1b[5n");
        let mut expected = b"\x1b[0n".repeat(254);
        expected.extend_from_slice(b"\x1b[7;13R");
        assert_eq!(p.callbacks_mut().take(), expected);

        p.process(&b"\x1b[5n".repeat(257));
        assert_eq!(p.callbacks_mut().take(), b"\x1b[0n".repeat(256));
        p.process(b"\x1b[6n");
        assert_eq!(p.callbacks_mut().take(), b"\x1b[7;13R");
        assert!(p.callbacks_mut().take().is_empty());
    }
}
