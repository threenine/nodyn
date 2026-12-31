use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use image::{ExtendedColorType, ImageEncoder, ImageFormat, Rgba, codecs::jpeg::JpegEncoder};
use rcgen::{CertifiedKey, generate_simple_self_signed};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::pki_types::PrivatePkcs8KeyDer;
use tokio_rustls::rustls::{RootCertStore, ServerConfig};

use super::download::{MOST_BYTES, MOST_MOVES, is_public, provider};
use super::*;

/// The host that [`TestWeb`] has a certificate for.
pub const HOST: &str = "pictures.example";

/// What [`TestWeb`] does when it is asked for a path.
#[derive(Clone)]
pub enum Reply {
    /// Sends these bytes as they are, then closes the connection.
    Raw(Vec<u8>),
    /// The same after a wait.
    Late(Duration, Vec<u8>),
}

impl Reply {
    pub fn file(content: &[u8]) -> Self {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            content.len()
        );
        Self::Raw([head.as_bytes(), content].concat())
    }

    fn moved(to: &str) -> Self {
        let head = format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\n\r\n");
        Self::Raw(head.into())
    }
}

type Replies = Arc<Mutex<HashMap<String, Reply>>>;

/// A web server on this computer that keeps what it was sent. Anything it has no reply for is
/// "not found".
pub struct TestWeb {
    pub port: u16,
    replies: Replies,
    requests: Arc<Mutex<Vec<String>>>,
    connections: Arc<Mutex<usize>>,
    roots: RootCertStore,
    _tasks: JoinSet<()>,
}

impl TestWeb {
    pub async fn start() -> Self {
        let CertifiedKey { cert, signing_key } =
            generate_simple_self_signed([HOST.to_owned()]).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(cert.der().clone()).unwrap();
        let key = PrivatePkcs8KeyDer::from(signing_key.serialize_der());
        let config = ServerConfig::builder_with_provider(Arc::new(provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.der().clone()], key.into())
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let replies = Replies::default();
        let requests = Arc::<Mutex<Vec<String>>>::default();
        let connections = Arc::<Mutex<usize>>::default();
        let mut tasks = JoinSet::new();
        let (r, q, c) = (replies.clone(), requests.clone(), connections.clone());
        tasks.spawn(async move {
            let mut open = JoinSet::new();
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                *c.lock().unwrap() += 1;
                let (acceptor, replies, requests) = (acceptor.clone(), r.clone(), q.clone());
                open.spawn(async move {
                    // Fails if the client does not trust the certificate.
                    let Ok(mut stream) = acceptor.accept(stream).await else {
                        return;
                    };
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        match stream.read_u8().await {
                            Ok(byte) => request.push(byte),
                            Err(_) => return,
                        }
                    }
                    let request = String::from_utf8(request).unwrap();
                    let path = request.split(' ').nth(1).unwrap().to_owned();
                    requests.lock().unwrap().push(request);
                    let reply = replies.lock().unwrap().get(&path).cloned();
                    let bytes = match reply {
                        Some(Reply::Raw(bytes)) => bytes,
                        Some(Reply::Late(wait, bytes)) => {
                            sleep(wait).await;
                            bytes
                        }
                        None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".into(),
                    };
                    // The client may have stopped listening.
                    let _ = stream.write_all(&bytes).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self {
            port,
            replies,
            requests,
            connections,
            roots,
            _tasks: tasks,
        }
    }

    /// Answers this path like this from now on.
    pub fn at(&self, path: &str, reply: Reply) {
        self.replies.lock().unwrap().insert(path.to_owned(), reply);
    }

    pub fn url(&self, path: &str) -> String {
        format!("https://{HOST}:{}{path}", self.port)
    }

    /// The paths it was asked for, in order.
    pub fn paths(&self) -> Vec<String> {
        let requests = self.requests.lock().unwrap();
        let path = |request: &String| request.split(' ').nth(1).unwrap().to_owned();
        requests.iter().map(path).collect()
    }

    pub fn connections(&self) -> usize {
        *self.connections.lock().unwrap()
    }

    /// A network where [`HOST`] is this server, and this computer may be connected to.
    pub fn network(&self) -> Network {
        let mut network = Network::trusting(self.roots.clone());
        network.allows = |_| true;
        network.hosts = HashMap::from([(HOST.to_owned(), vec![self.place()])]);
        network
    }

    fn place(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.port))
    }

    async fn download(&self, path: &str) -> Option<Vec<u8>> {
        self.network().download(&address(&self.url(path))).await
    }
}

fn address(address: &str) -> Address {
    Address::parse(address).unwrap()
}

/// A plain picture of one colour.
pub fn plain(colour: [u8; 3], format: ImageFormat) -> Vec<u8> {
    let [r, g, b] = colour;
    let image = RgbaImage::from_pixel(40, 30, Rgba([r, g, b, 255]));
    let mut file = Cursor::new(Vec::new());
    let image = DynamicImage::from(image);
    // JPEG has no opacity.
    let image = DynamicImage::from(image.into_rgb8());
    image.write_to(&mut file, format).unwrap();
    file.into_inner()
}

/// The colour in the middle of a picture.
pub fn colour(picture: &Picture) -> [u8; 4] {
    pixel(picture, picture.side() / 2, picture.side() / 2)
}

fn pixel(picture: &Picture, x: u32, y: u32) -> [u8; 4] {
    picture.image.get_pixel(x, y).0
}

fn is_close(a: [u8; 4], b: [u8; 4]) -> bool {
    a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 6)
}

