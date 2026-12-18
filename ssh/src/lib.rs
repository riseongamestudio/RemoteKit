//! Loopback SSH forwarding. Pairing authenticates transport; OpenSSH still
//! authenticates the SSH host and user. No SSH bytes are replayed after bridging.

use iroh::endpoint::Connection;
use peerlink::{PairKey, RemoteConfig, stream::StreamEndpoint};
use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncWriteExt, copy},
    net::{TcpListener, TcpStream},
    time::timeout,
};

const MARK: &[u8] = b"PLSSH1";
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
fn route(c: &Connection, expected: Ipv4Addr) -> bool {
    let paths = c.paths();
    let mut selected = paths.iter().filter(|path| path.is_selected());
    let Some(path) = selected.next() else {
        return false;
    };
    if selected.next().is_some() {
        return false;
    }
    match path.remote_addr() {
        iroh::TransportAddr::Relay(_) => expected.is_unspecified(),
        iroh::TransportAddr::Ip(a) => !expected.is_unspecified() && a.ip() == expected,
        _ => false,
    }
}
fn route_any(c: &Connection) -> bool {
    c.paths().iter().any(|path| {
        path.is_selected()
            && matches!(
                path.remote_addr(),
                iroh::TransportAddr::Relay(_) | iroh::TransportAddr::Ip(_)
            )
    })
}
async fn direct(
    key: &PairKey,
    local: Ipv4Addr,
    peer: Ipv4Addr,
    port: u16,
) -> Result<(StreamEndpoint, Connection, Ipv4Addr)> {
    let cfg = RemoteConfig::Direct {
        bind: (local, 0).into(),
        desktop: Some((peer, port).into()),
    };
    if let Ok(Ok((ep, c))) = timeout(Duration::from_secs(2), async {
        let ep = StreamEndpoint::dialer_with_transport(key, cfg, direct_transport()).await?;
        let c = ep.connect().await?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>((ep, c))
    })
    .await
        && route(&c, peer)
    {
        note("connected pinned direct");
        return Ok((ep, c, peer));
    }
    Err("no direct connection".into())
}
async fn connect(
    key: &PairKey,
    local: Ipv4Addr,
    peer: Ipv4Addr,
    port: u16,
    config: &Config,
) -> Result<(StreamEndpoint, Connection, Ipv4Addr)> {
    if config.auto {
        note("discovering paired identity route");
        let ep = StreamEndpoint::dialer_with_transport(key, RemoteConfig::Auto, direct_transport())
            .await?;
        let (c, _) = ep.connect_with_discovery().await?;
        if !route_any(&c) {
            return Err("discovery returned no authenticated path".into());
        }
        note("connected verified direct or relay");
        return Ok((ep, c, Ipv4Addr::UNSPECIFIED));
    }
    if !config.relay_only
        && let Ok(d) = direct(key, local, peer, port).await
    {
        return Ok(d);
    }
    if !config.allow_community_relay {
        return Err("direct unavailable; relay not enabled".into());
    }
    note("discovering opted-in community relay");
    let ep = StreamEndpoint::dialer_with_transport(key, RemoteConfig::RelayOnly, relay_transport())
        .await?;
    let (c, _) = ep.connect_with_discovery().await?;
    if !route(&c, Ipv4Addr::UNSPECIFIED) {
        return Err("unexpected relay path".into());
    }
    note("connected verified relay only");
    Ok((ep, c, Ipv4Addr::UNSPECIFIED))
}
async fn bridge(
    mut tcp: TcpStream,
    (mut tx, mut rx): (iroh::endpoint::SendStream, iroh::endpoint::RecvStream),
    server: bool,
) -> Result<()> {
    tcp.set_nodelay(true)?;
    if !server {
        tcp.write_all(b"SSH-").await?;
    }
    let (mut rd, mut wr) = tcp.split();
    let to_quic = async {
        copy(&mut rd, &mut tx).await?;
        tx.finish()?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    };
    let from_quic = async {
        copy(&mut rx, &mut wr).await?;
        wr.shutdown().await?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    };
    tokio::try_join!(to_quic, from_quic)?;
    let _ = timeout(Duration::from_secs(3), tx.stopped()).await;
    Ok(())
}
fn note(what: &str) {
    // Coarse state only: no pairing code, address, identity or SSH payload.
    eprintln!("remotekit-ssh: {what}");
}
fn direct_transport() -> iroh::endpoint::QuicTransportConfig {
    iroh::endpoint::QuicTransportConfig::builder()
        .initial_mtu(1200)
        .mtu_discovery_config(None)
        .enable_segmentation_offload(false)
        .keep_alive_interval(Duration::from_secs(3))
        .send_window(524288)
        .build()
}
fn relay_transport() -> iroh::endpoint::QuicTransportConfig {
    iroh::endpoint::QuicTransportConfig::builder()
        .send_window(131072)
        .keep_alive_interval(Duration::from_secs(3))
        .build()
}

