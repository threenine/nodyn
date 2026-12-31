//! Downloads one file from a host that is not trusted.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Empty};
use hyper::body::{Body, Bytes};
use hyper::client::conn::http1;
use hyper::{Request, StatusCode, header};
use hyper_util::rt::TokioIo;
use tokio::net::{TcpStream, lookup_host};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::crypto::{CryptoProvider, ring};
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use url::Host;

use super::{Address, Picture};

/// The most bytes to download.
pub(super) const MOST_BYTES: usize = 10 * 1024 * 1024;
/// How many times a host may say that the picture is somewhere else.
pub(super) const MOST_MOVES: usize = 3;
/// For everything, from finding the host to the last byte.
const TIME: Duration = Duration::from_secs(20);
/// For each of a host's network addresses, so that one that does not answer leaves time for the
/// next.
const CONNECT_TIME: Duration = Duration::from_secs(5);
const HTTPS_PORT: u16 = 443;

/// The way to the internet. Only tests use another than [`Network::default`].
#[derive(Clone)]
pub(crate) struct Network {
    tls: Arc<ClientConfig>,
    /// Whether a network address may be connected to.
    pub(crate) allows: fn(IpAddr) -> bool,
    pub(super) time: Duration,
    /// Lets one picture be opened at a time, because a large one takes much memory. Clones share
    /// it.
    pub(crate) opening: Arc<Semaphore>,
    /// Where hosts are, instead of asking the system.
    #[cfg(test)]
    pub(crate) hosts: std::collections::HashMap<String, Vec<SocketAddr>>,
}

impl Default for Network {
    fn default() -> Self {
        Self::trusting(RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        })
    }
}

/// What a host answered.
enum Answer {
    File(Vec<u8>),
    /// It is at this address instead.
    Moved(Address),
}

impl Network {
    pub(super) fn trusting(roots: RootCertStore) -> Self {
        let mut tls = ClientConfig::builder_with_provider(Arc::new(provider()))
            .with_safe_default_protocol_versions()
            .expect("ring supports the default versions of TLS")
            .with_root_certificates(roots)
            .with_no_client_auth();
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        Self {
            tls: Arc::new(tls),
            allows: is_public,
            time: TIME,
            opening: Arc::new(Semaphore::new(1)),
            #[cfg(test)]
            hosts: std::collections::HashMap::new(),
        }
    }

    /// Downloads a picture and makes it ready to show, this many pixels wide. `None` if any of that fails: whatever the
    /// reason, there is nothing the user can do about it here.
    pub async fn picture(&self, address: &Address, side: u32) -> Option<Picture> {
        let file = self.download(address).await?;
        let turn = self.opening.clone().acquire_owned().await.ok()?;
        tokio::task::spawn_blocking(move || {
            // Kept until this ends, even if nobody waits for it any more.
            let _turn = turn;
            Picture::make(&file, side)
        })
        .await
        .ok()?
    }

    pub(super) async fn download(&self, address: &Address) -> Option<Vec<u8>> {
        timeout(self.time, async {
            let mut address = address.clone();
            for _ in 0..=MOST_MOVES {
                match self.get(&address).await? {
                    Answer::File(file) => return Some(file),
                    Answer::Moved(to) => address = to,
                }
            }
            None
        })
        .await
        .ok()?
    }

    async fn get(&self, address: &Address) -> Option<Answer> {
        let stream = self.connect(address).await?;
        let name = match address.0.host()? {
            Host::Domain(name) => ServerName::try_from(name.to_owned()).ok()?,
            Host::Ipv4(ip) => ServerName::from(IpAddr::V4(ip)),
            Host::Ipv6(ip) => ServerName::from(IpAddr::V6(ip)),
        };
        // Made anew each time, so the host cannot tell from an earlier visit who this is.
        let stream = TlsConnector::from(self.tls.clone())
            .connect(name, stream)
            .await
            .ok()?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.ok()?;
        // Ends with this function.
        let mut tasks = JoinSet::new();
        tasks.spawn(connection);
        let answer = sender.send_request(request(address)?).await.ok()?;

        if answer.status().is_redirection() {
            let location = answer.headers().get(header::LOCATION)?.to_str().ok()?;
            return address.moved_to(location).map(Answer::Moved);
        }
        if answer.status() != StatusCode::OK {
            return None;
        }
        let mut body = answer.into_body();
        // What the host says. It may say nothing, or something wrong, so count as well.
        if body.size_hint().lower() > MOST_BYTES as u64 {
            return None;
        }
        let mut file = Vec::new();
        while let Some(frame) = body.frame().await {
            // Anything else is a trailer.
            if let Ok(data) = frame.ok()?.into_data() {
                if file.len() + data.len() > MOST_BYTES {
                    return None;
                }
                file.extend_from_slice(&data);
            }
        }
        Some(Answer::File(file))
    }