#[test]
fn only_plain_https_addresses_are_used() {
    for good in [
        "https://a.example/me.png",
        "  https://a.example:8443/me?size=1  ",
        "https://a.example",
    ] {
        assert!(Address::parse(good).is_some(), "{good}");
    }
    for bad in [
        "",
        "me.png",
        "http://a.example/me.png",
        "ftp://a.example/me.png",
        "file:///etc/passwd",
        "data:image/png;base64,AAAA",
        "blossom:abc.png",
        "https://",
        "https://name@a.example/me.png",
        "https://name:word@a.example/me.png",
        "https://:word@a.example/me.png",
        &format!("https://a.example/{}", "a".repeat(2048)),
    ] {
        assert!(Address::parse(bad).is_none(), "{bad}");
    }
}

#[test]
fn a_profile_can_have_an_address_or_not() {
    let found = |content: &str| Address::in_profile(content).map(|a| a.as_str().to_owned());
    let good =
        r#"{"name":7,"picture":"https://a.example/me.png#top","banner":"https://b.example"}"#;
    assert_eq!(found(good).as_deref(), Some("https://a.example/me.png"));
    for bad in [
        "",
        "[]",
        "{}",
        r#"{"picture":""}"#,
        r#"{"picture":["https://a.example/me.png"]}"#,
        r#"{"banner":"https://a.example/me.png","website":"https://a.example"}"#,
    ] {
        assert_eq!(found(bad), None, "{bad}");
    }
}

#[test]
fn only_the_internet_is_public() {
    let is = |ip: &str| is_public(ip.parse::<IpAddr>().unwrap());
    for public in [
        "1.1.1.1",
        "9.255.255.255",
        "100.63.255.255",
        "100.128.0.0",
        "172.15.0.1",
        "172.32.0.1",
        "192.0.1.1",
        "192.167.1.1",
        "198.17.0.1",
        "198.20.0.1",
        "223.255.255.255",
        "2606:4700::1111",
        "2001:4860:4860::8888",
        "2a00:1450::1",
        // 1.1.1.1, for a network without IPv4.
        "64:ff9b::101:101",
    ] {
        assert!(is(public), "{public}");
    }
    for other in [
        "0.0.0.0",
        "10.0.0.1",
        "100.64.0.1",
        "100.127.255.255",
        "127.0.0.1",
        "127.9.9.9",
        "169.254.169.254",
        "172.16.0.1",
        "172.31.255.255",
        "192.0.0.1",
        "192.0.2.1",
        "192.88.99.1",
        "192.168.1.1",
        "198.18.0.1",
        "198.19.255.255",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "240.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::7f00:1",
        "::ffff:127.0.0.1",
        "::ffff:1.1.1.1",
        "64:ff9b::7f00:1",
        "64:ff9b::c0a8:101",
        "64:ff9b:1::101:101",
        "100::1",
        "2001::1",
        "2001:1ff::1",
        "2001:db8::1",
        "2002:7f00:1::",
        "3fff::1",
        "fc00::1",
        "fd12:3456::1",
        "fe80::1",
        "fec0::1",
        "ff02::1",
    ] {
        assert!(!is(other), "{other}");
    }
}

