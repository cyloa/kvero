//! The Azure view (PLAN-AZURE-VIEW): what the Azure CLI is signed in to, listed, and built into
//! connections that live in memory and are never written to `connections.toml`.
//!
//! - `listing`: what is listed ([`Listing`]), its checks, how answers change it, and the cache's
//!   encoding.
//! - `tables`: the `[azure.<cloud>]` tables of `connections.toml` ([`CloudConfig`]), read and
//!   written.
//! - `build`: a [`Connection`] for each listed resource or database ([`build`]), with what it
//!   inherits, its unique name, and whether it is open to MCP.
//!
//! The ids and fingerprints are here: what a built connection is keyed by ([`built_id`]), and
//! what a grant or approval was given for ([`fingerprint`]).

mod build;
mod listing;
mod tables;
#[cfg(test)]
mod tests;

use sha2::{Digest, Sha256};

pub use build::{AzConn, Built, EntryState, Level, ScriptScope, base_name, build, inherited};
pub use listing::{
    AccountKind, AzAccount, AzAccounts, AzItem, AzSubscription, AzTenant, DROP_AFTER_MISSES, DROP_AFTER_SECS, Entry, ItemKind, Listing, Outcome,
    PUBLIC_ENDPOINT_PORT, Part, PartAnswer, Query, Stamp, SubEntry, public_endpoint, sql_domain, sql_host, text_ok, under_server,
};
pub use tables::{AzField, AzScope, AzSettings, AzValue, CloudConfig, DEFAULT_REFRESH_AFTER, ResourceKey, cloud_key};
pub(super) use tables::{keep_openings, make_view, missing_names, read_azure, rename_azure, write_azure};

use super::model::{Cloud, Connection, SshProfile, jump_chain};

/// What every built connection's id starts with. `valid_id` refuses `:`, so no profile can have
/// such an id, now or later.
pub const ID_PREFIX: &str = "az:";

/// Whether `id` is a built connection's.
pub fn is_built(id: &str) -> bool {
    id.starts_with(ID_PREFIX)
}

/// The id of a built connection made of `parts`: `az:` and 16 base-36 characters of a SHA-256
/// of the parts in lower case joined by a line feed, cut to 80 bits. The parts are the cloud and
/// what the resource is (PLAN-AZURE-VIEW section 7), so the id stays with a resource through a
/// move and through a change of the account `az` reaches it with.
pub fn built_id(parts: &[&str]) -> String {
    const ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let joined = parts.iter().map(|p| p.trim().to_lowercase()).collect::<Vec<_>>().join("\n");
    let hash = Sha256::digest(joined.as_bytes());
    let mut n = hash[..10].iter().fold(0u128, |n, &b| (n << 8) | u128::from(b));
    let mut digits = [b'0'; 16];
    for d in digits.iter_mut().rev() {
        *d = ALPHABET[(n % 36) as usize];
        n /= 36;
    }
    format!("{ID_PREFIX}{}", std::str::from_utf8(&digits).expect("ASCII digits"))
}

/// The id of what `item` is in `cloud`, if it holds what its kind needs.
pub fn item_id(cloud: Cloud, item: &AzItem) -> Option<String> {
    let identity = item.identity()?;
    let mut parts = vec![cloud_key(cloud)];
    parts.extend(identity.iter().map(String::as_str));
    Some(built_id(&parts))
}

/// What a grant or an approval for `c` was given for: its target and login (engine, host, port,
/// instance, database, user, auth, tenant, account, subscription, Application or Workspace ID,
/// cloud and endpoint) and the SSH hosts it goes through, and nothing that only labels it. A
/// connection that keeps its id while `az` changes the account under it, or whose host the user
/// edits, gets another fingerprint, which ends its grants.
///
/// `ssh` are the SSH profiles of the file. Every hop counts with all it says, as the same
/// database address behind another host is another database; only its script before connecting
/// does not. A chain that cannot be followed counts by why, as it connects nowhere.
pub fn fingerprint(c: &Connection, ssh: &[SshProfile]) -> u64 {
    let low = |s: &Option<String>| s.as_deref().map(|s| s.trim().to_lowercase());
    let port = c.effective_port().and_then(|p| p.known());
    let hops = c.ssh.as_deref().filter(|_| c.engine.uses(super::ConnField::Ssh)).map(|name| {
        let chain = jump_chain(ssh, name).map(|chain| chain.into_iter().map(|p| SshProfile { before: None, ..p.clone() }).collect::<Vec<_>>());
        format!("{name:?} {chain:?}")
    });
    let fields: [(&str, Option<String>); 15] = [
        ("engine", Some(format!("{:?}", c.engine))),
        ("host", low(&c.host)),
        ("port", port.map(|p| p.to_string())),
        ("instance", c.instance().map(str::to_ascii_lowercase)),
        ("database", c.database.as_deref().map(|d| d.trim().to_string())),
        ("user", c.user.as_deref().filter(|_| c.uses_password()).map(|u| u.trim().to_string())),
        ("auth", Some(format!("{:?}", c.auth()))),
        ("tenant", low(&c.tenant)),
        ("account", low(&c.account)),
        ("subscription", low(&c.subscription)),
        ("app_id", low(&c.app_id)),
        ("workspace", low(&c.workspace)),
        ("cloud", c.engine.uses(super::ConnField::Cloud).then(|| cloud_key(c.cloud).to_string())),
        ("endpoint", c.endpoint.as_deref().map(|e| e.trim().to_string())),
        ("ssh", hops),
    ];
    let mut h = Sha256::new();
    for (k, v) in fields {
        h.update(k.as_bytes());
        match v {
            Some(v) => {
                h.update(b"=");
                h.update(v.as_bytes());
            }
            None => h.update(b"-"),
        }
        h.update(b"\n");
    }
    let d = h.finalize();
    u64::from_be_bytes(d[..8].try_into().expect("eight bytes"))
}
