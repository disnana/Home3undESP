use crate::{signals::Source, write_frame, writer, Mode, Rear, Result, HELP};
use h3_link::{JitterBuffer, Key, MasterPeer, NodePeer, Nonce, Pcm, AUDIO_BYTES, FRAMES};
use std::{
    fs, io,
    net::{SocketAddr, UdpSocket},
    thread,
    time::{Duration, Instant},
};

fn random() -> Nonce {
    let mut bytes = [0; 16];
    getrandom::getrandom(&mut bytes).expect("OS random unavailable");
    bytes
}
fn key(path: &str) -> Result<Key> {
    fs::read(path)?
        .try_into()
        .map_err(|_| "expected a 32-byte binary peer key".into())
}
fn receive(sock: &UdpSocket, buf: &mut [u8]) -> io::Result<Option<(usize, SocketAddr)>> {
    match sock.recv_from(buf) {
        Ok(v) => Ok(Some(v)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}
fn send(sock: &UdpSocket, data: &[u8], to: SocketAddr) -> io::Result<()> {
    match sock.send_to(data, to) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(()),
        Err(e) => Err(e),
    }
}
fn audio_addr(mut addr: SocketAddr) -> Result<SocketAddr> {
    addr.set_port(
        addr.port()
            .checked_add(1)
            .ok_or("control port must be below 65535")?,
    );
    Ok(addr)
}
struct Peer {
    addr: SocketAddr,
    audio: SocketAddr,
    master: MasterPeer,
}
fn pace(start: Instant, seq: u64) {
    let next = start + Duration::from_micros((seq + 1) * 2500);
    thread::sleep(next.saturating_duration_since(Instant::now()));
}
pub fn run(a: &[String]) -> Result<()> {
    if a.len() < 5 {
        return Err(HELP.into());
    }
    let seconds: u64 = a[2].parse()?;
    if !(1..=3600).contains(&seconds) {
        return Err("seconds must be 1..3600".into());
    }
    let sock = UdpSocket::bind(&a[1])?;
    sock.set_nonblocking(true)?;
    let audio = UdpSocket::bind(audio_addr(sock.local_addr()?)?)?;
    audio.set_nonblocking(true)?;
    let mut buf = [0; AUDIO_BYTES + 1];
    if a[0] == "master" {
        if !(a.len() - 3).is_multiple_of(2) {
            return Err(HELP.into());
        }
        let mut peers = Vec::new();
        for pair in a[3..].as_chunks::<2>().0 {
            let addr = pair[0].parse()?;
            peers.push(Peer {
                addr,
                audio: audio_addr(addr)?,
                master: MasterPeer::new(&key(&pair[1])?),
            });
        }
        let mut rear = Rear::new();
        let mut source = Source::new();
        let mut pcm: Pcm = [[0; 2]; FRAMES];
        let mut out = [0; AUDIO_BYTES];
        let start = Instant::now();
        for seq in 0..seconds * 400 {
            let ms = start.elapsed().as_millis() as u64;
            for _ in 0..8 {
                let Some((n, addr)) = receive(&sock, &mut buf)? else {
                    break;
                };
                if let Some(p) = peers.iter_mut().find(|p| p.addr == addr) {
                    if let Some(reply) = p.master.control_at(
                        &buf[..n],
                        ms,
                        Some(start.elapsed().as_micros() as u64),
                        random,
                    ) {
                        send(&sock, &reply, addr)?;
                    }
                }
            }
            for v in &mut pcm {
                *v = rear
                    .frame(source.next(), Mode::Adaptive)
                    .map(|x| (x * 32767.) as i16);
            }
            for p in &peers {
                if p.master
                    .session(ms)
                    .is_some_and(|s| s.seal(seq, &pcm, &mut out))
                {
                    send(&audio, &out, p.audio)?;
                }
            }
            pace(start, seq);
        }
    } else {
        if a.len() != 6 {
            return Err(HELP.into());
        }
        let addr: SocketAddr = a[3].parse()?;
        let mut node = NodePeer::new(&key(&a[4])?, random());
        let from_audio = audio_addr(addr)?;
        let mut w = writer(&a[5])?;
        let mut jitter = JitterBuffer::new();
        let start = Instant::now();
        let mut received = 0u64;
        for seq in 0..seconds * 400 {
            let us = start.elapsed().as_micros() as u64;
            if let Some(p) = node.poll(us / 1000, random) {
                send(&sock, &p, addr)?;
            }
            for _ in 0..12 {
                let Some((n, from)) = receive(&audio, &mut buf)? else {
                    break;
                };
                if from != from_audio {
                    continue;
                }
                if let Some((number, data)) = node.audio(&buf[..n], us / 1000) {
                    received += 1;
                    jitter.insert(number, data, us);
                }
            }
            for _ in 0..2 {
                let Some((n, from)) = receive(&sock, &mut buf)? else {
                    break;
                };
                if from == addr {
                    if node.offer(&buf[..n], us / 1000) {
                        jitter.reset();
                    } else {
                        node.timing(&buf[..n], us / 1000);
                    }
                }
            }
            jitter.prepare_at(
                FRAMES,
                node.source_offset_us(us / 1000)
                    .map(|v| us.saturating_add_signed(v)),
            );
            for _ in 0..FRAMES {
                write_frame(&mut w, jitter.frame())?;
            }
            pace(start, seq);
        }
        w.finalize()?;
        println!(
            "authenticated_packets={received} concealed_packets={} late={}",
            jitter.lost, jitter.late
        );
        if received == 0 {
            return Err("no authenticated audio received".into());
        }
    }
    Ok(())
}
