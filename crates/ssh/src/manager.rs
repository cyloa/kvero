//! The session manager: one SSH session per SSH profile, shared by every stream through it,
//! opened on first use and closed a while after the last stream ends.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll};

use russh::ChannelStream;
use russh::client::Msg;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::watch;

use crate::SshError;
use crate::config::SshConfig;
use crate::profile::{self, SshEnv, SshOptions, SshProfile, Via};
use crate::prompt::{ChainHop, Destination, HopChain, Prompter};
use crate::session::{self, Session, Transport};
use crate::system::{self, SystemStream};

/// How many hosts a jump chain may have, the target included. A loop that names a host twice
/// is found by its name; one whose names differ (ssh_config aliases of one host) ends here.
pub(crate) const MAX_HOPS: usize = 8;

/// Hands out byte streams to `host:port` as seen from SSH hosts. Cheap to clone; all clones
/// share the sessions. Runs on any tokio runtime, the current-thread one included; sessions
/// and forwards run as tasks on it.
#[derive(Clone)]
pub struct SshManager {
    inner: Arc<Inner>,
    /// Who asks the user when a session is opened through this handle.
    prompter: Arc<dyn Prompter>,
}

type Slot = Arc<tokio::sync::Mutex<Option<Arc<Live>>>>;

struct Inner {
    env: SshEnv,
    opts: SshOptions,
    slots: Mutex<HashMap<String, Slot>>,
}

/// An open session and the count of streams using it.
struct Live {
    session: Session,
    profile: SshProfile,
    /// The SSH hosts from this machine to this session's, itself last: where the questions of
    /// a session opened through this one start.
    hops: Vec<ChainHop>,
    users: watch::Sender<usize>,
}

/// What a session is opened for, as the hosts on the way learn it: the hosts that wait for it
/// (the one whose jump host it is first), and where the stream at the end goes.
#[derive(Clone, Default)]
struct Way {
    /// The profile names of the hosts that wait, the one the stream leaves from first: for
    /// finding a loop, and for the error that names it.
    names: Vec<String>,
    /// The same hosts as the questions show them, nearest first.
    after: Vec<ChainHop>,
    to: Option<Destination>,
}

/// One user of a session; the session may close once none are left.
struct Lease {
    live: Arc<Live>,
}

impl Lease {
    fn new(live: Arc<Live>) -> Self {
        live.users.send_modify(|n| *n += 1);
        Lease { live }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.live.users.send_modify(|n| *n = n.saturating_sub(1));
    }
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

impl SshManager {
    pub fn new(env: SshEnv, opts: SshOptions, prompter: Arc<dyn Prompter>) -> Self {
        SshManager { inner: Arc::new(Inner { env, opts, slots: Mutex::new(HashMap::new()) }), prompter }
    }

    /// The same sessions, whose questions go to `prompter` when one is opened through the
    /// handle this gives: for a caller that has something to add to them.
    pub fn asking(&self, prompter: Arc<dyn Prompter>) -> Self {
        SshManager { inner: self.inner.clone(), prompter }
    }

    /// A stream to `host:port` as seen from the SSH host of `profile` (PostgreSQL, MSSQL, and
    /// MySQL through a loopback port of its own).
    pub async fn open_stream(&self, profile: &SshProfile, host: &str, port: u16) -> Result<TunnelStream, SshError> {
        self.open_stream_to(profile, &Destination::new(host, port, "")).await
    }

    /// [`SshManager::open_stream`] to `to`, which the questions of the logins on the way show
    /// at the end of their [`HopChain`], by its name.
    pub async fn open_stream_to(&self, profile: &SshProfile, to: &Destination) -> Result<TunnelStream, SshError> {
        let way = Way { to: Some(to.clone()), ..Way::default() };
        self.stream(profile, &to.host, to.port, way).await
    }

    /// Opens (or reuses) the session of `profile` and logs in, without opening a channel: the
    /// first stages of the connection test. False when there is no separate login to test: a
    /// profile through the system ssh logs in inside each stream's own ssh process. The
    /// questions on the way show `to`, where the stream that comes next goes, at the end of
    /// their chain.
    pub async fn connect(&self, profile: &SshProfile, to: Option<&Destination>) -> Result<bool, SshError> {
        if profile.via == Via::System {
            return Ok(false);
        }
        self.lease(profile, Way { to: to.cloned(), ..Way::default() }).await.map(|_| true)
    }

    /// The host and port the SSH host of `profile` is reached at, after ssh_config's `HostName`
    /// and `Port`, for a script run before connecting to it. An ssh_config that cannot be read
    /// gives the profile's own; its jump hosts change nothing here.
    pub fn address(&self, profile: &SshProfile) -> (String, u16) {
        let cfg = self.config().unwrap_or_default();
        let mut alone = profile.clone();
        alone.jump = None;
        match profile::hop_names(&cfg, &self.inner.env, &alone).into_iter().next() {
            Some(h) => (h.host, h.port),
            None => (profile.host.clone(), profile.port.unwrap_or(22)),
        }
    }