#[tokio::test]
async fn the_request_says_nothing_about_the_user() {
    let web = TestWeb::start().await;
    web.at("/me.png?size=9", Reply::file(b"picture"));
    let file = web.download("/me.png?size=9#part").await;
    assert_eq!(file.as_deref(), Some(&b"picture"[..]));
    let expected = format!(
        "GET /me.png?size=9 HTTP/1.1\r\nhost: {HOST}:{}\r\n\
         accept: image/webp,image/png,image/jpeg,image/gif\r\nuser-agent: Nodyn\r\n\r\n",
        web.port
    );
    assert_eq!(*web.requests.lock().unwrap(), [expected]);
}

#[tokio::test]
async fn nothing_on_this_computer_or_the_local_network_is_contacted() {
    let web = TestWeb::start().await;
    web.at("/me.png", Reply::file(b"picture"));
    let mut network = web.network();
    // What the app uses.
    network.allows = is_public;
    let local = [
        web.url("/me.png"),
        format!("https://127.0.0.1:{}/me.png", web.port),
        format!("https://2130706433:{}/me.png", web.port),
        format!("https://0x7f.1:{}/me.png", web.port),
        format!("https://[::ffff:127.0.0.1]:{}/me.png", web.port),
    ];
    for url in &local {
        assert_eq!(network.download(&address(url)).await, None, "{url}");
    }
    // One public address among them changes nothing.
    let public = SocketAddr::from(([1, 1, 1, 1], web.port));
    for places in [[web.place(), public], [public, web.place()]] {
        network.hosts.insert(HOST.into(), places.into());
        assert_eq!(network.download(&address(&local[0])).await, None);
    }
    // What the app has if nothing is changed for a test.
    assert_eq!(Network::default().download(&address(&local[1])).await, None);
    assert_eq!(web.connections(), 0);
}

#[tokio::test]
async fn a_host_may_send_nodyn_elsewhere_but_not_anywhere() {
    let web = TestWeb::start().await;
    web.at("/me.png", Reply::file(b"picture"));
    web.at("/near", Reply::moved("me.png"));
    web.at("/far", Reply::moved(&web.url("/near")));
    for path in ["/near", "/far"] {
        assert_eq!(web.download(path).await.as_deref(), Some(&b"picture"[..]));
    }

    let elsewhere = TestWeb::start().await;
    let insecure = format!("http://{HOST}:{}/me.png", elsewhere.port);
    let password = format!("https://a:b@{HOST}:{}/me.png", elsewhere.port);
    for (path, to) in [("/http", &insecure), ("/password", &password)] {
        web.at(path, Reply::moved(to));
        assert_eq!(web.download(path).await, None, "{path}");
    }
    assert_eq!(elsewhere.connections(), 0);
    web.at("/nowhere", Reply::Raw(b"HTTP/1.1 302 Found\r\n\r\n".into()));
    assert_eq!(web.download("/nowhere").await, None);

    // The network address is checked again after each move.
    let mut network = web.network();
    network.allows = |ip| ip == IpAddr::from([127, 0, 0, 1]);
    let private = format!("https://127.0.0.2:{}/me.png", elsewhere.port);
    web.at("/private", Reply::moved(&private));
    assert_eq!(network.download(&address(&web.url("/private"))).await, None);
    assert_eq!(elsewhere.connections(), 0);
}

