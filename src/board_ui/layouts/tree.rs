//! Tree: the ranked ask tree with questions inline under the ask they block, and the selected
//! ask's thread beside it when wide.
//!
//! Shows the placeholder layout until this layout is built.

use crate::board_ui::Layout;

pub fn new() -> Box<dyn Layout> {
    Box::new(super::basic::Basic::default())
}
