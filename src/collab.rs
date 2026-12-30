//! Opt-in Stick rooms. LAN uses TCP/UDP. Internet rooms use a separate
//! encrypted Iroh endpoint. Only listed ones answer local discovery requests.
pub(crate) mod control;
mod voice;
mod audit;
mod quality;
mod admin_message;
pub(crate) use admin_message::AdminMessage;
mod managed;
pub(crate) use managed::Staff;
pub(crate) mod mesh;
use crate::{live_ink::Preview,owned_layers::{self,Delta}};
use crate::project::{AniProject, Stroke};
use crate::cursor_sync::{CursorPosition, CursorSender, RemoteCursors};
use crate::project_sync::{self, ProjectEdit};
use crate::remote_access::{self, TailnetInfo};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Write};
use std::net::{ Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const TCP_PORT: u16 = 47554;
const DISCOVERY_PORT: u16 = 47553;
const DISCOVER_REQUEST: &[u8] = b"STICK_STUDIO_LAN_DISCOVER_V1";
// v6 carries private reconnect seats, avatar thumbnails and editing rights.
// v8 adds room chat and one-time, host-approved guest requests. Older peers cannot
// decode these packets, so reject them at Hello.
// v10 carries explicit layer ends. Older clients would extend all tracks on playback.
// v11 transports Opus packets, avatar changes and role requests.
// v12 peers understand the new brush variants in previews, edits and snapshots.
pub const PROTOCOL: u16 = 12;
const MAX_PACKET: usize = 8 * 1024 * 1024;
pub(crate) const MAX_MEMBERS: usize = 16;
const MAX_FRAME: usize = 20_000;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum OnlineMode { Drawing, Animation }

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct RoomListing {
    #[serde(default)] pub managed:bool,
    pub title: String,
    pub address: String,
    pub mode: OnlineMode,
    pub members: usize,
    pub limit: usize,
    pub locked: bool,
    pub port: u16,
    pub protocol: u16,
    #[serde(default)]
    pub room_code: String,
    #[serde(default)]
    pub cover:String,
}

// Compare in logical order, accepting Arabic and Persian digits copied from chat.
fn search_key(s:&str)->String {
    s.chars().filter_map(|c| match c {
        '٠'..='٩'=>Some((b'0'+(c as u32 - '٠' as u32) as u8) as char),
        '۰'..='۹'=>Some((b'0'+(c as u32 - '۰' as u32) as u8) as char),
        '\u{0640}'|'\u{064b}'..='\u{065f}'|'\u{200e}'|'\u{200f}'|'\u{061c}'=>None,
        _=>Some(c),
    }).flat_map(char::to_lowercase).collect()
}

impl RoomListing {
    pub fn valid(&self)->bool{
        self.protocol==PROTOCOL && !self.title.trim().is_empty() && self.title.chars().count()<=48
         && !self.title.chars().any(char::is_control) && self.room_code.len()==8
         && self.room_code.bytes().all(|b|b.is_ascii_digit()) && (2..=MAX_MEMBERS).contains(&self.limit)
         && (1..=self.limit).contains(&self.members) && (self.cover.is_empty() || avatar_bytes(&self.cover).is_some())
    }
    // The previous protocol can be shown with an update hint, never joined.
    pub fn displayable(&self)->bool{
        if (8..PROTOCOL).contains(&self.protocol){
            let mut old=self.clone();old.protocol=PROTOCOL;old.valid()
        }else{self.valid()}
    }
    pub fn matches(&self,query:&str)->bool {
        let q=search_key(query.trim().trim_start_matches('#').trim());
        search_key(&self.title).contains(&q) || self.room_code.contains(&q)
    }
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct Participant {
    pub id: u64,
    pub name: String,
    pub level: u32,
    pub color: [u8;3],
    pub can_draw: bool,
    pub can_reorder: bool,
    pub avatar: String,
}

pub const AVATAR_SIZE:usize=32;
pub fn avatar_bytes(data:&str)->Option<Vec<u8>>{
    use base64::Engine;
    if data.len()>5500 {return None;}
    let bytes=base64::engine::general_purpose::STANDARD.decode(data).ok()?;
    (bytes.len()==AVATAR_SIZE*AVATAR_SIZE*4).then_some(bytes)
}

struct Route { admin_messages:bool, compact_holds:bool, assist:bool, target:String, visitor:bool, alias:String, probe:Option<quality::Probe> }
#[derive(Clone,Serialize,Deserialize,Debug,Default)]
pub struct Transfer {
    #[serde(default,skip_serializing_if="Option::is_none")] join_key:Option<managed::JoinKey>,
    #[serde(default)] rules:control::Rules,
    #[serde(default)] host_color:Option<[u8;3]>,
    #[serde(default)] host_level:Option<u32>,
    // Each redirect carries just one single-use seat. The new host alone
    // receives the seat map. Roster packets never contain credentials.
    seats:HashMap<String,Participant>,
    // A separate entry also keeps older successors from treating a visitor
    // token as a permanent, password-bearing member seat.
    #[serde(default,skip_serializing_if="Option::is_none")]
    visitor_seat:Option<(String,Participant)>,
    blocked:control::Blocks,
    token:String,
    alias:String,
    cover:String,
}

impl Transfer {
    fn validate(&self)->bool{
        let mut ids=std::collections::HashSet::new();
        (self.join_key.is_none() || self.rules.managed) && self.host_level.is_none_or(|v| v<=1000) && self.rules.valid() && self.blocked.valid() && (self.cover.is_empty() || avatar_bytes(&self.cover).is_some()) && self.token.len()<=64 && self.alias.chars().count()<=40 && self.seats.len()<MAX_MEMBERS &&
            self.seats.iter().all(|(k,m)|k.len()==32 && (1..1_000_000_000).contains(&m.id)
                && ids.insert(m.id) && valid_member(m))
            && match (&self.visitor_seat, self.rules.visitor) {
                (None,None) => true,
                (Some((k,m)),Some(id)) => self.rules.managed && self.token.is_empty() && id==m.id
                    && (1..1_000_000_000).contains(&id) && k.len()==32 && !self.seats.contains_key(k)
                    && !ids.contains(&id) && valid_member(m),
                _ => false,
            }
    }
}

fn valid_member(m:&Participant)->bool {
    m.name.chars().count()<=40 && !m.name.chars().any(char::is_control)
        && (m.avatar.is_empty() || avatar_bytes(&m.avatar).is_some())

}

const MEMBER_COLORS: [[u8;3];MAX_MEMBERS + 1] = [
    [64,185,250], [247,115,87], [159,125,248], [47,207,147],
    [240,186,54], [229,98,184], [76,200,210], [244,141,68],
    [164,223,75], [128,166,251], [248,102,135], [191,150,247],
    [254,225,120], [47,168,180], [194,157,106], [99,230,206], [178,197,218],
];
fn member_color(id:u64) -> [u8;3] { MEMBER_COLORS[id as usize % MEMBER_COLORS.len()] }
fn new_room_code() -> String {
    // System-seeded SipHash state + fresh time: an 8-digit locator, NOT an auth token.
    let state = std::collections::hash_map::RandomState::new();
    let mut h = state.build_hasher();
    h.write_u128(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos());
    format!("{:08}", 10_000_000 + h.finish() % 90_000_000)
}
#[cfg(test)]
pub fn find_room_by_code<'a>(rooms:&'a [RoomListing], code:&str) -> Option<&'a RoomListing> {
    let key = code.trim();
    if key.len()!=8 || !key.bytes().all(|b| b.is_ascii_digit()) { return None; }
    rooms.iter().find(|r| r.room_code == key)
}

#[derive(Clone, Serialize, Deserialize, Debug)]
enum Packet {
    // Local-only, immutable wire bytes. Large deltas are encoded once per
    // edit, not once per recipient. Never deserialize preframed network data.
    #[serde(skip)]
    Encoded(u32,Arc<[u8]>),
    // A local queue item only. The wire format is still HostHandoff.
    #[serde(skip)]
    PreparedHandoff(u32, Vec<u8>),
    Hello { name: String, level: u32, protocol: u16, mode: OnlineMode, #[serde(default)] quality:bool, #[serde(default)] assist:bool, #[serde(default)] compact_holds:bool, #[serde(default)] admin_messages:bool },
    AdminMessage(AdminMessage),
    Neighbors(Vec<mesh::Node>,Option<Box<mesh::Backup>>),
    Permit(u64,Vec<[u8;32]>),
    Bundle(mesh::Bundle),
    Need(Vec<usize>),
    Sent(Vec<u64>,mesh::Live),
    Link{seq:u32,values:Vec<(u64,u16)>},
    Echo(u32),
    Challenge { nonce: String, code:String },
    Auth { proof: String, route:String, seat:String, alias:String },
    RequestVisit { route:String, alias:String },
    StaffSeat { route:String, alias:String, response:String },
    ActivateStaff { response:String },
    Mode(OnlineMode),
    Removed(u64),
    Audit([u8;32]),
    Repair(Box<AniProject>),
    Control{id:u64,action:control::Action},
    Rules(control::Rules),
    Voice{id:u64,body:String,#[serde(skip,default="Instant::now")]queued:Instant},
    Chat(String),
    RoomLine(crate::room_chat::Line),
    Avatar(String),
    Photo{id:u64,data:String},
    AskModerator,
    Decision(bool),
    ControlError(String),
    Receipt,
    Welcome { project: Box<AniProject>, id:u64, can_draw:bool, title:String, room_code:String },
    Rejected { reason: String },
    Strokes { layer: usize, frame: usize, strokes: Vec<Stroke> },
    Edits { edits: Vec<ProjectEdit> },
    Layers{user:u64,delta:Delta},
    Order(Vec<u64>),
    Refresh,
    Snapshot { project: Box<AniProject> },
    Members { count: usize },
    Roster { participants: Vec<Participant> },
    Sketch(Option<Preview>),
    ArtistSketch { id:u64, preview:Option<Preview> },
    Pointer { position: Option<CursorPosition> },
    ParticipantPointer { id: u64, position: Option<CursorPosition> },
    Kicked { reason: String },
    // Rare handoffs must not inflate every queued pointer, ink and audio packet.
    HostHandoff { address: String, promote: bool, title: String, room_code: String,
        limit: usize, transfer:Box<Transfer>, project: Option<Box<AniProject>> },
    Goodbye,
}

#[derive(Debug)]
pub enum OnlineEvent {
    AdminMessage(AdminMessage),
    Mode(OnlineMode),
    Removed(u64),
    Rules(control::Rules),
    Repair(AniProject),
    Connected(AniProject,String,String),
    Disconnected(String),
    Strokes { layer: usize, frame: usize, strokes: Vec<Stroke> },
    Edits(Vec<ProjectEdit>),
    Layers{user:u64,delta:Delta},
    Order(Vec<u64>),
    Snapshot(AniProject),
    Members(usize),
    Roster(Vec<Participant>),
    Sketch {id:u64,preview:Option<Preview>},
    Cursor { id: u64, position: Option<CursorPosition>, received: Instant },
    HostHandoff { address: String, promote: bool, title: String, room_code: String,
        limit: usize, transfer:Box<Transfer>, project: Option<AniProject> },
    Chat(crate::room_chat::Line),
    Visit(crate::room_chat::Visit),
    Notice(String),
    ModeratorRequest(u64),
    TakeOver(u64),
    Decision(bool),
    ControlError(String),
    Photo{id:u64,data:String},
}

fn proof(password: &str, nonce: &str) -> String {
    format!("{:x}", Sha256::digest(format!("{}:{}", nonce, password).as_bytes()))
}
#[cfg(test)]
fn nonce() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("{:x}-{:x}", t, NEXT.fetch_add(1, Ordering::Relaxed))
}

// Protocol 9 keeps interactive cursor packets tiny and caps both sides of
// compression. The high bit is never accepted during pre-admission handshakes.
const COMPRESSED:u32=1<<31;
const MAX_EXPANDED:usize=64*1024*1024;
fn packet_body(msg:&Packet)->io::Result<(u32,Vec<u8>)>{
    let mut bytes=serde_json::to_vec(msg).map_err(io::Error::other)?;
    if bytes.len()>MAX_EXPANDED{return Err(io::Error::other("Room snapshot exceeds 64 MiB"));}
    let mut flag=0;
    if bytes.len()>=16*1024 || (bytes.len()>=2048 && matches!(msg,Packet::Layers{..})){
        let small=zstd::bulk::compress(&bytes,1)?;
        if small.len()<bytes.len(){flag=COMPRESSED;bytes=small;}
    }
    if bytes.len()>MAX_PACKET{return Err(io::Error::other("Compressed room message exceeds 8 MiB"));}
    Ok((flag|bytes.len() as u32,bytes))
}
fn packet_write(stream: &mut TcpStream, msg: &Packet) -> io::Result<()> {
    if let Packet::Encoded(header,bytes)=msg{
        stream.write_all(&header.to_be_bytes())?;
        return stream.write_all(bytes);
    }
    if let Packet::PreparedHandoff(header,bytes)=msg{
        stream.write_all(&header.to_be_bytes())?;
        return stream.write_all(bytes);
    }
    let (header,bytes)=packet_body(msg)?;
    // Cursor, voice and control updates fit in a single short TCP write.
    // Keep large frames separate to avoid copying the compressed snapshot.
    if bytes.len()<=4092 {
        let mut frame=[0u8;4096];
        frame[..4].copy_from_slice(&header.to_be_bytes());
        frame[4..4+bytes.len()].copy_from_slice(&bytes);
        stream.write_all(&frame[..4+bytes.len()])
    } else {
        stream.write_all(&header.to_be_bytes())?;
        stream.write_all(&bytes)
    }
}

// Read precisely a framed message. Timeouts never discard partial headers/bodies.
fn read_exact_running(stream: &mut TcpStream, buf: &mut [u8], running: &AtomicBool, deadline:Option<Instant>) -> io::Result<()> {
    let mut pos = 0;
    while pos < buf.len() {
        if deadline.is_some_and(|end|Instant::now()>=end) {
            return Err(io::Error::new(io::ErrorKind::TimedOut,"Room handshake timed out"));
        }
        if !running.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "Session closed"));
        }
        match stream.read(&mut buf[pos..]) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "Peer disconnected")),
            Ok(n) => pos += n,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
