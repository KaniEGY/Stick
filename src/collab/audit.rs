//! Small periodic consistency probes. Only a mismatched client requests a
//! correction. Its local settings, unfinished drawing and undo stay local.
use super::*;
pub(super) fn fingerprint(mut p: AniProject) -> Option<[u8; 32]> {
    p = public_project(p);
    p.onion_skin = Default::default();
    p.xp_credited_frames.clear();
    p.pose_guide = Default::default();
    for l in &mut p.layers {
        l.visible = true;
        l.xp_first_paint_rewarded = false;
    }
    let symbols: std::collections::BTreeMap<_, _> =
        std::mem::take(&mut p.library_symbols).into_iter().collect();
    let mut digest = Sha256::new();
    serde_json::to_writer(&mut digest, &(p, symbols)).ok()?;
    Some(digest.finalize().into())
}
fn merge(p: &mut AniProject, source: &AniProject, id: u64) {
    let visibility: HashMap<_, _> = p.layers.iter().map(|l| (l.room_key, l.visible)).collect();
    let skin = p.onion_skin.clone();
    let pose = p.pose_guide.clone();
    let xp = std::mem::take(&mut p.xp_credited_frames);
    owned_layers::personal(source, p, id, false);
    for l in &mut p.layers {
        if let Some(&v) = visibility.get(&l.room_key) {
            l.visible = v;
        }
    }
    p.onion_skin = skin;
    p.xp_credited_frames = xp;
    p.pose_guide = pose;
}
impl OnlineSession {
    pub(crate) fn reconcile(&self, p: &mut AniProject, source: &AniProject) {
        let id = self.member_id();
        merge(p, source, id);
        if let Some(base) = self.baseline.lock().unwrap().as_mut() {
            merge(base, source, id);
        }
    }
    pub(crate) fn audit_if_due(&mut self, p: &AniProject) {
        self.probe_guests(Instant::now());
        if self.last_probe.elapsed() < Duration::from_secs(60)
            || !owned_layers::protected(p)
            || self.member_id() == u64::MAX
        {
            return;
        }
        self.last_probe = Instant::now();
        let here = p.clone();
        let host = self.host.clone();
        let tx = self.outgoing.clone();
        thread::spawn(move || {
            let Some(local) = fingerprint(here) else {
                return;
            };
            if let Some(h) = host {
                let snapshot = h.project.lock().unwrap().clone();
                if fingerprint(snapshot) != Some(local) {
                    let _gate = h.edit_order.lock().unwrap();
                    let _ = h
                        .events
                        .send(OnlineEvent::Repair(h.project.lock().unwrap().clone()));
                }
            } else if let Some(tx) = tx {
                let _ = tx.send(Packet::Audit(local));
            }
        });
    }
}
// Handle periodic checks away from the TCP reader. An entire room checking
// in at once needs one hash and a bounded set of pending requests.
#[derive(Default)]
pub(super) struct Batch {
    active: bool,
    pending: HashMap<u64, [u8; 32]>,
}
impl Batch {
    fn enqueue(&mut self, id: u64, hash: [u8; 32]) -> bool {
        if self.pending.len() >= MAX_MEMBERS + 1 && !self.pending.contains_key(&id) {
            return false;
        }
        self.pending.insert(id, hash);
        !std::mem::replace(&mut self.active, true)
    }
    fn drain(&mut self) -> Option<HashMap<u64, [u8; 32]>> {
        if self.pending.is_empty() {
            self.active = false;
            return None;
        }
        Some(std::mem::take(&mut self.pending))
    }
}
impl HostShared {
    pub(super) fn check_guest(self: &Arc<Self>, id: u64, stamp: [u8; 32]) {
        if !self.protected || !self.audits.lock().is_ok_and(|mut a| a.enqueue(id, stamp)) {
            return;
        }
        let host = self.clone();
        let job = thread::Builder::new()
            .name("Stick room checks".into())
            .spawn(move || {
                thread::sleep(Duration::from_millis(75));
                while host.running.load(Ordering::Acquire)
                    && !host.transferring.load(Ordering::Acquire)
                {
                    let Some(batch) = host.audits.lock().ok().and_then(|mut a| a.drain()) else {
                        return;
                    };
                    let Ok(copy) = host.project.lock().map(|p| p.clone()) else {
                        return;
                    };
                    let Some(digest) = fingerprint(copy) else {
                        continue;
                    };
                    let repair: Vec<_> = batch
                        .into_iter()
                        .filter(|(_, hash)| *hash != digest)
                        .map(|(id, _)| id)
                        .collect();
                    if repair.is_empty() {
                        continue;
                    }
                    // Re-read after checking. No changes that came in while hashing
                    // can be rolled back by a stale correction.
                    let Ok(_order) = host.edit_order.lock() else {
                        return;
                    };
                    if !host.running.load(Ordering::Acquire)
                        || host.transferring.load(Ordering::Acquire)
                    {
                        return;
                    }
                    let Ok(fresh) = host.project.lock().map(|p| public_project(p.clone())) else {
                        return;
                    };
                    let senders = host
                        .peers
                        .lock()
                        .map(|peers| {
                            repair
                                .iter()
                                .filter_map(|id| peers.get(id).map(|v| v.0.clone()))
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    for tx in senders {
                        let _ = tx.send(Packet::Repair(Box::new(fresh.clone())));
                    }
                }
            });
        if job.is_err() {
            if let Ok(mut a) = self.audits.lock() {
                *a = Batch::default();
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_checks_share_one_worker_and_newer_values_win() {
        let mut q = Batch::default();
        assert!(q.enqueue(1, [1; 32]));
        assert!(!q.enqueue(1, [2; 32]));
        assert!(!q.enqueue(2, [3; 32]));
        let batch = q.drain().unwrap();
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[&1], [2; 32]);
        assert!(!q.enqueue(3, [4; 32]));
        assert_eq!(q.drain().unwrap().len(), 1);
        assert!(q.drain().is_none());
        assert!(q.enqueue(1, [5; 32]));
    }
    #[test]
    fn nested_symbols_are_stable_across_independent_deserializations() {
        let mut doc = AniProject::default();
        let mut symbol: crate::project::Symbol = serde_json::from_str("{}").unwrap();
        for i in (1..=30).rev() {
            symbol.nested_keyframes.insert(i, vec![]);
        }
        doc.library_symbols.insert("motion".into(), symbol);
        let bytes = serde_json::to_vec(&doc).unwrap();
        let other = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(fingerprint(other), fingerprint(doc.clone()));
        let before = fingerprint(doc.clone());
        doc.library_symbols
            .get_mut("motion")
            .unwrap()
            .nested_keyframes
            .remove(&5);
        assert_ne!(before, fingerprint(doc));
    }
    #[test]
    fn reconcile_restores_missing_peer_without_overwriting_unsent_work() {
        let mut source = AniProject::default();
        owned_layers::start(&mut source);
        source.layers.push(AniProject::default().layers.remove(0));
        owned_layers::assign(&mut source, 1);
        let mut local = source.clone();
        local.onion_skin.enabled = !source.onion_skin.enabled;
        local.layers[1].visible = false;
        assert_eq!(fingerprint(local.clone()), fingerprint(source.clone()));
        local.layers.remove(0);
        assert_ne!(fingerprint(local.clone()), fingerprint(source.clone()));
        local.layers[0].name = "mine".into();
        merge(&mut local, &source, 1);
        assert_eq!(local.layers[0], source.layers[0]);
        assert_eq!(local.layers[1].name, "mine");
        assert!(!local.layers[1].visible);
        assert_ne!(local.onion_skin.enabled, source.onion_skin.enabled);
    }
}
