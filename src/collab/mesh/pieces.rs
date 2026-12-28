//! Content-defined boundaries allow unchanged regions to survive an insertion.
//! Only data that arrived as a public room snapshot is cached, never user files.
use super::*;
use iroh::endpoint::{RecvStream, SendStream};
type Hash = [u8; 32];
const STEP: usize = 96 * 1024;
const MAX_BLOCK: usize = STEP + 2048;
const MIN: usize = 24 * 1024;
#[derive(Default)]
pub(in crate::collab) struct Cache {
    blocks: HashMap<Hash, Arc<[u8]>>,
    grants: HashMap<u64, (Instant, HashSet<Hash>)>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(in crate::collab) struct Bundle {
    id: u64,
    draw: bool,
    title: String,
    code: String,
    nodes: Vec<Node>,
    index: Vec<(Hash, usize)>,
}
fn pack(project: &AniProject) -> Option<Vec<Vec<u8>>> {
    let bytes = serde_json::to_vec(project).ok()?;
    if !(MIN * 2..=MAX_EXPANDED).contains(&bytes.len()) {
        return None;
    }
    let mut out = vec![];
    let mut cursor = 0;
    let mut size = 0;
    while cursor < bytes.len() {
        let end = (cursor + STEP).min(bytes.len());
        let mut hash = 0u32;
        let mut boundary = end;
        for (i, &v) in bytes[cursor..end].iter().enumerate().skip(MIN) {
            hash = hash
                .wrapping_shl(1)
                .wrapping_add(u32::from(v).wrapping_mul(0x9e3779b9));
            if hash & 0x7fff == 0 {
                boundary = cursor + i;
                break;
            }
        }
        let data = zstd::bulk::compress(&bytes[cursor..boundary], 1).ok()?;
        size += data.len();
        if data.len() > MAX_BLOCK || size > MAX_PACKET {
            return None;
        }
        out.push(data);
        cursor = boundary;
    }
    Some(out)
}
fn good(bytes: &[u8], (hash, len): &(Hash, usize)) -> bool {
    bytes.len() == *len && Hash::from(Sha256::digest(bytes)) == *hash
}
fn valid(index: &[(Hash, usize)]) -> bool {
    !index.is_empty()
        && index.len() <= MAX_EXPANDED / MIN + 1
        && index.iter().all(|(_, n)| (1..=MAX_BLOCK).contains(n))
        && index.iter().map(|v| v.1).sum::<usize>() <= MAX_PACKET
}
pub(in crate::collab) fn send_welcome(
    host: &HostShared,
    stream: &mut TcpStream,
    packet: &Packet,
) -> io::Result<()> {
    let Packet::Welcome {
        project,
        id,
        can_draw,
        title,
        room_code,
    } = packet
    else {
        return packet_write(stream, packet);
    };
    let Some(parts) = pack(project) else {
        return packet_write(stream, packet);
    };
    let index: Vec<(Hash, usize)> = parts
        .iter()
        .map(|b| (Sha256::digest(b).into(), b.len()))
        .collect();
    let nodes = {
        let peers = host
            .peers
            .lock()
            .map_err(|_| io::Error::other("Room closed"))?;
        if !peers.contains_key(id) {
            return Err(io::Error::other("Left room"));
        }
        // A slow uplink must not seed a new guest. Without a host probe
        // yet, fetch still requires a fresh direct ping before any payload.
        let mut nodes = members(&peers);
        nodes.retain(|n| {
            n.id == *id
                || peers[&n.id]
                    .2
                    .probe
                    .as_ref()
                    .and_then(|q| q.value(Instant::now()))
                    .is_none_or(|ms| ms <= MAX_RTT)
        });
        for n in &nodes {
            if n.id != *id {
                let _ = peers[&n.id]
                    .0
                    .send(Packet::Permit(*id, index.iter().map(|v| v.0).collect()));
            }
        }
        nodes
    };
    packet_write(
        stream,
        &Packet::Bundle(Bundle {
            id: *id,
            draw: *can_draw,
            title: title.clone(),
            code: room_code.clone(),
            nodes,
            index,
        }),
    )?;
    let deadline = Some(Instant::now() + Duration::from_secs(12));
    let Packet::Need(indices) = read_packet(stream, &host.running, 16 * 1024, deadline)? else {
        return Err(io::Error::other("Expected missing pieces"));
    };
    if indices.len() > parts.len()
        || indices.windows(2).any(|a| a[0] >= a[1])
        || indices.last().is_some_and(|&i| i >= parts.len())
    {
        return Err(io::Error::other("Bad indices"));
    }
    for i in indices {
        if !host.running.load(Ordering::Relaxed)
            || !host.peers.lock().is_ok_and(|p| p.contains_key(id))
        {
            return Err(io::Error::other("Room closed"));
        }
        stream.write_all(&parts[i])?;
    }
    Ok(())
}
impl Mesh {
    pub(in crate::collab) fn grant(&self, id: u64, hashes: Vec<Hash>) {
        if self.cap == 0
            || hashes.len() > MAX_EXPANDED / MIN + 1
            || !self.state.lock().unwrap().nodes.contains_key(&id)
        {
            return;
        }
        let mut c = self.cache.lock().unwrap();
        c.grants
            .retain(|_, (t, _)| t.elapsed() < Duration::from_secs(10));
        if c.grants.len() < MAX_MEMBERS {
            c.grants
                .insert(id, (Instant::now(), hashes.into_iter().collect()));
        }
    }
    pub(super) async fn serve_pieces(
        &self,
        id: u64,
        channel: Connection,
        mut send: SendStream,
        mut recv: RecvStream,
    ) {
        let Ok(keys) = recv.read_to_end(32 * (MAX_EXPANDED / MIN + 1)).await else {
            return;
        };
        if keys.is_empty() || keys.len() % 32 != 0 || !self.attached(id, &channel) {
            return;
        }
        let blocks = {
            let mut c = self.cache.lock().unwrap();
            let Some((since, permitted)) = c.grants.remove(&id) else {
                return;
            };
            if since.elapsed() > Duration::from_secs(10) {
                return;
            }
            keys.as_chunks::<32>()
                .0
                .iter()
                .map(|h| {
                    if permitted.contains(h) {
                        c.blocks.get(h).cloned()
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
        };
        for block in blocks {
            if !self.attached(id, &channel) {
                return;
            }
            let bytes = block.as_deref().unwrap_or_default();
            if send
                .write_all(&(bytes.len() as u32).to_be_bytes())
                .await
                .is_err()
            {
                return;
            }
            for segment in bytes.chunks(8192) {
                while !self.spend(segment.len(), true) {
                    sleep(Duration::from_millis(25)).await;
                }
                if !self.attached(id, &channel) || send.write_all(segment).await.is_err() {
                    return;
                }
                self.sent.fetch_add(segment.len() as u64, Ordering::Relaxed);
            }
        }
        let _ = send.finish();
    }
    async fn fetch(&self, index: &[(Hash, usize)], parts: &mut [Vec<u8>], running: &AtomicBool) {
        let begin = Instant::now();
        let mut channels = vec![];
        while running.load(Ordering::Relaxed) && begin.elapsed() < Duration::from_millis(1700) {
            let ready = {
                let m = self.state.lock().unwrap();
                let mut routes: Vec<_> = m.links.values().filter(|l| l.viable(MAX_RTT)).collect();
                routes.sort_by_key(|l| l.ping);
                channels = routes.into_iter().map(|l| l.conn.clone()).collect();
                !channels.is_empty()
                    && (channels.len() + 1 >= m.nodes.len()
                        || begin.elapsed() > Duration::from_millis(1100))
            };
            if ready {
                break;
            }
            sleep(Duration::from_millis(30)).await;
        }
        if channels.is_empty() || !running.load(Ordering::Relaxed) {
            return;
        }
        let n = channels.len();
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        for (slot, c) in channels.into_iter().enumerate() {
            let group: Vec<_> = index
                .iter()
                .copied()
                .enumerate()
                .skip(slot)
                .step_by(n)
                .collect();
            if group.is_empty() {
                continue;
            }
            let tx = tx.clone();
            tokio::spawn(async move {
                let Ok((mut send, mut recv)) = c.open_bi().await else {
                    return;
                };
                let keys: Vec<_> = group.iter().flat_map(|v| v.1 .0).collect();
                if send.write_all(&keys).await.is_err() || send.finish().is_err() {
                    return;
                }
                for (i, key) in group {
                    let mut len = [0u8; 4];
                    if recv.read_exact(&mut len).await.is_err() {
                        return;
                    }
                    let len = u32::from_be_bytes(len) as usize;
                    if len == 0 {
                        continue;
                    }
                    if len != key.1 {
                        return;
                    }
                    let mut bytes = vec![0; len];
                    if recv.read_exact(&mut bytes).await.is_err() || !good(&bytes, &key) {
                        return;
                    }
                    if tx.send((i, bytes)).await.is_err() {
                        return;
                    }
                }
            });
        }
        drop(tx);
        while let Some((i, bytes)) = rx.recv().await {
            self.received
                .fetch_add(bytes.len() as u64, Ordering::Relaxed);
            parts[i] = bytes;
        }
    }
    pub(in crate::collab) fn receive(
        &self,
        b: Bundle,
        stream: &mut TcpStream,
        running: &AtomicBool,
    ) -> Result<Packet, String> {
        if self.cap == 0
            || !valid(&b.index)
            || b.nodes.len() > MAX_MEMBERS
            || b.id == 0
            || b.id >= 1_000_000_000
        {
            return Err("Invalid room manifest".into());
        }
        let sources = b.nodes.len() > 1;
        self.roster(b.id, b.nodes, None);
        let mut parts = vec![vec![]; b.index.len()];
        if sources {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(async {
                    let _ = timeout(
                        Duration::from_secs(4),
                        self.fetch(&b.index, &mut parts, running),
                    )
                    .await;
                });
            }
        }
        let missing = parts
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.is_empty().then_some(i))
            .collect();
        packet_write(stream, &Packet::Need(missing)).map_err(|e| e.to_string())?;
        let deadline = Some(Instant::now() + Duration::from_secs(55));
        let mut raw = Vec::new();
        let mut blocks = HashMap::new();
        for (mut data, key) in parts.into_iter().zip(&b.index) {
            if data.is_empty() {
                data.resize(key.1, 0);
                read_exact_running(stream, &mut data, running, deadline)
                    .map_err(|e| e.to_string())?;
            }
            if !good(&data, key) {
                return Err("Invalid room block".into());
            }
            let part = zstd::bulk::decompress(&data, STEP).map_err(|e| e.to_string())?;
            if raw.len() + part.len() > MAX_EXPANDED {
                return Err("Oversized project".into());
            }
            raw.extend_from_slice(&part);
            blocks.insert(key.0, Arc::from(data));
        }
        let project = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
        self.cache.lock().unwrap().blocks = blocks;
        Ok(Packet::Welcome {
            project,
            id: b.id,
            can_draw: b.draw,
            title: b.title,
            room_code: b.code,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verifies_content_and_bounds_before_accepting_chunks() {
        let key = (Sha256::digest(b"abc").into(), 3);
        assert!(good(b"abc", &key) && !good(b"aba", &key) && !good(b"abc0", &key));
        assert!(valid(&[key]) && !valid(&[]) && !valid(&[(key.0, usize::MAX)]));
    }
}
