use crate::Error;
use crate::engines::TlsMode;
use crate::engines::reconnect;
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::task::JoinHandle;
use tokio_rustls::TlsConnector;

const ACCEPT: u8 = 2;
const ADMIT_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_GRACE: Duration = Duration::from_secs(5);
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HEADER: usize = 8;
const INTERRUPT: [u8; 11] = [0, 0, 0, 11, 12, 0, 0, 0, 1, 0, 3];
const LOOPBACK: &str = "127.0.0.1";
const MAX_PACKET: usize = 8 << 20;
const READ_SIZE: usize = 64 << 10;

pub trait Wire: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Wire for T {}

#[derive(Clone)]
pub struct Target {
    pub host: String,
    pub mode: TlsMode,
    pub port: u16,
    pub server_name: String,
    pub tls: Option<Arc<ClientConfig>>,
}

pub struct Relay {
    pub port: u16,
    pub token: String,
    closed: Arc<AtomicBool>,
    interrupts: UnboundedSender<()>,
    task: JoinHandle<()>,
}

impl Relay {
    // The thin client can't interrupt a call or reach a socket of ours, so it talks to the server
    // through this relay, which owns the real connection: its TLS, its keepalive and its breaks.
    pub async fn open(target: &Target) -> Result<Relay, Error> {
        let server: Box<dyn Wire> = dial(target).await?;
        let listener: TcpListener = TcpListener::bind((LOOPBACK, 0)).await?;
        let port: u16 = listener.local_addr()?.port();
        let token: String = token();
        let (interrupts, commands) = mpsc::unbounded_channel::<()>();
        let closed: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
        let task: JoinHandle<()> = tokio::spawn(run(
            listener,
            token.clone(),
            server,
            commands,
            Arc::clone(&closed),
        ));

        Ok(Relay {
            port,
            token,
            closed,
            interrupts,
            task,
        })
    }

    pub fn interrupt(&self) {
        if self.interrupts.send(()).is_err() {
            log::debug!("The relay was already closed when interrupting");
        }
    }

    pub fn abandon(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.task.abort();
    }

    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst) || self.task.is_finished()
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        let task = self.task.abort_handle();
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    tokio::time::sleep(CLOSE_GRACE).await;
                    task.abort();
                });
            }
            Err(_) => task.abort(),
        }
    }
}

pub fn token() -> String {
    let nanos: u128 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u128(nanos);

    format!("RC{:016X}", hasher.finish())
}

async fn dial(target: &Target) -> Result<Box<dyn Wire>, Error> {
    let stream: TcpStream = tcp(target).await?;
    match target.mode {
        TlsMode::Disable => Ok(Box::new(stream)),
        TlsMode::Prefer => match handshake(stream, target).await {
            Ok(wire) => Ok(wire),
            Err(err) => {
                log::info!(
                    "Connecting without TLS, since the handshake failed: {}",
                    err
                );

                Ok(Box::new(tcp(target).await?))
            }
        },
        TlsMode::Require | TlsMode::VerifyCa | TlsMode::VerifyFull => {
            handshake(stream, target).await
        }
    }
}

async fn tcp(target: &Target) -> Result<TcpStream, Error> {
    let connecting = TcpStream::connect((target.host.as_str(), target.port));
    let stream: TcpStream = match tokio::time::timeout(CONNECT_TIMEOUT, connecting).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => {
            return Err(reconnect::unsent(format!(
                "Could not reach {}:{}: {}",
                target.host, target.port, err
            )));
        }
        Err(_) => {
            return Err(reconnect::unsent(format!(
                "Timed out connecting to {}:{}",
                target.host, target.port
            )));
        }
    };
    stream.set_nodelay(true)?;
    reconnect::keepalive(&stream)?;

    Ok(stream)
}

async fn handshake(stream: TcpStream, target: &Target) -> Result<Box<dyn Wire>, Error> {
    let config: Arc<ClientConfig> = match &target.tls {
        Some(config) => Arc::clone(config),
        None => return Err("TLS isn't configured".into()),
    };
    let name: ServerName<'static> = ServerName::try_from(target.server_name.clone())
        .map_err(|err| format!("Invalid server name {}: {}", target.server_name, err))?;
    let connecting = TlsConnector::from(config).connect(name, stream);
    let wire = match tokio::time::timeout(CONNECT_TIMEOUT, connecting).await {
        Ok(Ok(wire)) => wire,
        Ok(Err(err)) => return Err(format!("TLS handshake failed: {}", err).into()),
        Err(_) => return Err("Timed out during the TLS handshake".into()),
    };

    Ok(Box::new(wire))
}

