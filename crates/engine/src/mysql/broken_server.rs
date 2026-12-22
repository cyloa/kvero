//! What a broken or hostile server may answer to the login, to the settings the driver reads after
//! it and as the header of a result, from a fake server on 127.0.0.1. Each answer gives an error or
//! is read as far as it can be; none may panic, in the login or in a task it leaves behind, since a
//! panic ends the app.

use std::cell::Cell;
use std::sync::Once;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::*;

thread_local! {
    /// The panics on this thread, also those tokio caught in a spawned task.
    static PANICS: Cell<usize> = const { Cell::new(0) };
}

/// Counts the panics of every thread from now on.
fn count_panics() {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let usual = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            PANICS.set(PANICS.get() + 1);
            usual(info);
        }));
    });
}

/// The server's end of a connection. What the client no longer takes is dropped.
struct Wire {
    stream: TcpStream,
    seq: u8,
}

impl Wire {
    async fn send(&mut self, payload: &[u8]) {
        let len = u32::try_from(payload.len()).unwrap().to_le_bytes();
        let mut packet = vec![len[0], len[1], len[2], self.seq];
        packet.extend_from_slice(payload);
        self.seq = self.seq.wrapping_add(1);
        let _ = self.stream.write_all(&packet).await;
    }

    /// The client's next packet; empty once it is gone.
    async fn recv(&mut self) -> Vec<u8> {
        let mut head = [0; 4];
        if self.stream.read_exact(&mut head).await.is_err() {
            return Vec::new();
        }
        self.seq = head[3].wrapping_add(1);
        let mut payload = vec![0; u32::from_le_bytes([head[0], head[1], head[2], 0]) as usize];
        let _ = self.stream.read_exact(&mut payload).await;
        payload
    }

    /// Greets the client and takes its login.
    async fn greet(&mut self, version: &str, capabilities: u32) {
        self.send(&handshake(version, capabilities)).await;
        self.recv().await;
    }

    /// Lets the client in and answers its question for the settings with one row of `values`.
    async fn let_in(&mut self, values: [&str; 2]) {
        self.send(OK).await;
        self.recv().await;
        self.send(&[2]).await;
        self.send(&column(ColumnType::MYSQL_TYPE_VAR_STRING)).await;
        self.send(&column(ColumnType::MYSQL_TYPE_VAR_STRING)).await;
        self.send(&values.map(text).concat()).await;
        self.send(END).await;
    }
}

const SSL: u32 = 0x800;
const LONG_PASSWORD: u32 = 1;
const MYSQL: &str = "8.4.0";
const SETTINGS: [&str; 2] = ["67108864", "28800"];

/// RSA keys of 1024 and 512 bits, made for these tests: as MySQL sends one, and as OpenSSL's older
/// form has it.
const KEY: &str = "-----BEGIN PUBLIC KEY-----\n\
MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDk5kNeMo98F6/rzVd0Z4syfeDs\n\
/Skw8o3CY4dZGaqzHzukJ5HklYS1kOvxYMI0zkd7rF0zw4xsOvGx4UFZH74RtCvn\n\
i2jsQoQHol/lp/BJAu4M88Fd86Iv13nBmH9J1D9X+Q7ShqT2hufXNDRShhX9DmcQ\n\
5NLQ6LvTogxV+tr79wIDAQAB\n\
-----END PUBLIC KEY-----\n";
const OLD_FORM: &str = "-----BEGIN RSA PUBLIC KEY-----\n\
MIGJAoGBAOTmQ14yj3wXr+vNV3RnizJ94Oz9KTDyjcJjh1kZqrMfO6QnkeSVhLWQ\n\
6/FgwjTOR3usXTPDjGw68bHhQVkfvhG0K+eLaOxChAeiX+Wn8EkC7gzzwV3zoi/X\n\
ecGYf0nUP1f5DtKGpPaG59c0NFKGFf0OZxDk0tDou9OiDFX62vv3AgMBAAE=\n\
-----END RSA PUBLIC KEY-----\n";
const SHORT_KEY: &str = "-----BEGIN PUBLIC KEY-----\n\
MFwwDQYJKoZIhvcNAQEBBQADSwAwSAJBAKLYO4oaBZ4TzQh2V+9au3WZr0RhU+J9\n\
dVbSGXEaH3Jvq3oivlwinWEE9H0Dj6VTbaiMwv9nirn1WEn9C49q+n8CAwEAAQ==\n\
-----END PUBLIC KEY-----\n";