    /// Whether a live session for the profile named `name` exists.
    pub async fn is_open(&self, name: &str) -> bool {
        let slot = self.inner.slots.lock().ok().and_then(|s| s.get(name).cloned());
        match slot {
            Some(slot) => slot.lock().await.as_ref().is_some_and(|l| !l.session.is_closed()),
            None => false,
        }
    }

    /// Closes the session of the profile named `name` now; its streams fail. A profile through
    /// the system ssh has no session here: each of its streams is an ssh process of its own,
    /// which ends when the stream is dropped.
    pub async fn disconnect(&self, name: &str) {
        // The slot is emptied, not taken out of the map: a lease may hold it already and put
        // its new session there, which has to stay where the next disconnect finds it.
        let slot = self.inner.slots.lock().ok().and_then(|s| s.get(name).cloned());
        if let Some(slot) = slot
            && let Some(live) = slot.lock().await.take()
        {
            live.session.close().await;
        }
    }

    /// Closes every session, e.g. at exit.
    pub async fn close_all(&self) {
        let names: Vec<String> = self.inner.slots.lock().map(|s| s.keys().cloned().collect()).unwrap_or_default();
        for n in names {
            self.disconnect(&n).await;
        }
    }

    fn config(&self) -> io::Result<SshConfig> {
        match &self.inner.env.ssh_config {
            Some(p) => SshConfig::load(p, &self.inner.env),
            None => Ok(SshConfig::default()),
        }
    }

    fn stream<'a>(&'a self, profile: &'a SshProfile, host: &'a str, port: u16, way: Way) -> BoxFuture<'a, Result<TunnelStream, SshError>> {
        Box::pin(async move {
            if profile.via == Via::System {
                // ssh reads ssh_config itself, and says so when it cannot; here it only names the
                // SSH host in error texts.
                let cfg = self.config().unwrap_or_default();
                let s = system::start(&self.inner.env, &self.inner.opts, &cfg, profile, host, port).await?;
                let hops = system_hops(&cfg, &self.inner.env, profile);
                return Ok(TunnelStream { inner: Kind::System(s), hops });
            }
            let lease = self.lease(profile, way).await?;
            let channel = lease.live.session.open_direct(host, port, self.inner.opts.channel_timeout).await?;
            let hops = lease.live.hops.clone();
            Ok(TunnelStream { inner: Kind::Channel { stream: channel.into_stream(), lease }, hops })
        })
    }

    /// The live session of `profile`, opened if there is none, with one user counted. Its
    /// questions show the way the stream it is opened for takes.
    fn lease<'a>(&'a self, profile: &'a SshProfile, way: Way) -> BoxFuture<'a, Result<Lease, SshError>> {
        Box::pin(async move {
            let mut chain = way.names.clone();
            let looped = chain.contains(&profile.name);
            if looped || chain.len() >= MAX_HOPS {
                chain.push(profile.name.clone());
                let hops = chain.join(" → ");
                return Err(SshError::Config {
                    profile: chain[0].clone(),
                    message: if looped { format!("jump hosts form a loop: {hops}") } else { format!("more than {MAX_HOPS} hosts in the jump chain: {hops}") },
                });
            }
            let slot = self.slot(&profile.name);
            let mut guard = slot.lock().await;
            if let Some(live) = guard.as_ref()
                && !live.session.is_closed()
                && live.profile == *profile
            {
                return Ok(Lease::new(live.clone()));
            }
            // A lost session, or one for a profile that has since changed: forget it. Streams
            // still using it keep it until they end; then its reaper closes it.
            guard.take();

            let inner = &self.inner;
            let cfg = self.config().map_err(|e| SshError::Config { profile: profile.name.clone(), message: format!("cannot read ssh_config: {e}") })?;
            let mut hop = profile::resolve(&cfg, &inner.env, profile)?;
            let here = hop.chain_hop();
            // Through the jump host's channel for a nested session, else over TCP. The jump
            // host's session learns that this host waits for it, and this one learns the hosts
            // before it from the jump host's stream.
            let (transport, mut hops): (Box<dyn Transport>, Vec<ChainHop>) = match &hop.jump {
                Some(j) => {
                    chain.push(profile.name.clone());
                    let mut after = vec![here.clone()];
                    after.extend(way.after.iter().cloned());
                    let through = Way { names: chain, after, to: way.to.clone() };
                    // The jump host could not reach this one: it is this profile's host that
                    // was not reached.
                    let s = self.stream(j, &hop.host, hop.port, through).await.map_err(|e| match e {
                        SshError::Channel { ssh_host, target, reason, unreached: Some(crate::Unreached::Target) } => {
                            SshError::Channel { ssh_host, target, reason, unreached: Some(crate::Unreached::Ssh(profile.name.clone())) }
                        }
                        e => e,
                    })?;
                    let before = s.hops.clone();
                    (Box::new(s), before)
                }
                None => (Box::new(session::tcp_connect(&profile.name, &hop.host, hop.port, inner.opts.connect_timeout).await?), Vec::new()),
            };
            hops.push(here);
            let asking = hops.len() - 1;
            hop.chain = HopChain { hops: hops.iter().chain(&way.after).cloned().collect(), asking, to: way.to, note: profile.note.clone() };
            let session = session::connect(&inner.env, &inner.opts, self.prompter.clone(), &hop, transport).await?;
            let (users, rx) = watch::channel(0usize);
            let live = Arc::new(Live { session, profile: profile.clone(), hops, users });
            spawn_reaper(Arc::downgrade(&self.inner), profile.name.clone(), Arc::downgrade(&live), rx, inner.opts.idle_close);
            *guard = Some(live.clone());
            Ok(Lease::new(live))
        })
    }

    fn slot(&self, name: &str) -> Slot {
        let mut slots = self.inner.slots.lock().unwrap_or_else(|p| p.into_inner());
        slots.entry(name.to_owned()).or_default().clone()
    }
}

