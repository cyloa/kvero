//! Kvero. Without arguments it opens the window; `kvero --exec <connection> <sql>` runs a
//! query headlessly and prints TSV; `kvero mcp` is the bridge an MCP client starts
//! (PLAN-MCP section 2).
//!
//! On Windows it is a window program, so that no console window opens with the window. The
//! modes that talk to the user in a terminal borrow the console of the one they were started
//! from (`terminal::use_parent_console`). The attribute has to be here, on the binary itself.
#![cfg_attr(windows, windows_subsystem = "windows")]

use kvero_platform::terminal::use_parent_console;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The file dialog of a running Kvero, on a system where a second process asks for it.
    kvero_platform::picker::run_helper(&args);
    // Not the MCP bridge, which talks through the pipes its client gave it and nothing else.
    if !args.is_empty() && args != ["mcp"] {
        use_parent_console();
    }
    match args.first().map(String::as_str) {
        Some("--exec") => std::process::exit(kvero::exec::main(&args[1..])),
        Some("mcp") => std::process::exit(kvero::mcp::main(&args[1..])),
        None => {
            if let Err(e) = kvero::gui::run() {
                use_parent_console();
                eprintln!("kvero: {e}");
                std::process::exit(1);
            }
        }
        Some(_) => {
            eprintln!("usage: kvero                      open the window");
            eprintln!("       kvero --exec <connection name or id> <sql | ->");
            eprintln!("       kvero mcp                  the MCP server an MCP client starts");
            eprintln!("       kvero mcp --print-config   how to set a client up for it");
            eprintln!("       kvero mcp --check-sandbox  what a sandboxed command can reach");
            std::process::exit(2);
        }
    }
}
