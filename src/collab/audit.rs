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
impl HostShared {
    pub(super) fn check_guest(&self, id: u64, stamp: [u8; 32]) {
        if !self.protected {
            return;
        }
        let p = self.project.lock().unwrap().clone();
        if fingerprint(p) == Some(stamp) {
            return;
        }
        let _gate = self.edit_order.lock().unwrap();
        let fresh = public_project(self.project.lock().unwrap().clone());
        if let Some((tx, _, _)) = self.peers.lock().unwrap().get(&id) {
            let _ = tx.send(Packet::Repair(Box::new(fresh)));
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
