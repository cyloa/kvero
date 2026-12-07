//! SSH servers for the engine's tests (russh's server, on loopback ports; no Docker): user
//! `tester` logs in with a password or a key, as the server is told. A server with an inner
//! one runs it on a channel to the inner one's name (by default [`INNER`]) on port 22, as a
//! jump host forwards to the next hop; one told to forward a port connects a channel to
//! `localhost` on that port to the test's own loopback; every other channel is refused.

use std::sync::Arc;
use std::time::Duration;

use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::{PrivateKey, PublicKey};
use russh::server::{self, Auth, Msg};
use russh::{Channel, ChannelOpenFailure, MethodKind, MethodSet};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::oneshot;

/// The host name of a jump host's inner server, as the outer server knows it, unless the inner
/// server's [`Spec::name`] says another.
pub const INNER: &str = "inner.test";

/// How `tester` logs in.
#[derive(Clone)]
pub enum Login {
    Password(&'static str),
    Key(PublicKey),
}

/// One server: its login, the server it runs for a channel to that one's name, how long it
/// takes to check a password, as a server far away does, and its host key.
#[derive(Clone)]
pub struct Spec {
    pub login: Login,
    pub inner: Option<Box<Spec>>,
    pub checks_for: Duration,
    /// The seed of its Ed25519 host key: another seed is the same server reinstalled.
    pub host_key: u8,
    /// The name its outer server forwards to it by, on port 22.
    pub name: &'static str,
    /// A port a channel to `localhost` reaches on 127.0.0.1, as a server in front of the
    /// test's fake HTTPS server would.
    pub forward: Option<u16>,
}

impl Spec {
    /// A server where `tester` logs in with `login`, at once, with the host key of seed 7,
    /// known as [`INNER`] to an outer one.
    pub fn new(login: Login) -> Spec {
        Spec { login, inner: None, checks_for: Duration::ZERO, host_key: 7, name: INNER, forward: None }
    }

    /// This server, with `inner` behind it.
    pub fn through(self, inner: Spec) -> Spec {
        Spec { inner: Some(Box::new(inner)), ..self }
    }

    fn methods(&self) -> MethodSet {
        match self.login {
            Login::Password(_) => MethodSet::from(&[MethodKind::Password][..]),
            Login::Key(_) => MethodSet::from(&[MethodKind::PublicKey][..]),
        }
    }

    fn reject(&self) -> Auth {
        Auth::Reject { proceed_with_methods: Some(self.methods()), partial_success: false }
    }

    fn takes(&self, user: &str, key: &PublicKey) -> bool {
        matches!(&self.login, Login::Key(k) if user == "tester" && k.key_data() == key.key_data())
    }
}

impl server::Handler for Spec {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        tokio::time::sleep(self.checks_for).await;
        Ok(match self.login {
            Login::Password(p) if user == "tester" && password == p => Auth::Accept,
            _ => self.reject(),
        })
    }

    async fn auth_publickey_offered(&mut self, user: &str, offer: server::PublicKeyOffer<'_>) -> Result<Auth, Self::Error> {
        Ok(if self.takes(user, offer.public_key) { Auth::Accept } else { self.reject() })
    }

    async fn auth_publickey(&mut self, user: &str, key: server::VerifiedPublicKey<'_>) -> Result<Auth, Self::Error> {
        Ok(if self.takes(user, key.public_key) { Auth::Accept } else { self.reject() })
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host: &str,
        port: u32,
        _originator: &str,
        _originator_port: u32,
        reply: server::ChannelOpenHandle,
        _session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        match &self.inner {
            Some(inner) if host == inner.name => {
                reply.accept().await;
                tokio::spawn(serve((**inner).clone(), channel.into_stream()));
            }
            _ if host == "localhost" && self.forward.is_some_and(|f| u32::from(f) == port) => {
                match tokio::net::TcpStream::connect(("127.0.0.1", port as u16)).await {
                    Ok(mut tcp) => {
                        reply.accept().await;
                        tokio::spawn(async move {
                            let mut stream = channel.into_stream();
                            let _ = tokio::io::copy_bidirectional(&mut stream, &mut tcp).await;
                        });
                    }
                    Err(_) => reply.reject(ChannelOpenFailure::Other { code: 2, reason: "Connection refused".into() }).await,
                }
            }
            _ => {
                let refused = ChannelOpenFailure::Other { code: 2, reason: "Connection refused".into() };
                reply.reject(refused).await;
            }
        }
        Ok(())
    }
}

/// Runs `spec`'s server on one connection until it ends.
async fn serve<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(spec: Spec, stream: S) {
    let config = server::Config {
        keys: vec![PrivateKey::from(Ed25519Keypair::from_seed(&[spec.host_key; 32]))],
        auth_rejection_time: Duration::ZERO,
        auth_rejection_time_initial: Some(Duration::ZERO),
        methods: spec.methods(),
        ..Default::default()
    };
    if let Ok(running) = server::run_stream(Arc::new(config), stream, spec).await {
        let _ = running.await;
    }
}

/// A server listening on a loopback port, on a thread of its own; stopped when dropped.
pub struct Server {
    pub port: u16,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    pub fn start(spec: Spec) -> Server {
        let (port_tx, port_rx) = std::sync::mpsc::channel();
        let (stop, stopped) = oneshot::channel::<()>();
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                port_tx.send(listener.local_addr().unwrap().port()).unwrap();
                tokio::pin!(stopped);
                loop {
                    tokio::select! {
                        _ = &mut stopped => return,
                        accepted = listener.accept() => {
                            let Ok((socket, _)) = accepted else { return };
                            tokio::spawn(serve(spec.clone(), socket));
                        }
                    }
                }
            });
        });
        Server { port: port_rx.recv().unwrap(), stop: Some(stop), thread: Some(thread) }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