const OK: &[u8] = &[0, 0, 0, 2, 0, 0, 0];
/// The end of a result's rows.
const END: &[u8] = &[0xfe, 0, 0, 2, 0, 0, 0];

/// Text with its length before it.
fn text(s: &str) -> Vec<u8> {
    [&[u8::try_from(s.len()).unwrap()], s.as_bytes()].concat()
}

/// The first packet of a server, which can do all but what `without` names.
fn handshake(version: &str, without: u32) -> Vec<u8> {
    let capabilities = (!without).to_le_bytes();
    let mut p = vec![10];
    p.extend_from_slice(version.as_bytes());
    p.extend_from_slice(&[0, 7, 0, 0, 0]);
    p.extend_from_slice(b"12345678\0");
    p.extend_from_slice(&capabilities[..2]);
    p.extend_from_slice(&[45, 2, 0]);
    p.extend_from_slice(&capabilities[2..]);
    p.push(21);
    // The last four bytes are MariaDB's further capabilities.
    p.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]);
    p.extend_from_slice(b"123456789012\0caching_sha2_password\0");
    p
}

/// The request to log in by `plugin` instead.
fn switch_to(plugin: &str, nonce: &[u8]) -> Vec<u8> {
    [&[0xfe], plugin.as_bytes(), &[0], nonce].concat()
}

/// A result's column of type `t`.
fn column(t: ColumnType) -> Vec<u8> {
    let mut p = ["def", "", "", "", "c", ""].map(text).concat();
    p.extend_from_slice(&[12, 45, 0, 255, 0, 0, 0, t as u8, 0, 0, 0, 0, 0]);
    p
}

/// Logs in to the fake server with `password` as the driver does, and gives the session or the
/// error it would show.
async fn log_in(port: u16, tls: TlsMode, password: &str) -> Result<(Conn, Endpoint), DbError> {
    let mut conn = Connection::new(Engine::Mysql);
    conn.tls = Some(tls);
    let mut login = MyLogin { conn, route: Route::Direct, host: "127.0.0.1".into(), port, user: "tester".into(), tls: tls != TlsMode::Off };
    let way = login.open(&mut |_| {}).await.expect("the fake server listens");
    match login.attempt(way, Some(&Secret::new(password))).await {
        Ok(session) => Ok(session),
        Err(Refusal::Failed(e)) => Err(e),
        Err(_) => panic!("the server refused no password"),
    }
}

/// What `client` makes of `server`, which takes one connection. Both run on this thread, as does
/// what the client leaves behind (the connection's end), so that every panic is counted here.
fn against<T>(server: impl AsyncFnOnce(&mut Wire), client: impl AsyncFnOnce(u16) -> T) -> T {
    count_panics();
    let before = PANICS.get();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let answer = runtime.block_on(async {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let serve = async {
            let mut wire = Wire { stream: listener.accept().await.unwrap().0, seq: 0 };
            server(&mut wire).await;
            // Until the client is gone.
            let _ = wire.stream.shutdown().await;
            let _ = tokio::io::copy(&mut wire.stream, &mut tokio::io::sink()).await;
        };
        let both = async { tokio::join!(client(port), serve).0 };
        let answer = tokio::time::timeout(Duration::from_secs(20), both).await.expect("neither side waits for the other");
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        answer
    });
    assert_eq!(PANICS.get(), before, "a panic, which ends the app");
    answer
}

/// How a login with `password` over plain TCP goes: the server's version, or the error.
fn login(password: &str, server: impl AsyncFnOnce(&mut Wire)) -> Result<(u16, u16, u16), String> {
    against(server, async |port| log_in(port, TlsMode::Off, password).await.map(|(c, _)| c.server_version()).map_err(|e| e.message))
}