#[tokio::test]
async fn a_host_that_keeps_moving_the_picture_is_given_up() {
    let web = TestWeb::start().await;
    for n in 0..10 {
        web.at(&format!("/{n}"), Reply::moved(&format!("/{}", n + 1)));
    }
    web.at("/3", Reply::file(b"picture"));
    assert!(web.download("/0").await.is_some());
    web.at("/3", Reply::moved("/4"));
    web.at("/4", Reply::file(b"picture"));
    let before = web.paths().len();
    assert_eq!(web.download("/0").await, None);
    assert_eq!(web.paths().len() - before, MOST_MOVES + 1);
}

#[tokio::test]
async fn a_file_that_is_too_large_is_given_up() {
    let web = TestWeb::start().await;
    let head = |line: &str| format!("HTTP/1.1 200 OK\r\n{line}\r\n").into_bytes();
    let most = vec![7; MOST_BYTES];
    web.at("/most", Reply::file(&most));
    assert_eq!(
        web.download("/most").await.map(|f| f.len()),
        Some(MOST_BYTES)
    );

    // Says so, and sends nothing: it is given up without waiting.
    let line = format!("Content-Length: {}\r\n", MOST_BYTES + 1);
    web.at("/honest", Reply::Raw(head(&line)));
    // Does not say.
    let more = vec![7; MOST_BYTES + 1];
    web.at("/silent", Reply::Raw([head(""), more.clone()].concat()));
    // In parts, which have no total.
    let part = format!("{:x}\r\n", more.len());
    let chunked = [
        head("Transfer-Encoding: chunked\r\n"),
        part.into(),
        more,
        b"\r\n0\r\n\r\n".into(),
    ];
    web.at("/parts", Reply::Raw(chunked.concat()));
    for path in ["/honest", "/silent", "/parts"] {
        assert_eq!(web.download(path).await, None, "{path}");
    }
}

#[tokio::test]
async fn a_host_that_fails_or_is_slow_gives_nothing() {
    let web = TestWeb::start().await;
    web.at("/late", Reply::Late(Duration::from_mins(1), vec![]));
    web.at(
        "/cut",
        Reply::Raw(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nabc".into()),
    );
    web.at("/nonsense", Reply::Raw(b"hello".into()));
    let page = b"HTTP/1.1 403 Forbidden\r\nContent-Length: 2\r\n\r\nno";
    web.at("/refused", Reply::Raw(page.into()));
    for path in ["/missing", "/cut", "/nonsense", "/refused"] {
        assert_eq!(web.download(path).await, None, "{path}");
    }
    let mut network = web.network();
    network.time = Duration::from_millis(300);
    let start = Instant::now();
    assert_eq!(network.download(&address(&web.url("/late"))).await, None);
    assert!(start.elapsed() < Duration::from_secs(10));

    // A certificate nobody vouches for, and one for another host.
    web.at("/me.png", Reply::file(b"picture"));
    let mut network = Network::default();
    network.allows = |_| true;
    network.hosts = web.network().hosts;
    assert_eq!(network.download(&address(&web.url("/me.png"))).await, None);
    let by_number = format!("https://127.0.0.1:{}/me.png", web.port);
    assert_eq!(web.network().download(&address(&by_number)).await, None);
}

#[test]
fn every_supported_type_becomes_a_small_square() {
    for format in [
        ImageFormat::Png,
        ImageFormat::Jpeg,
        ImageFormat::WebP,
        ImageFormat::Gif,
    ] {
        let picture = Picture::make(&plain([200, 40, 90], format), Picture::SIZE).unwrap();
        assert_eq!(picture.pixels().len(), 256 * 256 * 4);
        assert!(is_close(colour(&picture), [200, 40, 90, 255]), "{format:?}");
    }
}

#[test]
fn a_picture_keeps_its_middle_and_loses_its_corners() {
    // Red, green and blue bands, so only the green is left.
    let bands = RgbaImage::from_fn(300, 100, |x, _| {
        let mut colour = [0, 0, 0, 255];
        colour[x as usize / 100] = 255;
        Rgba(colour)
    });
    let mut file = Cursor::new(Vec::new());
    bands.write_to(&mut file, ImageFormat::Png).unwrap();
    let picture = Picture::make(file.get_ref(), Picture::SIZE).unwrap();
    for (x, y) in [(128, 128), (5, 128), (250, 128), (128, 0), (128, 255)] {
        assert_eq!(pixel(&picture, x, y), [0, 255, 0, 255], "{x},{y}");
    }
    // The same on all sides, and the same shape as the dot pattern.
    let last = Picture::SIZE - 1;
    for (n, opacity) in [(0, 0), (17, 0), (20, 255), (64, 255)] {
        for (x, y) in [(n, n), (last - n, n), (n, last - n), (last - n, last - n)] {
            assert_eq!(pixel(&picture, x, y)[3], opacity, "{x},{y}");
        }
    }
    assert_eq!(pixel(&picture, 64, 0)[3], 255);

    let same = Picture::from_png(&picture.to_png().unwrap(), Picture::SIZE).unwrap();
    assert_eq!(same, picture);
}

#[test]
fn a_photo_is_turned_the_way_it_was_taken() {
    // Red above blue, taken with the camera on its side.
    let image = RgbaImage::from_fn(80, 80, |_, y| {
        Rgba(if y < 40 {
            [255, 0, 0, 255]
        } else {
            [0, 0, 255, 255]
        })
    });
    let rgb = DynamicImage::from(image).into_rgb8();
    // Exif with only "orientation: 6", which means to turn it clockwise.
    let exif = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
    let mut file = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut file, 95);
    encoder.set_exif_metadata(exif.to_vec()).unwrap();
    encoder
        .write_image(&rgb, 80, 80, ExtendedColorType::Rgb8)
        .unwrap();
    let picture = Picture::make(&file, Picture::SIZE).unwrap();
    assert!(is_close(pixel(&picture, 220, 128), [255, 0, 0, 255]));
    assert!(is_close(pixel(&picture, 30, 128), [0, 0, 255, 255]));
    // Nothing else from the file is kept.
    let png = picture.to_png().unwrap();
    assert!(!png.windows(4).any(|name| name == b"eXIf"));
}

