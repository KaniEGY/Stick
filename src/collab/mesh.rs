//! Optional, room-scoped peer links. The host admits and identifies each endpoint.
//! Only ephemeral voice/ink and hash-verified snapshot pieces travel between guests.
//! Editing, history and moderation always use the ordered host connection.
use super::*;
use crate::internet;
use iroh::{endpoint::Connection, Endpoint};
use std::collections::HashSet;
use tokio::time::{sleep, timeout};
mod pieces;
pub(super) use pieces::{send_welcome, Bundle};
pub(crate) const AUTO_CAP: u32 = 256;
pub(crate) const MAX_RTT: u16 = 150;
fn within_budget(ms: Option<u16>) -> bool {
    matches!(ms, Some(1..=MAX_RTT))
}

// A direct measurement is required, even during the initial snapshot when
// host telemetry hasn't arrived yet. Prefer the host when that path is faster.
fn live_limit(here: Option<u16>, there: Option<u16>) -> u16 {
    if [here, there]
        .into_iter()
        .flatten()
        .any(|n| !within_budget(Some(n)))
    {
        return 0;
    }
    here.zip(there)
        .map_or(MAX_RTT, |(a, b)| a.saturating_add(b).clamp(12, MAX_RTT))
}

pub(crate) const PEER: &[u8] = b"stick/peer/1";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Node {
    pub id: u64,
    pub route: String,
    pub draw: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum Live {
    Voice(String),
    Ink(Option<Preview>),
}
#[derive(Serialize, Deserialize)]
enum Wire {
    Probe(u32),
    Echo(u32),
    Data(u64, Live),
    Lost(u64),
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Backup {
    epoch: u64,
    next: u64,
    limit: usize,
    transfer: Transfer,
}
struct Link {
    conn: Connection,
    ping: Option<u16>,
    seen: Instant,
    seq: u32,
    sent: Instant,
    missed: u8,
    lost: Option<u64>,
}
impl Link {
    fn viable(&self, limit: u16) -> bool {
        within_budget(self.ping) && self.ping.is_some_and(|r| r <= limit) && self.recent()
    }
    fn recent(&self) -> bool {
        self.ping.is_some()
            && self.seen.elapsed() < Duration::from_secs(5)
            && self.missed == 0
            && self.conn.close_reason().is_none()
    }
}
#[derive(Default)]
struct Map {
    id: u64,
    nodes: HashMap<u64, Node>,
    links: HashMap<u64, Link>,
    dialing: HashSet<u64>,
    muted: HashSet<u64>,
    latency: HashMap<u64, u16>,
    updated: Option<Instant>,
    backup: Option<Backup>,
}
struct Rate {
    at: Instant,
    credit: f64,
}
impl Default for Rate {
    fn default() -> Self {
        Self {
            at: Instant::now(),
            credit: 0.,
        }
    }
}
pub(crate) struct Mesh {
    pub(super) cap: u32,
    state: Mutex<Map>,
    rate: Mutex<Rate>,
    sequence: AtomicU64,
    sent: AtomicU64,
    received: AtomicU64,
    cache: Mutex<pieces::Cache>,
    tasks: Arc<tokio::sync::Semaphore>,
    requests: Arc<tokio::sync::Semaphore>,
}
impl Default for Mesh {
    fn default() -> Self {
        Self {
            cap: 0,
            state: Default::default(),
            rate: Default::default(),
            sequence: Default::default(),
            sent: Default::default(),
            received: Default::default(),
            cache: Default::default(),
            tasks: Arc::new(tokio::sync::Semaphore::new(18)),
            requests: Arc::new(tokio::sync::Semaphore::new(4)),
        }
    }
}
impl Mesh {
    pub(super) fn new(cap: u32) -> Arc<Self> {
        Arc::new(Self {
            cap: if cap == 0 { 0 } else { cap.clamp(64, 2048) },
            ..Default::default()
        })
    }
    // Charge payload bytes across all recipients, giving live packets priority.
    fn spend(&self, n: usize, bulk: bool) -> bool {
        if self.cap == 0 {
            return false;
        }
        let mut r = self.rate.lock().unwrap();
        let max = self.cap as f64 * 1024.;
        r.credit = (r.credit + r.at.elapsed().as_secs_f64() * max).min(max);
        r.at = Instant::now();
        if r.credit < n as f64 + if bulk { max * 0.2 } else { 0. } {
            return false;
        }
        r.credit -= n as f64;
        true
    }
    pub(super) fn roster(&self, id: u64, nodes: Vec<Node>, backup: Option<Backup>) {
        if self.cap == 0 || nodes.len() > MAX_MEMBERS || id == 0 || id == u64::MAX {
            return;
        }
        let mut routes = HashSet::new();
        let mut next = HashMap::new();
        for n in nodes {
            if n.id == 0
                || !internet::valid(&n.route, None)
                || !routes.insert(n.route[7..].to_string())
                || next.insert(n.id, n).is_some()
            {
                return;
            }
        }
        if !next.contains_key(&id) {
            return;
        }
        let mut m = self.state.lock().unwrap();
        m.links.retain(|who, l| {
            let keep = next
                .get(who)
                .is_some_and(|n| internet::valid(&n.route, Some(&l.conn.remote_id().to_string())));
            if !keep {
                l.conn.close(0u32.into(), b"left");
            }
            keep
        });
        m.nodes = next;
        m.id = id;
        m.backup = backup.filter(|b| {
            b.transfer.validate()
                && m.nodes.contains_key(&b.next)
                && (2..=MAX_MEMBERS).contains(&b.limit)
        });
    }
    pub(super) fn rules(&self, r: &control::Rules) {
        self.state.lock().unwrap().muted = r.muted.clone();
    }
    pub(super) fn latency(&self, values: &[(u64, u16)]) {
        if self.cap != 0 && values.len() <= MAX_MEMBERS {
            let mut m = self.state.lock().unwrap();
            m.latency = values.iter().copied().collect();
            m.updated = Some(Instant::now());
        }
    }
    pub(super) fn send(&self, data: &Live) -> Vec<u64> {
        if self.cap == 0 {
            return vec![];
        }
        let Ok(m) = self.state.try_lock() else {
            return vec![];
        };
        if m.links.is_empty() {
            return vec![];
        }
        let Ok(buf) = rmp_serde::to_vec(&Wire::Data(
            self.sequence.fetch_add(1, Ordering::Relaxed) + 1,
            data.clone(),
        )) else {
            return vec![];
        };
        let mut links: Vec<_> = m.links.iter().collect();
        links.sort_by_key(|(_, l)| l.ping);
        let mut delivered = vec![];
        for (&id, l) in links {
            let limit = if m
                .updated
                .is_some_and(|at| at.elapsed() < Duration::from_secs(12))
            {
                live_limit(m.latency.get(&m.id).copied(), m.latency.get(&id).copied())
            } else {
                MAX_RTT
            };
            if !l.viable(limit)
                || l.conn.max_datagram_size().unwrap_or(0) < buf.len()
                || l.conn.datagram_send_buffer_space() < buf.len()
                || !self.spend(buf.len(), false)
            {
                continue;
            }
            if l.conn.send_datagram(buf.clone().into()).is_ok() {
                self.sent.fetch_add(buf.len() as u64, Ordering::Relaxed);
                delivered.push(id);
            }
        }
        delivered
    }
    // Only the authenticated endpoint listed for this room can provide a packet.
    fn identity(&self, c: &Connection) -> Option<u64> {
        if c.alpn() != PEER {
            return None;
        }
        let m = self.state.lock().ok()?;
        let remote = c.remote_id().to_string();
        m.nodes
            .iter()
            .find(|(id, n)| **id != m.id && internet::valid(&n.route, Some(&remote)))
            .map(|(&id, _)| id)
    }
    fn attached(&self, id: u64, c: &Connection) -> bool {
        self.state
            .lock()
            .unwrap()
            .links
            .get(&id)
            .is_some_and(|l| l.conn.stable_id() == c.stable_id() && l.viable(MAX_RTT))
    }
    fn heartbeat(&self) {
        let mut m = self.state.lock().unwrap();
        for l in m.links.values_mut() {
            if l.sent.elapsed() < Duration::from_secs(2) {
                continue;
            }
            if l.seen < l.sent {
                l.missed = l.missed.saturating_add(1);
            }
            l.seq = l.seq.wrapping_add(1);
            l.sent = Instant::now();
            send_control(&l.conn, Wire::Probe(l.seq));
        }
    }
    async fn listen(self: Arc<Self>, c: Connection, io: Channels) {
        let Some(id) = self.identity(&c) else { return };
        {
            let mut m = self.state.lock().unwrap();
            if m.links.contains_key(&id)
                || !m
                    .nodes
                    .get(&id)
                    .is_some_and(|n| internet::valid(&n.route, Some(&c.remote_id().to_string())))
            {
                return;
            }
            let now = Instant::now();
            m.links.insert(
                id,
                Link {
                    conn: c.clone(),
                    ping: None,
                    seen: now,
                    sent: now,
                    seq: 1,
                    missed: 0,
                    lost: None,
                },
            );
            send_control(&c, Wire::Probe(1));
        }
        let mut voice = voice::Budget::default();
        let mut ink = voice::Budget::default();
        let mut budget = voice::Budget::default();
        let mut last = [0, 0];
        loop {
            tokio::select! {
              req=c.accept_bi()=>{
                let Ok((send,recv))=req else{break};
                if let Ok(slot)=self.requests.clone().try_acquire_owned(){
                  let mesh=self.clone();let channel=c.clone();
                  tokio::spawn(async move{
                     let _guard=slot;
                     let _=timeout(Duration::from_secs(4),mesh.serve_pieces(id,channel,send,recv)).await;
                  });
                }
              },
              data=c.read_datagram()=>{
                let Ok(buf)=data else{break};
                let now=Instant::now();
                if buf.len()>1500||!budget.take(now,110.){continue}
                let Ok(packet)=rmp_serde::from_slice::<Wire>(&buf)else{continue};
                let mut m=self.state.lock().unwrap();
                let Some(node)=m.nodes.get(&id)else{break};
                let draw=node.draw;
                let muted=m.muted.contains(&id);
                let Some(l)=m.links.get_mut(&id)else{break};
                if l.conn.stable_id()!=c.stable_id(){break}
                match packet{
                  Wire::Probe(n)=>send_control(&c,Wire::Echo(n)),
                  Wire::Echo(n) if n==l.seq && (l.ping.is_none()||l.seen<l.sent)=>{
                    let ms=l.sent.elapsed().as_millis().clamp(1,65535) as u16;
                    l.ping=Some(ms);l.seen=now;l.missed=0;
                  }
                  Wire::Lost(epoch)=>l.lost=Some(epoch),
                  Wire::Data(seq,Live::Voice(body)) if !muted && seq>last[0] && voice.allow(now) && voice::valid(&body)=>{
                     last[0]=seq;drop(m);io.speaker.play(id,&body);
                     self.received.fetch_add(buf.len() as u64,Ordering::Relaxed);
                  }
                  Wire::Data(seq,Live::Ink(preview)) if draw && seq>last[1] && ink.take(now,32.) && preview.as_ref().is_none_or(Preview::valid)=>{
                     last[1]=seq;drop(m);
                     let _=io.events.send(OnlineEvent::Sketch{id,preview});
                     self.received.fetch_add(buf.len() as u64,Ordering::Relaxed);
                     if let Some(w)=io.wake.get(){w();}
                  }
                  _=>{}
                }
              }
            }
        }
        let mut m = self.state.lock().unwrap();
        if m.links
            .get(&id)
            .is_some_and(|l| l.conn.stable_id() == c.stable_id())
        {
            m.links.remove(&id);
        }
    }
    pub(crate) async fn run(self: Arc<Self>, ep: Endpoint, io: Channels, flag: Arc<AtomicBool>) {
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        let mut retry = Instant::now();
        while flag.load(Ordering::Acquire) {
            tokio::select! {
              _=tick.tick()=>{
                self.heartbeat();
                if retry.elapsed()<Duration::from_millis(850){continue}
                retry=Instant::now();
                let mut m=self.state.lock().unwrap();
                let candidates:Vec<_>=m.nodes.iter().filter(|(id,_)|**id<m.id&&!m.links.contains_key(id)&&!m.dialing.contains(id)).map(|(&id,n)|(id,n.route.clone())).collect();
                for (id,ticket) in candidates{
                   let Ok(addr)=internet::destination(&ticket)else{continue};
                   m.dialing.insert(id);
                   let (ep,me,io)=(ep.clone(),self.clone(),io.clone());
                   tokio::spawn(async move{
                     let result=timeout(Duration::from_secs(4),ep.connect(addr,PEER)).await;
                     me.state.lock().unwrap().dialing.remove(&id);
                     if let Ok(Ok(c))=result{me.listen(c,io).await;}
                   });
                }
              }
              inc=ep.accept()=>{
                let Some(inc)=inc else{return};
                let Ok(slot)=self.tasks.clone().try_acquire_owned()else{continue};
                let (me,io)=(self.clone(),io.clone());
                tokio::spawn(async move{
                  let _guard=slot;
                  if let Ok(Ok(c))=timeout(Duration::from_secs(4),async move{inc.await}).await{
                     me.listen(c,io).await;
                  }
                });
              }
            }
        }
    }
    pub(crate) fn shutdown(&self) {
        let mut m = self.state.lock().unwrap();
        m.nodes.clear();
        for (_, link) in m.links.drain() {
            link.conn.close(0u32.into(), b"session ended");
        }
    }
}
fn send_control(conn: &Connection, msg: Wire) {
    if let Ok(bytes) = rmp_serde::to_vec(&msg) {
        let _ = conn.send_datagram(bytes.into());
    }
}
#[derive(Clone)]
pub(crate) struct Channels {
    pub(super) events: mpsc::Sender<OnlineEvent>,
    pub(super) speaker: voice::Speaker,
    pub(super) wake: CursorWake,
}
impl OnlineSession {
    pub(crate) fn sharing(&self) -> (u32, usize, u64, u64) {
        let m = &self.mesh;
        (
            m.cap,
            m.state
                .lock()
                .unwrap()
                .links
                .values()
                .filter(|l| l.viable(MAX_RTT))
                .count(),
            m.sent.load(Ordering::Relaxed),
            m.received.load(Ordering::Relaxed),
        )
    }
    pub(crate) fn peer_ping(&self, id: u64) -> Option<u16> {
        let m = self.mesh.state.lock().ok()?;
        let l = m.links.get(&id)?;
        l.recent().then_some(l.ping?)
    }
}

type Members = HashMap<u64, (mpsc::Sender<Packet>, Participant, Route)>;
fn members(p: &Members) -> Vec<Node> {
    p.iter()
        .filter(|(_, (_, _, r))| r.assist)
        .map(|(&id, (_, user, r))| Node {
            id,
            route: r.target.clone(),
            draw: user.can_draw,
        })
        .collect()
}
fn rank(id: u64, r: &Route) -> (bool, u16, u64) {
    (
        !r.assist,
        if r.assist {
            r.probe
                .as_ref()
                .and_then(|q| q.value(Instant::now()))
                .unwrap_or(u16::MAX)
        } else {
            0
        },
        id,
    )
}
fn measured(p: &Members, id: u64) -> Option<u16> {
    p.get(&id)?
        .2
        .probe
        .as_ref()?
        .value(Instant::now())
        .filter(|v| within_budget(Some(*v)))
}

fn backup_candidate(p: &Members) -> Option<u64> {
    p.iter()
        .filter(|(_, (_, _, r))| r.assist && !r.visitor)
        .filter_map(|(&id, _)| Some((measured(p, id)?, id)))
        .min()
        .map(|v| v.1)
}

pub(super) fn successor(p: &Members) -> Option<u64> {
    p.iter()
        .filter(|(_, (_, _, r))| {
            !r.visitor
                && r.probe
                    .as_ref()
                    .and_then(|q| q.value(Instant::now()))
                    .is_none_or(|ms| ms <= MAX_RTT)
        })
        .min_by_key(|(id, (_, _, r))| rank(**id, r))
        .map(|(&id, _)| id)
}
impl HostShared {
    pub(super) fn reconsider_backup(&self, p: &Members) {
        if !self.succession.load(Ordering::Acquire)
            || p.len() < 2
            || !p.values().all(|(_, _, r)| r.assist)
            || self.transferring.load(Ordering::Acquire)
            || !self.running.load(Ordering::Acquire)
        {
            return;
        }
        let old = self.designated.lock().ok().and_then(|v| *v);
        let best = backup_candidate(p);
        if old == best {
            return;
        }
        // No hysteresis at the hard ceiling. Inside it, avoid reshuffling
        // the backup on minor variations in the round-trip time.
        if let (Some(a), Some(b)) = (
            old.and_then(|v| measured(p, v)),
            best.and_then(|v| measured(p, v)),
        ) {
            if b.saturating_add(30) >= a {
                return;
            }
        }
        self.announce_network(p);
    }
    pub(super) fn announce_network(&self, p: &Members) {
        let nodes = members(p);
        if nodes.is_empty() {
            return;
        }
        let backup = if self.succession.load(Ordering::Acquire)
            && nodes.len() >= 2
            && nodes.len() == p.len()
        {
            self.make_plan(p)
        } else {
            None
        };
        *self.designated.lock().unwrap() = backup.as_ref().map(|b| b.next);
        for n in &nodes {
            let plan = backup.as_ref().and_then(|b| {
                if n.id == b.next {
                    return Some(b.clone());
                }
                let token = b
                    .transfer
                    .seats
                    .iter()
                    .find(|(_, v)| v.id == n.id)?
                    .0
                    .clone();
                Some(Backup {
                    next: b.next,
                    epoch: b.epoch,
                    limit: b.limit,
                    transfer: Transfer {
                        token,
                        ..Default::default()
                    },
                })
            });
            let _ = p[&n.id]
                .0
                .send(Packet::Neighbors(nodes.clone(), plan.map(Box::new)));
        }
    }
    fn make_plan(&self, p: &Members) -> Option<Backup> {
        let next = backup_candidate(p)?;
        let mut transfer = Transfer {
            alias: p[&next].1.name.clone(),
            blocked: self.blocked.lock().ok()?.clone(),
            cover: self.cover.lock().ok()?.clone(),
            rules: self.rules.lock().ok()?.clone(),
            ..Default::default()
        };
        transfer.rules.succession(next, false);
        for (&id, (_, user, _)) in p {
            if id == next {
                continue;
            }
            let mut key = [0; 16];
            getrandom::getrandom(&mut key).ok()?;
            transfer
                .seats
                .insert(format!("{:032x}", u128::from_le_bytes(key)), user.clone());
        }
        Some(Backup {
            epoch: self.epoch.fetch_add(1, Ordering::Relaxed) + 1,
            next,
            transfer,
            limit: self.limit,
        })
    }
}
impl OnlineSession {
    pub(crate) fn backup_requested(&self) -> bool {
        self.host
            .as_ref()
            .is_some_and(|h| h.succession.load(Ordering::Acquire))
    }
    pub(crate) fn backup_enabled(&self, enable: bool) {
        if let Some(h) = &self.host {
            h.succession.store(enable, Ordering::Release);
            h.announce_members();
        }
    }
    pub(crate) fn backup_id(&self) -> Option<u64> {
        if let Some(h) = &self.host {
            let p = h.peers.lock().ok()?;
            if !h.succession.load(Ordering::Acquire)
                || p.len() < 2
                || !p.values().all(|(_, _, r)| r.assist)
            {
                return None;
            }
            return h.designated.lock().ok().and_then(|x| *x);
        }
        self.mesh.state.lock().ok()?.backup.as_ref().map(|b| b.next)
    }
}
impl Mesh {
    // Require every listed guest to independently report losing the same host.
    // A kick, deliberate close or isolated client timeout must not elect a host.
    pub(super) fn recover(
        &self,
        running: &AtomicBool,
        title: String,
        room_code: String,
        events: &mpsc::Sender<OnlineEvent>,
    ) -> Option<OnlineEvent> {
        let (backup, id, address, n) = {
            let m = self.state.lock().ok()?;
            let b = m.backup.clone()?;
            (
                b.clone(),
                m.id,
                m.nodes.get(&b.next)?.route.clone(),
                m.nodes.len(),
            )
        };
        if n < 2 {
            return None;
        }
        let _ = events.send(OnlineEvent::Notice(
            "Checking backup host / جاري التحقق من المضيف البديل".into(),
        ));
        // A reset reaches some peers immediately while others may wait for
        // transport idle expiry. Keep voting as long as all peers are reachable.
        let start = Instant::now();
        let mut ready = None;
        let mut incomplete = None;
        while running.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(48) {
            {
                let m = self.state.lock().ok()?;
                if m.backup.as_ref()?.epoch != backup.epoch {
                    return None;
                }
                if m.links.len() + 1 == n {
                    incomplete = None;
                } else if ready.is_none()
                    && incomplete.get_or_insert_with(Instant::now).elapsed()
                        > Duration::from_secs(6)
                {
                    return None;
                }
                for l in m.links.values() {
                    send_control(&l.conn, Wire::Lost(backup.epoch));
                }
                if m.links.len() == n - 1 && m.links.values().all(|l| l.lost == Some(backup.epoch))
                {
                    ready.get_or_insert_with(Instant::now);
                }
            }
            if ready.is_some_and(|t| {
                t.elapsed() > Duration::from_millis(if id == backup.next { 1300 } else { 1750 })
            }) {
                return Some(OnlineEvent::HostHandoff {
                    address,
                    promote: id == backup.next,
                    title,
                    room_code,
                    limit: backup.limit,
                    transfer: Box::new(backup.transfer),
                    project: None,
                });
            }
            thread::sleep(Duration::from_millis(110));
        }
        None
    }
}

#[test]
fn automatic_peer_selection_caps_rtt_and_prefers_a_faster_host() {
    assert!(!within_budget(None));
    assert!(!within_budget(Some(0)));
    assert!(within_budget(Some(150)));
    assert!(!within_budget(Some(151)));
    assert_eq!(live_limit(None, None), 150);
    assert_eq!(live_limit(Some(151), Some(20)), 0);
    assert_eq!(live_limit(Some(30), Some(35)), 65);
    assert_eq!(live_limit(Some(130), Some(90)), 150);
}
