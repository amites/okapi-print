//! A local HTTP service that lets web pages talk to label printers, wire
//! compatible with Zebra Browser Print.

pub mod app;
pub mod approval;
pub mod cli;
pub mod convert;
pub mod devices;
pub mod dialog;
pub mod origin;
pub mod preferences;
pub mod tls;
pub mod usb;
#[cfg(windows)]
mod usbprint;
pub mod wire;

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

use app::AppState;
use approval::{Approvals, Prompter, Timing};
use devices::{DeviceProvider, Preferring};
use origin::OriginPolicy;
use preferences::Preferences;

pub const DEFAULT_HTTP_PORT: u16 = 9100;
pub const DEFAULT_HTTPS_PORT: u16 = 9101;

/// Connections served at once. A web page can open many; this bounds what
/// they can cost.
const MAX_CONNECTIONS: usize = 64;
/// How long a client may take to send its request line and headers.
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a TLS handshake may take.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// After this long a connection finishes the request it is serving and
/// closes; a browser simply opens another.
const CONNECTION_SOFT_LIMIT: Duration = Duration::from_secs(45);
/// A connection still open this long after the soft limit is dropped,
/// whatever it is doing. This is what stops a client that sends a request
/// and then never reads the answer from keeping its place for ever.
const CONNECTION_GRACE: Duration = Duration::from_secs(15);

pub struct Config {
    /// Port for plain HTTP; 0 picks a free one.
    pub http_port: u16,
    /// Port for HTTPS; 0 picks a free one.
    pub https_port: u16,
    /// Where the certificate and private key are kept.
    pub data_dir: PathBuf,
    /// Websites allowed to use the service for as long as it runs, whatever
    /// the saved answers say.
    pub allowed_origins: Vec<String>,
    /// Asks the user about any other website the first time it calls.
    pub prompter: Arc<dyn Prompter>,
}

/// A started service. Dropping it does not stop it; call [`Running::stop`].
pub struct Running {
    pub http: SocketAddr,
    pub https: SocketAddr,
    /// The saved answers about websites, for a program that shows them.
    pub approvals: Arc<Approvals>,
    /// The user's saved choices.
    pub preferences: Arc<Preferences>,
    /// The printers, as clients of the service see them.
    pub devices: Arc<dyn DeviceProvider>,
    tasks: Vec<JoinHandle<()>>,
}

impl Running {
    pub fn stop(self) {
        for task in self.tasks {
            task.abort();
        }
    }
}

/// Binds both ports on the loopback interface and starts serving.
///
/// The reference service listens on every network interface. This one is
/// reachable from this computer only.
pub async fn start(config: Config, devices: Arc<dyn DeviceProvider>) -> io::Result<Running> {
    let tls = TlsAcceptor::from(tls::load_or_create(&config.data_dir)?);
    let approvals = Approvals::load(&config.data_dir, config.prompter, Timing::default())?;
    let preferences = Arc::new(Preferences::load(&config.data_dir));
    let devices: Arc<dyn DeviceProvider> = Arc::new(Preferring::new(devices, preferences.clone()));
    let state = Arc::new(AppState::new(
        devices.clone(),
        OriginPolicy::new(config.allowed_origins),
        approvals.clone(),
    ));
    let connections = Arc::new(Semaphore::new(MAX_CONNECTIONS));

    #[cfg(windows)]
    for port in [config.http_port, config.https_port] {
        refuse_shared_port(port)?;
    }
    let http = TcpListener::bind((Ipv4Addr::LOCALHOST, config.http_port)).await.map_err(in_use)?;
    let https = TcpListener::bind((Ipv4Addr::LOCALHOST, config.https_port)).await.map_err(in_use)?;
    let (http_addr, https_addr) = (http.local_addr()?, https.local_addr()?);

    let tasks = vec![
        tokio::spawn(accept(http, None, state.clone(), connections.clone())),
        tokio::spawn(accept(https, Some(tls), state, connections)),
    ];
    Ok(Running {
        http: http_addr,
        https: https_addr,
        approvals,
        preferences,
        devices,
        tasks,
    })
}

