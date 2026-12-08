use crate::{authentic, keyed, sign, Key, Mac256, Replay, Session};

pub type Nonce = [u8; 16];
pub const CONTROL_BYTES: usize = 52;
pub type Control = [u8; CONTROL_BYTES];

fn control(auth: &Mac256, kind: u8, client: Nonce, server: Nonce) -> Control {
    let mut p = [0; CONTROL_BYTES];
    p[..3].copy_from_slice(b"H3\x01");
    p[3] = kind;
    p[4..20].copy_from_slice(&client);
    p[20..36].copy_from_slice(&server);
    let tag = sign(auth, &p[..36]);
    p[36..].copy_from_slice(&tag[..16]);
    p
}
fn parse(p: &[u8]) -> Option<(u8, Nonce, Nonce)> {
    if p.len() != CONTROL_BYTES || &p[..3] != b"H3\x01" {
        return None;
    }
    Some((p[3], p[4..20].try_into().ok()?, p[20..36].try_into().ok()?))
}
struct Pending {
    client: Nonce,
    server: Nonce,
    at: u64,
}

pub struct MasterPeer {
    root: Mac256,
    pending: Option<Pending>,
    recent_clients: [Option<Nonce>; 8],
    next_client: usize,
    active: Option<Session>,
    last_seen: u64,
    last_offer: Option<u64>,
    heartbeat: u64,
}
impl MasterPeer {
    pub fn new(key: &Key) -> Self {
        Self {
            root: keyed(key),
            pending: None,
            recent_clients: [None; 8],
            next_client: 0,
            active: None,
            last_seen: 0,
            last_offer: None,
            heartbeat: 0,
        }
    }
    pub fn session(&self, ms: u64) -> Option<&Session> {
        if ms.saturating_sub(self.last_seen) > 3000 {
            None
        } else {
            self.active.as_ref()
        }
    }
    /// Caller budgets control datagrams separately from audio. Only authenticated
    /// requests consume the per-peer reply allowance or modify state.
    pub fn control(
        &mut self,
        p: &[u8],
        ms: u64,
        random: impl FnOnce() -> Nonce,
    ) -> Option<Control> {
        self.control_at(p, ms, None, random)
    }

    /// Source time is microseconds on the ADC sample timeline (packet zero = 0).
    pub fn control_at(
        &mut self,
        p: &[u8],
        ms: u64,
        source_us: Option<u64>,
        random: impl FnOnce() -> Nonce,
    ) -> Option<Control> {
        let (op, c, s) = parse(p)?;
        match op {
            b'H' => {
                if s != [0; 16]
                    || self.recent_clients.contains(&Some(c))
                    || self
                        .pending
                        .as_ref()
                        .is_some_and(|p| p.client != c && ms.saturating_sub(p.at) <= 2000)
                    || self.last_offer.is_some_and(|v| ms.saturating_sub(v) < 250)
                    || !authentic(&self.root, &p[..36], &p[36..])
                {
                    return None;
                }
                if self
                    .pending
                    .as_ref()
                    .is_none_or(|x| x.client != c || ms.saturating_sub(x.at) > 2000)
                {
                    self.pending = Some(Pending {
                        client: c,
                        server: random(),
                        at: ms,
                    });
                }
                self.last_offer = Some(ms);
                Some(control(&self.root, b'O', c, self.pending.as_ref()?.server))
            }
            b'C' => {
                let pending = self.pending.as_ref()?;
                if c != pending.client
                    || s != pending.server
                    || ms.saturating_sub(pending.at) > 2000
                    || !authentic(&self.root, &p[..36], &p[36..])
                {
                    return None;
                }
                self.recent_clients[self.next_client] = Some(c);
                self.next_client = (self.next_client + 1) % self.recent_clients.len();
                self.active = Some(Session::derive(&self.root, c, s));
                self.last_seen = ms;
                self.heartbeat = 0;
                self.pending = None;
                None
            }
            b'K' => {
                let session = self.session(ms)?;
                let count = u64::from_le_bytes(c[8..].try_into().ok()?);
                if c[..8] == session.id
                    && count > self.heartbeat
                    && authentic(&session.auth, &p[..36], &p[36..])
                {
                    let reply = source_us.map(|us| {
                        let mut stamp = [0; 16];
                        stamp[..8].copy_from_slice(&us.to_le_bytes());
                        control(&session.auth, b'T', c, stamp)
                    });
                    self.heartbeat = count;
                    self.last_seen = ms;
                    return reply;
                }
                None
            }
            _ => None,
        }
    }
}

struct ClockSample {
    offset_us: i64,
    at_ms: u64,
    rtt_ms: u64,
}

