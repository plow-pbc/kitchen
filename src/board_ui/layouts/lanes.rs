//! Lanes: whose-move lanes (you, sous, cooks, done), the ask tree beside them when wide.
//!
//! Shows the placeholder layout until this layout is built.

use crate::board_ui::Layout;

pub fn new() -> Box<dyn Layout> {
    Box::new(super::basic::Basic::default())
}
