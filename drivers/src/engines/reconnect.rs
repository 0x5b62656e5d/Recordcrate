use crate::Error;
use crate::engines::{keyword, transport};
use reqwest::Client;
use socket2::{SockRef, TcpKeepalive};
use std::fmt::{Display, Formatter};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};
use tokio::net::TcpStream;

pub const CHECK_TIMEOUT: Duration = Duration::from_secs(5);
pub const IDLE_CHECK: Duration = Duration::from_secs(60);
pub const KEEPALIVE_IDLE: Duration = Duration::from_secs(30);
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
pub const KEEPALIVE_RETRIES: u32 = 3;
pub const LOST_CHANGE: &str = "The connection to the server was lost. It has been reopened; the change may or may not have been saved.";
pub const LOST_SESSION: &str = "The connection to the server was lost and has been reopened. This tab's transaction, temporary tables and session settings are gone. Run the statement again.";
const READ_KEYWORDS: [&str; 6] = ["DESC", "DESCRIBE", "SELECT", "SHOW", "TABLE", "VALUES"];
const WRITE_WORDS: [&str; 17] = [
    "ALTER", "CALL", "CREATE", "DELETE", "DO", "DROP", "EXEC", "EXECUTE", "GRANT", "INSERT",
    "INTO", "MERGE", "NEXTVAL", "REVOKE", "SETVAL", "TRUNCATE", "UPDATE",
];

#[derive(Debug)]
pub struct Lost {
    pub message: String,
    pub sent: bool,
}

pub struct Idle {
    since: Mutex<SystemTime>,
}

pub type Build = Box<dyn Fn() -> Result<Client, Error> + Send + Sync>;

pub struct Pool {
    build: Build,
    client: Mutex<Client>,
    idle: Idle,
}

impl Display for Lost {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Lost {}

impl Default for Idle {
    fn default() -> Idle {
        Idle {
            since: Mutex::new(SystemTime::now()),
        }
    }
}

impl Idle {
    pub fn touch(&self) {
        if let Ok(mut since) = self.since.lock() {
            *since = SystemTime::now();
        }
    }

    // Wall-clock time, because the monotonic clock stops while the Mac sleeps.
    pub fn is_stale(&self) -> bool {
        match self.since.lock() {
            Ok(since) => since.elapsed().map_or(true, |elapsed| elapsed > IDLE_CHECK),
            Err(_) => true,
        }
    }
}

impl Pool {
    pub fn new(build: Build) -> Result<Pool, Error> {
        let client: Client = build()?;

        Ok(Pool {
            build,
            client: Mutex::new(client),
            idle: Idle::default(),
        })
    }

    // Pooled connections that sat idle may have died silently, e.g. while the Mac slept.
    pub fn current(&self) -> Client {
        let stale: bool = self.idle.is_stale();
        self.idle.touch();
        let mut client: MutexGuard<'_, Client> =
            self.client.lock().unwrap_or_else(PoisonError::into_inner);
        if stale {
            match (self.build)() {
                Ok(fresh) => {
                    *client = fresh;
                    log::info!("Opening new connections after sitting idle");
                }
                Err(err) => log::warn!("Could not open new connections: {}", err),
            }
        }

        client.clone()
    }
}

pub fn lost(message: impl Display) -> Error {
    Box::new(Lost {
        message: message.to_string(),
        sent: true,
    })
}

pub fn unsent(message: impl Display) -> Error {
    Box::new(Lost {
        message: message.to_string(),
        sent: false,
    })
}

pub fn is_lost(err: &Error) -> bool {
    err.is::<Lost>()
}

pub fn was_sent(err: &Error) -> bool {
    err.downcast_ref::<Lost>().is_none_or(|lost| lost.sent)
}

pub fn labelled(label: String, err: Error) -> Error {
    if is_lost(&err) {
        return err;
    }

    format!("{}: {}", label, err).into()
}

pub fn plain(err: Error) -> Error {
    if is_lost(&err) {
        return err.to_string().into();
    }

    err
}

pub fn reads_only(statement: &str) -> bool {
    if !READ_KEYWORDS.contains(&keyword(statement).as_str()) {
        return false;
    }
    let body: &str = statement.trim().trim_end_matches(';');
    if body.contains(';') {
        return false;
    }

    !body
        .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .any(|word| WRITE_WORDS.contains(&word.to_ascii_uppercase().as_str()))
}

pub fn sending(err: reqwest::Error) -> Error {
    if err.is_connect() {
        return unsent(transport(err));
    }

    lost(transport(err))
}

pub fn probes() -> TcpKeepalive {
    TcpKeepalive::new()
        .with_time(KEEPALIVE_IDLE)
        .with_interval(KEEPALIVE_INTERVAL)
        .with_retries(KEEPALIVE_RETRIES)
}

pub fn keepalive(stream: &TcpStream) -> std::io::Result<()> {
    SockRef::from(stream).set_tcp_keepalive(&probes())
}