/// The version a server gives in its greeting, which may be any text: one whose digits are not
/// ASCII's is refused by name.
#[test]
fn a_servers_version() {
    let version = |v: &str| {
        login("secret", async |w| {
            w.greet(v, SSL).await;
            w.let_in(SETTINGS).await;
        })
    };
    for (v, want) in [("8.4.0", (8, 4, 0)), ("8.0.36-für uns", (8, 0, 36)), ("5.5.5-11.8.0-MariaDB", (11, 8, 0)), ("", (0, 0, 0)), ("99.99.999", (99, 99, 999))]
    {
        assert_eq!(version(v), Ok(want), "{v}");
    }
    for v in ["٨.٤.٠", "٨.٤.٠-MariaDB", "8.4.٠"] {
        assert!(version(v).is_err_and(|e| e.contains(v)), "{v}");
    }
}

/// MariaDB's `ed25519` and `parsec` accounts, whose plugins are not built in, are refused by name,
/// with a password and without one, and nothing of the password is sent.
#[test]
fn a_plugin_that_is_not_built_in() {
    for plugin in ["client_ed25519", "parsec", "dialog"] {
        for password in ["secret", ""] {
            let e = login(password, async |w| {
                w.greet("11.8.0-MariaDB", SSL).await;
                w.send(&switch_to(plugin, &[7; 32])).await;
            })
            .unwrap_err();
            assert!(e.contains(plugin), "{e}");
        }
    }
}

/// `caching_sha2_password` over plain TCP: the password goes encrypted with the key the server
/// sends. One that is no RSA public key in PEM, or is too short for the password, is refused
/// before anything is encrypted with it; the login works with a good one in either form.
#[test]
fn the_servers_public_key() {
    let with_key = |password: &str, key: &[u8]| {
        let mut sent = 0;
        let got = login(password, async |w| {
            w.greet(MYSQL, SSL).await;
            w.send(&[1, 4]).await;
            assert_eq!(w.recv().await, [2], "asks for the key");
            w.send(key).await;
            sent = w.recv().await.len();
            w.let_in(SETTINGS).await;
        });
        (got.map(drop), sent)
    };
    let pem = |pem: &str| [&[1], pem.as_bytes()].concat();
    let in_pem = |body: &str| pem(&format!("-----BEGIN PUBLIC KEY-----\n{body}\n-----END PUBLIC KEY-----\n"));
    for good in [pem(KEY), pem(OLD_FORM), pem(&KEY.replace('\n', "\r\n")), pem(&format!("a comment\n{KEY}\n{SHORT_KEY}"))] {
        assert_eq!(with_key("secret", &good), (Ok(()), 128), "{}", String::from_utf8_lossy(&good));
    }
    assert_eq!(with_key("012345678901234567890", &pem(SHORT_KEY)), (Ok(()), 64), "the longest password the key takes");

    let body: String = KEY.lines().filter(|l| !l.starts_with('-')).collect();
    let der = |bytes: &[u8]| in_pem(&base64(bytes));
    let bad: Vec<(&str, Vec<u8>)> = vec![
        ("an empty packet", Vec::new()),
        ("an empty key", vec![1]),
        ("no PEM", pem("secret")),
        ("no end", pem(&KEY.replace("-----END PUBLIC KEY-----", ""))),
        ("the end of another", pem(&KEY.replace("END PUBLIC", "END RSA PUBLIC"))),
        ("not UTF-8", [pem("-----BEGIN PUBLIC KEY-----\n"), vec![0xff, 0xfe], b"\n-----END PUBLIC KEY-----".to_vec()].concat()),
        ("nothing in it", in_pem("")),
        ("no base64", in_pem("MIGf*A0G")),
        ("base64 cut short", in_pem(&body[..body.len() - 1])),
        ("base64 with bits left over", in_pem("MIH=")),
        ("a key cut short", in_pem(&body[..120])),
        ("the lengths alone", der(&[0x30])),
        ("a length beyond the end", der(&[0x30, 0x84, 0xff, 0xff, 0xff, 0xff])),
        ("a length of 127 bytes", der(&[0x30, 0xff, 1])),
        ("another type", der(&[0x31, 0])),
        ("an empty algorithm and bit string", der(&[0x30, 4, 0x30, 0, 3, 0])),
        ("a bit string with unused bits", der(&[0x30, 6, 0x30, 0, 3, 2, 1, 0])),
        ("a modulus of zero", der(&[0x30, 13, 0x30, 0, 3, 9, 0, 0x30, 6, 2, 1, 0, 2, 1, 3])),
        ("a modulus of one byte", der(&[0x30, 13, 0x30, 0, 3, 9, 0, 0x30, 6, 2, 1, 5, 2, 1, 3])),
    ];
    for (what, key) in bad {
        let (got, sent) = with_key("secret", &key);
        assert!(got.as_ref().is_err_and(|e| e.contains("public key")), "{what}: {got:?}");
        assert!(sent <= 1, "{what}: {sent} bytes sent");
    }
    let (got, sent) = with_key("0123456789012345678901", &pem(SHORT_KEY));
    assert!(got.as_ref().is_err_and(|e| e.contains("too long")), "{got:?}");
    assert!(sent <= 1, "{sent} bytes sent");
}