/// All addresses and pairing namespaces are supplied by the caller. No installation
/// or network activity occurs until `run` is awaited. Community use is opt-in.
#[derive(Clone, Debug)]
pub struct Config {
    pub server: bool,
    pub local_ip: Ipv4Addr,
    pub peer_ip: Ipv4Addr,
    pub quic_port: u16,
    pub listen: SocketAddr,
    pub target: SocketAddr,
    pub allow_community_relay: bool,
    pub relay_only: bool,
    /// Address-free mode. The paired identity is the only persistent peer hint.
    pub auto: bool,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            server: false,
            local_ip: Ipv4Addr::UNSPECIFIED,
            peer_ip: Ipv4Addr::UNSPECIFIED,
            quic_port: 42223,
            listen: (Ipv4Addr::LOCALHOST, 42222).into(),
            target: (Ipv4Addr::LOCALHOST, 22).into(),
            allow_community_relay: false,
            relay_only: false,
            auto: false,
        }
    }
}
impl Config {
    pub fn validate(&self) -> Result<()> {
        if !self.listen.ip().is_loopback() || !self.target.ip().is_loopback() {
            return Err("TCP listener and SSH target must be loopback".into());
        }
        if self.listen.port() == 0 || self.target.port() == 0 || self.quic_port == 0 {
            return Err("ports must be nonzero".into());
        }
        if self.auto && (self.relay_only || !self.allow_community_relay) {
            return Err("auto requires discovery and cannot be relay-only".into());
        }
        if self.relay_only && !self.allow_community_relay {
            return Err("relay-only requires explicit community relay opt-in".into());
        }
        if !self.relay_only && !self.auto {
            for ip in [self.local_ip, self.peer_ip] {
                if ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() {
                    return Err(
                        "direct mode requires explicit unicast local and peer IPv4 addresses"
                            .into(),
                    );
                }
            }
        }
        Ok(())
    }
}