pub struct NodePeer {
    clock: Option<ClockSample>,
    acknowledged: u64,
    root: Mac256,
    client: Nonce,
    server: Option<Nonce>,
    session: Option<Session>,
    replay: Replay,
    last_send: Option<u64>,
    last_audio: Option<u64>,
    offer_at: u64,
    heartbeat: u64,
}
impl NodePeer {
    pub fn new(key: &Key, client: Nonce) -> Self {
        Self {
            root: keyed(key),
            clock: None,
            acknowledged: 0,
            client,
            server: None,
            session: None,
            replay: Replay::default(),
            last_send: None,
            last_audio: None,
            offer_at: 0,
            heartbeat: 0,
        }
    }
    pub fn connected(&self) -> bool {
        self.last_audio.is_some()
    }
    /// Call periodically. A new client nonce is mandatory on reconnect.
    pub fn poll(&mut self, ms: u64, random: impl FnOnce() -> Nonce) -> Option<Control> {
        if self.session.is_some()
            && ms.saturating_sub(self.last_audio.unwrap_or(self.offer_at)) > 1000
        {
            self.client = random();
            self.clock = None;
            self.acknowledged = 0;
            self.server = None;
            self.session = None;
            self.last_audio = None;
            self.replay = Replay::default();
            self.last_send = None;
            self.heartbeat = 0;
        }
        if self.last_send.is_some_and(|v| ms.saturating_sub(v) < 300) {
            return None;
        }
        self.last_send = Some(ms);
        if self.connected() {
            let session = self.session.as_ref()?;
            self.heartbeat += 1;
            let mut id = [0; 16];
            id[..8].copy_from_slice(&session.id);
            id[8..].copy_from_slice(&self.heartbeat.to_le_bytes());
            return Some(control(&session.auth, b'K', id, [0; 16]));
        }
        Some(if let Some(s) = self.server {
            control(&self.root, b'C', self.client, s)
        } else {
            control(&self.root, b'H', self.client, [0; 16])
        })
    }
    pub fn offer(&mut self, p: &[u8], ms: u64) -> bool {
        let Some((b'O', c, s)) = parse(p) else {
            return false;
        };
        if c != self.client || self.session.is_some() || !authentic(&self.root, &p[..36], &p[36..])
        {
            return false;
        }
        self.server = Some(s);
        self.session = Some(Session::derive(&self.root, c, s));
        self.offer_at = ms;
        self.last_send = None;
        true
    }
    /// Estimate the ADC sample timeline from a signed response to our latest heartbeat.
    /// The half-RTT approximation assumes symmetric transport. Discard stale/high RTT.
    pub fn timing(&mut self, p: &[u8], ms: u64) -> bool {
        let Some((b'T', id, stamp)) = parse(p) else {
            return false;
        };
        let Some(session) = self.session.as_ref() else {
            return false;
        };
        let count = u64::from_le_bytes(id[8..].try_into().unwrap());
        if !self.connected()
            || id[..8] != session.id
            || count != self.heartbeat
            || count <= self.acknowledged
            || !authentic(&session.auth, &p[..36], &p[36..])
        {
            return false;
        }
        let Some(sent) = self.last_send else {
            return false;
        };
        self.acknowledged = count;
        let rtt = ms.saturating_sub(sent);
        if rtt > 40
            || self
                .clock
                .as_ref()
                .is_some_and(|x| ms.saturating_sub(x.at_ms) < 1200 && rtt > x.rtt_ms + 1)
        {
            return false;
        }
        let source = u64::from_le_bytes(stamp[..8].try_into().unwrap());
        let midpoint = sent.saturating_mul(1000).saturating_add(rtt * 500);
        let Ok(offset_us) = i64::try_from(i128::from(source) - i128::from(midpoint)) else {
            return false;
        };
        self.clock = Some(ClockSample {
            offset_us,
            at_ms: ms,
            rtt_ms: rtt,
        });
        true
    }
    pub fn source_offset_us(&self, local_ms: u64) -> Option<i64> {
        self.clock
            .as_ref()
            .filter(|x| local_ms.saturating_sub(x.at_ms) <= 2000)
            .map(|x| x.offset_us)
    }
    /// Returns authenticated sequence and borrowed interleaved PCM16LE.
    pub fn audio<'a>(&mut self, p: &'a [u8], ms: u64) -> Option<(u64, &'a [u8])> {
        let frame = self.session.as_ref()?.open(p, &mut self.replay)?;
        if self.last_audio.is_none() {
            self.last_send = None;
        }
        self.last_audio = Some(ms);
        Some(frame)
    }
}