/// `bytes` in base64.
fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = u32::from_be_bytes([0, chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)]);
        for i in 0..4 {
            out.push(if i <= chunk.len() { char::from(DIGITS[(n >> (18 - 6 * i)) as usize & 63]) } else { '=' });
        }
    }
    out
}

/// A second request to switch, and a switch to `caching_sha2_password` without the bytes the
/// password is mixed with.
#[test]
fn a_switch_without_its_bytes() {
    let twice = login("secret", async |w| {
        w.greet(MYSQL, SSL).await;
        w.send(&switch_to("mysql_native_password", b"12345678901234567890\0")).await;
        w.recv().await;
        w.send(&switch_to("mysql_native_password", b"12345678901234567890\0")).await;
    });
    assert!(twice.is_err(), "{twice:?}");
    let bare = login("secret", async |w| {
        w.greet(MYSQL, SSL).await;
        w.send(&switch_to("caching_sha2_password", b"")).await;
        w.recv().await;
        w.send(&[1, 4]).await;
        w.recv().await;
        w.send(&[&[1], KEY.as_bytes()].concat()).await;
    });
    assert!(bare.is_err(), "{bare:?}");
}

/// Settings that are no numbers leave the driver's own; the session works.
#[test]
fn settings_that_are_no_numbers() {
    for values in [["many", "soon"], ["-1", "-1"], ["", "1.5"], ["99999999999999999999", "99999999999999999999"], ["18446744073709551615", "0"]] {
        let got = login("secret", async |w| {
            w.greet(MYSQL, SSL).await;
            w.let_in(values).await;
        });
        assert_eq!(got, Ok((8, 4, 0)), "{values:?}");
    }
}

/// How the first question of the session, the one for the settings, goes when it is answered with
/// `packets`.
fn settings(packets: &[Vec<u8>]) -> Result<(), String> {
    login("secret", async |w| {
        w.greet(MYSQL, SSL).await;
        w.send(OK).await;
        w.recv().await;
        for p in packets {
            w.send(p).await;
        }
    })
    .map(drop)
}

/// The header of a result: a number of columns no server has is not taken at its word, and an
/// empty packet is neither a row nor the end of the rows.
#[test]
fn a_results_header() {
    let c = || column(ColumnType::MYSQL_TYPE_VAR_STRING);
    let count = |n: u64| [&[0xfe], &n.to_le_bytes()[..]].concat();
    assert_eq!(settings(&[vec![2], c(), c(), ["1024", "1"].map(text).concat(), END.to_vec()]), Ok(()));
    assert_eq!(settings(&[vec![1], c(), text("1024"), END.to_vec()]), Ok(()), "a value short");
    for n in [u64::MAX, u64::MAX / 24, 1 << 40, 70_000] {
        assert!(settings(&[count(n), c()]).is_err(), "{n} columns");
    }
    assert!(settings(&[vec![0xfc, 0, 0], c()]).is_err(), "no columns");
    assert!(settings(&[Vec::new()]).is_err(), "an empty header");
    assert!(settings(&[vec![1], Vec::new()]).is_err(), "an empty column");
    assert!(settings(&[vec![1], c(), Vec::new()]).is_err(), "an empty row");
}

