//! SRT caller: sends an MPEG-TS stream to a listener.

use anyhow::{anyhow, bail, Context, Result};
use bytes::Bytes;
use futures::{FutureExt, SinkExt, StreamExt};
use srt_tokio::options::ByteCount;
use srt_tokio::SrtSocket;
use std::net::ToSocketAddrs;
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq)]
pub struct SrtUrl {
    pub host: String,
    pub port: u16,
    pub stream_id: Option<String>,
    pub latency_ms: u64,
    /// Encrypts the stream (AES): both ends need the same one.
    pub passphrase: Option<String>,
}

/// SRT's own limits on a passphrase.
pub fn check_passphrase(p: &str) -> Result<()> {
    let n = p.chars().count();
    if !(10..=79).contains(&n) {
        bail!("an SRT passphrase has to be 10 to 79 characters (this one is {n})");
    }
    Ok(())
}

/// The passphrase in a `?passphrase=…` (decoded), if there is one.
pub fn passphrase_in(query: &str) -> Option<String> {
    query.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == "passphrase").map(|(_, v)| crate::util::percent_decode(v, false)).filter(|p| !p.is_empty())
}

/// An SRT socket builder with the passphrase on (when there is one).
pub fn with_passphrase(b: srt_tokio::SrtSocketBuilder, passphrase: Option<&str>) -> Result<srt_tokio::SrtSocketBuilder> {
    Ok(match passphrase {
        Some(p) if crate::secrets::missing(p) => bail!("the passphrase has to be typed in again"),
        Some(p) => {
            check_passphrase(p)?;
            b.encryption(16, p)
        }
        None => b,
    })
}

/// srt://host:port[?streamid=...&latency=ms&passphrase=...]
pub fn parse_url(url: &str) -> Result<SrtUrl> {
    let rest = url.trim().strip_prefix("srt://").ok_or_else(|| anyhow!("the address must start with srt://"))?;
    let (hostport, query) = rest.split_once('?').unwrap_or((rest, ""));
    let hostport = hostport.trim_end_matches('/');
    let (host, port) = hostport.rsplit_once(':').ok_or_else(|| anyhow!("the address needs a port (srt://host:port)"))?;
    // An IPv6 address is written in brackets: srt://[::1]:9000
    let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    let port: u16 = port.parse().map_err(|_| anyhow!("bad port \"{port}\""))?;
    let mut stream_id = None;
    let mut latency_ms = 200;
    let passphrase = passphrase_in(query);
    if let Some(p) = &passphrase {
        check_passphrase(p)?;
    }
    for kv in query.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        match k {
            "streamid" => stream_id = Some(crate::util::percent_decode(v, false)),
            "latency" => latency_ms = v.parse().unwrap_or(200),
            _ => {}
        }
    }
    if host.is_empty() {
        bail!("the address has no host");
    }
    Ok(SrtUrl { host: host.to_string(), port, stream_id, latency_ms, passphrase })
}

/// What to say when the SRT library fails a call without a reason of its own
/// (a listener that never answers is one: it gives up after 3 seconds).
pub fn wordless_failure(kind: std::io::ErrorKind, u: &SrtUrl) -> anyhow::Error {
    match kind {
        std::io::ErrorKind::TimedOut => anyhow!("no SRT listener answered at {}:{}", u.host, u.port),
        std::io::ErrorKind::ConnectionRefused => anyhow!("{}:{} refused the SRT connection (is the listener running?)", u.host, u.port),
        kind => anyhow!("SRT connection to {}:{} failed ({kind:?})", u.host, u.port),
    }
}

/// Room for pictures waiting to go out, in bytes.
const SEND_BUFFER: u64 = 12_000_000;

/// How the connection is coping, from the library's own counts. It takes
/// whatever it's given, however slow the way out is, so a connection that
/// can't keep up shows only in how much has to be sent again.
#[derive(Default)]
struct Strain {
    /// At the last look: packets sent for the first time, and again.
    last: (u64, u64),
    /// The share sent again, in the last two looks.
    again: [f32; 2],
}

impl Strain {
    /// New counts (about once a second).
    fn counted(&mut self, first: u64, again: u64) {
        let (first_now, again_now) = (first.saturating_sub(self.last.0), again.saturating_sub(self.last.1));
        if first_now + again_now < 20 {
            return;
        }
        self.last = (first, again);
        self.again = [self.again[1], again_now as f32 / (first_now + again_now) as f32];
    }

