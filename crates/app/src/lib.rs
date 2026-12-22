//! Kvero, the application: the state behind the window and the glue between the engine and
//! the widgets. `main.rs` is the binary; `gui` is the window around [`state::AppState`], which
//! holds everything that can be tested without a window.

pub mod activity;
pub mod azure_tree;
pub mod browse;
pub mod card;
pub mod colors;
pub mod complete;
pub mod connections;
pub mod control;
pub mod exec;
pub mod export;
pub mod files;
pub mod find;
pub mod fmt;
pub mod gui;
pub mod highlight;
pub mod history;
pub mod keymap;
pub mod latest;
pub mod layout;
pub mod mcp;
pub mod mcp_hub;
pub mod panel;
pub mod pins;
pub mod problems;
pub mod prompts;
pub mod results;
pub mod safety;
pub mod schema;
pub mod session;
pub mod settings_form;
pub mod sidebar;
pub mod starters;
pub mod state;
pub mod store_page;
pub mod tab;
pub mod time_range;
pub mod upload;
pub mod viewer;