/// How a statement of the client's, run by its handle, goes on a session of a server of `version`
/// that answers its execution with `packets`.
fn executed(version: &str, without: u32, packets: &[Vec<u8>]) -> Result<Vec<mysql_async::Row>, String> {
    let server = async |w: &mut Wire| {
        w.greet(version, without | SSL).await;
        w.let_in(SETTINGS).await;
        // The statement's handle, with one column and no parameters.
        w.recv().await;
        w.send(&[0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await;
        w.send(&column(ColumnType::MYSQL_TYPE_LONG)).await;
        w.recv().await;
        for p in packets {
            w.send(p).await;
        }
    };
    against(server, async |port| {
        let (mut c, _way) = log_in(port, TlsMode::Off, "secret").await.map_err(|e| e.message)?;
        c.exec::<mysql_async::Row, _, _>("SELECT 1", ()).await.map_err(|e| e.to_string())
    })
}

/// Results of the binary protocol: a column of a type that is never sent, and a second result
/// that leaves out its columns, which only a statement's first can.
#[test]
fn a_statements_result() {
    use ColumnType as T;
    let row = vec![0, 0, 5, 0, 0, 0];
    let rows = executed(MYSQL, 0, &[vec![1], column(T::MYSQL_TYPE_LONG), row.clone(), END.to_vec()]).unwrap();
    assert_eq!((rows.len(), rows[0].as_ref(0)), (1, Some(&Value::Int(5))));
    for t in [T::MYSQL_TYPE_TIMESTAMP2, T::MYSQL_TYPE_DATETIME2, T::MYSQL_TYPE_TIME2, T::MYSQL_TYPE_TYPED_ARRAY, T::MYSQL_TYPE_UNKNOWN] {
        assert!(executed(MYSQL, 0, &[vec![1], column(t), row.clone(), END.to_vec()]).is_err(), "{t:?}");
    }
    let mariadb = |packets: &[Vec<u8>]| executed("5.5.5-11.8.0-MariaDB", LONG_PASSWORD, packets);
    // A byte after the number of columns says whether they follow.
    let known = vec![1, 0];
    let rows = mariadb(&[known.clone(), row.clone(), END.to_vec()]).unwrap();
    assert_eq!((rows.len(), rows[0].as_ref(0)), (1, Some(&Value::Int(5))));
    let more = vec![0xfe, 0, 0, 10, 0, 0, 0];
    assert!(mariadb(&[known.clone(), row.clone(), more, known, row, END.to_vec()]).is_err());
}

/// A TLS handshake that fails, or that the login's time limit ends: the connection goes, without
/// a word of farewell over a stream that is gone.
#[test]
fn a_tls_handshake_that_fails() {
    for tls in [TlsMode::Prefer, TlsMode::Verify] {
        let got = against(
            async |w| {
                w.greet(MYSQL, 0).await;
                let _ = w.stream.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").await;
            },
            async |port| log_in(port, tls, "secret").await.map(drop),
        );
        assert!(got.is_err(), "{got:?}");
        let in_time = against(
            async |w| {
                w.greet(MYSQL, 0).await;
                // The client's first TLS message, which is not answered.
                let _ = w.stream.read_u8().await;
            },
            async |port| {
                let limit = Duration::from_millis(300);
                let r = tokio::time::timeout(limit, log_in(port, tls, "secret")).await;
                r.map(|r| r.map(drop))
            },
        );
        assert!(!matches!(in_time, Ok(Ok(()))), "{in_time:?}");
    }
}