/// Windows answers "access denied" for a port that another program holds
/// exclusively or that Windows has set aside. To the user that is a port in
/// use like any other.
fn in_use(error: io::Error) -> io::Error {
    if cfg!(windows) && error.kind() == io::ErrorKind::PermissionDenied {
        return io::Error::new(io::ErrorKind::AddrInUse, format!("the port is taken or reserved: {error}"));
    }
    error
}

/// Fails if another program has this port on every network interface, as the
/// reference service does.
///
/// Windows lets a program take such a port for one address, which would
/// quietly cut the other program off. Asking for the same addresses it holds
/// is what Windows refuses. Nothing listens here, so the firewall stays out
/// of it.
#[cfg(windows)]
fn refuse_shared_port(port: u16) -> io::Result<()> {
    use std::net::Ipv6Addr;
    use tokio::net::TcpSocket;
    if port == 0 {
        return Ok(());
    }
    let everywhere = [
        TcpSocket::new_v4().and_then(|socket| socket.bind((Ipv4Addr::UNSPECIFIED, port).into())),
        TcpSocket::new_v6().and_then(|socket| socket.bind((Ipv6Addr::UNSPECIFIED, port).into())),
    ];
    // Any other failure, such as a system without IPv6, says nothing about
    // the port.
    match everywhere.into_iter().filter_map(Result::err).map(in_use).find(|error| error.kind() == io::ErrorKind::AddrInUse) {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

async fn accept(
    listener: TcpListener,
    tls: Option<TlsAcceptor>,
    state: Arc<AppState>,
    connections: Arc<Semaphore>,
) {
    loop {
        let Ok(permit) = connections.clone().acquire_owned().await else {
            return;
        };
        let Ok((stream, _)) = listener.accept().await else {
            // Out of file descriptors, most likely; give the system a moment.
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let (state, tls) = (state.clone(), tls.clone());
        tokio::spawn(async move {
            let _permit = permit;
            match tls {
                None => serve(stream, state).await,
                Some(tls) => {
                    if let Ok(Ok(stream)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, tls.accept(stream)).await {
                        serve(stream, state).await;
                    }
                }
            }
        });
    }
}

async fn serve<S>(stream: S, state: Arc<AppState>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = service_fn(move |request| app::handle(state.clone(), request));
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT)
        .title_case_headers(true)
        .serve_connection(TokioIo::new(stream), service);
    let mut connection = std::pin::pin!(connection);
    // A connection that ends badly is the client's problem; there is nobody
    // to report it to.
    if tokio::time::timeout(CONNECTION_SOFT_LIMIT, connection.as_mut()).await.is_err() {
        connection.as_mut().graceful_shutdown();
        let _ = tokio::time::timeout(CONNECTION_GRACE, connection).await;
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::net::Ipv6Addr;

    use tokio::net::TcpSocket;

    use super::*;

    fn refused(port: u16) -> bool {
        refuse_shared_port(port).is_err_and(|error| error.kind() == io::ErrorKind::AddrInUse)
    }

    #[tokio::test]
    async fn a_port_another_program_has_on_every_interface_is_refused() {
        let four = TcpSocket::new_v4().unwrap();
        four.bind((Ipv4Addr::UNSPECIFIED, 0).into()).unwrap();
        let port = four.local_addr().unwrap().port();
        assert!(refused(port));
        drop(four);
        assert!(refuse_shared_port(port).is_ok());

        let six = TcpSocket::new_v6().unwrap();
        six.bind((Ipv6Addr::UNSPECIFIED, 0).into()).unwrap();
        assert!(refused(six.local_addr().unwrap().port()));
    }

    #[tokio::test]
    async fn any_free_port_may_be_asked_for() {
        assert!(refuse_shared_port(0).is_ok());
    }
}
