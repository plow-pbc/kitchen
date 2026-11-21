//! Threads: asks as conversations ordered by who owes the next move, and the selected one's
//! thread with answerable questions and a compose line.
//!
//! Shows the placeholder layout until this layout is built.

use crate::board_ui::Layout;

pub fn new() -> Box<dyn Layout> {
    Box::new(super::basic::Basic::default())
}
