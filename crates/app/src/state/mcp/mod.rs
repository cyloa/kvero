//! The window's side of MCP clients' requests (PLAN-MCP sections 3 and 6). The hub
//! (`crate::mcp_hub`) keeps the requests and each MCP tab's lane, and builds the answers from
//! the engine's events; here the window takes the requests in, opens the MCP tabs and sends
//! their runs (`requests`), and shows the card that asks the user about a run (`card`).
//!
//! What goes back to the client is always an `assist::Response`, built in `kvero_core::assist` from
//! schema parts, column metadata, counts and the app's own words, through the hub's link. The
//! grid's rows never pass through here: of a run only its events' counts are read.

mod card;
mod opening;
mod requests;

pub use card::{ARM_DELAY, CardCmd, RequestCard};
pub use requests::CALL_IN_USE;