    /// Connects to the host, unless any of its network addresses is one that a stranger's link
    /// must not reach.
    async fn connect(&self, address: &Address) -> Option<TcpStream> {
        let port = address.0.port().unwrap_or(HTTPS_PORT);
        let places = match address.0.host()? {
            Host::Domain(name) => self.look_up(name, port).await?,
            Host::Ipv4(ip) => vec![SocketAddr::from((ip, port))],
            Host::Ipv6(ip) => vec![SocketAddr::from((ip, port))],
        };
        if !places.iter().all(|place| (self.allows)(place.ip())) {
            return None;
        }
        for place in places {
            // To what was checked. Looking the name up again could give another answer.
            if let Ok(Ok(stream)) = timeout(CONNECT_TIME, TcpStream::connect(place)).await {
                return Some(stream);
            }
        }
        None
    }

    async fn look_up(&self, name: &str, port: u16) -> Option<Vec<SocketAddr>> {
        #[cfg(test)]
        if !self.hosts.is_empty() {
            return self.hosts.get(name).cloned();
        }
        Some(lookup_host((name, port)).await.ok()?.collect())
    }
}

/// The cryptography that the relay connections use too. Named, because there could be more than one
/// to choose from.
// Deprecated for having no post-quantum key exchange. That protects what stays secret for decades,
// and a profile picture is public. The other choice needs a C library to be built.
#[allow(deprecated)]
pub(super) fn provider() -> CryptoProvider {
    ring::default_provider()
}

/// Asks for the file and says nothing about the user. Without a `User-Agent`, some hosts refuse.
fn request(address: &Address) -> Option<Request<Empty<Bytes>>> {
    let url = &address.0;
    let host = match url.port() {
        Some(port) => format!("{}:{port}", url.host_str()?),
        None => url.host_str()?.to_owned(),
    };
    let path = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    Request::get(path)
        .header(header::HOST, host)
        .header(header::ACCEPT, "image/webp,image/png,image/jpeg,image/gif")
        .header(header::USER_AGENT, crate::NAME)
        .body(Empty::new())
        .ok()
}

/// Whether an address is on the internet, and not this computer, a local network or a range with a
/// special meaning (IANA's special-purpose address registries).
pub(super) fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => is_public_v6(ip),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(matches!(a, 0 | 10 | 127 | 224..)
        || matches!(
            (a, b),
            (100, 64..=127) | (169, 254) | (172, 16..=31) | (192, 168) | (198, 18 | 19)
        )
        || matches!(
            (a, b, c),
            (192, 0, 0 | 2) | (192, 88, 99) | (198, 51, 100) | (203, 0, 113)
        ))
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let segments = ip.segments();
    // How a network without IPv4 reaches an IPv4 address, which is in the last 32 bits.
    if segments.starts_with(&[0x64, 0xff9b, 0, 0, 0, 0]) {
        let [.., a, b, c, d] = ip.octets();
        return is_public_v4(Ipv4Addr::new(a, b, c, d));
    }
    let [a, b, ..] = segments;
    // Everything given out so far starts with 2 or 3. That leaves out this computer, local
    // networks, multicast and IPv4 addresses written as IPv6 ones.
    (0x2000..=0x3fff).contains(&a)
        // Special purposes, such as Teredo, which holds an IPv4 address.
        && !(a == 0x2001 && b < 0x200)
        // Documentation.
        && !(a == 0x2001 && b == 0xdb8)
        && !(a == 0x3fff && b < 0x1000)
        // 6to4, which holds an IPv4 address.
        && a != 0x2002
}
