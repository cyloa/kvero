//! The application state driven like the window drives it: synthetic keys and clicks, a real
//! engine against SQLite files and Local (no Docker), and the engine's part played by a script
//! where a test needs the events in an order of its choosing. Frames are drawn offscreen after
//! every step, as the window would, so the grid's geometry (which decides fetching more rows) is
//! real.
//!
//! One module per feature: `activity_bar` (the strip of views left of the sidebar, folding the
//! sidebar away, and their keys and session), `forms` (the connection form, one taller than the window, the
//! engine's questions and where typed secrets go), `azure_form` (the connection form for Azure Monitor Logs and its test's steps), `azure_logs`
//! (a KQL run on the real engine against a fake query API: its time range, rows and cost, the
//! tables with data first in the tree, and errors marked in place), `azure_mcp` (the MCP
//! client's requests on Azure Monitor Logs: its checks, refusals, time range and errors), `results` (runs, the grid, the cell viewer and the messages, and runs paired with
//! their start and the engine's refusals), `row_details` (a row opened under itself, and the filters its
//! lines' menus write into the query and run), `chart` (a result as a chart, F4, and the controls around it), `grid_times` (times with an
//! offset in the grid: their fractions lined up, and local time), `viewer` (the cell viewer with values of megabytes),
//! `schema` (the tree and completion), `schema_filter` (typing in the tree filters it),
//! `narrow_sidebar` (names before what stands beside them in the smallest window), `history`,
//! `legacy_tls` (the question about outdated TLS and where its answer is saved), `windows_login`
//! (SQL Server's Windows login in the connection form), `named_instance`
//! (a SQL Server instance typed into the host), `moved_logins` (kept passwords follow what our own forms
//! change, and not what the file does), `files` (files and the session), `unsaved` (changes
//! not in a tab's file: the dot for them, and saving them on closing), `file_picker` (Browse…
//! beside every field that takes a file, and what the system's file dialog answers),
//! `recent_files` (the files opened or saved last, under Open's field), `first_connection` (the
//! ways to a new connection), `tooltips` (what the window's frame says under the pointer), `dots`
//! (the dot before a connection, wherever it is drawn), `pins` (and their refreshes), `export`, `profiles` (config changes under open
//! tabs, and a tab whose connection is replaced), `transactions` (and the wait for a COMMIT),
//! `command_palette` (F1: every action with its key, and the tables it finds), `keys_view`
//! (Shift+F1: every key at a glance), `settings` (the form over `settings.toml`, and what saving
//! it changes at once),
//! `confirmations` (the questions asked before something is done), `config_problems` (what is
//! wrong in the files edited by hand, said in the window), `connect_advice` (what a failed
//! connect says to check), `contrast` (text on a lit row, measured in the pixels), `menus` (a context menu
//! chosen from after the tab or result it was for stopped showing), `editor` (tabs, keys, find,
//! sizes and the status bar), `editor_menu` (the editor's right click), `kql_tabs` (a tab on Azure Monitor Logs: its blocks),
//! `kql_completion` (completion in a KQL tab, through the pipes), `kql_errors` (a KQL error
//! that names no place: the name marked, what was meant, classic names rewritten), `kql_tree`
//! (a workspace's tree: a table's latest rows, a column's description), `operation` ("Show this
//! operation" on a row of a result on Azure Monitor Logs), `query_store` (SQL Server's Query
//! Store: its place in the tree and its list, a query's row, and the watch), `store_page` (the
//! Query Store's page: where it opens, what it asks when, its hours, keys, narrow window and
//! restart), `starters` (the starter queries of a
//! tab on Azure Monitor Logs), `ssh` (SSH logins and a jump chain), `ssh_prompts` (the way an
//! SSH question shows, and when a changed key was trusted), `stale_result` (the result of the
//! run before, kept dimmed while a run has none yet, and nothing acting on it or on the result
//! that took the place of the one a dialog was opened on), `tabs` (the tab strip: tabs
//! dragged and moved, where new ones go, a tab's menu and name, copies, closed tabs reopened,
//! several closed at once, the mark of an open transaction), `time_range` (the
//! time range of a tab on Azure Monitor Logs: its bar, its list, custom times, the history and
//! the session), `upload` (a Local result into a server tab's temporary table, and a pin into
//! one), `mcp` (MCP runs
//! paired with their requests), `mcp_approvals` (what an approval and a grant fix, and what is
//! left of them when the profile changes before the answer), `mcp_card` (the request card in
//! windows of every size, with long SQL and long notes), `mcp_opening` (a `connections.toml` changed outside Kvero that would let
//! an MCP client do more), `mcp_questions` (questions of a connect the MCP client caused) and
//! `mcp_requests` (the MCP client's requests on a real engine).
//! The rig, built with `Rig::builder()`, and the helpers the modules share are in `support`.
//!
//! No password is ever printed: secrets are compared, and the messages say which one differed.
//!
//! Twenty-two tests are ignored. Twenty write PPM images to `$KVERO_SNAPSHOT_DIR` (default
//! `$TMPDIR/kvero-app-snapshots`) for a person to look at: those of `snapshots` (the main states,
//! the time range, the chart view, the switcher, the tabs, the tabs past the window's width and
//! the Azure view), `forms::dialog_snapshots`, `file_picker::file_picker_snapshots`,
//! `query_store::query_store_snapshots`, `store_page::store_page_snapshots`,
//! `first_connection::first_connection_snapshots`, `tooltips::tooltip_snapshots`,
//! `schema_filter::schema_filter_snapshots`, `command_palette::command_palette_snapshots`,
//! `mcp_card::mcp_card_snapshots`, `keys_view::keys_view_snapshots`, `settings::settings_snapshots`
//! and `unsaved::unsaved_snapshots`. Two need Docker: `end_to_end::end_to_end_through_ssh`,
//! with the rig of `docker`, and `ssh::a_jump_chain_asks_each_hop_once_and_remembers_it`, with
//! two sshds of its own. All run with `cargo test -p kvero --test gui -- --ignored`.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use kvero::connections::{ConnForm, ScriptForm, SshForm};
use kvero::control::ControlEvent;
use kvero::export::ExportForm;
use kvero::files::PathPrompt;
use kvero::history::HistoryView;
use kvero::keymap::Focus;
use kvero::pins::PinForm;
use kvero::prompts::PromptDialog;
use kvero::results::View;
use kvero::sidebar::Row;
use kvero::state::mcp::RequestCard;
use kvero::state::{AfterTx, Choice, Confirm};
use kvero_core::assist::Request;
use kvero_core::config::{DbAuth, Settings};
use kvero_core::driver::{DbError, HostKeyFailure, SqlPosition, Stage, Summary};
use kvero_core::result::ResultState;
use kvero_core::secrets::{SecretKey, Secrets};
use kvero_engine::{
    Answer, Command, Event, History, HistoryLimits, HistorySource, HostKeyDecision, JobEnd, KeyboardInteractive, LoginTarget, NewHistoryEntry, PinInfo,
    PinStage, PromptKind, Refusal, RunEvent, TabEvent, TabId, TabState, TxState, UnknownHostKey,
};
use kvero_ui::theme::{LATTE, Theme};
use kvero_ui::widgets::Input;
use kvero_ui::widgets::form_dialog::{FormDialog, StepState};
use kvero_ui::widgets::palette::Palette;
use kvero_ui::window::{ModifiersState as M, MouseButton, NamedKey};
use serde_json::Value;