#[test]
fn whatever_is_not_a_good_picture_is_refused() {
    let good = plain([1, 2, 3], ImageFormat::Png);
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"/>"#;
    for bad in [
        &b""[..],
        b"<!doctype html><p>Not found",
        svg,
        &good[..good.len() / 2],
    ] {
        assert!(Picture::make(bad, Picture::SMALL).is_none());
    }
    // Only the size is changed, so opening it would fail too. That it takes no time or memory
    // was measured before this was built.
    for (width, height) in [(30_000, 30_000), (8193, 1), (8000, 8000), (0, 9)] {
        assert!(decoder(&sized(width, height)).is_none(), "{width}x{height}");
    }
    assert!(decoder(&sized(6000, 4000)).is_some());
    // The right type, but not one that Nodyn wrote.
    assert!(Picture::from_png(&good, Picture::SMALL).is_none());
}

/// A PNG that says it has this size, with nothing in it.
fn sized(width: u32, height: u32) -> Vec<u8> {
    let mut file = b"\x89PNG\r\n\x1a\n".to_vec();
    for (name, data) in [
        (
            b"IHDR",
            [
                &width.to_be_bytes()[..],
                &height.to_be_bytes(),
                &[8, 6, 0, 0, 0],
            ]
            .concat(),
        ),
        (b"IDAT", vec![]),
    ] {
        let content = [&name[..], &data].concat();
        file.extend(u32::try_from(data.len()).unwrap().to_be_bytes());
        file.extend(&content);
        file.extend(checksum(&content).to_be_bytes());
    }
    file
}

/// CRC-32, as PNG uses it.
fn checksum(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |sum, byte| {
        (0..8).fold(sum ^ u32::from(*byte), |sum, _| {
            (sum >> 1) ^ (0xedb8_8320 & (sum & 1).wrapping_neg())
        })
    })
}