fn packet_read(stream: &mut TcpStream, running: &AtomicBool) -> io::Result<Packet> {
    read_packet(stream,running,MAX_PACKET,None)
}
fn read_packet(stream:&mut TcpStream,running:&AtomicBool,limit:usize,deadline:Option<Instant>)->io::Result<Packet>{
    let mut header = [0u8; 4];
    read_exact_running(stream, &mut header, running,deadline)?;
    let word=u32::from_be_bytes(header);
    let compressed=word&COMPRESSED!=0;
    if compressed && limit!=MAX_PACKET{return Err(io::Error::other("Invalid handshake encoding"));}
    let len=(word&!COMPRESSED) as usize;
    if len == 0 || len > limit { return Err(io::Error::new(io::ErrorKind::InvalidData, "Invalid packet length")); }
    let mut body = vec![0u8; len];
    read_exact_running(stream, &mut body, running,deadline)?;
    if compressed{
        let mut decoder=zstd::stream::read::Decoder::new(&body[..])?;
        decoder.window_log_max(26)?;
        let mut output=Vec::new();
        decoder.take(MAX_EXPANDED as u64+1).read_to_end(&mut output)?;
        if output.len()>MAX_EXPANDED{return Err(io::Error::other("Oversized room message"));}
        body=output;
    }
    serde_json::from_slice(&body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}
fn valid_strokes(layer: usize, frame: usize, strokes: &[Stroke], project: &AniProject) -> bool {
    layer < project.layers.len() && (1..=MAX_FRAME).contains(&frame)
        && !strokes.is_empty() && strokes.len() <= 32
        && strokes.iter().all(|s| s.points.len() <= 15_000 && s.points.iter().all(|p|
            p.x.is_finite() && p.y.is_finite() && p.pressure.is_finite()))
}
pub fn apply_strokes(project: &mut AniProject, layer: usize, frame: usize, strokes: Vec<Stroke>) -> bool {
    if !valid_strokes(layer, frame, &strokes, project) { return false; }
    project.total_frames = project.total_frames.max(frame);
    let target=&mut project.layers[layer];
    if !target.keyframes.contains_key(&frame) {
        let previous=target.exposure_at(frame).map(|(_,fd)|fd.clone()).unwrap_or_default();
        target.start_cell(frame);
        target.keyframes.insert(frame,previous);
    }
    if let Some(data) = target.keyframes.get_mut(&frame) { data.strokes.extend(strokes); }
    true
}
// Never publish absolute host filesystem paths to other room participants.
// Media transfer is intentionally outside the first collaboration preview.
pub(crate) fn public_project(mut project: AniProject) -> AniProject {
    for track in &mut project.audio_tracks { track.file_path.clear(); }
    for layer in &mut project.layers {
        owned_layers::clear_media_paths(layer);
    }
    project
}

fn checked_snapshot(project:AniProject)->Result<AniProject,String> {
    crate::persistence::validate_project_bounds(&project)?;
    if project.layers.len()>256 || project.total_frames>MAX_FRAME ||
        project.layers.iter().any(|layer|!(1..=MAX_FRAME).contains(&layer.exposure_end) ||
            layer.keyframes.keys().any(|k| !(1..=MAX_FRAME).contains(k))) {
        return Err("Invalid online project".into());
    }
    Ok(public_project(project))
}

fn local_address() -> String {
    UdpSocket::bind("0.0.0.0:0").ok()
        .and_then(|s| { s.connect("8.8.8.8:80").ok()?; s.local_addr().ok() })
        .map(|addr| format!("{}:{}", addr.ip(), TCP_PORT))
        .unwrap_or_else(|| format!("127.0.0.1:{}", TCP_PORT))
}

type Members = HashMap<u64, (mpsc::Sender<Packet>, Participant, Route)>;
struct HostShared {
    join_key: Option<managed::JoinKey>,
    reserve_until: Option<Instant>,
    epoch:AtomicU64,designated:Mutex<Option<u64>>,
    running: Arc<AtomicBool>,
    peers: Mutex<Members>,
    local: Participant,
    local_level: std::sync::atomic::AtomicU32,
    local_color: Mutex<[u8; 3]>,
    local_avatar:Mutex<String>,
    cover:Mutex<String>,
    directory:crate::room_directory::Publisher,
    protected:bool,
    audits:Mutex<audit::Batch>,
    seats:Mutex<HashMap<String,Participant>>,
    asking:AtomicBool,
    transferring:AtomicBool,
    receipts:Mutex<Option<mpsc::Sender<u64>>>,
    room_code: String,
    project: Mutex<AniProject>,
    /// Serialize application + broadcast so parallel peer threads cannot reorder edits.
    edit_order: Mutex<()>,
    password: String,
    title: String,
    mode:Mutex<OnlineMode>,
    speaker:voice::Speaker,
    blocked:Mutex<control::Blocks>,
    deleted:Mutex<std::collections::HashSet<u64>>,
    rules:Mutex<control::Rules>,
    limit: usize,
    events: mpsc::Sender<OnlineEvent>,
    cursor_wake: CursorWake,
    peer_ids: AtomicU64,
    connections: std::sync::atomic::AtomicUsize,
}

impl HostShared {
    // A guest that never reconnected must not keep a room slot or the
    // single managed role indefinitely, nor pass a stale role to a new host.
    fn drop_missing_roles(&self, rules:&mut control::Rules) {
        for m in self.seats.lock().unwrap().values(){rules.forget(m.id);}
    }

    fn release_expired_seats(&self,now:Instant) {
        if !self.reserve_until.is_some_and(|until|now>=until) {return;}
        let Ok(_gate)=self.edit_order.try_lock() else{return;};
        if self.transferring.load(Ordering::Acquire) {return;}
        {
            let mut seats=self.seats.lock().unwrap();
            if seats.is_empty() {return;}
            let mut rules=self.rules.lock().unwrap();
            for (_,member) in seats.drain(){rules.forget(member.id);}
        }
        self.publish_rules();
        self.announce_members();
    }

    // Resolve authors on the host and order every chat delivery under one lock.
    fn chat(&self,id:u64,text:String){
        if !crate::room_chat::valid(&text){return;}
        let Ok(peers)=self.peers.lock() else{return;};
        if !self.rules.lock().is_ok_and(|r| !r.read_only_chat.contains(&id)){return;}
        let (name,color)=if id==self.local.id{
            (self.local.name.clone(),self.local_color.lock().map(|c|*c).unwrap_or(self.local.color))
        }else if let Some((_,p,_))=peers.get(&id){
            (p.name.clone(),p.color)
        }else{return;};
        let line=crate::room_chat::Line{id,name,color,text};
        for (tx,_,_) in peers.values(){let _=tx.send(Packet::RoomLine(line.clone()));}
        let _=self.events.send(OnlineEvent::Chat(line));
        if let Some(wake)=self.cursor_wake.get(){wake();}
    }
    fn approve_visit(&self,name:&str)->bool{
        if self.asking.swap(true,Ordering::AcqRel){return false;}
        let (tx,rx)=mpsc::sync_channel(1);
        let expires=Instant::now()+Duration::from_secs(30);
        let visit=crate::room_chat::Visit{name:name.into(),reply:tx,expires};
        let _=self.events.send(OnlineEvent::Visit(visit));
        if let Some(wake)=self.cursor_wake.get(){wake();}
        let accepted=loop{
            if !self.running.load(Ordering::Acquire) || self.transferring.load(Ordering::Acquire) || Instant::now()>=expires {break false;}
            match rx.recv_timeout(Duration::from_millis(150)){
                Ok(value)=>break value && Instant::now()<expires,
                Err(mpsc::RecvTimeoutError::Disconnected)=>break false,
                Err(mpsc::RecvTimeoutError::Timeout)=>{}
            }
        };
        self.asking.store(false,Ordering::Release);
        accepted
    }
    fn writable(&self,id:u64)->bool{
        !self.transferring.load(Ordering::Acquire) && self.peers.lock().is_ok_and(|p|p.get(&id).is_some_and(|(_,m,_)|m.can_draw))
    }
    fn listing(&self,address:String,port:u16)->RoomListing {
        // Never hold the mode lock while waiting for a simultaneous admission.
        let mode=*self.mode.lock().unwrap();
        let managed=self.rules.lock().is_ok_and(|r|r.managed);
        RoomListing {
            managed,
            title:self.title.clone(), address, mode, members:self.member_count(),
            limit:self.limit, locked:self.join_key.is_some() || !self.password.is_empty(), port, protocol:PROTOCOL,
            room_code:self.room_code.clone(),cover:self.cover.lock().unwrap().clone(),
        }
    }
    fn refresh(&self,id:u64){
        let Some(p)=self.project.lock().ok().map(|p|public_project(p.clone())) else{return};
        if let Some((tx,_,_))=self.peers.lock().unwrap().get(&id){
            let _=tx.send(Packet::Snapshot{project:Box::new(p)});
        }
    }
    fn commit_layers(&self,user:u64,delta:Delta,reorder:bool)->Result<(),String>{
        if let Some((_,after))=&delta.layout {
            let deleted=self.deleted.lock().unwrap();
            if after.iter().any(|key|deleted.contains(key)){return Err("Layer removed by host".into());}
        }
        // Membership and commits share edit_order. A legacy receiver must get
        // a complete old-format edit even when the sender is already updated.
        let delta = if delta.compact_hold() && self.peers.lock().map_err(|_| "Room unavailable")?
            .iter().any(|(&id, (_, _, route))| id != user && !route.compact_holds) {
            let current = self.project.lock().map_err(|_| "Room unavailable")?.clone();
            let mut after = current.clone();
            delta.apply(&mut after, user, reorder)?;
            Delta::between_legacy(&current, &after, user, reorder)?.ok_or("Missing exposure edit")?
        } else { delta };
        let layout=delta.layout.is_some();
        let message=Packet::Layers{user,delta};
        let (word,bytes)=packet_body(&message).map_err(|_|"Room edit exceeds packet limit")?;
        let Packet::Layers{delta,..}=message else{unreachable!()};
        let keys={
            let mut p=self.project.lock().map_err(|_|"Room unavailable")?;
            delta.apply(&mut p,user,reorder)?;
            layout.then(||owned_layers::order(&p))
        };
        if user!=0{
            let _=self.events.send(OnlineEvent::Layers{user,delta});
        }
        self.broadcast(&Packet::Encoded(word,Arc::from(bytes)),Some(user));
        if let Some(keys)=keys{
            // Acknowledge the canonical order even to the optimistic sender.
            let _=self.events.send(OnlineEvent::Order(keys.clone()));
            self.broadcast(&Packet::Order(keys),None);
        }
        if let Some(wake)=self.cursor_wake.get(){wake();}
        Ok(())
    }
    fn member_count(&self) -> usize { self.peers.lock().map(|p| 1+p.values().filter(|(_,_,route)|!route.visitor).count()).unwrap_or(1) }
    fn broadcast(&self, msg: &Packet, exclude: Option<u64>) {
        if let Ok(peers) = self.peers.lock() {
            for (id, (tx, _, _)) in peers.iter() {
                if Some(*id) != exclude { let _ = tx.send(msg.clone()); }
            }
        }
    }
    // Serialize deltas with membership changes. A photo must never create a
    // member, change a permission, trigger a snapshot, or send a file path.
    fn change_photo(&self,id:u64,data:String){
        if !data.is_empty() && avatar_bytes(&data).is_none(){return;}
        let Ok(mut peers)=self.peers.lock() else{return};
        if id==0{
            let Ok(mut local)=self.local_avatar.lock() else{return};
            if *local==data{return;}
            *local=data.clone();
        }else{
            let Some((_,member,_))=peers.get_mut(&id) else{return};
            if member.avatar==data{return;}
            member.avatar=data.clone();
        }
        for (tx,_,_) in peers.values(){let _=tx.send(Packet::Photo{id,data:data.clone()});}
        let _=self.events.send(OnlineEvent::Photo{id,data});
    }
    fn announce_members(&self) {
        // Publish under the membership lock so concurrent joins/leaves cannot
        // deliver an older roster after the new one and resurrect a departed cursor.
        let Ok(peers) = self.peers.lock() else { return; };
        // When an endpoint is shutting down, all peers are being removed by
        // their own workers. Publishing a partial roster here revokes the last
        // agreed backup on a subset of peers, preventing unanimous recovery.
        if !self.running.load(Ordering::Acquire) || self.transferring.load(Ordering::Acquire) {return;}
        let mut local = self.local.clone();
        local.level = self.local_level.load(Ordering::Relaxed);
        if let Ok(color) = self.local_color.lock() { local.color = *color; }
        if let Ok(avatar)=self.local_avatar.lock(){local.avatar=avatar.clone();}
        let mut roster = vec![local];
        roster.extend(peers.values().map(|(_, member, _)| member.clone()));
        roster.sort_by_key(|member| member.id);
        let count = roster.len();
        for (tx, _, _) in peers.values() {
            let _ = tx.send(Packet::Members { count });
            let _ = tx.send(Packet::Roster { participants: roster.clone() });
        }
        self.announce_network(&peers);
        let _ = self.events.send(OnlineEvent::Members(count));
        let _ = self.events.send(OnlineEvent::Roster(roster));
    }
}

// Sample only the latest replaceable positions in each run, before encoding.
// A clear, permission change, reliable edit, audio packet or handoff is a barrier.
// Never wait to build a batch. A live connection with no backlog sends at once.
fn live_key(packet:&Packet)->Option<(u64,bool)> {
    match packet {
        Packet::Pointer{position:Some(_)} =>Some((0,false)),
        Packet::ParticipantPointer{id,position:Some(_)} =>Some((*id,false)),
        Packet::Sketch(Some(_))=>Some((0,true)),
        Packet::ArtistSketch{id,preview:Some(_)}=>Some((*id,true)),
        _=>None,
    }
}
fn compact_live_packets(batch:&mut Vec<Packet>){
    if batch.len()<2 {return;}
    let mut seen=std::collections::HashSet::new();
    batch.reverse();
    batch.retain(|pkt| match live_key(pkt) {
        Some(key)=>seen.insert(key),
        None=>{seen.clear();true}
    });
    batch.reverse();
}
fn writer_loop(mut stream: TcpStream, rx: mpsc::Receiver<Packet>, running: Arc<AtomicBool>) {
    let mut batch=Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(packet) => {
                let replaceable=live_key(&packet).is_some();
                batch.push(packet);
                if replaceable {
                    batch.extend(rx.try_iter().take(63));
                    compact_live_packets(&mut batch);
                }
                for packet in batch.drain(..) {
                    if matches!(&packet,Packet::Voice{queued,..} if queued.elapsed()>Duration::from_millis(180)){continue;}
                    let finish = matches!(packet,
                        Packet::Goodbye | Packet::Kicked { .. } | Packet::HostHandoff { .. } | Packet::PreparedHandoff(..));
                    if packet_write(&mut stream, &packet).is_err() || finish { return; }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !running.load(Ordering::Relaxed) { break; }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

// Bound all open readers, including joins still waiting for authentication.
fn accept_guest(host:Arc<HostShared>,stream:TcpStream,remote:Option<String>){
    struct Slot(Arc<HostShared>);
    impl Drop for Slot {
        fn drop(&mut self){self.0.connections.fetch_sub(1,Ordering::AcqRel);}
    }
    let count=host.connections.fetch_add(1,Ordering::AcqRel);
    let slot=Slot(host.clone());
    if count>=MAX_MEMBERS*2 {return;}
    let _=thread::Builder::new().name("Stick guest".into()).spawn(move||{
        let _slot=slot;
        let _=host_peer(stream,host,remote);
    });
}

// Every admitted connection owns its seat through snapshot delivery and
// socket setup. Early I/O errors must release it just like a normal goodbye.
struct PeerSeat<'a>(&'a HostShared, u64);
impl Drop for PeerSeat<'_> {
    fn drop(&mut self) {
        let Self(host,id)=*self;
        let Ok(_gate)=host.edit_order.lock() else {return};
        {
            let Ok(mut peers)=host.peers.lock() else {return};
            if peers.remove(&id).is_none() {return;} // already kicked
            if let Ok(mut rules)=host.rules.lock(){rules.forget(id);}
        }
        if !host.running.load(Ordering::Acquire) || host.transferring.load(Ordering::Acquire) {return;}
        host.publish_rules();
        host.announce_members();
    }
}

fn host_peer(mut stream: TcpStream, host: Arc<HostShared>, remote:Option<String>) -> io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_millis(300)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    // Public rooms can receive incomplete joins. Only small identity and
    // authentication messages are permitted before the guest is accepted.
    let deadline=Some(Instant::now()+Duration::from_secs(15));
    let (name, level, protocol, mode, quality, assist, compact_holds, admin_messages) = match read_packet(&mut stream, &host.running,4096,deadline)? {
        Packet::Hello { name, level, protocol, mode, quality, assist, compact_holds, admin_messages } => (name, level, protocol, mode, quality, assist, compact_holds, admin_messages),
        _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "Handshake required")),
    };
    if protocol != PROTOCOL || name.trim().is_empty() || name.chars().count() > 40 || !crate::room_chat::valid(&name) {
        packet_write(&mut stream, &Packet::Rejected { reason: "Invalid name or client protocol".into() })?;
        return Ok(());
    }
    // Each connection gets a fresh nonce; the raw password is never transmitted.
    let challenge = host.challenge()?;
    packet_write(&mut stream, &Packet::Challenge { nonce: challenge.clone(),code:host.room_code.clone() })?;
    let encrypted=remote.is_some();
    let (supplied,route,seat,visitor,alias,staff) = match read_packet(&mut stream, &host.running,4096,deadline)? {
        Packet::Auth { proof,route,seat,alias } => (proof,route,seat,false,alias,false),
        Packet::RequestVisit {route,alias} => (String::new(),route,String::new(),true,alias,false),
        Packet::StaffSeat{route,alias,response} => (response,route,String::new(),false,alias,true),
        _ => return Ok(()),
    };
    if alias.len()!=64 || !alias.bytes().all(|b|b.is_ascii_hexdigit()){return Ok(());}
    host.release_expired_seats(Instant::now());
    if let Some(reason)=host.blocked.lock().unwrap().notice(&alias){
        packet_write(&mut stream,&Packet::Rejected{reason})?;
        return Ok(());
    }
    let mut assist=assist && encrypted && !visitor;
    let mut visitor=visitor;
    let target=if let Some(identity)=remote {
        if !crate::internet::valid(&route,Some(&identity)){return Ok(());}
        route
    }else{std::net::SocketAddr::new(stream.peer_addr()?.ip(),TCP_PORT).to_string()};
    if visitor {
        // Only an explicit answer from this room's host may admit this socket.
        // Do not hold any edit/peer locks while waiting for the host.
        if host.peers.lock().map_or(true,|p|p.values().any(|(_,_,route)|route.visitor)) || !host.approve_visit(&name){
            packet_write(&mut stream,&Packet::Rejected{reason:"Visit not approved".into()})?;
            return Ok(());
        }
    } else if staff {
        let granted=encrypted && host.rules.lock().is_ok_and(|r|r.managed && r.active_admin.is_none() && r.delegate.is_none())
            && managed::verify_staff(&challenge,&target,&supplied);
        if !granted {
            packet_write(&mut stream,&Packet::Rejected{reason:"No authorized admin seat".into()})?;
            return Ok(());
        }
    } else if encrypted && !seat.is_empty() && host.rules.lock().is_ok_and(|r|r.managed) {
        // An encrypted redirect carries its own random, single-use seat.
        // It is consumed and checked below under the membership lock.
    } else if !host.join_key.as_ref().map_or_else(|| supplied==proof(&host.password,&challenge),
        |key|key.accepts(&challenge,&supplied)) {
        packet_write(&mut stream, &Packet::Rejected { reason: "Incorrect room password".into() })?;
        return Ok(());
    }
    // Serialize admission and snapshot under the peer lock to enforce capacity.
    let id;
    let (out_tx, out_rx) = mpsc::channel();
    {
        // Admission must share the edit ordering gate: Welcome cannot
        // contain an edit which is then redundantly replayed to the new peer.
        let _order = host.edit_order.lock().map_err(|_| io::Error::other("Edit gate poisoned"))?;
        let mut peers = host.peers.lock().map_err(|_| io::Error::other("Peer registry poisoned"))?;
        if host.transferring.load(Ordering::Acquire) || !host.running.load(Ordering::Acquire){return Ok(());}
        if let Some(reason)=host.blocked.lock().unwrap().notice(&alias){
            packet_write(&mut stream,&Packet::Rejected{reason})?;
            return Ok(());
        }
        // Only a checked, single-use transfer credential can restore a
        // visitor. Its original seat type and drawing policy travel with it.
        let (previous,reserved,visitor_pending)={
            let mut seats=host.seats.lock().map_err(|_|io::Error::other("Seats unavailable"))?;
            let previous=seats.remove(&seat);
            if !seat.is_empty() && previous.is_none() {
                drop(seats);
                packet_write(&mut stream,&Packet::Rejected{reason:"Reconnect seat expired".into()})?;
                return Ok(());
            }
            let viewer=host.rules.lock().unwrap().visitor;
            if previous.as_ref().is_some_and(|m|Some(m.id)==viewer) {
                visitor=true;
                assist=false;
            }
            let pending=seats.values().any(|p|Some(p.id)==viewer);
            (previous,seats.len()-usize::from(pending),pending)
        };
        let occupied=peers.values().filter(|(_,_,r)|!r.visitor).count()+1+reserved;
        if (visitor && (visitor_pending || peers.values().any(|(_,_,r)|r.visitor))) || (!visitor && occupied>=host.limit) {
            packet_write(&mut stream, &Packet::Rejected { reason: "Room is full".into() })?;
            return Ok(());
        }
        // Snapshot and registration are ordered with subsequent host operations.
        let project = host.project.lock().map_err(|_| io::Error::other("Room project lock poisoned"))?.clone();
        id=previous.as_ref().map_or_else(||host.peer_ids.fetch_add(1,Ordering::Relaxed),|m|m.id);
        let can_draw=previous.as_ref().map_or(!visitor, |m|m.can_draw);
        if visitor {host.rules.lock().unwrap().visitor=Some(id);}
        // The socket writer serializes the greeting first. Slow joins no longer
        // hold up the entire room while writing a large project to the network.
        let _=out_tx.send(Packet::Welcome{project:Box::new(public_project(project)),id,can_draw,title:host.title.clone(),room_code:host.room_code.clone()});
        let current=*host.mode.lock().unwrap();
        if mode!=current{let _=out_tx.send(Packet::Mode(current));}
        if staff {
            let mut rules=host.rules.lock().unwrap();
            if !rules.admit_admin(id) {
                drop(rules);
                packet_write(&mut stream,&Packet::Rejected{reason:"No authorized admin seat".into()})?;
                return Ok(());
            }
        }
        let _=out_tx.send(Packet::Rules(host.rules.lock().unwrap().clone()));
        let local_color = host.local_color.lock().map(|color| *color).unwrap_or(host.local.color);
        let color = (0..MEMBER_COLORS.len()).map(|offset| member_color(id.wrapping_add(offset as u64)))
            .find(|color| *color != local_color && peers.values().all(|(_, member, _)| member.color != *color))
            .unwrap_or_else(|| member_color(id));
        let member=previous.unwrap_or(Participant{id,name,level:level.min(1000),color,can_draw,can_reorder:true,avatar:String::new()});
        peers.insert(id,(out_tx,member,Route{compact_holds,admin_messages,assist,target,visitor,alias,probe:None}));
    }
    let _seat=PeerSeat(&host,id);
    host.announce_members();
    if staff || visitor {host.publish_rules();}
    let hello=out_rx.recv().map_err(|_|io::Error::other("No initial snapshot"))?;
    if assist {
        mesh::send_welcome(&host,&mut stream,&hello)?;
    } else {
        packet_write(&mut stream,&hello)?;
    }
    // A route is visible to the room during a slow initial download. Install the
    // probe only once the greeting has left this socket, so periodic ticks cannot
    // count snapshot work or queue a second probe before the first echo.
    if quality {
        if let Ok(mut peers)=host.peers.lock(){
            if let Some((tx,_,r))=peers.get_mut(&id){
                let p=r.probe.insert(quality::Probe::default());
                let _=tx.send(Packet::Link{seq:p.begin(Instant::now()),values:vec![]});
            }
        }
    }
    let writer = stream.try_clone()?;
    let running = host.running.clone();
    thread::spawn(move || writer_loop(writer, out_rx, running));
    let mut photo_budget=voice::Budget::default();
    let mut last_request:Option<Instant>=None;
    let mut last_chat:Option<Instant>=None;
    let mut last_refresh:Option<Instant>=None;
    let mut last_sketch:Option<Instant>=None;
    let mut last_audit:Option<Instant>=None;
    let mut voice_budget=voice::Budget::default();
    let mut controls=voice::Budget::default();
    loop {
        if !host.peers.lock().map(|peers| peers.contains_key(&id)).unwrap_or(false) { break; }
        let mut skip=Vec::new();
        let message=match packet_read(&mut stream,&host.running){
            Ok(Packet::Sent(ids,payload)) if assist&&ids.len()<=MAX_MEMBERS=>{
               skip=ids;
               Ok(match payload{mesh::Live::Voice(body)=>Packet::Voice{id,body,queued:Instant::now()},mesh::Live::Ink(preview)=>Packet::Sketch(preview)})
            }
            message=>message
        };
        match message {
            Ok(Packet::Receipt) if host.transferring.load(Ordering::Acquire)=>{
                if let Ok(tx)=host.receipts.lock(){if let Some(tx)=tx.as_ref(){let _=tx.send(id);}}
                break;
            }
            Ok(Packet::AskModerator)=>{
                if last_request.is_none_or(|t|t.elapsed()>=Duration::from_secs(15)){
                    last_request=Some(Instant::now());
                    let _=host.events.send(OnlineEvent::ModeratorRequest(id));
                }
            }
            Ok(Packet::ActivateStaff{response}) if encrypted && controls.take(Instant::now(), 8.)=>{
                if let Err(e)=host.activate_staff(id,&challenge,&response){
                    host.send_control_error(id,&e);
                }
            }
            Ok(Packet::Control{id:target,action})=>{
                if controls.take(Instant::now(),8.){
                    if let Err(e)=host.moderate(id,target,action){
                        host.send_control_error(id,&e);
                    }
                }
            }
            Ok(Packet::Voice{body,..})=>{
                if voice_budget.allow(Instant::now()){
                    host.relay_voice(id,body,&skip);
                }
            }
            Ok(Packet::Echo(seq))=>{
                if let Ok(mut peers)=host.peers.lock(){
                    if let Some(probe)=peers.get_mut(&id).and_then(|(_,_,r)|r.probe.as_mut()){
                        probe.record(seq,Instant::now());
                    }
                    host.reconsider_backup(&peers);
                }
            }
            Ok(Packet::Audit(stamp))=>{
                if last_audit.is_none_or(|t|t.elapsed()>=Duration::from_secs(40)){
                    last_audit=Some(Instant::now());
                    host.check_guest(id,stamp);
                }
            }
            Ok(Packet::Chat(text))=>{
                if last_chat.is_none_or(|t|t.elapsed()>=Duration::from_millis(250)){
                    last_chat=Some(Instant::now());
                    host.chat(id,text);
                }
            }
            Ok(Packet::Avatar(data))=>{
                if photo_budget.take(Instant::now(),2.){host.change_photo(id,data);}
            }
            Ok(Packet::Sketch(preview)) if preview.as_ref().is_none_or(Preview::valid) && host.writable(id)=>{
                if preview.is_some() && last_sketch.is_some_and(|t|t.elapsed()<Duration::from_millis(20)){continue;}
                last_sketch=preview.as_ref().map(|_|Instant::now());
                if let Ok(peers)=host.peers.lock(){
                    for (&other,(tx,_,r)) in peers.iter(){
                        if other!=id && (!r.assist||!skip.contains(&other)||preview.is_none()){
                           let _=tx.send(Packet::ArtistSketch{id,preview:preview.clone()});
                        }
                    }
                }
                let _=host.events.send(OnlineEvent::Sketch{id,preview});
                if let Some(wake)=host.cursor_wake.get(){wake();}
            }
            Ok(Packet::Pointer { position }) if position.is_none_or(CursorPosition::valid) => {
                // The authenticated socket determines identity. Never echo a pointer to its owner.
                let _ = host.events.send(OnlineEvent::Cursor { id, position, received: Instant::now() });
                if let Some(wake) = host.cursor_wake.get() { wake(); }
                host.broadcast(&Packet::ParticipantPointer { id, position }, Some(id));
            }
            Ok(Packet::Refresh)=>{
                if last_refresh.is_none_or(|t|t.elapsed()>=Duration::from_secs(1)){
                    let _gate=host.edit_order.lock().unwrap();
                    host.refresh(id);
                    last_refresh=Some(Instant::now());
                }
            }
            Ok(Packet::Layers{delta,..}) if host.protected=>{
                let _gate=host.edit_order.lock().unwrap();
                if !host.writable(id){continue;}
                let reorder=host.peers.lock().unwrap().get(&id).is_some_and(|(_,m,_)|m.can_reorder);
                if host.commit_layers(id,delta,reorder).is_err(){
                    host.refresh(id);
                }
            }
            Ok(Packet::Strokes{..}|Packet::Edits{..}) if host.protected=>host.refresh(id),
            Ok(Packet::Strokes { layer, frame, strokes }) => {
                // Strokes and structural edits must use the same host gate;
                // otherwise a stroke and a layer delete may be broadcast in
                // the opposite order from their canonical application.
                let _order = host.edit_order.lock().map_err(|_| io::Error::other("Edit gate poisoned"))?;
                // A kicked guest must never sneak in one final queued edit.
                if !host.peers.lock().map(|p| p.contains_key(&id)).unwrap_or(false) { break; }
                if !host.writable(id){continue;}
                let accepted = host.project.lock().map(|mut p|
                    apply_strokes(&mut p, layer, frame, strokes.clone())).unwrap_or(false);
                if accepted {
                    let _ = host.events.send(OnlineEvent::Strokes { layer, frame, strokes: strokes.clone() });
                    host.broadcast(&Packet::Strokes { layer, frame, strokes }, Some(id));
                }
            }
            Ok(Packet::Edits { edits }) => {
                if !host.peers.lock().map(|p| p.contains_key(&id)).unwrap_or(false) { break; }
                // Acquiring the gate until after relay is essential: otherwise
                // peer B could broadcast edit #2 ahead of peer A's edit #1.
                let _order = host.edit_order.lock().map_err(|_| io::Error::other("Edit gate poisoned"))?;
                if !host.writable(id){continue;}
                let accepted = host.project.lock().map(|mut p|
                    project_sync::apply_edits(&mut p, &edits).is_ok()).unwrap_or(false);
                if accepted {
                    let _ = host.events.send(OnlineEvent::Edits(edits.clone()));
                    if let Some(wake)=host.cursor_wake.get(){wake();}
                    host.broadcast(&Packet::Edits { edits }, Some(id));
                } else {
                    // Invalid/stale edits cannot silently diverge: restore this peer
                    // to the host's authoritative document.
                    let state = host.project.lock().ok().map(|p| public_project(p.clone()));
                    if let Some(state) = state {
                        if let Ok(peers) = host.peers.lock() {
                            if let Some((tx, _, _)) = peers.get(&id) {
                                let _ = tx.send(Packet::Snapshot { project: Box::new(state) });
                            }
                        }
                    }
                }
            }
            Ok(Packet::Goodbye) => break,
            Err(_) => break,
            _ => {}
        }
    }
    Ok(())
}

