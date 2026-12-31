//! Front-end logic shared by the Ratatui TUI and a later GPUI app (PLAN.md, section 3).
//!
//! Nothing here depends on a UI library: front ends draw the state in [`app::App`] and turn
//! their input into [`keys::Key`]s and [`mouse::Mouse`] events.

pub mod app;
pub mod board;
pub mod columns;
pub mod conn;
pub mod keys;
pub mod mouse;
pub mod prompt_box;
pub mod select;
pub mod settings;
pub mod term;
pub mod text;
pub mod width;
pub mod work;
pub mod worklog;