#[cfg(test)]
mod tests;

/// The hosts of a stream through the system ssh, from this machine on, with ssh_config applied
/// as the built-in client applies it ([`profile::hop_names`]), so that a chain that mixes the
/// two names each host alike. ssh logs in to each without asking the app anything, so this is
/// only what a session opened through such a stream shows before its own host.
fn system_hops(cfg: &SshConfig, env: &SshEnv, profile: &SshProfile) -> Vec<ChainHop> {
    let mut hops: Vec<ChainHop> =
        profile::hop_names(cfg, env, profile).into_iter().map(|h| ChainHop { profile: h.profile, user: h.user, host: h.host, port: h.port }).collect();
    hops.reverse();
    hops
}

/// Closes a session once it has had no users for `grace`.
fn spawn_reaper(inner: Weak<Inner>, name: String, live: Weak<Live>, mut users: watch::Receiver<usize>, grace: std::time::Duration) {
    tokio::spawn(async move {
        loop {
            if users.wait_for(|n| *n == 0).await.is_err() {
                return;
            }
            tokio::select! {
                () = tokio::time::sleep(grace) => {}
                r = users.changed() => {
                    if r.is_err() {
                        return;
                    }
                    continue;
                }
            }
            let Some(this) = live.upgrade() else { return };
            // Take it out of its slot under the slot's lock, so that no new user can pick it
            // up in between.
            if let Some(inner) = inner.upgrade() {
                let slot = inner.slots.lock().ok().and_then(|s| s.get(&name).cloned());
                if let Some(slot) = slot {
                    let mut g = slot.lock().await;
                    if *this.users.borrow() != 0 {
                        continue;
                    }
                    if g.as_ref().is_some_and(|l| Arc::ptr_eq(l, &this)) {
                        g.take();
                    }
                }
            }
            this.session.close().await;
            return;
        }
    });
}

/// A byte stream to the target: an SSH channel, or the standard streams of a system `ssh -W`.
/// When the SSH session behind a channel is lost, reads and writes fail with
/// `ConnectionAborted` and a message naming the session, instead of looking like a clean end.
pub struct TunnelStream {
    inner: Kind,
    /// The SSH hosts from this machine to the one the stream leaves from, that one last.
    hops: Vec<ChainHop>,
}

enum Kind {
    Channel { stream: ChannelStream<Msg>, lease: Lease },
    System(SystemStream),
}

impl TunnelStream {
    fn lost(lease: &Lease) -> io::Error {
        let s = &lease.live.session;
        io::Error::new(io::ErrorKind::ConnectionAborted, format!("SSH session with {} was lost: {}", s.label, s.lost_reason()))
    }
}

impl AsyncRead for TunnelStream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().inner {
            Kind::Channel { stream, lease } => {
                // A read into a full buffer returns nothing without meaning the end.
                let had_room = buf.remaining() > 0;
                let before = buf.filled().len();
                match Pin::new(stream).poll_read(cx, buf) {
                    Poll::Ready(Ok(())) if had_room && buf.filled().len() == before && lease.live.session.is_closed() => Poll::Ready(Err(Self::lost(lease))),
                    Poll::Ready(Err(_)) if lease.live.session.is_closed() => Poll::Ready(Err(Self::lost(lease))),
                    other => other,
                }
            }
            Kind::System(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for TunnelStream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        match &mut self.get_mut().inner {
            Kind::Channel { stream, lease } => match Pin::new(stream).poll_write(cx, data) {
                Poll::Ready(Err(_)) if lease.live.session.is_closed() => Poll::Ready(Err(Self::lost(lease))),
                other => other,
            },
            Kind::System(s) => Pin::new(s).poll_write(cx, data),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().inner {
            Kind::Channel { stream, lease } => match Pin::new(stream).poll_flush(cx) {
                Poll::Ready(Err(_)) if lease.live.session.is_closed() => Poll::Ready(Err(Self::lost(lease))),
                other => other,
            },
            Kind::System(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().inner {
            Kind::Channel { stream, .. } => Pin::new(stream).poll_shutdown(cx),
            Kind::System(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}