mod docker;
mod support;

mod activity_bar;
mod azure_form;
mod azure_logs;
mod azure_mcp;
mod azure_view;
mod chart;
mod command_palette;
mod config_problems;
mod confirmations;
mod connect_advice;
mod connect_script;
mod contrast;
mod dots;
mod editor;
mod editor_menu;
mod end_to_end;
mod entra_login;
mod env_from_name;
mod export;
mod file_picker;
mod files;
mod first_connection;
mod forms;
mod grid_times;
mod history;
mod keys_view;
mod kql_completion;
mod kql_errors;
mod kql_tabs;
mod kql_tree;
mod legacy_tls;
mod mcp;
mod mcp_approvals;
mod mcp_card;
mod mcp_opening;
mod mcp_questions;
mod mcp_requests;
mod menus;
mod moved_logins;
mod named_instance;
mod narrow_sidebar;
mod no_where;
mod operation;
mod pins;
mod profiles;
mod query_store;
mod recent_files;
mod results;
mod row_details;
mod runs;
mod schema;
mod schema_filter;
mod settings;
mod snapshots;
mod ssh;
mod ssh_prompts;
mod stale_result;
mod starters;
mod store_page;
mod tabs;
mod time_range;
mod tooltips;
mod transactions;
mod unsaved;
mod upload;
mod viewer;
mod windows_login;

use support::*;
