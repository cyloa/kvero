//! Processes where no port provides the calls yet: every process counts as running, so nothing
//! in use is removed, and nothing else can be told.

pub(super) fn is_alive(_pid: u32) -> bool {
    true
}

pub(super) fn user_id() -> Option<u32> {
    None
}

pub(super) fn account_name() -> Option<String> {
    None
}

pub(super) fn host_name() -> Option<String> {
    None
}

pub(super) fn set_non_dumpable() -> bool {
    false
}

pub(super) fn is_dumpable() -> Option<bool> {
    None
}

pub(super) fn hide_console(_cmd: &mut std::process::Command) {}

/// Nothing yet: see `process::own_group`.
pub(super) fn own_group(_cmd: &mut std::process::Command) {}

/// Nothing yet: see `process::end_group`.
pub(super) fn end_group(_pid: u32) {}

/// No group to end: the caller ends the child itself.
pub(super) struct Group;

impl Group {
    pub(super) fn of(_pid: u32) -> Group {
        Group
    }

    pub(super) fn end(&self) {}
}

/// Nothing: there is no execute bit (see `process::make_executable`).
pub(super) fn make_executable(_path: &std::path::Path) -> std::io::Result<()> {
    Ok(())
}