async fn pulse(c: Connection) {
    let mut lost = 0;
    loop {
        tokio::select! {_ = c.closed()=>break,_=tokio::time::sleep(Duration::from_secs(2))=>{}}
        let ping = async {
            let (mut tx, mut rx) = c.open_bi().await?;
            tx.write_all(b"PING01").await?;
            tx.finish()?;
            let mut ack = [0; 4];
            rx.read_exact(&mut ack).await?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(ack == *b"PONG")
        };
        if matches!(timeout(Duration::from_secs(2), ping).await, Ok(Ok(true))) {
            lost = 0
        } else {
            lost += 1;
            note("missed pong");
            if lost >= 3 {
                c.close(1u32.into(), b"no pong");
                break;
            }
        }
    }
}
/// Runs one configured listener. Dropping this future stops accepting new TCP
/// connections; process shutdown also closes retained in-flight sessions.
pub async fn run(key: PairKey, config: Config) -> Result<()> {
    config.validate()?;
    let key = Arc::new(key);
    let permits = Arc::new(tokio::sync::Semaphore::new(48));
    if config.server {
        let listen = |cfg: RemoteConfig,
                      expected: Ipv4Addr,
                      transport: iroh::endpoint::QuicTransportConfig| {
            let key = key.clone();
            let permits = permits.clone();
            let target = config.target;
            async move {
                loop {
                    match StreamEndpoint::listen_with_transport(
                        &key,
                        cfg.clone(),
                        transport.clone(),
                    )
                    .await
                    {
                        Ok(ep) => serve(ep, expected, config.auto, target, permits.clone()).await,
                        Err(_) => note("listener unavailable; retrying in 5 seconds"),
                    }
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        };
        let direct = async {
            if config.auto {
                listen(
                    RemoteConfig::Auto,
                    Ipv4Addr::UNSPECIFIED,
                    direct_transport(),
                )
                .await;
            } else if !config.relay_only {
                listen(
                    RemoteConfig::Direct {
                        bind: (config.local_ip, config.quic_port).into(),
                        desktop: None,
                    },
                    config.peer_ip,
                    direct_transport(),
                )
                .await;
            }
        };
        let relay = async {
            if config.allow_community_relay && !config.auto {
                listen(
                    RemoteConfig::RelayOnly,
                    Ipv4Addr::UNSPECIFIED,
                    relay_transport(),
                )
                .await;
            }
        };
        tokio::join!(direct, relay);
        return Err("listeners exited".into());
    }
    client(key, config, permits).await
}
async fn serve(
    ep: StreamEndpoint,
    peer: Ipv4Addr,
    auto: bool,
    target: SocketAddr,
    permits: Arc<tokio::sync::Semaphore>,
) {
    loop {
        let Ok(c) = ep.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        if !(if auto { route_any(&c) } else { route(&c, peer) }) {
            c.close(1u32.into(), b"unexpected path");
            continue;
        }
        note(if auto {
            "accepted verified direct or relay"
        } else if peer.is_unspecified() {
            "accepted verified relay only"
        } else {
            "accepted pinned direct"
        });
        let slots = permits.clone();
        tokio::spawn(async move {
            while let Ok(stream) = c.accept_bi().await {
                if !(if auto { route_any(&c) } else { route(&c, peer) }) {
                    break;
                }
                let Ok(slot) = slots.clone().try_acquire_owned() else {
                    continue;
                };
                tokio::spawn(async move {
                    let _slot = slot;
                    let (mut tx, mut rx) = stream;
                    let mut mark = [0; 6];
                    if !matches!(
                        timeout(Duration::from_secs(4), rx.read_exact(&mut mark)).await,
                        Ok(Ok(_))
                    ) {
                        return;
                    }
                    if &mark == b"PING01" {
                        let _ = tx.write_all(b"PONG").await;
                        let _ = tx.finish();
                    } else if mark == MARK
                        && let Ok(Ok(t)) =
                            timeout(Duration::from_secs(5), TcpStream::connect(target)).await
                    {
                        let _ = bridge(t, (tx, rx), true).await;
                    }
                });
            }
        });
    }
}
async fn client(
    key: Arc<PairKey>,
    config: Config,
    permits: Arc<tokio::sync::Semaphore>,
) -> Result<()> {
    let sock = TcpListener::bind(config.listen).await?;
    // One UDP identity for the lifetime of this listener. A slow banner on a
    // new channel must never move or tear down active mirror streams.
    type Session = (
        Arc<StreamEndpoint>,
        Connection,
        Ipv4Addr,
        std::time::Instant,
    );
    let session = Arc::new(tokio::sync::Mutex::new(None::<Session>));

    loop {
        let (tcp, _) = sock.accept().await?;
        let Ok(slot) = permits.clone().try_acquire_owned() else {
            continue;
        };
        let session = session.clone();

        let key = key.clone();
        let config = config.clone();

        tokio::spawn(async move {
            let _slot = slot;
            // Local port health checks must not consume an sshd login.
            let mut first = [0; 1];
            if !matches!(
                timeout(Duration::from_secs(3), tcp.peek(&mut first)).await,
                Ok(Ok(1))
            ) || first[0] != b'S'
            {
                return;
            }
            for _ in 0..2 {
                let (_keep_endpoint, c, selected) = {
                    let mut lock = session.lock().await;
                    if lock
                        .as_ref()
                        .is_some_and(|(_, c, _, _)| c.close_reason().is_some())
                    {
                        *lock = None
                    }
                    // Only new sessions try the recovered LAN. Each active bridge
                    // holds its own endpoint, including during the old relay's drain.
                    if let Some((_, _, addr, last)) = lock.as_mut()
                        && !config.auto
                        && !config.relay_only
                        && addr.is_unspecified()
                        && last.elapsed() >= Duration::from_secs(10)
                    {
                        *last = std::time::Instant::now();
                        if let Ok((ep, conn, addr)) =
                            direct(&key, config.local_ip, config.peer_ip, config.quic_port).await
                        {
                            tokio::spawn(pulse(conn.clone()));
                            *lock = Some((Arc::new(ep), conn, addr, std::time::Instant::now()));
                        }
                    }
                    if lock.is_none() {
                        let connected = match connect(
                            &key,
                            config.local_ip,
                            config.peer_ip,
                            config.quic_port,
                            &config,
                        )
                        .await
                        {
                            Ok(value) => value,
                            Err(_) => {
                                note("discovery or authentication failed");
                                return;
                            }
                        };
                        // Relay queues can delay application pongs behind video data.
                        // QUIC keepalive and idle timeout track authenticated packet
                        // progress without killing unrelated streams on slow replies.
                        if !connected.2.is_unspecified() {
                            tokio::spawn(pulse(connected.1.clone()));
                        }
                        *lock = Some((
                            Arc::new(connected.0),
                            connected.1,
                            connected.2,
                            std::time::Instant::now(),
                        ));
                    }
                    let (ep, conn, addr, _) = lock.as_ref().unwrap();
                    (ep.clone(), conn.clone(), *addr)
                };
                let probe = async {
                    let (mut tx, mut rx) = c.open_bi().await?;
                    tx.write_all(MARK).await?;
                    let mut header = [0; 4];
                    rx.read_exact(&mut header).await?;
                    if &header != b"SSH-"
                        || !(if config.auto {
                            route_any(&c)
                        } else {
                            route(&c, selected)
                        })
                    {
                        return Err("bad path or banner".into());
                    }
                    Ok::<_, Box<dyn std::error::Error + Send + Sync>>((tx, rx))
                };
                let deadline = if selected.is_unspecified() {
                    7500
                } else {
                    2400
                };
                let res = timeout(Duration::from_millis(deadline), probe).await;
                if let Ok(Ok(stream)) = res {
                    let _ = bridge(tcp, stream, false).await;
                    return;
                }
                note(&format!(
                    "banner failure {}",
                    match res {
                        Err(_) => "timeout",
                        Ok(Err(_)) => "protocol or connection",
                        _ => unreachable!(),
                    }
                ));
                if c.close_reason().is_none() {
                    continue;
                }
                let mut lock = session.lock().await;
                if lock
                    .as_ref()
                    .is_some_and(|(_, old, _, _)| old.stable_id() == c.stable_id())
                {
                    *lock = None
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::AsyncReadExt;

    fn key() -> PairKey {
        // Public synthetic test material; production pairing is generated externally.
        PairKey::new(
            "org.example.remotekit-test",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        )
        .unwrap()
    }

    #[test]
    fn configuration_is_default_off_and_loopback_only() {
        assert!(Config::default().validate().is_err());
        let mut config = Config {
            relay_only: true,
            ..Config::default()
        };
        assert!(config.validate().is_err());
        config.allow_community_relay = true;
        assert!(config.validate().is_ok());
        config.target = "192.0.2.1:22".parse().unwrap();
        assert!(config.validate().is_err());
        config.target = "127.0.0.1:22".parse().unwrap();
        config.listen = "0.0.0.0:2222".parse().unwrap();
        assert!(config.validate().is_err());
    }

    #[tokio::test]
    async fn actual_multiplexed_ssh_banner_payload_half_close_and_bad_marker() {
        timeout(Duration::from_secs(15), async {
            let hits = Arc::new(AtomicUsize::new(0));
            let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let target_addr = target.local_addr().unwrap();
            let observed = hits.clone();
            let echo = tokio::spawn(async move {
                loop {
                    let (mut stream, _) = target.accept().await.unwrap();
                    observed.fetch_add(1, Ordering::SeqCst);
                    tokio::spawn(async move {
                        stream
                            .write_all(b"SSH-2.0-synthetic-target\r\n")
                            .await
                            .unwrap();
                        let (mut rd, mut wr) = stream.split();
                        copy(&mut rd, &mut wr).await.unwrap();
                        wr.shutdown().await.unwrap();
                    });
                }
            });
            let host = StreamEndpoint::listen_with_transport(
                &key(),
                RemoteConfig::Direct {
                    bind: "127.0.0.1:0".parse().unwrap(),
                    desktop: None,
                },
                direct_transport(),
            )
            .await
            .unwrap();
            let host_addr = host
                .bound_sockets()
                .into_iter()
                .find(|a| a.is_ipv4())
                .unwrap();
            let serving = tokio::spawn(serve(
                host,
                Ipv4Addr::LOCALHOST,
                false,
                target_addr,
                Arc::new(tokio::sync::Semaphore::new(48)),
            ));

            // Unknown stream markers must never reach the configured SSH target.
            let endpoint = StreamEndpoint::dialer(
                &key(),
                RemoteConfig::Direct {
                    bind: "127.0.0.1:0".parse().unwrap(),
                    desktop: Some(host_addr),
                },
            )
            .await
            .unwrap();
            let conn = endpoint.connect().await.unwrap();
            let (mut tx, mut rx) = conn.open_bi().await.unwrap();
            tx.write_all(b"BADBAD").await.unwrap();
            tx.finish().unwrap();
            let _ = rx.read_to_end(1).await;
            assert_eq!(hits.load(Ordering::SeqCst), 0);
            endpoint.close().await;

            let reservation = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let listen = reservation.local_addr().unwrap();
            drop(reservation);
            let config = Config {
                local_ip: Ipv4Addr::LOCALHOST,
                peer_ip: Ipv4Addr::LOCALHOST,
                quic_port: host_addr.port(),
                listen,
                target: target_addr,
                ..Config::default()
            };
            let forwarding = tokio::spawn(run(key(), config));
            let mut ready = false;
            for _ in 0..100 {
                if let Ok(stream) = TcpStream::connect(listen).await {
                    drop(stream);
                    ready = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(ready);
            let mut cases = tokio::task::JoinSet::new();
            for value in 1u8..=3 {
                cases.spawn(async move {
                    let mut payload = b"SSH-2.0-synthetic-client\r\n".to_vec();
                    payload.extend(vec![value; 384 * 1024]);
                    let mut tcp = TcpStream::connect(listen).await.unwrap();
                    let (mut rd, mut wr) = tcp.split();
                    let sending = async {
                        wr.write_all(&payload).await.unwrap();
                        wr.shutdown().await.unwrap();
                    };
                    let reading = async {
                        let mut received = Vec::new();
                        rd.read_to_end(&mut received).await.unwrap();
                        received
                    };
                    let (_, received) = tokio::join!(sending, reading);
                    let mut expected = b"SSH-2.0-synthetic-target\r\n".to_vec();
                    expected.extend(payload);
                    assert_eq!(received, expected);
                });
            }
            while let Some(case) = cases.join_next().await {
                case.unwrap();
            }
            assert_eq!(hits.load(Ordering::SeqCst), 3);
            forwarding.abort();
            serving.abort();
            echo.abort();
            let _ = tokio::join!(forwarding, serving, echo);
        })
        .await
        .expect("bounded isolated loopback test");
    }
}
