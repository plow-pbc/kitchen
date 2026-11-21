//! The board's layouts, one module each. Each only renders the model and maps keys to actions
//! (see the `board_ui` module docs). `basic` is the placeholder every layout shows until its own
//! lands; a layout's builder replaces the body of its own module and touches nothing else.

pub mod basic;
pub mod lanes;
pub mod threads;
pub mod tree;