    /// As full as a queue would be on a connection like this (0..1), which is
    /// what lowering the bitrate goes by: over 0.3 it can't keep up, a little
    /// holds it where it is. (Measured: with one packet in ten lost, up to a
    /// fifth is sent again and everything still arrives; with too little
    /// room, a quarter or more is and most of it comes too late. One bad
    /// second, as at a big picture, is no trouble.)
    fn level(&self) -> f32 {
        match self.again[0].min(self.again[1]) {
            a if a >= 0.25 => 0.5,
            a if a >= 0.1 => 0.1,
            _ => 0.0,
        }
    }
}

pub struct SrtSender {
    rt: tokio::runtime::Runtime,
    socket: SrtSocket,
    sent: u64,
    strain: Strain,
}

impl SrtSender {
    pub fn connect(url: &str, timeout: Duration) -> Result<SrtSender> {
        let u = parse_url(url)?;
        let addr = (u.host.as_str(), u.port)
            .to_socket_addrs()
            .with_context(|| format!("can't find {}", u.host))?
            .min_by_key(|a| a.is_ipv6())
            .ok_or_else(|| anyhow!("can't find {}", u.host))?;
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
        // A whole picture is handed over at once, and one that doesn't fit in
        // the send buffer stops the stream for good while it still looks sent.
        // The library's own buffer is about 40 KB; a sharp HD key picture is
        // 150 KB or more. (It lets go of what's over a second late, so the
        // buffer only fills on a bad connection.)
        let builder = SrtSocket::builder().latency(Duration::from_millis(u.latency_ms)).set(|o| o.sender.buffer_size = ByteCount(SEND_BUFFER));
        let builder = with_passphrase(builder, u.passphrase.as_deref())?;
        let socket = rt.block_on(async {
            tokio::time::timeout(
                timeout,
                // (Ready made: the library can't read an IPv6 one as text.)
                builder.call(addr, u.stream_id.as_deref()),
            )
            .await
        });
        let socket = match socket {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                let detail = e.to_string();
                if detail.trim().is_empty() {
                    return Err(wordless_failure(e.kind(), &u));
                }
                bail!("SRT connection to {}:{} failed: {detail}", u.host, u.port)
            }
            Err(_) => bail!("no SRT listener answered at {}:{}", u.host, u.port),
        };
        Ok(SrtSender { rt, socket, sent: 0, strain: Strain::default() })
    }

    /// Send transport stream data (multiple of 188 bytes), 7 packets per
    /// SRT datagram.
    pub fn send(&mut self, ts: &[u8]) -> Result<()> {
        let socket = &mut self.socket;
        self.rt.block_on(async {
            for chunk in ts.chunks(188 * 7) {
                tokio::time::timeout(Duration::from_secs(5), socket.send((Instant::now(), Bytes::copy_from_slice(chunk))))
                    .await
                    .map_err(|_| anyhow!("the SRT connection stalled"))?
                    .map_err(|e| anyhow!("SRT connection lost: {e}"))?;
            }
            Ok::<_, anyhow::Error>(())
        })?;
        self.sent += ts.len() as u64;
        if let Some(Some(s)) = self.socket.statistics().next().now_or_never() {
            self.strain.counted(s.tx_unique_data, s.tx_retransmit_data);
        }
        Ok(())
    }

    /// How far behind the connection is (0..1, like a queue filling up).
    pub fn strain(&self) -> f32 {
        self.strain.level()
    }

    pub fn bytes_sent(&self) -> u64 {
        self.sent
    }

    pub fn close(mut self) {
        let socket = &mut self.socket;
        let _ = self.rt.block_on(async { tokio::time::timeout(Duration::from_secs(2), socket.close_and_finish()).await });
        self.rt.shutdown_timeout(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        let u = parse_url("srt://10.0.0.5:9000?streamid=show&latency=500").unwrap();
        assert_eq!(u, SrtUrl { host: "10.0.0.5".into(), port: 9000, stream_id: Some("show".into()), latency_ms: 500, passphrase: None });
        assert_eq!(parse_url("srt://h:1?passphrase=a%20long%20secret").unwrap().passphrase.as_deref(), Some("a long secret"));
        assert!(parse_url("srt://h:1?passphrase=short").is_err(), "SRT needs 10 to 79 characters");
        assert!(parse_url("srt://host").is_err());
        assert_eq!(parse_url("srt://h:1").unwrap().latency_ms, 200);
        let u = parse_url("srt://[::1]:9000?streamid=%23%21%3A%3Ar%3Dlive").unwrap();
        assert_eq!((u.host.as_str(), u.stream_id.as_deref()), ("::1", Some("#!::r=live")));
    }

    /// A sharp HD picture is far bigger than the library's own send buffer,
    /// and it's handed over in one go: all of it has to arrive.
    #[test]
    fn big_pictures_arrive_whole() {
        let port = crate::util::free_udp_port();
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let listener = rt.spawn(async move {
            use futures::StreamExt;
            // (Long enough for what a busy machine drops to be sent again.)
            let b = SrtSocket::builder().latency(Duration::from_millis(2000));
            let mut s = tokio::time::timeout(Duration::from_secs(10), b.listen_on(port)).await.expect("the sender calls").unwrap();
            let mut got = 0;
            while let Ok(Some(Ok((_, data)))) = tokio::time::timeout(Duration::from_secs(3), s.next()).await {
                got += data.len();
            }
            got
        });
        std::thread::sleep(Duration::from_millis(300));
        let mut s = SrtSender::connect(&format!("srt://127.0.0.1:{port}"), Duration::from_secs(5)).unwrap();
        // Two seconds of video: a 150 KB key picture each second, 20 KB ones between.
        for i in 0..60 {
            s.send(&vec![0x47; 188 * if i % 30 == 0 { 800 } else { 106 }]).unwrap();
            std::thread::sleep(Duration::from_millis(33));
        }
        let sent = s.bytes_sent() as usize;
        s.close();
        let got = rt.block_on(listener).unwrap();
        assert!(got * 100 >= sent * 95, "{got} of {sent} bytes arrived");
    }

    /// Nothing at the other end (something holds the port but never
    /// answers): said in words the app explains as "Can't reach…".
    #[test]
    fn no_answer_says_so() {
        let quiet = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = quiet.local_addr().unwrap().port();
        let e = SrtSender::connect(&format!("srt://127.0.0.1:{port}"), Duration::from_secs(10)).err().expect("nobody answers");
        assert_eq!(e.to_string(), format!("no SRT listener answered at 127.0.0.1:{port}"));
    }

    /// A slow way from a sender to `to`: `kbps` at most once that's set (0: no
    /// limit yet), with a third of a second of room in the queue before it.
    fn slow_way(to: u16, kbps: std::sync::Arc<std::sync::atomic::AtomicU32>) -> u16 {
        let (near, far) = (std::net::UdpSocket::bind("127.0.0.1:0").unwrap(), std::net::UdpSocket::bind("127.0.0.1:0").unwrap());
        far.connect(("127.0.0.1", to)).unwrap();
        let port = near.local_addr().unwrap().port();
        let from = std::sync::Arc::new(std::sync::Mutex::new(None));
        let (near2, far2, from2) = (near.try_clone().unwrap(), far.try_clone().unwrap(), from.clone());
        std::thread::spawn(move || {
            let mut b = [0u8; 2048];
            while let Ok(n) = far2.recv(&mut b) {
                let to: Option<std::net::SocketAddr> = *from2.lock().unwrap();
                if let Some(a) = to {
                    let _ = near2.send_to(&b[..n], a);
                }
            }
        });
        std::thread::spawn(move || {
            let (mut b, mut free) = ([0u8; 2048], Instant::now());
            while let Ok((n, a)) = near.recv_from(&mut b) {
                *from.lock().unwrap() = Some(a);
                let limit = kbps.load(std::sync::atomic::Ordering::Relaxed);
                free = free.max(Instant::now());
                if limit > 0 {
                    if free > Instant::now() + Duration::from_millis(300) {
                        continue;
                    }
                    free += Duration::from_secs_f64(n as f64 / 125.0 / limit as f64);
                }
                let _ = far.send(&b[..n]);
            }
        });
        port
    }

    /// A connection with too little room is noticed, though the library takes
    /// everything it's given (E8).
    #[test]
    fn a_connection_that_cant_keep_up_is_noticed() {
        let port = crate::util::free_udp_port();
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        rt.spawn(async move {
            let mut s = SrtSocket::builder().listen_on(port).await.unwrap();
            while s.next().await.is_some() {}
        });
        std::thread::sleep(Duration::from_millis(300));
        let kbps = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let mut s = SrtSender::connect(&format!("srt://127.0.0.1:{}", slow_way(port, kbps.clone())), Duration::from_secs(10)).unwrap();
        assert_eq!(s.strain(), 0.0);
        kbps.store(1000, std::sync::atomic::Ordering::Relaxed);
        // About 3000 kbps, by the clock: on a busy machine this comes round
        // less often, and at a third of that there'd be nothing to notice.
        let (since, mut sent) = (Instant::now(), 0u64);
        let until = since + Duration::from_secs(30);
        while s.strain() <= 0.3 {
            assert!(Instant::now() < until, "never noticed");
            let due = (since.elapsed().as_secs_f64() * 3_000_000.0 / 8.0) as u64;
            while sent <= due {
                s.send(&[0x47; 188 * 63]).expect("noticed before the connection goes");
                sent += 188 * 63;
            }
            std::thread::sleep(Duration::from_millis(33));
        }
    }

    /// Packets lost here and there are sent again in time, so they lower
    /// nothing, and neither does one bad second (E8). The counts are from real
    /// connections.
    #[test]
    fn a_few_lost_packets_are_no_trouble() {
        let level = |seconds: &[(u64, u64)]| {
            let (mut s, mut total, mut worst) = (Strain::default(), (0, 0), 0.0f32);
            for (first, again) in seconds {
                total = (total.0 + first, total.1 + again);
                s.counted(total.0, total.1);
                worst = worst.max(s.level());
            }
            worst
        };
        assert_eq!(level(&[(307, 3), (276, 3), (310, 2), (307, 3)]), 0.0, "1 in 100 lost");
        assert_eq!(level(&[(307, 21), (270, 36), (307, 28), (316, 21)]), 0.0, "1 in 20");
        assert_eq!(level(&[(309, 66), (268, 62), (307, 55), (270, 77)]), 0.1, "1 in 10: no lower, no higher");
        assert_eq!(level(&[(316, 87), (307, 0), (261, 267), (276, 0), (310, 60)]), 0.0, "only at each big picture");
        assert_eq!(level(&[(307, 262), (270, 97), (307, 169)]), 0.5, "too little room");
    }

    /// A receiver with an IPv6 address gets the stream too.
    #[test]
    fn calls_ipv6_receivers() {
        let Ok(quiet) = std::net::UdpSocket::bind("[::1]:0") else { return eprintln!("no IPv6 on this machine") };
        let port = quiet.local_addr().unwrap().port();
        drop(quiet);
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let listener = rt.spawn(async move {
            use futures::StreamExt;
            let on: std::net::SocketAddr = format!("[::1]:{port}").parse().unwrap();
            let mut s = tokio::time::timeout(Duration::from_secs(10), SrtSocket::builder().listen_on(on)).await.expect("the sender calls").unwrap();
            tokio::time::timeout(Duration::from_secs(5), s.next()).await.is_ok_and(|d| d.is_some())
        });
        std::thread::sleep(Duration::from_millis(300));
        let mut s = SrtSender::connect(&format!("srt://[::1]:{port}"), Duration::from_secs(5)).unwrap();
        s.send(&[0x47; 188]).unwrap();
        assert!(rt.block_on(listener).unwrap());
        s.close();
    }

    /// With a passphrase, the sender with the same one gets in; one with
    /// another (or none) doesn't.
    #[test]
    fn passphrases_must_match() {
        let port = crate::util::free_udp_port();
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let listener = rt.spawn(async move {
            let mut got = 0;
            for _ in 0..1 {
                let b = with_passphrase(SrtSocket::builder().latency(Duration::from_millis(50)), Some("the right passphrase")).unwrap();
                if let Ok(Ok(mut s)) = tokio::time::timeout(Duration::from_secs(10), b.listen_on(port)).await {
                    use futures::StreamExt;
                    if let Ok(Some(Ok(_))) = tokio::time::timeout(Duration::from_secs(5), s.next()).await {
                        got += 1;
                    }
                }
            }
            got
        });
        std::thread::sleep(Duration::from_millis(300));
        let wrong = SrtSender::connect(&format!("srt://127.0.0.1:{port}?passphrase=the%20wrong%20passphrase"), Duration::from_secs(2));
        assert!(wrong.is_err(), "the wrong passphrase is refused");
        let mut right = SrtSender::connect(&format!("srt://127.0.0.1:{port}?passphrase=the%20right%20passphrase"), Duration::from_secs(5)).expect("the right one gets in");
        right.send(&[0x47; 188]).unwrap();
        assert_eq!(rt.block_on(listener).unwrap(), 1);
        right.close();
    }
}