type CursorWake = Arc<OnceLock<Box<dyn Fn() + Send + Sync>>>;

pub struct OnlineSession {
    mesh:Arc<mesh::Mesh>,
    pub(crate) rules:control::Rules,
    admission:Arc<OnceLock<(String,String)>>,
    devices:Arc<voice::Devices>,
    last_probe:Instant,
    last_ping:Option<Instant>,
    report:Arc<Mutex<quality::Report>>,
    pub standby:crate::internet::Standby,
    drawing:Arc<AtomicBool>,
    reorder:Arc<AtomicBool>,
    identity:Arc<AtomicU64>,
    pub internet: bool,
    pub internet_invite: crate::internet::Invite,
    pub title: String,
    pub mode: OnlineMode,
    pub address: String,
    pub is_host: bool,
    pub room_code: String,
    /// Kept only in memory for a planned handoff/reconnection.
    pub password: String,
    event_rx: mpsc::Receiver<OnlineEvent>,
    outgoing: Option<mpsc::Sender<Packet>>,
    host: Option<Arc<HostShared>>,
    /// Local optimistic baseline; new edits are relative to this document.
    baseline: Mutex<Option<AniProject>>,
    pub sketches: HashMap<u64,(Preview,Instant)>,
    sketch_sender:crate::live_ink::Sender,
    cursor_sender: CursorSender,
    cursor_wake: CursorWake,
    pub cursors: RemoteCursors,
    running: Arc<AtomicBool>,
}

impl OnlineSession {
    pub fn host_room(title: String, password: String, limit: usize, mode: OnlineMode, project: AniProject, nickname: String, level: u32) -> Result<Self, String> {
        Self::host_room_with_code(title, password, limit, mode, project, nickname, level, None)
    }

    pub fn host_room_with_code(title: String, password: String, limit: usize,
        mode: OnlineMode, project: AniProject, nickname: String, level: u32,
        retained_code: Option<String>) -> Result<Self, String> {
        Self::start_room(title,password,limit,mode,project,nickname,level,retained_code,false,None,Transfer::default())
    }

    pub fn host_internet(title: String, password: String, limit: usize, mode: OnlineMode,
                         project: AniProject, nickname: String, level: u32) -> Result<Self,String> {

        let snapshot=Packet::Welcome{project:Box::new(public_project(project.clone())),id:u64::MAX,can_draw:false,title:title.clone(),room_code:"00000000".into()};
        packet_body(&snapshot).map_err(|e|e.to_string())?;
        Self::start_room(title,password,limit,mode,project,nickname,level,None,true,None,Transfer::default())
    }