async fn run(
    listener: TcpListener,
    token: String,
    server: Box<dyn Wire>,
    commands: UnboundedReceiver<()>,
    closed: Arc<AtomicBool>,
) {
    let admitted = tokio::time::timeout(CONNECT_TIMEOUT, admit(&listener, &token)).await;
    drop(listener);
    let (client, first): (TcpStream, Vec<u8>) = match admitted {
        Ok(Ok(admitted)) => admitted,
        Ok(Err(err)) => {
            log::warn!("The Oracle relay failed to accept the client: {}", err);
            closed.store(true, Ordering::SeqCst);

            return;
        }
        Err(_) => {
            log::warn!("The Oracle client never reached its relay");
            closed.store(true, Ordering::SeqCst);

            return;
        }
    };

    let (client_read, client_write) = client.into_split();
    let (server_read, server_write) = tokio::io::split(server);
    let full: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    tokio::select! {
        outcome = up(client_read, server_write, first, commands, Arc::clone(&full)) => {
            if let Err(err) = outcome {
                log::debug!("The Oracle relay stopped sending: {}", err);
            }
        }
        outcome = down(server_read, client_write, full) => {
            if let Err(err) = outcome {
                log::debug!("The Oracle relay stopped receiving: {}", err);
            }
        }
    }
    closed.store(true, Ordering::SeqCst);
    log::debug!("Closed an Oracle relay");
}

// Another local process could reach the port first, so only the client that names this relay's
// token in its connect descriptor gets through.
async fn admit(listener: &TcpListener, token: &str) -> Result<(TcpStream, Vec<u8>), Error> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        match tokio::time::timeout(ADMIT_TIMEOUT, greeting(&mut stream, token)).await {
            Ok(Ok(Some(first))) => return Ok((stream, first)),
            Ok(Ok(None)) | Ok(Err(_)) | Err(_) => {
                log::warn!("Turned away a local connection to the Oracle relay");
            }
        }
    }
}

async fn greeting(stream: &mut TcpStream, token: &str) -> Result<Option<Vec<u8>>, Error> {
    let mut first: Vec<u8> = Vec::new();
    for _ in 0..2 {
        let mut header: [u8; HEADER] = [0; HEADER];
        stream.read_exact(&mut header).await?;
        let length: usize = u16::from_be_bytes([header[0], header[1]]) as usize;
        if length < HEADER {
            return Ok(None);
        }
        let start: usize = first.len();
        first.extend_from_slice(&header);
        first.resize(start + length, 0);
        stream.read_exact(&mut first[start + HEADER..]).await?;

        let text: String = String::from_utf8_lossy(&first).to_uppercase();
        if text.contains(token) {
            return Ok(Some(first));
        }
    }

    Ok(None)
}

async fn up(
    mut client: OwnedReadHalf,
    mut server: WriteHalf<Box<dyn Wire>>,
    first: Vec<u8>,
    mut commands: UnboundedReceiver<()>,
    full: Arc<AtomicBool>,
) -> Result<(), Error> {
    server.write_all(&first).await?;
    server.flush().await?;
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk: Vec<u8> = vec![0; READ_SIZE];
    let mut listening: bool = true;
    loop {
        tokio::select! {
            biased;
            command = commands.recv(), if listening => match command {
                Some(()) if full.load(Ordering::SeqCst) => {
                    server.write_all(&INTERRUPT).await?;
                    server.flush().await?;
                    log::debug!("Sent an interrupt to the Oracle server");
                }
                Some(()) => log::debug!("Ignored an interrupt before the connection was set up"),
                None => listening = false,
            },
            read = client.read(&mut chunk) => {
                let read: usize = read?;
                if read == 0 {
                    return Ok(());
                }
                buffer.extend_from_slice(&chunk[..read]);
                let complete: usize = complete(&buffer, full.load(Ordering::SeqCst))?;
                if complete > 0 {
                    server.write_all(&buffer[..complete]).await?;
                    server.flush().await?;
                    buffer.drain(..complete);
                }
            }
        }
    }
}

async fn down(
    mut server: ReadHalf<Box<dyn Wire>>,
    mut client: OwnedWriteHalf,
    full: Arc<AtomicBool>,
) -> Result<(), Error> {
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk: Vec<u8> = vec![0; READ_SIZE];
    while !full.load(Ordering::SeqCst) {
        let read: usize = server.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        buffer.extend_from_slice(&chunk[..read]);

        loop {
            let length: usize = match packet(&buffer, false)? {
                Some(length) => length,
                None => break,
            };
            if buffer[4] == ACCEPT {
                full.store(true, Ordering::SeqCst);
            }
            client.write_all(&buffer[..length]).await?;
            buffer.drain(..length);
            if full.load(Ordering::SeqCst) {
                break;
            }
        }
    }
    client.write_all(&buffer).await?;
    tokio::io::copy(&mut server, &mut client).await?;

    Ok(())
}

fn complete(buffer: &[u8], full: bool) -> Result<usize, Error> {
    let mut offset: usize = 0;
    while let Some(length) = packet(&buffer[offset..], full)? {
        offset += length;
    }

    Ok(offset)
}

// Packets start with a 16-bit length until the server accepts the connection, then a 32-bit one.
fn packet(buffer: &[u8], full: bool) -> Result<Option<usize>, Error> {
    if buffer.len() < HEADER {
        return Ok(None);
    }
    let length: usize = if full {
        u32::from_be_bytes([buffer[0], buffer[1], buffer[2], buffer[3]]) as usize
    } else {
        u16::from_be_bytes([buffer[0], buffer[1]]) as usize
    };
    if !(HEADER..=MAX_PACKET).contains(&length) {
        return Err(format!("Unexpected packet length {}", length).into());
    }
    if buffer.len() < length {
        return Ok(None);
    }

    Ok(Some(length))
}