    #[allow(clippy::too_many_arguments)]
    fn start_room(title: String, password: String, limit: usize, mode: OnlineMode,
        project: AniProject, nickname: String, level: u32, retained_code: Option<String>,
        internet:bool,standby:Option<crate::internet::Standby>,transfer:Transfer) -> Result<Self, String> {
        if !transfer.validate(){return Err("Bad room transfer".into());}
        let mut transfer=transfer;
        if let Some((key,viewer))=transfer.visitor_seat.take() {
            transfer.seats.insert(key,viewer);
        }
        let first_id=transfer.seats.values().map(|m|m.id)
            .chain(project.layers.iter().map(|l|owned_layers::owner(l.room_key))).max().unwrap_or(0)+1;
        if title.trim().is_empty() || title.chars().count() > 48 || title.chars().any(char::is_control) { return Err("Room name must have 1–48 characters".into()); }
        if !password.is_empty() && (!(4..=128).contains(&password.trim().chars().count()) || password.len()>512 || password.chars().any(char::is_control)){
            return Err("Use an empty password or 4–128 characters".into());
        }
        if !(2..=MAX_MEMBERS).contains(&limit) { return Err("Room capacity must be 2–16".into()); }
        let (event_tx, event_rx) = mpsc::channel();
        let running = Arc::new(AtomicBool::new(true));
        let room_code = retained_code.filter(|code|
            code.len() == 8 && code.bytes().all(|c| c.is_ascii_digit()))
            .unwrap_or_else(new_room_code);
        let cursor_wake = CursorWake::default();
        let devices=Arc::new(voice::Devices::default());
        transfer.rules.enhanced=true;
        transfer.rules.compact_holds=true;
        transfer.rules.admin_messages=true;
        let level=transfer.host_level.unwrap_or(level).min(1000);
        transfer.rules.in_room_admin=transfer.rules.managed && internet;
        if !internet && transfer.rules.managed {return Err("Managed rooms need an encrypted connection".into());}
        let initial_rules=transfer.rules.clone();
        let host_color=transfer.host_color.unwrap_or_else(||member_color(0));
        let join_key=if internet && initial_rules.managed {
            transfer.join_key.or_else(||(!password.is_empty()).then(||managed::JoinKey::derive(&room_code,&password)))
        }else{None};
        let host = Arc::new(HostShared {
            join_key,
            reserve_until:(!transfer.seats.is_empty()).then(||Instant::now()+Duration::from_secs(60)),
            epoch:AtomicU64::new(0),designated:Mutex::new(None),
            running: running.clone(), peers: Mutex::new(HashMap::new()),
            local_level: level.into(),
            local: Participant { id: 0, name: nickname, level, color: host_color,can_draw:true,can_reorder:true,avatar:String::new() },
            directory:Default::default(),protected:owned_layers::protected(&project),audits:Default::default(),
            cover:Mutex::new(transfer.cover),local_avatar:Mutex::new(String::new()),seats:Mutex::new(transfer.seats),
            asking:AtomicBool::new(false),transferring:AtomicBool::new(false),receipts:Mutex::new(None),
            local_color: Mutex::new(host_color),
            room_code: room_code.clone(),
            project: Mutex::new(project.clone()), edit_order: Mutex::new(()), password: password.clone(),
            title: title.clone(), mode:Mutex::new(mode), limit, events: event_tx,
            blocked:Mutex::new(transfer.blocked),deleted:Default::default(),rules:Mutex::new(transfer.rules),speaker:devices.speaker.clone(), cursor_wake: cursor_wake.clone(),
            peer_ids: AtomicU64::new(first_id),
            connections: Default::default(),
        });
        let internet_invite=crate::internet::Invite::default();
        if internet {
            let peers=host.clone();
            let errors=host.events.clone();
            crate::internet::host(running.clone(),internet_invite.clone(),standby,move |stream,identity|{
                let shared=peers.clone();
                accept_guest(shared,stream,Some(identity));
            },move |reason| {let _=errors.send(OnlineEvent::Disconnected(reason));})?;
        } else {
            let listener = TcpListener::bind(("0.0.0.0", TCP_PORT)).map_err(|e|
                format!("Cannot host on port {}: {} (allow Stick through the firewall)", TCP_PORT, e))?;
            listener.set_nonblocking(true).map_err(|e| e.to_string())?;
            let host_accept = host.clone();
            thread::spawn(move || {
                while host_accept.running.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let shared = host_accept.clone();
                            accept_guest(shared,stream,None);
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(100)),
                        Err(_) => break,
                    }
                }
            });
            serve_discovery(host.clone(),None);
        }
        Ok(Self { admission:Default::default(),mesh:Default::default(),devices,last_probe:Instant::now(),rules:initial_rules,last_ping:None,report:Default::default(),standby:Default::default(),reorder:Arc::new(AtomicBool::new(true)),drawing:Arc::new(AtomicBool::new(true)),identity:Arc::new(AtomicU64::new(0)),internet,internet_invite,title, mode, address: if internet {String::new()} else {local_address()}, is_host: true,
            room_code, password, event_rx, outgoing: None, host: Some(host),
            baseline: Mutex::new(Some(project)), sketches:Default::default(),sketch_sender:Default::default(),cursor_sender: Default::default(), cursor_wake, cursors: Default::default(), running })
    }

    pub fn join_room(address: String, password: String, nickname: String, level: u32, mode: OnlineMode) -> Result<Self, String> {
        Self::join_room_internal(address, password, nickname, level, mode, false,String::new(),false,0,None)
    }

    pub(crate) fn join_assisted(address:String,password:String,name:String,level:u32,mode:OnlineMode,cap:u32)->Result<Self,String>{
        Self::join_room_internal(address,password,name,level,mode,false,String::new(),false,cap,None)
    }

    pub fn request_visit(address:String,nickname:String,level:u32,mode:OnlineMode)->Result<Self,String>{
        Self::join_room_internal(address,String::new(),nickname,level,mode,false,String::new(),true,0,None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn continue_room(&self,address:String,project:Option<AniProject>,title:String,code:String,limit:usize,
                         transfer:Transfer,nickname:String,level:u32)->Result<Self,String>{
        if !transfer.validate(){return Err("Invalid room transfer".into());}
        if let Some(project)=project {
            let name=if transfer.alias.is_empty(){nickname}else{transfer.alias.clone()};
            Self::start_room(title,self.password.clone(),limit,self.mode,project,name,level,Some(code),
                self.internet,self.internet.then(||self.standby.clone()),transfer)
        }else{
            let mut guest=Self::join_room_internal(address,self.password.clone(),nickname,level,self.mode,true,transfer.token,false,self.mesh.cap,None)?;
            guest.title=title;guest.room_code=code;Ok(guest)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn join_room_internal(address: String, password: String, nickname: String,
        level: u32, mode: OnlineMode, is_handoff: bool,seat:String,visit:bool,cap:u32,staff:Option<managed::Staff>) -> Result<Self, String> {
        let address = crate::online_invite::validate_endpoint(&address)
            .map_err(|reason| reason.to_string())?;
        let internet=address.starts_with("iroh-");

        let address = if internet {address} else if address.starts_with('[') {
            if address.ends_with(']') { format!("{}:{}", address, TCP_PORT) } else { address }
        } else if address.contains(':') { address } else { format!("{}:{}", address, TCP_PORT) };
        // Resolve DNS inside the connection worker, never block egui's event loop.
        let guest_password = password.clone();
        let (event_tx, event_rx) = mpsc::channel();
        let (out_tx, out_rx) = mpsc::channel();
        let running = Arc::new(AtomicBool::new(true));
        let running_worker = running.clone();
        let cursor_wake = CursorWake::default();
        let worker_wake = cursor_wake.clone();
        let standby=crate::internet::Standby::default();
        let guest_endpoint=standby.clone();
        let identity=Arc::new(AtomicU64::new(u64::MAX));
        let self_id=identity.clone();
        let drawing=Arc::new(AtomicBool::new(false));
        let permission=drawing.clone();
        let reorder=Arc::new(AtomicBool::new(true));
        let order_permission=reorder.clone();
        let receipts=out_tx.clone();
        let report=Arc::new(Mutex::new(quality::Report::default()));
        let readings=report.clone();
        let devices=Arc::new(voice::Devices::default());
        let speaker=devices.speaker.clone();
        let mesh=mesh::Mesh::new(if internet&&!visit{cap}else{0});
        let share=mesh.clone();
        let admission=Arc::new(OnceLock::new());
        let for_role=admission.clone();
        let address_for_worker=address.clone();
        thread::spawn(move || {
            let mut room=None;
            let result = (|| -> Result<(), String> {
                let mut route=String::new();
                let mut stream = if internet {
                    let channels=mesh::Channels{events:event_tx.clone(),speaker:speaker.clone(),wake:worker_wake.clone()};
                    // Allow the elected client to switch its authenticated endpoint to host service.
                    if is_handoff {
                        thread::sleep(Duration::from_millis(550));
                        if !running_worker.load(Ordering::Acquire){return Err("Room closed".into());}
                    }
                    let mut attempts=if is_handoff{4}else{1};
                    let (socket,home)=loop{
                        match crate::internet::dial(&address_for_worker,running_worker.clone(),guest_endpoint.clone(),(share.cap>0).then(||(share.clone(),channels.clone()))){
                            Ok(pair)=>break pair,
                            Err(_) if attempts>1&&running_worker.load(Ordering::Acquire)=>{attempts-=1;thread::sleep(Duration::from_millis(350));}
                            Err(e)=>return Err(e),
                        }
                    };
                    route=home;
                    socket
                } else {
                    let addrs: Vec<SocketAddr> = address_for_worker.to_socket_addrs()
                        .map_err(|_| format!("Cannot resolve host address: {address_for_worker}"))?
                        .take(8).collect();
                    if addrs.is_empty() { return Err("No IP addresses found for this host".into()); }
                    let mut retry_count = 0;
                    loop {
                        let mut connected = None;
                        let mut last_error = None;
                        for addr in &addrs {
                            match TcpStream::connect_timeout(addr, if is_handoff {
                                Duration::from_millis(500)
                            } else { Duration::from_secs(3) }) {
                                Ok(stream) => { connected = Some(stream); break; }
                                Err(error) => last_error = Some(error),
                            }
                        }
                        if let Some(stream) = connected { break stream; }
                        if is_handoff && retry_count < 25 {
                            retry_count += 1;
                            thread::sleep(Duration::from_millis(220));
                            continue;
                        }
                        return Err(format!(
                            "Connection failed: {}. Check host TCP 47554, firewall and network reachability. A room code or invite does not bypass NAT.",
                            last_error.map(|e| e.to_string()).unwrap_or_else(|| "no route".into())));
                    }
                };
                stream.set_nodelay(true).map_err(|e| e.to_string())?;
                stream.set_read_timeout(Some(Duration::from_millis(300))).map_err(|e| e.to_string())?;
                stream.set_write_timeout(Some(Duration::from_secs(3))).map_err(|e| e.to_string())?;
                packet_write(&mut stream, &Packet::Hello { name: nickname, level: level.min(1000), protocol: PROTOCOL, mode, quality:true,assist:share.cap!=0,compact_holds:true,admin_messages:true }).map_err(|e| e.to_string())?;
                let (nonce,alias,code) = match read_packet(&mut stream,&running_worker,4096,Some(Instant::now()+Duration::from_secs(20))).map_err(|e| e.to_string())? {
                    Packet::Challenge { nonce,code } if code.len()==8 && code.bytes().all(|c|c.is_ascii_digit()) => (nonce,control::room_alias(&code),code),
                    Packet::Rejected { reason } => return Err(reason),
                    _ => return Err("Unexpected room handshake".into()),
                };
                if internet && !visit {
                    // Public connection context only. No password or staff key is retained here.
                    let _=for_role.set((nonce.clone(),route.clone()));
                }
                let auth=if let Some(admin)=staff {
                    if !internet {return Err("Managed rooms require Internet".into());}
                    Packet::StaffSeat{response:admin.response(&nonce,&route),route,alias}
                }else if visit {Packet::RequestVisit{route,alias}}
                else {Packet::Auth{proof:managed::guest_proof(&code,&password,&nonce),route,seat,alias}};
                packet_write(&mut stream,&auth).map_err(|e|e.to_string())?;
                let mut greeting=read_packet(&mut stream,&running_worker,MAX_PACKET,Some(Instant::now()+Duration::from_secs(60))).map_err(|e| e.to_string())?;
                if let Packet::Bundle(bundle)=greeting {greeting=share.receive(bundle,&mut stream,&running_worker)?;}
                match greeting {
                    Packet::Welcome { project,id,can_draw,title,room_code } => {
                        if title.trim().is_empty() || title.chars().count()>48 || title.chars().any(char::is_control)
                            || room_code.len()!=8 || !room_code.bytes().all(|c|c.is_ascii_digit()) {
                            return Err("Invalid room identity".into());
                        }
                        room=Some((title.clone(),room_code.clone()));
                        self_id.store(id,Ordering::Release);
                        permission.store(can_draw,Ordering::Release);
                        let _=event_tx.send(OnlineEvent::Connected(checked_snapshot(*project)?,title,room_code));
                    }
                    Packet::Rejected { reason } => return Err(reason),
                    _ => return Err("Room rejected the connection".into()),
                }
                let writer = stream.try_clone().map_err(|e| e.to_string())?;
                let writer_running = running_worker.clone();
                thread::spawn(move || writer_loop(writer, out_rx, writer_running));
                let mut room_policy=None;
                let mut admin_sender=None;
                let mut message_budget=voice::Budget::default();
                while running_worker.load(Ordering::Relaxed) {
                    match packet_read(&mut stream, &running_worker) {
                        Ok(Packet::Neighbors(nodes,backup))=>share.roster(self_id.load(Ordering::Acquire),nodes,backup.map(|b|*b)),
                        Ok(Packet::Permit(id,hashes))=>share.grant(id,hashes),
                        Ok(Packet::Rules(rules)) if rules.valid()=>{
                            if (!internet && rules.managed) || *room_policy.get_or_insert(rules.managed)!=rules.managed {
                                return Err("Room access policy changed".into());
                            }
                            admin_sender=if rules.admin_messages && rules.managed {rules.active_admin}else{None};
                            share.rules(&rules);
                            let _=event_tx.send(OnlineEvent::Rules(rules));
                        }
                        Ok(Packet::AdminMessage(note))=>{
                            if admin_sender==Some(note.actor) && note.target==self_id.load(Ordering::Acquire)
                                && note.valid() && message_budget.take(Instant::now(),4.) {
                                let _=event_tx.send(OnlineEvent::AdminMessage(note));
                                if let Some(wake)=worker_wake.get(){wake();}
                            }
                        }
                        Ok(Packet::Link{seq,values})=>{
                            share.latency(&values);
                            if readings.lock().is_ok_and(|mut r|r.accept(values,Instant::now())){
                                let _=receipts.send(Packet::Echo(seq));
                            }
                        }
                        Ok(Packet::Voice{id,body,..})=>speaker.play(id,&body),
                        Ok(Packet::Photo{id,data}) if data.is_empty() || avatar_bytes(&data).is_some()=>{
                            let _=event_tx.send(OnlineEvent::Photo{id,data});
                        }
                        Ok(Packet::Decision(allowed))=>{let _=event_tx.send(OnlineEvent::Decision(allowed));}
                        Ok(Packet::ControlError(e)) if e.len()<256=>{let _=event_tx.send(OnlineEvent::ControlError(e));}
                        Ok(Packet::Mode(mode))=>{let _=event_tx.send(OnlineEvent::Mode(mode));}
                        Ok(Packet::Removed(key)) if key!=0=>{let _=event_tx.send(OnlineEvent::Removed(key));}
                        Ok(Packet::Repair(p))=>{let _=event_tx.send(OnlineEvent::Repair(checked_snapshot(*p)?));}
                        Ok(Packet::RoomLine(line)) if line.valid()=>{
                            let _=event_tx.send(OnlineEvent::Chat(line));
                            if let Some(wake)=worker_wake.get(){wake();}
                        }
                        Ok(Packet::ArtistSketch{id,preview}) if preview.as_ref().is_none_or(Preview::valid)=>{
                            let _=event_tx.send(OnlineEvent::Sketch{id,preview});
                            if let Some(wake)=worker_wake.get(){wake();}
                        }
                        Ok(Packet::ParticipantPointer { id, position }) if position.is_none_or(CursorPosition::valid) => {
                            let _ = event_tx.send(OnlineEvent::Cursor { id, position, received: Instant::now() });
                            if let Some(wake) = worker_wake.get() { wake(); }
                        }
                        Ok(Packet::Strokes { layer, frame, strokes }) => {
                            let _ = event_tx.send(OnlineEvent::Strokes { layer, frame, strokes });
                        }
                        Ok(Packet::Layers{user,delta})=>{
                            let _=event_tx.send(OnlineEvent::Layers{user,delta});
                            if let Some(wake)=worker_wake.get(){wake();}
                        }
                        Ok(Packet::Order(keys))=>{let _=event_tx.send(OnlineEvent::Order(keys));}
                        Ok(Packet::Snapshot { project }) => { let _ = event_tx.send(OnlineEvent::Snapshot(checked_snapshot(*project)?)); }
                        Ok(Packet::Edits { edits }) => { let _ = event_tx.send(OnlineEvent::Edits(edits)); if let Some(wake)=worker_wake.get(){wake();} }
                        Ok(Packet::Members { count }) => { let _ = event_tx.send(OnlineEvent::Members(count)); }
                        Ok(Packet::Roster { participants }) => {
                            if participants.len()>MAX_MEMBERS+1 || !participants.iter().all(valid_member){return Err("Invalid roster".into());}
                            if let Some(me)=participants.iter().find(|p|p.id==self_id.load(Ordering::Acquire)){
                                permission.store(me.can_draw,Ordering::Release);
                                order_permission.store(me.can_reorder,Ordering::Release);
                            }
                            let _ = event_tx.send(OnlineEvent::Roster(participants));
                        }
                        Ok(Packet::Kicked { reason }) => return Err(reason),
                        Ok(Packet::HostHandoff { address, promote, title, room_code, limit, project,transfer }) => {
                            if (promote && transfer.rules.managed!=room_policy.unwrap_or(false))
                                || promote!=project.is_some() || !transfer.validate() || !(2..=MAX_MEMBERS).contains(&limit)
                                || if internet {!crate::internet::valid(&address,None)} else {address.parse::<std::net::SocketAddr>().is_err()} {
                                return Err("Invalid host transfer".into());
                            }
                            let project=project.map(|p|checked_snapshot(*p)).transpose()?;
                            let _=receipts.send(Packet::Receipt);
                            let _ = event_tx.send(OnlineEvent::HostHandoff {
                                address, promote, title, room_code, limit, project,transfer,
                            });
                            running_worker.store(false, Ordering::Relaxed);
                            return Ok(());
                        }
                        Ok(Packet::Goodbye) => break,
                        Err(e) => {
                            if let Some((title,code))=room.take(){
                                if let Some(transfer)=share.recover(&running_worker,title,code,&event_tx){
                                    let _=event_tx.send(transfer);
                                    running_worker.store(false,Ordering::Release);
                                    return Ok(());
                                }
                            }
                            return Err(format!("Lost connection: {}", e))
                        }
                        _ => {}
                    }
                }
                Ok(())
            })();
            if running_worker.load(Ordering::Relaxed) {
                let _ = event_tx.send(OnlineEvent::Disconnected(result.err().unwrap_or_else(|| "Room closed".into())));
            }
        });
        Ok(Self { admission,mesh,devices,last_probe:Instant::now(),rules:Default::default(),last_ping:None,report,standby,drawing,reorder,identity,internet,internet_invite:Default::default(),title: String::new(), mode, address, is_host: false,
            room_code: String::new(), password: guest_password, event_rx, outgoing: Some(out_tx),
            host: None, baseline: Mutex::new(None), sketches:Default::default(),sketch_sender:Default::default(),cursor_sender: Default::default(), cursor_wake, cursors: Default::default(), running })
    }

    pub fn configure_listing(&self,cover:String,listed:bool){
        let Some(host)=&self.host else{return};
        if !cover.is_empty() && avatar_bytes(&cover).is_none(){return;}
        *host.cover.lock().unwrap()=cover;
        self.set_listed(listed);
    }

    pub fn listing_status(&self)->crate::room_directory::Status {
        self.host.as_ref().map(|h|h.directory.status()).unwrap_or_default()
    }

    pub fn set_listed(&self,listed:bool){
        let Some(host)=&self.host else{return};
        if !self.internet{return;}
        let invite=self.internet_invite.clone();
        let source=host.clone();
        if host.directory.set(listed,self.running.clone(),move||{
            let target=invite.lock().ok()?.clone()?;
            Some(source.listing(target,0))
        }){
            // Same LAN / tailnet can find a public Iroh host even during a directory outage.
            serve_discovery(host.clone(),Some(self.internet_invite.clone()));
        }
    }

    pub fn send_chat(&self,text:String)->bool{
        if !crate::room_chat::valid(&text)||self.rules.read_only_chat.contains(&self.member_id()){return false;}
        if let Some(host)=&self.host{host.chat(host.local.id,text);true}
        else{self.outgoing.as_ref().is_some_and(|tx|tx.send(Packet::Chat(text)).is_ok())}
    }
    pub fn member_id(&self)->u64 {self.identity.load(Ordering::Acquire)}
    pub fn can_draw(&self)->bool {self.drawing.load(Ordering::Acquire)}
    pub fn share_avatar(&self,data:String){
        if let Some(host)=&self.host {host.change_photo(0,data);}
        else if let Some(tx)=&self.outgoing {
            if data.is_empty() || avatar_bytes(&data).is_some(){let _=tx.send(Packet::Avatar(data));}
        }
    }

    pub fn allow_drawing(&self,id:u64,allowed:bool)->Result<(),String>{
        self.host.as_ref().ok_or("Host only")?.moderate(0,id,control::Action::Draw(allowed))
    }

    pub fn can_reorder(&self)->bool{self.reorder.load(Ordering::Acquire)}
    pub fn allow_reorder(&self,id:u64,allowed:bool)->Result<(),String>{
        self.host.as_ref().ok_or("Host only")?.moderate(0,id,control::Action::Reorder(allowed))
    }
    pub fn restore_known(&self)->Option<AniProject>{self.baseline.lock().ok()?.clone()}
    pub fn request_refresh(&self){
        if let Some(tx)=&self.outgoing{let _=tx.send(Packet::Refresh);}
        if let Some(h)=&self.host{
            let _gate=h.edit_order.lock().unwrap();
            let _=h.events.send(OnlineEvent::Snapshot(h.project.lock().unwrap().clone()));
        }
    }
    pub fn ingest_layers(&self,doc:&mut AniProject,user:u64,delta:&Delta)->Result<(),String>{
        let mut baseline=self.baseline.lock().map_err(|_| "Project sync lock poisoned")?;
        let Some(known) = baseline.as_mut() else { return delta.apply(doc, user, true); };
        // Never advance the sync baseline if the visible copy rejects an edit.
        // Equal copies can share the result, including the newly painted cel.
        if *known == *doc {
            delta.apply(doc, user, true)?;
            *known = doc.clone();
        } else {
            let mut staged = known.clone();
            delta.apply(&mut staged, user, true)?;
            delta.apply(doc, user, true)?;
            *known = staged;
        }
        Ok(())
    }
    pub fn align(&self,doc:&mut AniProject,keys:&[u64]){
        owned_layers::align(doc,keys);
        if let Some(known)=self.baseline.lock().unwrap().as_mut(){owned_layers::align(known,keys);}
    }

    pub fn viewer_restore(&self,document:&AniProject)->Option<AniProject>{
        if self.can_draw(){return None;}
        let mut lock=self.baseline.lock().ok()?;
        let original=lock.as_mut()?;
        original.onion_skin.clone_from(&document.onion_skin);
        for (a,b) in original.layers.iter_mut().zip(&document.layers){
            if a.room_key==b.room_key{a.visible=b.visible;}
        }
        (*original!=*document).then(||original.clone())
    }

    pub fn events(&self) -> Vec<OnlineEvent> {
        if let Some(host)=&self.host {host.release_expired_seats(Instant::now());}
        let mut batch:Vec<_>=self.event_rx.try_iter().collect();
        compact_live_events(&mut batch);
        batch
    }

    pub fn wake_on_cursor(&self, setup: impl FnOnce() -> Box<dyn Fn() + Send + Sync>) {
        self.cursor_wake.get_or_init(setup);
    }

    pub fn update_ink(&mut self,layer:usize,key:u64,frame:usize,stroke:Option<&Stroke>){
        self.sketches.retain(|_,(_,t)|t.elapsed()<Duration::from_secs(3));
        let stroke=stroke.filter(|_|self.can_draw());
        if let Some(preview)=self.sketch_sender.next(layer,key,frame,stroke,Instant::now()){
            if let Some(host)=&self.host {host.broadcast(&Packet::ArtistSketch{id:0,preview},None);}
            else if let Some(tx)=&self.outgoing {
                let data=mesh::Live::Ink(preview.clone());
                let sent=self.mesh.send(&data);
                let _=tx.send(if sent.is_empty(){Packet::Sketch(preview)}else{Packet::Sent(sent,data)});
            }
        }
    }

    pub fn update_cursor(&mut self, position: Option<CursorPosition>, now: Instant) {
        if !self.cursor_sender.should_send(position, now) { return; }
        if let Some(host) = &self.host {
            host.broadcast(&Packet::ParticipantPointer { id: host.local.id, position }, None);
        } else if let Some(tx) = &self.outgoing {
            let _ = tx.send(Packet::Pointer { position });
        }
    }

    pub fn set_baseline(&self, project: &AniProject) {
        if let Ok(mut baseline) = self.baseline.lock() { *baseline = Some(project.clone()); }
    }

    /// Merge an incoming host-ordered edit with the visible document and the
    /// optimistic baseline; never echo remote edits as local changes.
    pub fn ingest_remote_edits(
        &self, project: &mut AniProject, edits: &[ProjectEdit]
    ) -> Result<AniProject, String> {
        let mut baseline = self.baseline.lock().map_err(|_| "Project sync lock poisoned")?;
        let mut preview = project.clone();
        project_sync::apply_edits(&mut preview, edits)?;
        if let Some(ref mut known) = *baseline {
            project_sync::apply_edits(known, edits)?;
        }
        // Compare indexed changes with the document BEFORE the remote edit.
        Ok(std::mem::replace(project,preview))
    }

    /// Send every document mutation, not merely newly drawn strokes.
    /// The host applies batches serially and relays them to all other peers.
    pub fn sync_local_changes(&self, project: &AniProject) -> Result<(), String> {
        if !self.can_draw(){return Ok(());}
        let mut baseline = self.baseline.lock().map_err(|_| "Project sync lock poisoned")?;
        let Some(known) = baseline.as_ref() else { return Ok(()); };
        // Pointer-only repaints must not clone and serialize the entire document.
        if known == project { return Ok(()); }
        if owned_layers::protected(known){
            let user=self.member_id();
            let difference = if self.is_host || self.rules.compact_holds {
                Delta::between(known,project,user,self.can_reorder())?
            } else {
                Delta::between_legacy(known,project,user,self.can_reorder())?
            };
            if let Some(delta)=difference{
                if let Some(host)=&self.host{
                    let _gate=host.edit_order.lock().map_err(|_|"Room unavailable")?;
                    host.commit_layers(0,delta,true)?;
                }else if let Some(tx)=&self.outgoing{
                    let (word,bytes)=packet_body(&Packet::Layers{user,delta}).map_err(|_|"Room edit exceeds packet limit")?;
                    tx.send(Packet::Encoded(word,Arc::from(bytes))).map_err(|_|"Room disconnected")?;
                } else {return Err("Room disconnected".into());}
            }
            *baseline=Some(project.clone());
            return Ok(());
        }
        // Never transmit host/guest filesystem paths through incremental edits.
        // A typed ink operation contains no media paths. Only copy and
        // sanitize whole documents for the generic, structural fallback.
        let edits = if let Some(change)=crate::online_ink::Change::between(known,project) {
            vec![ProjectEdit::Ink(change)]
        } else {
            project_sync::structural_diff(&public_project(known.clone()), &public_project(project.clone()))?
        };
        if edits.is_empty() {
            // A local media path can change without changing the public document.
            *baseline = Some(project.clone());
            return Ok(());
        }
        let packet = Packet::Edits { edits: edits.clone() };
        let encoded = serde_json::to_vec(&packet).map_err(|e| e.to_string())?;
        if encoded.len() > MAX_PACKET { return Err("Project edit is too large for online sync".into()); }
        if let Some(host) = &self.host {
            let _order = host.edit_order.lock().map_err(|_| "Edit gate poisoned")?;
            let mut canonical = host.project.lock().map_err(|_| "Room project lock poisoned")?;
            project_sync::apply_edits(&mut canonical, &edits)?;
            drop(canonical);
            host.broadcast(&packet, None);
        } else if let Some(tx) = &self.outgoing {
            tx.send(packet).map_err(|_| "Room connection is no longer active")?;
        } else { return Err("Online room is not connected".into()); }
        *baseline = Some(project.clone());
        Ok(())
    }

    #[cfg(test)]
    pub fn send_strokes(&self, layer: usize, frame: usize, strokes: Vec<Stroke>) {
        if !self.can_draw(){return;}
        if let Some(host) = &self.host {
            if let Ok(_order) = host.edit_order.lock() {
                if host.project.lock().map(|mut p| apply_strokes(&mut p, layer, frame, strokes.clone())).unwrap_or(false) {
                    host.broadcast(&Packet::Strokes { layer, frame, strokes }, None);
                }
            }
        } else if let Some(tx) = &self.outgoing {
            let _ = tx.send(Packet::Strokes { layer, frame, strokes });
        }
    }

    /// Explicit host-authoritative structure resync; clients never replace host state.
    pub fn resync_from_host(&self, project: AniProject) {
        if let Some(host) = &self.host {
            let Ok(_order) = host.edit_order.lock() else { return; };
            let project=if host.protected{
                host.project.lock().unwrap().clone()
            }else{
                if let Ok(mut state) = host.project.lock() { *state = project.clone(); }
                project
            };
            self.set_baseline(&project);
            host.broadcast(&Packet::Snapshot { project: Box::new(public_project(project)) }, None);
        }
    }
    /// The first eligible artist in join order inherits a graceful exit.
    pub fn handoff_before_leave(&self) -> Result<bool, String> {

        let Some(host) = &self.host else { return Ok(false); };
        Self::handoff(host,None,false)
    }

    // Validate again under the edit gate after the UI has flushed the host's
    // latest edits. Never wait for an acknowledgement on the UI thread.
    pub(crate) fn transfer_to_delegate(&self, id:u64) -> Result<(),String> {
        self.start_transfer(id,false)
    }
    pub(crate) fn report_transfer_error(&self,id:u64,reason:&str) {
        if let Some(host)=&self.host {host.send_control_error(id,reason);}
    }

    // Only the local host UI can choose a target directly. No packet
    // contains this switch, including a moderator's takeover command.
    pub(crate) fn give_host(&self,id:u64,project:&AniProject)->Result<(),String>{
        if !self.is_host || id==0 {return Err("Host only".into());}
        self.sync_local_changes(project)?;
        self.start_transfer(id,true)
    }

    fn start_transfer(&self,id:u64,local_choice:bool)->Result<(),String> {
        let host=self.host.clone().ok_or("Host unavailable")?;
        thread::Builder::new().name("Stick room transfer".into()).spawn(move||{
            if let Err(msg)=Self::handoff(&host,Some(id),local_choice){
                host.send_control_error(id,&msg);
                let _=host.events.send(OnlineEvent::ControlError(msg));
            }
        }).map_err(|e|e.to_string())?;
        Ok(())
    }

    fn handoff(host:&HostShared, appointed:Option<u64>,local_choice:bool)->Result<bool,String>{
        let _gate = host.edit_order.lock().map_err(|_| "Room edit gate poisoned")?;
        let peers = host.peers.lock().map_err(|_| "Room participants unavailable")?;
        if host.transferring.load(Ordering::Acquire) || !host.running.load(Ordering::Acquire){return Ok(false);}
        let successor_id=if let Some(id)=appointed{
            if !peers.get(&id).is_some_and(|(_,_,r)|!r.visitor)
                || (!local_choice && host.rules.lock().unwrap().delegate!=Some(id)){
                return Err("Delegation expired / انتهى التفويض".into());
            }
            if peers.values().any(|(_,_,r)|r.visitor) && !host.rules.lock().unwrap().managed {
                return Err("Wait for the visitor to leave / استنى الضيف المؤقت يخرج".into());
            }
            id
        }else if let Some(id)=mesh::successor(&peers){id}else{return Ok(false)};
        let (_,successor,route)=&peers[&successor_id];
        let address=route.target.clone();
        let mut transfer=Transfer{host_color:Some(successor.color),host_level:Some(successor.level),join_key:host.join_key.clone(),blocked:host.blocked.lock().unwrap().clone(),cover:host.cover.lock().unwrap().clone(),alias:successor.name.clone(),rules:host.rules.lock().unwrap().clone(),..Default::default()};
        let keep_viewer=appointed.is_some() && transfer.rules.managed;
        host.drop_missing_roles(&mut transfer.rules);
        transfer.rules.succession(successor_id,appointed.is_some());
        let mut return_token=String::new();
        if appointed.is_some(){
            let mut former=host.local.clone();
            former.level=host.local_level.load(Ordering::Relaxed);
            former.id=successor_id;
            former.color = *host.local_color.lock().unwrap();
            former.avatar=host.local_avatar.lock().unwrap().clone();
            let mut bytes=[0;16];
            getrandom::getrandom(&mut bytes).map_err(|_|"Cannot issue return seat")?;
            return_token=format!("{:032x}",u128::from_le_bytes(bytes));
            transfer.seats.insert(return_token.clone(),former);
        }
        for (&id,(_,member,route)) in peers.iter(){
            if route.visitor && !keep_viewer {transfer.rules.forget(id);continue;}
            if id==successor_id {continue;}
            let mut bytes=[0u8;16];
            getrandom::getrandom(&mut bytes).map_err(|_|"Cannot issue reconnect seat")?;
            let token=format!("{:032x}",u128::from_le_bytes(bytes));
            if route.visitor {
                transfer.visitor_seat=Some((token,member.clone()));
            }else{
                transfer.seats.insert(token,member.clone());
            }
        }
        // A host must transfer its authoritative document, including remote
        // edits already accepted by the network worker.
        let snapshot = host.project.lock().map_err(|_| "Room project unavailable")?
            .clone();
        let mut snapshot = public_project(snapshot);
        if appointed.is_some() {
            owned_layers::swap_host(&mut snapshot,successor_id);
        }else{owned_layers::promote(&mut snapshot,successor_id);}
        let mut snapshot=Some(Box::new(snapshot));
        let mut lead=None;
        let mut transfers = Vec::new();
        for (&id, (tx, _, route)) in peers.iter() {
            if route.visitor && !keep_viewer {continue;}
            let promote = id == successor_id;
            let packet = Packet::HostHandoff {
                address: address.clone(), promote,
                title: host.title.clone(), room_code: host.room_code.clone(),
                limit: host.limit,
                transfer: Box::new(if promote {transfer.clone()} else {
                    let token=if route.visitor {
                        transfer.visitor_seat.as_ref().filter(|(_,m)|m.id==id).ok_or("Missing visitor seat")?.0.clone()
                    } else {
                        transfer.seats.iter().find(|(_,m)|m.id==id).ok_or("Missing seat")?.0.clone()
                    };
                    Transfer{token,..Default::default()}
                }),
                project: if promote {snapshot.take()} else {None},
            };
            // Encode just once. In particular do not clone, reserialize and
            // recompress an entire project on the successor's socket thread.
            let (word,body)=packet_body(&packet)
                .map_err(|_|"Room project is too large to transfer the host safely")?;
            let item=(tx.clone(),Packet::PreparedHandoff(word,body));
            if promote {lead=Some(item);}else{transfers.push(item);}

        }
        let (lead_tx,lead_packet)=lead.ok_or("New host unavailable")?;
        let (acks,receipts)=mpsc::channel();
        *host.receipts.lock().map_err(|_|"Transfer unavailable")?=Some(acks);
        host.transferring.store(true,Ordering::Release);
        let count=transfers.len();
        drop(peers);
        drop(_gate);
        // Do not disconnect the other artists until the successor has
        // actually received and validated the project. All waits run off
        // the drawing thread during an administrator transfer.
        let deadline=Instant::now()+Duration::from_secs(6);
        let ready=lead_tx.send(lead_packet).is_ok() && loop {
            match receipts.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(id) if id==successor_id => break true,
                Ok(_) => continue,
                Err(_) => break false,
            }
        };
        if !ready {
            if let Ok(mut pending)=host.receipts.lock(){pending.take();}
            host.transferring.store(false,Ordering::Release);
            host.publish_rules();
            host.announce_members();
            return Err("New host did not confirm receipt in time".into());
        }
        for (tx,packet) in transfers {let _=tx.send(packet);}
        let deadline=Instant::now()+Duration::from_secs(3);
        for _ in 0..count {
            if receipts.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_err(){break;}
        }
        if let Ok(mut pending)=host.receipts.lock(){pending.take();}
        if appointed.is_some(){
            let _=host.events.send(OnlineEvent::HostHandoff{
                address,promote:false,title:host.title.clone(),room_code:host.room_code.clone(),
                limit:host.limit,project:None,transfer:Box::new(Transfer{token:return_token,..Default::default()})
            });
            if let Some(wake)=host.cursor_wake.get(){wake();}
        }
        Ok(true)
    }

    pub fn kick_member(&self,id:u64)->Result<(),String>{
        self.host.as_ref().ok_or("Host only")?.moderate(0,id,control::Action::Kick)
    }

    pub fn change_member_name(&self, id: u64, name: String) -> Result<(), String> {
        if id == 0 {
            return Err("Change the host nickname from the local artist profile".into());
        }
        let name = name.trim().to_owned();
        if name.is_empty() || name.chars().count() > 40 || !crate::room_chat::valid(&name) {
            return Err("Nickname must contain 1–40 characters".into());
        }
        let host = self.host.as_ref().ok_or("Only the host can rename members")?;
        {
            let mut peers = host.peers.lock().map_err(|_| "Room participant lock failed")?;
            if peers.values().any(|(_, member, _)| member.id != id
                && member.name.eq_ignore_ascii_case(&name)) {
                return Err("Another participant already uses this nickname".into());
            }
            let (_, member, _) = peers.get_mut(&id).ok_or("Member already disconnected")?;
            member.name = name;
        }
        host.announce_members();
        Ok(())
    }

    pub fn change_member_color(&self, id: u64, color: [u8; 3]) -> Result<(), String> {
        let host = self.host.as_ref().ok_or("Only the host can change member colors")?;
        if id == 0 {
            *host.local_color.lock().map_err(|_| "Host color lock failed")? = color;
        } else {
            let mut peers = host.peers.lock().map_err(|_| "Room participant lock failed")?;
            let (_, member, _) = peers.get_mut(&id).ok_or("Member already disconnected")?;
            member.color = color;
        }
        host.announce_members();
        Ok(())
    }

    pub fn close(&self) {
        self.devices.stop();
        self.mesh.shutdown();
        if let Some(tx) = &self.outgoing { let _ = tx.send(Packet::Goodbye); }
        self.running.store(false, Ordering::Relaxed);
    }
}
impl Drop for OnlineSession { fn drop(&mut self) { self.close(); } }

#[derive(Debug, Clone)]
pub struct RoomSearchResult {
    pub rooms: Vec<RoomListing>,
    pub tailnet: TailnetInfo,
}

/// Discover both local LAN broadcasts and remote Tailscale peers.
/// Tailscale provides private routing; room discovery uses unicast UDP,
/// because normal LAN broadcasts are not forwarded across a tailnet.
pub fn discover_rooms_with_remote() -> RoomSearchResult {
    let tailnet = remote_access::current_tailnet();
    let rooms = discover_rooms_from_peers(&tailnet.peers);
    RoomSearchResult { rooms, tailnet }
}


// Port zero identifies a relay ticket. Never use a direct destination supplied
// in an advertisement: LAN TCP must always point back to the UDP sender.
fn discovery_reply(data:&[u8],from:SocketAddr)->Option<RoomListing>{
    let mut room=serde_json::from_slice::<RoomListing>(data).ok()?;
    if !room.displayable(){return None;}
    match room.port {
        TCP_PORT=>room.address=SocketAddr::new(from.ip(),TCP_PORT).to_string(),
        0 if crate::internet::valid(&room.address,None)=>{},
        _=>return None,
    }
    Some(room)
}

fn serve_discovery(host:Arc<HostShared>,invite:Option<crate::internet::Invite>){
    thread::spawn(move||{
        let Ok(socket)=UdpSocket::bind(("0.0.0.0",DISCOVERY_PORT)) else {
            if invite.is_none(){
                let _=host.events.send(OnlineEvent::Notice("LAN discovery unavailable. Direct-IP join still works.".into()));
            }
            return;
        };
        let _=socket.set_read_timeout(Some(Duration::from_millis(400)));
        let mut buf=[0u8;512];
        while host.running.load(Ordering::Acquire) {
            let Ok((len,peer))=socket.recv_from(&mut buf) else{continue};
            if &buf[..len]!=DISCOVER_REQUEST || !host.running.load(Ordering::Acquire){continue;}
            let mut room=if let Some(ticket)=&invite {
                if host.directory.status()==crate::room_directory::Status::Private{continue;}
                let Some(address)=ticket.lock().ok().and_then(|t|t.clone()) else{continue};
                host.listing(address,0)
            }else{
                host.listing(String::new(),TCP_PORT)
            };
            // Some networks discard fragmented UDP. Also send an MTU-safe row.
            if let Ok(json)=serde_json::to_vec(&room){let _=socket.send_to(&json,peer);}
            if !room.cover.is_empty(){
                room.cover.clear();
                if let Ok(json)=serde_json::to_vec(&room){let _=socket.send_to(&json,peer);}
            }
        }
    });
}

fn discover_rooms_from_peers(peer_ips: &[Ipv4Addr]) -> Vec<RoomListing> {
    let mut rooms:Vec<RoomListing> = Vec::new();
    let Ok(socket) = UdpSocket::bind("0.0.0.0:0") else { return rooms };
    let _ = socket.set_broadcast(true);
    let _ = socket.set_read_timeout(Some(Duration::from_millis(1200)));
    let _ = socket.send_to(DISCOVER_REQUEST, ("255.255.255.255", DISCOVERY_PORT));
    // Windows routers may drop global broadcast but accept the subnet broadcast.
    if let Ok(addr) = local_address().parse::<SocketAddr>() {
        if let std::net::IpAddr::V4(ip) = addr.ip() {
            let mut octets = ip.octets();
            if !ip.is_loopback() {
                octets[3] = 255;
                let bcast = std::net::Ipv4Addr::from(octets);
                let _ = socket.send_to(DISCOVER_REQUEST, (bcast, DISCOVERY_PORT));
            }
        }
    }
    let _ = socket.send_to(DISCOVER_REQUEST, ("127.0.0.1", DISCOVERY_PORT));
    // Peer-to-peer VPN does not forward local Ethernet broadcasts. Directly
    // ask each visible friend device if Stick is hosting a room.
    for &ip in peer_ips.iter().take(64) {
        let _ = socket.send_to(DISCOVER_REQUEST, (ip, DISCOVERY_PORT));
    }
    let mut buf = [0u8; 8192];
    let deadline=Instant::now()+Duration::from_millis(1300);
    while Instant::now()<deadline && rooms.len()<128 {
        match socket.recv_from(&mut buf) {
            Ok((len, from)) => {
                if let Some(listing)=discovery_reply(&buf[..len],from){
                    if let Some(old)=rooms.iter_mut().find(|r|r.address==listing.address){
                        if old.cover.is_empty() && !listing.cover.is_empty(){*old=listing;}
                    }else{rooms.push(listing);}
                }
            }
            Err(_) => break,
        }
    }
    rooms
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn internet_rejects_short_nonempty_passwords_before_starting_any_transport() {
        assert!(OnlineSession::host_internet("Studio".into(),"123".into(),2,
            OnlineMode::Drawing,AniProject::default(),"Artist".into(),1).is_err());
        let mut p=AniProject::default();
        p.layers.clear();
        assert!(checked_snapshot(p).is_err());
    }

    #[test]
    fn room_code_is_eight_digits_and_resolves_only_discovered_rooms() {
        let code = new_room_code();
        assert_eq!(code.len(),8);
        assert!(code.bytes().all(|b| b.is_ascii_digit()));
        let listings = vec![RoomListing {managed:false,title:"Art".into(),address:"127.0.0.1:47554".into(),
            mode:OnlineMode::Drawing,members:1,limit:4,locked:false,port:TCP_PORT,protocol:PROTOCOL,
            room_code:code.clone(),cover:String::new()}];
        assert!(listings[0].valid());
        assert!(listings[0].matches("aRt"));
        assert!(listings[0].matches(&format!("#{code}")));
        assert!(!listings[0].matches("unrelated"));
        assert_eq!(find_room_by_code(&listings,&code).unwrap().title,"Art");
        assert!(find_room_by_code(&listings,"123").is_none());
    }
    #[test]
    fn search_accepts_arabic_digits_and_lan_replies_cannot_redirect(){
        let from="192.168.0.25:47553".parse().unwrap();
        let mut room=RoomListing{managed:false,title:"مَـرسَم".into(),address:"other.net:123".into(),
            mode:OnlineMode::Animation,members:3,limit:3,locked:true,port:TCP_PORT,
            protocol:PROTOCOL,room_code:"12804567".into(),cover:String::new()};
        assert!(room.matches("مرسم") && room.matches("# ١٢٨٠٤٥٦٧") && room.matches("۱۲۸۰۴۵۶۷"));
        assert!(!room.matches("١٢٨٩"));
        let reply=|room:&RoomListing|discovery_reply(&serde_json::to_vec(room).unwrap(),from);
        assert_eq!(reply(&room).unwrap().address,"192.168.0.25:47554");
        room.port=0;
        assert!(reply(&room).is_none());
        room.address=format!("iroh-0-{}",iroh::SecretKey::from_bytes(&[8;32]).public());
        assert_eq!(reply(&room).unwrap().address,room.address);
        for version in [8,9,10,11] {
            room.protocol=version;
            assert!(reply(&room).is_some() && !room.valid());
        }
        room.protocol=7;
        assert!(reply(&room).is_none());
    }
    #[test]
    fn challenge_changes_proof_and_does_not_contain_password() {
        let a = proof("private-pass", "challenge-a");
        assert_ne!(a, proof("private-pass", "challenge-b"));
        assert!(!a.contains("private-pass"));
    }
    #[test]
    fn remote_strokes_reject_out_of_range_indices() {
        let mut project = AniProject::default();
        let stroke = Stroke { ink_id: 0, points: vec![], color: [0,0,0,255], fill_color: None,
            base_width: 3.0, is_vector: false, brush_preset: Default::default(),
            opacity: 1.0, brush_texture_id: None, tip_shape: Default::default() };
        assert!(!apply_strokes(&mut project, 99, 1, vec![stroke.clone()]));
        assert!(!apply_strokes(&mut project, 0, MAX_FRAME + 1, vec![stroke.clone()]));
        assert!(apply_strokes(&mut project, 0, 2, vec![stroke]));
        assert_eq!(project.total_frames, 2);
    }
    #[test]
    fn loopback_room_handshake_and_stroke_delivery() {
        let mut host = OnlineSession::host_room(
            "Loopback Test".into(), "unique-test-password".into(), 3,
            OnlineMode::Drawing, AniProject::default(), "Host".into(), 9,
        ).expect("open local TCP room");
        let mut guest = OnlineSession::join_room(
            format!("127.0.0.1:{}", TCP_PORT),
            "unique-test-password".into(), "Guest".into(), 5, OnlineMode::Drawing,
        ).expect("start local TCP join");
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        let mut connected = false;
        while std::time::Instant::now() < deadline {
            for event in guest.events() {
                if let OnlineEvent::Connected(project,title,code) = event {
                    assert_eq!(title,host.title);
                    assert_eq!(code,host.room_code);
                    assert_eq!(project.layers.len(), 1);
                    connected = true;
                }
            }
            if connected { break; }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(connected, "guest must receive an authenticated project snapshot");
        host.probe_guests(Instant::now());
        let deadline=Instant::now()+Duration::from_secs(3);
        while host.ping_ms(guest.member_id()).is_none() && Instant::now()<deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(host.ping_ms(guest.member_id()).is_some());
        // Verify the password challenge rejects a stranger before admitting them.
        let wrong_password = OnlineSession::join_room(
            format!("127.0.0.1:{}", TCP_PORT),
            "incorrect-password".into(), "Stranger".into(), 1, OnlineMode::Drawing,
        ).expect("start an unauthorized local guest");
        let unauthorized_deadline = std::time::Instant::now() + Duration::from_secs(4);
        let mut rejected = false;
        while std::time::Instant::now() < unauthorized_deadline {
            for event in wrong_password.events() {
                match event {
                    OnlineEvent::Disconnected(reason) => {
                        assert!(reason.contains("Incorrect room password"));
                        rejected = true;
                    }
                    OnlineEvent::Connected(..) => panic!("invalid password joined the room"),
                    _ => {}
                }
            }
            if rejected { break; }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(rejected, "incorrect room password must be rejected");
        wrong_password.close();
        let guest_two = OnlineSession::join_room(
            format!("127.0.0.1:{}", TCP_PORT),
            "unique-test-password".into(), "Guest Two".into(), 6, OnlineMode::Drawing,
        ).expect("start second guest");
        let peer_deadline = std::time::Instant::now() + Duration::from_secs(8);
        let mut peer_connected = false;
        while std::time::Instant::now() < peer_deadline {
            for event in guest_two.events() {
                if matches!(event, OnlineEvent::Connected(..)) { peer_connected = true; }
            }
            if peer_connected { break; }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(peer_connected, "second guest must join the same host room");
        fn next_cursor(session: &OnlineSession) -> (u64, Option<CursorPosition>) {
            let deadline = Instant::now() + Duration::from_secs(4);
            while Instant::now() < deadline {
                if let Some(cursor) = session.events().into_iter().find_map(|event| match event {
                    OnlineEvent::Cursor { id, position, .. } => Some((id, position)),
                    _ => None,
                }) { return cursor; }
                thread::sleep(Duration::from_millis(10));
            }
            panic!("Timed out waiting for a room cursor");
        }
        let guest_point = Some(CursorPosition { x: 42.0, y: 17.5, frame: 1 });
        let host_point = Some(CursorPosition { x: 80.0, y: 1.0, frame: 1 });
        let sent = Instant::now();
        guest.update_cursor(guest_point, sent);
        assert_eq!(next_cursor(&host), (1, guest_point));
        assert_eq!(next_cursor(&guest_two), (1, guest_point));
        host.update_cursor(host_point, sent);
        assert_eq!(next_cursor(&guest), (0, host_point)); // no self-echo
        assert_eq!(next_cursor(&guest_two), (0, host_point));
        guest.update_cursor(None, sent + Duration::from_secs(1));
        assert_eq!(next_cursor(&host), (1, None));
        assert_eq!(next_cursor(&guest_two), (1, None));
        assert_eq!(*host.host.as_ref().unwrap().project.lock().unwrap(), AniProject::default());
        let stroke = Stroke { ink_id: 0,
            points: vec![], color: [1, 2, 3, 255], fill_color: None,
            base_width: 3.0, is_vector: false,
            brush_preset: Default::default(), opacity: 1.0,
            brush_texture_id: None, tip_shape: Default::default(),
        };
        guest.send_strokes(0, 1, vec![stroke]);
        let mut delivered = false;
        let deadline = Instant::now() + Duration::from_secs(4);
        while std::time::Instant::now() < deadline {
            for event in host.events() {
                if let OnlineEvent::Strokes { layer, frame, strokes } = event {
                    assert_eq!((layer, frame, strokes.len()), (0, 1, 1));
                    delivered = true;
                }
            }
            if delivered { break; }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(delivered, "host must receive guest stroke once");

        // Regression: deleting or creating a layer/frame is an edit just like
        // painting, and must reach the host and every room participant.
        let mut guest_project = AniProject::default();
        guest.set_baseline(&guest_project);
        let added_layer = guest_project.layers[0].clone();
        guest_project.layers.insert(0, added_layer);
        guest_project.layers[0].name = "Guest's new layer".into();
        guest_project.layers[0].keyframes.insert(4, Default::default());
        guest_project.total_frames = 4;
        guest.sync_local_changes(&guest_project).expect("send structural edits");
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        let mut received_edits = false;
        while std::time::Instant::now() < deadline {
            for event in host.events() {
                if let OnlineEvent::Edits(edits) = event {
                    assert!(!edits.is_empty());
                    received_edits = true;
                }
            }
            if received_edits { break; }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(received_edits, "the host must see layer/frame changes");
        let peer_deadline = std::time::Instant::now() + Duration::from_secs(8);
        let mut forwarded = false;
        while std::time::Instant::now() < peer_deadline {
            for event in guest_two.events() {
                if let OnlineEvent::Edits(edits) = event {
                    forwarded = !edits.is_empty();
                }
            }
            if forwarded { break; }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(forwarded, "a layer/frame edit must also reach the OTHER guest");
        let host_document = host.host.as_ref().unwrap().project.lock().unwrap().clone();
        assert_eq!(host_document.layers.len(), 2);
        assert_eq!(host_document.layers[0].name, "Guest's new layer");
        assert!(host_document.layers[0].keyframes.contains_key(&4));

        // Host-only moderation propagates through the live roster.
        host.change_member_color(1, [247, 115, 87]).expect("host recolors first guest");
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        let mut color_received = false;
        while std::time::Instant::now() < deadline {
            for event in guest.events() {
                if let OnlineEvent::Roster(members) = event {
                    if members.iter().any(|p| p.name == "Guest" && p.color == [247,115,87]) {
                        color_received = true;
                    }
                }
            }
            if color_received { break; }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(color_received, "host color edits must reach the guest");

        host.change_member_name(1, "Renamed Guest".into()).expect("host renames first guest");
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        let mut name_received = false;
        while std::time::Instant::now() < deadline {
            for event in guest_two.events() {
                if let OnlineEvent::Roster(members) = event {
                    if members.iter().any(|p| p.id == 1 && p.name == "Renamed Guest") {
                        name_received = true;
                    }
                }
            }
            if name_received { break; }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(name_received, "host nickname edits must reach other guests");

        // The earliest guest is elected. Real takeover/binding requires
        // separate Windows PCs because both instances here use TCP 47554.
        assert!(host.handoff_before_leave().expect("handoff should queue"));
        host.close();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut first_promoted = false;
        let mut second_redirected = false;
        while std::time::Instant::now() < deadline {
            for event in guest.events() {
                if let OnlineEvent::HostHandoff { promote, project, room_code, .. } = event {
                    assert!(promote, "earliest guest should become the host");
                    assert!(project.is_some());
                    assert_eq!(room_code, host.room_code);
                    first_promoted = true;
                }
            }
            for event in guest_two.events() {
                if let OnlineEvent::HostHandoff { promote, project, .. } = event {
                    assert!(!promote);
                    assert!(project.is_none());
                    second_redirected = true;
                }
            }
            if first_promoted && second_redirected { break; }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(first_promoted && second_redirected,
            "all connected peers must receive the controlled host transfer");
        guest.close();
        guest_two.close();
    }

    #[test]
    fn host_transfer_packets_serialize_with_room_identity() {
        assert!(std::mem::size_of::<Packet>() < 384, "queued room packet size {}", std::mem::size_of::<Packet>());
        let packet = Packet::HostHandoff { address: "100.77.8.9:47554".into(),
            promote: true, title: "Artist room".into(), room_code: "12345678".into(),
            limit: 8, transfer:Box::default(),project: Some(Box::new(AniProject::default())) };
        let wire = serde_json::to_vec(&packet).unwrap();
        let decoded: Packet = serde_json::from_slice(&wire).unwrap();
        match decoded {
            Packet::HostHandoff { address, promote, room_code, project, .. } => {
                assert_eq!(address, "100.77.8.9:47554");
                assert!(promote);
                assert_eq!(room_code, "12345678");
                assert!(project.is_some());
            }
            _ => panic!("Handoff should deserialize"),
        }
    }
    #[test]
    fn handshake_has_a_separate_size_limit_and_deadline() {
        let listener=TcpListener::bind(("127.0.0.1",0)).unwrap();
        let mut guest=TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut peer,_)=listener.accept().unwrap();
        let running=AtomicBool::new(true);
        assert_eq!(read_packet(&mut peer,&running,4096,Some(Instant::now())).unwrap_err().kind(),io::ErrorKind::TimedOut);
        guest.write_all(&4097u32.to_be_bytes()).unwrap();
        assert_eq!(read_packet(&mut peer,&running,4096,None).unwrap_err().kind(),io::ErrorKind::InvalidData);
    }

    #[test]
    fn project_packets_compress_and_decode_but_handshakes_stay_small(){
        let mut doc=AniProject::default();
        doc.layers[0].keyframes.get_mut(&1).unwrap().label="frame".repeat(15000);
        let packet=Packet::Snapshot{project:Box::new(doc.clone())};
        let (word,body)=packet_body(&packet).unwrap();
        assert!(word&COMPRESSED!=0 && body.len()<8192);
        let listener=TcpListener::bind(("127.0.0.1",0)).unwrap();
        let mut guest=TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut peer,_)=listener.accept().unwrap();
        packet_write(&mut guest,&packet).unwrap();
        let Packet::Snapshot{project}=packet_read(&mut peer,&AtomicBool::new(true)).unwrap() else{panic!()};
        assert_eq!(doc,*project);
        guest.write_all(&word.to_be_bytes()).unwrap();
        assert!(read_packet(&mut peer,&AtomicBool::new(true),4096,None).is_err());
    }
    #[test]
    fn packet_roundtrip() {
        let packet = Packet::Members { count: 7 };
        let text = serde_json::to_string(&packet).unwrap();
        assert!(matches!(serde_json::from_str::<Packet>(&text).unwrap(), Packet::Members { count: 7 }));
    }
}

#[cfg(test)]
mod succession {
    use super::*;
    use base64::Engine;

    static TRANSPORT:Mutex<()>=Mutex::new(());
    mod mesh_tests {include!("collab/mesh_tests.rs");}
    mod admin_tests {include!("collab/admin_tests.rs");}
    fn wait(s:&OnlineSession,check:impl Fn(&OnlineEvent)->bool)->Result<OnlineEvent,String>{
        wait_bounded(s,check,40)
    }
    fn wait_bounded(s:&OnlineSession,check:impl Fn(&OnlineEvent)->bool,seconds:u64)->Result<OnlineEvent,String>{
        let end=Instant::now()+Duration::from_secs(seconds);
        loop {
            let event=s.event_rx.recv_timeout(end.saturating_duration_since(Instant::now())).map_err(|e|e.to_string())?;
            if let OnlineEvent::Disconnected(msg)=event {return Err(msg);}
            if check(&event){return Ok(event);}
        }
    }
    fn connected(s:&mut OnlineSession)->Result<AniProject,String>{
        let OnlineEvent::Connected(p,title,code)=wait(s,|e|matches!(e,OnlineEvent::Connected(..)))? else {unreachable!()};
        if !s.room_code.is_empty() {assert_eq!(code,s.room_code);}
        s.title=title;
        s.room_code=code;
        s.set_baseline(&p);
        Ok(p)
    }
    fn follow(s:OnlineSession,promoted:bool)->Result<OnlineSession,String>{
        let OnlineEvent::HostHandoff{address,project,title,room_code,limit,transfer,promote}=
            wait(&s,|e|matches!(e,OnlineEvent::HostHandoff{..}))? else {unreachable!()};
        assert_eq!(promote,promoted);
        let new=s.continue_room(address,project,title,room_code,limit,*transfer,"Guest".into(),7)?;
        assert_eq!(new.is_host,promoted);
        assert_eq!(new.room_code,s.room_code);
        Ok(new)
    }

    // Real encrypted endpoints, admission, editor stream and two changes of host.
    // Only the address lookup differs between loopback and the relay smoke test.
    fn exercise(local:bool)->Result<(),String>{
        assert!(OnlineSession::host_internet("Demo".into(),"123".into(),3,OnlineMode::Drawing,AniProject::default(),"A".into(),1).is_err());
        let pass=if local {"1234".into()} else {nonce()};
        let host=OnlineSession::host_internet("Demo".into(),pass.clone(),3,OnlineMode::Drawing,AniProject::default(),"A".into(),1)?;
        let end=Instant::now()+Duration::from_secs(35);
        let target=loop{
            if let Some(addr)=host.internet_invite.lock().unwrap().clone(){break addr;}
            for e in host.events(){if let OnlineEvent::Disconnected(msg)=e {return Err(msg);}}
            if Instant::now()>=end{return Err("No invitation".into());}
            thread::sleep(Duration::from_millis(20));
        };
        let link=crate::online_invite::make_invite(&target,&host.room_code,false)?;
        let join=|name:&str|OnlineSession::join_room(crate::online_invite::parse_invite(&link)?.address,
            pass.clone(),name.to_string(),7,OnlineMode::Drawing);
        let mut first=join("B")?;
        connected(&mut first)?;
        assert_eq!(first.room_code,host.room_code);
        assert_eq!(first.title,host.title);
        let mut second=join("C")?;
        let original=connected(&mut second)?;
        let id=second.member_id();
        assert!(id>first.member_id());
        assert!(second.allow_drawing(first.member_id(),false).is_err());
        host.change_member_name(id,"ضيف".into())?;
        host.allow_drawing(id,false)?;
        wait(&second,|e|matches!(e,OnlineEvent::Roster(r) if r.iter().any(|m|m.id==id && !m.can_draw && m.name=="ضيف")))?;
        assert!(!second.can_draw());
        let mut changed=original.clone();
        changed.layers[0].name="Changed".into();
        assert_eq!(second.viewer_restore(&changed).unwrap(),original);
        // Bypass the client's check. The host must independently reject this edit.
        second.outgoing.as_ref().unwrap().send(Packet::Edits{edits:project_sync::diff_projects(&original,&changed)?}).unwrap();
        let photo=base64::engine::general_purpose::STANDARD.encode([171u8;AVATAR_SIZE*AVATAR_SIZE*4]);
        let other=base64::engine::general_purpose::STANDARD.encode([20u8;AVATAR_SIZE*AVATAR_SIZE*4]);
        for data in [photo.clone(),other,String::new(),photo.clone()] {
            second.share_avatar(data.clone());
            wait(&first,|e|matches!(e,OnlineEvent::Photo{id:who,data:pic} if *who==id && *pic==data))?;
            assert!(!second.can_draw());
        }
        for data in [photo.clone(),String::new()]{
            host.share_avatar(data.clone());
            wait(&second,|e|matches!(e,OnlineEvent::Photo{id:0,data:pic} if *pic==data))?;
        }
        assert_eq!(host.host.as_ref().unwrap().peers.lock().unwrap()[&id].1.level,7);
        assert_eq!(host.host.as_ref().unwrap().project.lock().unwrap().layers[0].name,original.layers[0].name);
        assert!(host.handoff_before_leave()?);
        host.close();

        let next=follow(first,true)?;
        let mut guest=follow(second,false)?;
        assert_eq!(connected(&mut guest)?,original);
        assert_eq!(guest.member_id(),id);
        assert!(!guest.can_draw());
        wait(&next,|e|matches!(e,OnlineEvent::Roster(r) if r.iter().any(|m|m.id==id && m.avatar==photo && m.name=="ضيف" && !m.can_draw)))?;
        next.allow_drawing(id,true)?;
        wait(&guest,|e|matches!(e,OnlineEvent::Roster(r) if r.iter().any(|m|m.id==id && m.can_draw)))?;
        assert!(guest.can_draw());
        guest.sync_local_changes(&changed)?;
        wait(&next,|e|matches!(e,OnlineEvent::Edits(_)))?;
        assert!(next.handoff_before_leave()?);
        next.close();
        let last=follow(guest,true)?;
        assert_eq!(last.host.as_ref().unwrap().project.lock().unwrap().layers[0].name,"Changed");
        Ok(())
    }

    #[test]
    fn room_artists_receive_existing_keys_keep_selections_and_undo_independently()->Result<(),String>{
        let _guard=TRANSPORT.lock().unwrap_or_else(|e|e.into_inner());
        struct Reset;
        impl Drop for Reset{fn drop(&mut self){crate::internet::use_loopback(false);}}
        let _reset=Reset;
        crate::internet::use_loopback(true);
        let ctx=egui::Context::default();
        let mut doc=AniProject::default();
        doc.layers.push(doc.layers[0].clone());
        doc.total_frames=9;
        doc.layers[1].exposure_end=9;
        doc.layers[1].keyframes.entry(7).or_default().label="before".into();
        owned_layers::start(&mut doc);
        let host=OnlineSession::host_internet("Studio".into(),String::new(),4,OnlineMode::Animation,doc.clone(),"Host".into(),1)?;
        let end=Instant::now()+Duration::from_secs(30);
        let target=loop{
            if let Some(addr)=host.internet_invite.lock().unwrap().clone(){break addr;}
            assert!(Instant::now()<end);
            thread::sleep(Duration::from_millis(10));
        };
        let join=|name:&str|->Result<crate::StickApp,String>{
            let mut app=crate::StickApp::new(&ctx);
            app.config.sound_effects_enabled=false;
            app.workspace_mode=crate::WorkspaceMode::OnlineLobby;
            app.online_mode=OnlineMode::Animation;
            app.current_frame=5;
            app.project.onion_skin.enabled=true;
            app.online_session=Some(OnlineSession::join_room(target.clone(),String::new(),name.into(),1,app.online_mode)?);
            while !app.extras.joined{
                app.poll_online_events(&ctx);
                assert!(Instant::now()<end,"join timeout {}",app.online_message);
                thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(app.current_frame,1);
            assert_eq!(app.timeline_length,9);
            assert!(app.project.onion_skin.enabled);
            assert!(app.project.layers.iter().any(|l|l.keyframes.get(&7).is_some_and(|f|f.label=="before")));
            assert!(app.owns(app.active_layer_idx));
            Ok(app)
        };
        let mut a=join("a")?;
        let mut b=join("b")?;
        let sync=|a:&crate::StickApp|a.online_session.as_ref().unwrap().sync_local_changes(&a.project);
        let poll=|a:&mut crate::StickApp,b:&mut crate::StickApp,check:fn(&crate::StickApp)->bool|{
            loop{
                a.poll_online_events(&ctx);b.poll_online_events(&ctx);
                if check(a)&&check(b) && owned_layers::order(&a.project)==owned_layers::order(&b.project){return;}
                assert!(Instant::now()<end,"clients diverged {:?} {:?}",owned_layers::order(&a.project),owned_layers::order(&b.project));
                thread::sleep(Duration::from_millis(8));
            }
        };
        sync(&a)?;sync(&b)?;
        poll(&mut a,&mut b,|a|a.project.layers.len()==4);
        let other=b.project.layers[b.active_layer_idx].clone();
        a.extend_layer_tail(24);
        sync(&a)?;
        poll(&mut a,&mut b,|app|app.timeline_length==25 && app.project.layers.iter().any(|l|l.end_frame()==25));
        assert_eq!(b.project.layers[b.active_layer_idx],other);
        assert!(b.project.layers[b.active_layer_idx].exposure_at(2).is_none());
        assert!(b.extend_current_frame());
        sync(&b)?;
        poll(&mut a,&mut b,|app|app.project.layers.iter().any(|l|l.end_frame()==2));
        a.undo();sync(&a)?;
        poll(&mut a,&mut b,|app|app.timeline_length==9 && app.project.layers.iter().all(|l|l.end_frame()<=9));
        assert_eq!(b.project.layers[b.active_layer_idx].end_frame(),2);
        assert_eq!(host.host.as_ref().unwrap().project.lock().unwrap().total_frames,9);
        b.undo();sync(&b)?;
        poll(&mut a,&mut b,|app|app.project.layers.iter().filter(|l|l.end_frame()==1).count()==3);
        let edit=|a:&mut crate::StickApp,name:&str|{
            assert!(a.owns(a.active_layer_idx));
            a.save_undo_state();
            a.project.layers[a.active_layer_idx].keyframes.entry(9).or_default().label=name.into();
        };
        edit(&mut a,"left");edit(&mut b,"right");sync(&a)?;sync(&b)?;
        poll(&mut a,&mut b,|a|a.project.layers.iter().filter(|l|l.keyframes.contains_key(&9)).count()==2);
        a.undo();sync(&a)?;
        poll(&mut a,&mut b,|a|a.project.layers.iter().filter_map(|l|l.keyframes.get(&9)).map(|f|f.label.as_str()).eq(["right"]));
        // The same timeline selection used by Ctrl+C must travel as one edit.
        let layer=b.active_layer_idx;
        let cel=|frame|crate::advanced_timeline::CelAddress{layer,frame};
        b.timeline_delete_focus=true;
        b.current_frame=9;
        b.advanced_selected_cels=vec![cel(9),cel(1)];
        b.copy_art(false);
        b.seek_timeline(layer,12);
        b.paste_art();
        sync(&b)?;
        poll(&mut a,&mut b,|app|app.project.layers.iter().any(|l|l.keyframes.contains_key(&12)
            && l.keyframes.get(&13).is_some_and(|f|f.label=="right")));
        let other=b.project.layers.iter().position(|l|owned_layers::owner(l.room_key)==0).unwrap();
        let before=b.project.clone();
        b.paste_frame(other,8);
        assert_eq!(b.project,before);
        b.undo();sync(&b)?;
        poll(&mut a,&mut b,|app|app.timeline_length==9 && app.project.layers.iter().all(|l|l.end_frame()<=9));
        let id=b.online_session.as_ref().unwrap().member_id();
        host.allow_reorder(id,false)?;
        while b.online_session.as_ref().unwrap().can_reorder(){
            assert!(Instant::now()<end);
            thread::sleep(Duration::from_millis(8));
        }
        let i=b.active_layer_idx;
        b.project.layers.swap(i,i+1);
        assert!(sync(&b).is_err());
        b.project.layers.swap(i,i+1);
        let host_index=b.project.layers.iter().position(|l|owned_layers::owner(l.room_key)==0).unwrap();
        b.project.layers[host_index].name="tamper".into();
        assert!(sync(&b).is_err());
        b.online_session.as_ref().unwrap().request_refresh();
        poll(&mut a,&mut b,|a|a.project.layers.iter().all(|l|l.name!="tamper"));
        assert!(b.project.onion_skin.enabled);
        // A periodic check repairs lost peer data without overwriting my
        // active cel, my undo stack, or any local display preferences.
        let my_history=a.undo_stack.len();
        let own=a.project.layers[a.active_layer_idx].clone();
        let other_index=a.project.layers.iter().position(|l|owned_layers::owner(l.room_key)==id).unwrap();
        a.project.layers[other_index].keyframes.remove(&9);
        a.online_session.as_mut().unwrap().last_probe=Instant::now()-Duration::from_secs(61);
        poll(&mut a,&mut b,|app|app.project.layers.iter().any(|l|l.keyframes.get(&9).is_some_and(|k|k.label=="right")));
        assert_eq!(a.project.layers[a.active_layer_idx],own);
        assert_eq!(a.undo_stack.len(),my_history);
        assert!(a.online_session.as_ref().unwrap().switch_mode(OnlineMode::Drawing).is_err());
        host.switch_mode(OnlineMode::Drawing)?;
        poll(&mut a,&mut b,|app|app.workspace_mode==crate::WorkspaceMode::DrawingOnly);
        assert_eq!(host.host.as_ref().unwrap().listing(target.clone(),0).mode,OnlineMode::Drawing);
        host.switch_mode(OnlineMode::Animation)?;
        poll(&mut a,&mut b,|app|app.workspace_mode==crate::WorkspaceMode::AnimationStudio);
        let a_id=a.online_session.as_ref().unwrap().member_id();
        let audio=voice::test_receiver(b.online_session.as_ref().unwrap());
        assert!(!a.online_session.as_ref().unwrap().mic());
        let voice_data=voice::test_voice();
        let sample=||Packet::Voice{id:9999,body:voice_data.clone(),queued:Instant::now()};
        let send_sample=||a.online_session.as_ref().unwrap().outgoing.as_ref().unwrap().send(sample()).unwrap();
        send_sample();
        let (sender,data,_)=audio.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(sender,a_id);
        assert_eq!(data,voice::test_bytes(&voice_data));
        host.moderate(a_id,control::Action::Mute(true))?;
        thread::sleep(Duration::from_millis(35));
        send_sample();
        assert!(audio.recv_timeout(Duration::from_millis(220)).is_err());
        host.moderate(a_id,control::Action::Mute(false))?;
        assert!(a.online_session.as_ref().unwrap().moderate(0,control::Action::Mute(true)).is_err());
        assert!(host.host.as_ref().unwrap().moderate(a_id,id,control::Action::Kick).is_err());
        host.moderate(a_id,control::Action::Moderator(true))?;
        poll(&mut a,&mut b,|app|!app.online_session.as_ref().unwrap().rules.moderators.is_empty());
        a.online_session.as_ref().unwrap().moderate(0,control::Action::Mute(true))?;
        poll(&mut a,&mut b,|app|app.online_session.as_ref().unwrap().rules.muted.contains(&0));
        host.moderate(0,control::Action::Mute(false))?;
        poll(&mut a,&mut b,|app|app.online_session.as_ref().unwrap().rules.muted.is_empty());
        let key=b.project.layers[b.active_layer_idx].room_key;
        assert!(a.online_session.as_ref().unwrap().remove_layer(key).is_err());
        host.remove_layer(key)?;
        poll(&mut a,&mut b,|app|app.project.layers.len()==3);
        assert!(!b.project.layers.iter().any(|l|l.room_key==key));
        assert!(b.undo_stack.iter().all(|s|!owned_layers::order(&s.project).contains(&key)));
        host.moderate(id,control::Action::Block{seconds:120,reason:"سبب الاختبار".into()})?;
        while b.online_session.is_some(){
            b.poll_online_events(&ctx);assert!(Instant::now()<end);thread::sleep(Duration::from_millis(8));
        }
        assert!(b.online_message.contains("سبب الاختبار"));
        let mut rejoin=OnlineSession::join_room(target,String::new(),"again".into(),1,OnlineMode::Animation)?;
        assert!(connected(&mut rejoin).unwrap_err().contains("سبب الاختبار"));
        let mut editor=crate::StickApp::new(&ctx);
        editor.project=doc;
        editor.online_session=Some(host);
        editor.workspace_mode=crate::WorkspaceMode::AnimationStudio;
        editor.poll_online_events(&ctx);
        editor.continue_offline()?;
        assert!(editor.online_session.is_none());
        assert!(editor.project.layers.iter().all(|l|l.room_key==0));
        assert_eq!(editor.project.layers.len(),3);
        assert_eq!(editor.project.layers.iter().filter(|l|l.end_frame()==9).count(),1);
        while a.online_session.is_some(){
            a.poll_online_events(&ctx);assert!(Instant::now()<end);thread::sleep(Duration::from_millis(8));
        }
        Ok(())
    }

    #[test]
    fn protected_full_room_requires_explicit_consent_and_attributes_chat() -> Result<(),String> {
        let _lock=TRANSPORT.lock().unwrap_or_else(|e|e.into_inner());
        struct Reset;
        impl Drop for Reset {fn drop(&mut self){crate::internet::use_loopback(false);}}
        let _reset=Reset;
        crate::internet::use_loopback(true);
        let mode=OnlineMode::Drawing;
        let host=OnlineSession::host_internet("Studio".into(),"pass".into(),2,mode,AniProject::default(),"Host".into(),1)?;
        let end=Instant::now()+Duration::from_secs(5);
        let target=loop{
            if let Some(addr)=host.internet_invite.lock().unwrap().clone(){break addr;}
            assert!(Instant::now()<end);
            thread::sleep(Duration::from_millis(10));
        };
        let mut artist=OnlineSession::join_room(target.clone(),"pass".into(),"رسام".into(),2,mode)?;
        connected(&mut artist)?;
        for (pass,reason) in [("wrong","Incorrect room password"),("pass","Room is full")]{
            let mut rejected=OnlineSession::join_room(target.clone(),pass.into(),"Anon".into(),1,mode)?;
            assert_eq!(connected(&mut rejected).unwrap_err(),reason);
        }
        let knock=|allowed|->Result<OnlineSession,String>{
            let guest=OnlineSession::request_visit(target.clone(),"ضيف".into(),1,mode)?;
            let OnlineEvent::Visit(visit)=wait(&host,|e|matches!(e,OnlineEvent::Visit(_)))? else{unreachable!()};
            assert_eq!(visit.name,"ضيف");
            assert!(guest.events().is_empty());
            visit.reply.send(allowed).unwrap();
            Ok(guest)
        };
        let mut denied=knock(false)?;
        assert_eq!(connected(&mut denied).unwrap_err(),"Visit not approved");
        let mut guest=knock(true)?;
        connected(&mut guest)?;
        assert!(!guest.can_draw());
        let mut extra=OnlineSession::request_visit(target.clone(),"Other".into(),1,mode)?;
        assert_eq!(connected(&mut extra).unwrap_err(),"Visit not approved");
        let msg="مرحبا Stick 🎨".to_string();
        assert!(guest.send_chat(msg.clone()));
        for client in [&host,&artist,&guest]{
            let OnlineEvent::Chat(line)=wait(client,|e|matches!(e,OnlineEvent::Chat(_)))? else{unreachable!()};
            assert_eq!(line.text,msg);
            assert_eq!(line.name,"ضيف");
            assert_eq!(line.id,guest.member_id());
        }
        assert!(host.send_chat("Hello 👋".into()));
        let OnlineEvent::Chat(line)=wait(&guest,|e|matches!(e,OnlineEvent::Chat(_)))? else {unreachable!()};
        assert_eq!((line.id,line.name,line.text),(0,"Host".into(),"Hello 👋".into()));
        assert!(!guest.send_chat("x".repeat(401)));
        let who=guest.member_id();
        guest.request_moderator()?;
        wait(&host,|e|matches!(e,OnlineEvent::ModeratorRequest(id) if *id==who))?;
        assert!(guest.moderate(0,control::Action::Mute(true)).is_err());
        host.moderate(who,control::Action::Moderator(true))?;
        let OnlineEvent::Rules(rules)=wait(&guest,|e|matches!(e,OnlineEvent::Rules(r) if r.moderators.contains(&who)))? else {unreachable!()};
        guest.rules=rules;
        guest.moderate(0,control::Action::Mute(true))?;
        guest.moderate(artist.member_id(),control::Action::Draw(false))?;
        wait(&host,|e|matches!(e,OnlineEvent::Rules(r) if r.muted.contains(&0)))?;
        wait(&artist,|e|matches!(e,OnlineEvent::Roster(r) if r.iter().any(|p|p.id==artist.member_id() && !p.can_draw)))?;
        guest.moderate(artist.member_id(),control::Action::Reorder(false))?;
        wait(&artist,|e|matches!(e,OnlineEvent::Roster(r) if r.iter().any(|p|p.id==artist.member_id() && !p.can_reorder)))?;
        guest.moderate(artist.member_id(),control::Action::Draw(true))?;
        wait(&artist,|e|matches!(e,OnlineEvent::Roster(r) if r.iter().any(|p|p.id==artist.member_id() && p.can_draw)))?;
        host.moderate(who,control::Action::Moderator(false))?;
        // A stale client still has its old local role. The host must reject it.
        guest.moderate(artist.member_id(),control::Action::Kick)?;
        wait(&guest,|e|matches!(e,OnlineEvent::ControlError(_)))?;
        assert!(artist.can_draw());
        host.allow_drawing(guest.member_id(),true)?;
        wait(&guest,|e|matches!(e,OnlineEvent::Roster(r) if r.iter().any(|p|p.id==guest.member_id() && p.can_draw)))?;
        assert!(guest.can_draw());
        let ctx=egui::Context::default();
        let mut editor=crate::StickApp::new(&ctx);
        editor.workspace_mode=crate::WorkspaceMode::DrawingOnly;
        editor.online_session=Some(host);
        editor.has_unsaved_changes=true;
        editor.departure.request(&ctx);
        editor.poll_departure(&ctx);
        assert!(editor.workspace_mode==crate::WorkspaceMode::Launcher && !editor.allow_close);
        assert!(editor.has_unsaved_changes && editor.online_session.is_none());
        assert!(editor.departure.finish()?);
        let OnlineEvent::HostHandoff{promote,transfer,..}=wait(&artist,|e|matches!(e,OnlineEvent::HostHandoff{..}))? else {unreachable!()};
        assert!(promote && transfer.seats.is_empty());
        Ok(())
    }

    #[test]
    fn open_room_live_ink_then_interleaved_undo_and_redo() -> Result<(),String> {
        let _lock=TRANSPORT.lock().unwrap_or_else(|e|e.into_inner());
        struct Reset;
        impl Drop for Reset {fn drop(&mut self){crate::internet::use_loopback(false);}}
        let _reset=Reset;
        crate::internet::use_loopback(true);
        let host=OnlineSession::host_internet("Studio".into(),String::new(),3,OnlineMode::Drawing,AniProject::default(),"A".into(),1)?;
        let end=Instant::now()+Duration::from_secs(5);
        let target=loop{
            if let Some(addr)=host.internet_invite.lock().unwrap().clone(){break addr;}
            assert!(Instant::now()<end);
            thread::sleep(Duration::from_millis(10));
        };
        let ctx=egui::Context::default();
        let connect=|name:&str|->Result<crate::StickApp,String>{
            let mut session=OnlineSession::join_room(target.clone(),String::new(),name.into(),1,OnlineMode::Drawing)?;
            let mut app=crate::StickApp::new(&ctx);
            app.config.sound_effects_enabled=false;
            app.replace_document(connected(&mut session)?);
            app.online_session=Some(session);
            Ok(app)
        };
        let mut alice=connect("B")?;
        let mut bob=connect("C")?;
        let draw=|app:&mut crate::StickApp,x:f32|{
            app.save_undo_state();
            let mut stroke:Stroke=serde_json::from_str("{}").unwrap();
            stroke.points.push(crate::project::StrokePoint{x,y:5.,pressure:1.});
            let marks=&mut app.project.layers[0].keyframes.get_mut(&1).unwrap().strokes;
            crate::online_ink::identify(marks,std::slice::from_mut(&mut stroke));
            marks.push(stroke);
        };
        let sync=|app:&crate::StickApp|app.online_session.as_ref().unwrap().sync_local_changes(&app.project);
        let expect=|app:&mut crate::StickApp,want:&[f32]|{
            let end=Instant::now()+Duration::from_secs(4);
            loop{
                app.poll_online_events(&ctx);
                let have:Vec<_>=app.project.layers[0].keyframes[&1].strokes.iter().map(|s|s.points[0].x).collect();
                if have==want {return;}
                assert!(Instant::now()<end,"received {have:?}, expected {want:?}");
                thread::sleep(Duration::from_millis(5));
            }
        };
        let active:Stroke=serde_json::from_str(r#"{"points":[{"x":2,"y":3,"pressure":1}]}"#).unwrap();
        alice.online_session.as_mut().unwrap().update_ink(0,0,1,Some(&active));
        wait(&host,|e|matches!(e,OnlineEvent::Sketch{preview:Some(_),..}))?;
        wait(bob.online_session.as_ref().unwrap(),|e|matches!(e,OnlineEvent::Sketch{preview:Some(_),..}))?;
        assert!(host.host.as_ref().unwrap().project.lock().unwrap().layers[0].keyframes[&1].strokes.is_empty());
        alice.online_session.as_mut().unwrap().update_ink(0,0,1,None);
        wait(&host,|e|matches!(e,OnlineEvent::Sketch{preview:None,..}))?;
        draw(&mut alice,1.);sync(&alice)?;expect(&mut bob,&[1.]);
        draw(&mut bob,2.);sync(&bob)?;expect(&mut alice,&[1.,2.]);
        draw(&mut alice,3.);sync(&alice)?;expect(&mut bob,&[1.,2.,3.]);
        alice.undo();sync(&alice)?;expect(&mut bob,&[1.,2.]);
        alice.undo();sync(&alice)?;expect(&mut bob,&[2.]);
        draw(&mut bob,4.);sync(&bob)?;expect(&mut alice,&[2.,4.]);
        alice.redo();sync(&alice)?;expect(&mut bob,&[1.,2.,4.]);
        bob.undo();sync(&bob)?;expect(&mut alice,&[1.,2.]);
        bob.undo();sync(&bob)?;expect(&mut alice,&[1.]);
        assert_eq!(alice.project,bob.project);
        assert_eq!(alice.project,*host.host.as_ref().unwrap().project.lock().unwrap());
        Ok(())
    }

    #[test]
    fn encrypted_room_two_successions_avatar_permissions_and_edits(){
        let _lock=TRANSPORT.lock().unwrap_or_else(|e|e.into_inner());
        struct Reset;
        impl Drop for Reset {fn drop(&mut self){crate::internet::use_loopback(false);}}
        let _reset=Reset;
        crate::internet::use_loopback(true);
        exercise(true).unwrap();
    }

    #[test]
    fn relay_smoke_on_ci(){
        if std::env::var_os("GITHUB_ACTIONS").is_none() && std::env::var_os("STICK_TEST_RELAY").is_none() {return;}
        // Relay reachability is environment-dependent. Report it separately
        // from the required loopback test above. Only synthetic data is sent.
        let _lock=TRANSPORT.lock().unwrap_or_else(|e|e.into_inner());
        let outcome=exercise(false);
        let _=writeln!(std::io::stdout(),"Stick external relay exercise: {outcome:?}");
    }
}

// Collapse obsolete cursor/sketch samples only within contiguous runs.
// Preserve every reliable edit and all roster, permission and clear boundaries.
fn compact_live_events(events:&mut Vec<OnlineEvent>){
    if events.len()<2{return;}
    let mut latest=std::collections::HashSet::new();
    events.reverse();
    events.retain(|event|match event{
        OnlineEvent::Sketch{id,preview:Some(_)}=>latest.insert((*id,true)),
        OnlineEvent::Cursor{id,position:Some(_),..}=>latest.insert((*id,false)),
        _=>{latest.clear();true}
    });
    events.reverse();
}
#[test]
fn outbound_backlog_replaces_positions_without_crossing_a_reliable_message() {
    let cursor=|id,x|Packet::ParticipantPointer{id,position:Some(CursorPosition{x,y:1.,frame:2})};
    let mut packets=(0..500).map(|k|cursor(1,k as f32)).collect::<Vec<_>>();
    packets.extend([cursor(2,5.),cursor(1,500.),Packet::ParticipantPointer{id:1,position:None},
        cursor(1,6.),Packet::Order(vec![3]),cursor(1,7.),cursor(1,8.),Packet::Goodbye]);
    compact_live_packets(&mut packets);
    assert!(matches!(packets.as_slice(),[
        Packet::ParticipantPointer{id:2,..},Packet::ParticipantPointer{id:1,position:Some(CursorPosition{x:500.,..})},
        Packet::ParticipantPointer{position:None,..}, Packet::ParticipantPointer{position:Some(CursorPosition{x:6.,..}),..},
        Packet::Order(_),Packet::ParticipantPointer{position:Some(CursorPosition{x:8.,..}),..},Packet::Goodbye]));
}
#[test]
fn preview_backlog_respects_control_and_clear_boundaries(){
    let s=crate::build_geometric_stroke(crate::GeometricShapeKind::StraightLine,egui::pos2(0.,0.),egui::pos2(9.,8.),[4,5,6,255],4.);
    let preview=crate::live_ink::Sender::default().next(0,0,1,Some(&s),Instant::now()).unwrap();
    let ink=|id|OnlineEvent::Sketch{id,preview:preview.clone()};
    let mut v=vec![ink(1),ink(1),ink(2),ink(1),OnlineEvent::Members(2),ink(1),ink(1),OnlineEvent::Sketch{id:1,preview:None},ink(1)];
    compact_live_events(&mut v);
    assert!(matches!(v.as_slice(),[OnlineEvent::Sketch{id:2,..},OnlineEvent::Sketch{id:1,..},OnlineEvent::Members(2),
        OnlineEvent::Sketch{id:1,..},OnlineEvent::Sketch{id:1,preview:None},OnlineEvent::Sketch{id:1,..}]));
}
