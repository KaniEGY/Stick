//! The authenticated connection, never a local theme or a claimed sender ID,
//! determines who can moderate this room. No commands operate on other apps/files.
use super::*;
use std::collections::HashSet;

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub(crate) struct Rules {
    // Chosen by the room creator, never by an arriving participant.
    #[serde(default)]
    pub managed: bool,
    // Feature negotiation for members joining with the normal password.
    #[serde(default)]
    pub in_room_admin: bool,
    #[serde(default)]
    pub former_host: Option<u64>,
    // Only a verified managed-room admission can set this. Zero identifies
    // the current host. Ordinary moderators and delegates are distinct.
    #[serde(default)]
    pub active_admin: Option<u64>,
    /// A temporary visitor never inherits hosting, including on a redirect.
    #[serde(default)]
    pub visitor: Option<u64>,
    pub moderators: HashSet<u64>,
    pub muted: HashSet<u64>,
    #[serde(default)]
    pub read_only_chat: HashSet<u64>,
    // A host can explicitly entrust ONE connected member with full
    // succession. This is separate from ordinary moderation, managed access and RTT.
    #[serde(default)]
    pub delegate: Option<u64>,
    #[serde(default)]
    pub enhanced: bool,
    #[serde(default)]
    pub compact_holds: bool,
    #[serde(default)]
    pub admin_messages: bool,
}

impl Rules {
    pub(super) fn admit_admin(&mut self, id:u64) -> bool {
        if !self.managed || id==0 || self.visitor==Some(id) || self.active_admin.is_some() || self.delegate.is_some() {
            return false;
        }
        self.moderators.insert(id);
        self.delegate=Some(id);
        self.active_admin=Some(id);
        true
    }
    pub(super) fn valid(&self) -> bool {
        self.visitor.is_none_or(|id| id!=0 && self.delegate!=Some(id) && self.active_admin!=Some(id))
            && self.active_admin.is_none_or(|id| self.managed && (id==0 || self.delegate==Some(id)))
            && self.muted.len() <= MAX_MEMBERS + 1
            && self.moderators.len() <= MAX_MEMBERS
            && self.read_only_chat.len() <= MAX_MEMBERS + 1
            && self
                .delegate
                .is_none_or(|id| id != 0 && self.moderators.contains(&id))
    }
    pub(super) fn forget(&mut self, id: u64) {
        if self.visitor==Some(id) {self.visitor=None;}
        if self.active_admin==Some(id) {self.active_admin=None;}
        if self.former_host==Some(id) {self.former_host=None;}
        self.muted.remove(&id);
        self.read_only_chat.remove(&id);
        self.moderators.remove(&id);
        if self.delegate == Some(id) {
            self.delegate = None;
        }
    }
    pub(super) fn succession(&mut self, next: u64, returning: bool) {
        self.former_host = returning.then_some(next);
        if self.delegate == Some(next) { self.delegate = None; }
        self.moderators.remove(&next);
        match self.active_admin {
            Some(0) if returning => {
                self.active_admin=Some(next);
                self.moderators.insert(next);
                self.delegate=Some(next);
            }
            Some(0) => self.active_admin=None,
            Some(id) if id==next => self.active_admin=Some(0),
            _ => {}
        }
        for group in [&mut self.muted, &mut self.read_only_chat] {
            let prior = group.remove(&0);
            if group.remove(&next) && !returning {
                group.insert(0);
            }
            if returning && prior {
                group.insert(next);
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum Action {
    Message { text: String, levels: Option<(u32,u32)> },
    Delegate(bool),
    TakeOver,
    Chat(bool),
    Moderator(bool),
    Mute(bool),
    Draw(bool),
    Reorder(bool),
    Kick,
    Block { seconds: u64, reason: String },
}
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub(crate) struct Blocks(HashMap<String, (u64, String)>);
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Blocks {
    pub(super) fn valid(&self) -> bool {
        self.0.len() <= 512
            && self.0.iter().all(|(key, (_, msg))| {
                key.len() == 64 && msg.chars().count() <= 120 && crate::room_chat::valid(msg)
            })
    }
    pub(super) fn notice(&mut self, key: &str) -> Option<String> {
        let at = now();
        self.0.retain(|_, (until, _)| *until == 0 || *until > at);
        let (until, reason) = self.0.get(key)?;
        let left = if *until == 0 {
            "until this room ends / لنهاية الغرفة".into()
        } else {
            format!("{} s", until.saturating_sub(at))
        };
        Some(format!(
            "Room access blocked / حظر من الغرفة • {left} • {reason}"
        ))
    }
}

// A random, room-scoped pseudonym, not a hardware identifier. This is a
// best-effort rejoin block, not a substitute for server-managed accounts.
pub(super) fn room_alias(code: &str) -> String {
    static LOCAL: OnceLock<[u8; 32]> = OnceLock::new();
    let seed = LOCAL.get_or_init(|| {
        let mut buf = [0; 32];
        let _ = getrandom::getrandom(&mut buf);
        if let Some(root) = std::env::var_os("LOCALAPPDATA") {
            let dir = std::path::PathBuf::from(root).join("Stick");
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join("room_alias.bin");
            if let Ok(mut f) = std::fs::File::create_new(&path) {
                let _ = f.write_all(&buf);
            } else if let Ok(mut file) = std::fs::File::open(path) {
                let mut stored = [0; 32];
                if file.read_exact(&mut stored).is_ok() {
                    return stored;
                }
            }
        }
        buf
    });
    format!(
        "{:x}",
        Sha256::new()
            .chain_update(seed)
            .chain_update(code.as_bytes())
            .finalize()
    )
}

impl HostShared {
    pub(super) fn publish_rules(&self) {
        let rules = self.rules.lock().unwrap().clone();
        self.broadcast(&Packet::Rules(rules.clone()), None);
        let _ = self.events.send(OnlineEvent::Rules(rules));
    }
    pub(super) fn moderate(&self, actor: u64, id: u64, action: Action) -> Result<(), String> {
        if let Action::Message {text,levels}=action {
            return self.deliver_admin_message(actor,id,text,levels);
        }
        let _gate = self.edit_order.lock().map_err(|_| "Room unavailable")?;
        let mut peers = self.peers.lock().unwrap();
        let mut rules = self.rules.lock().unwrap();
        if actor != 0 && (!peers.contains_key(&actor) || !rules.moderators.contains(&actor)) {
            return Err("Host authorization required".into());
        }
        if id != 0 && !peers.contains_key(&id) {
            return Err("Member left".into());
        }
        if self.transferring.load(Ordering::Acquire) {
            return Err("Room is moving".into());
        }
        if actor!=0 && actor!=id && rules.active_admin==Some(id) {
            return Err("Only the admin can change their own controls".into());
        }
        match action {
            Action::Delegate(on) if actor == 0 && id != 0 && !rules.managed && !peers[&id].2.visitor => {
                if on {
                    rules.moderators.insert(id);
                    rules.delegate = Some(id);
                } else if rules.delegate == Some(id) {
                    rules.delegate = None;
                }
            }
            Action::TakeOver
                if actor == id && rules.delegate == Some(actor) && !peers[&actor].2.visitor =>
            {
                self.events
                    .send(OnlineEvent::TakeOver(actor))
                    .map_err(|_| "Host unavailable")?;
                if let Some(wake) = self.cursor_wake.get() {
                    wake();
                }
                return Ok(());
            }
            Action::Chat(allow)
                if actor != id && (actor == 0 || (id != 0 && !rules.moderators.contains(&id))) =>
            {
                if allow {
                    rules.read_only_chat.remove(&id);
                } else {
                    rules.read_only_chat.insert(id);
                }
            }
            Action::Moderator(enabled) if actor == 0 && id != 0 && rules.active_admin!=Some(id) => {
                let _ = peers[&id].0.send(Packet::Decision(enabled));
                if enabled {
                    rules.moderators.insert(id);
                } else {
                    rules.moderators.remove(&id);
                    if rules.delegate == Some(id) {
                        rules.delegate = None;
                    }
                }
            }
            Action::Mute(mute) => {
                if mute {
                    rules.muted.insert(id);
                } else {
                    rules.muted.remove(&id);
                }
            }
            Action::Reorder(enabled)
                if id != 0 && actor != id && (actor == 0 || !rules.moderators.contains(&id)) =>
            {
                peers.get_mut(&id).unwrap().1.can_reorder = enabled;
            }
            Action::Draw(enabled)
                if id != 0 && actor != id && (actor == 0 || !rules.moderators.contains(&id)) =>
            {
                let (tx, member, route) = peers.get_mut(&id).unwrap();
                if enabled && route.visitor && actor != 0 {
                    return Err("Viewer seat".into());
                }
                member.can_draw = enabled;
                let doc = public_project(self.project.lock().unwrap().clone());
                let _ = tx.send(Packet::Snapshot {
                    project: Box::new(doc),
                });
            }
            Action::Kick | Action::Block { .. }
                if id != 0 && actor != id && (actor == 0 || !rules.moderators.contains(&id)) =>
            {
                let reason = if let Action::Block { seconds, reason } = action {
                    let key = peers[&id].2.alias.clone();
                    if seconds > 365 * 86400
                        || reason.chars().count() > 120
                        || !crate::room_chat::valid(&reason)
                    {
                        return Err("Invalid block reason or duration".into());
                    }
                    let mut blocked = self.blocked.lock().unwrap();
                    let _ = blocked.notice(&key);
                    if blocked.0.len() >= 512 {
                        return Err("Room block list is full".into());
                    }
                    blocked.0.insert(
                        key.clone(),
                        (if seconds == 0 { 0 } else { now() + seconds }, reason),
                    );
                    blocked
                        .notice(&key)
                        .unwrap_or_else(|| "Room block expired".into())
                } else {
                    "Removed from the room / تم إخراجك من الغرفة".into()
                };
                if let Some((tx, _, _)) = peers.remove(&id) {
                    let _ = tx.send(Packet::Kicked { reason });
                }
                rules.forget(id);
            }
            _ => return Err("Not authorized for this member".into()),
        }
        drop(rules);
        drop(peers);
        self.publish_rules();
        self.announce_members();
        Ok(())
    }

    pub(super) fn voice(&self, id: u64, body: String) {
        self.relay_voice(id, body, &[]);
    }
    pub(super) fn relay_voice(&self, id: u64, body: String, skip: &[u64]) {
        if !super::voice::valid(&body) {
            return;
        }
        let Ok(peers) = self.peers.lock() else { return };
        if (id != 0 && !peers.contains_key(&id)) || self.rules.lock().unwrap().muted.contains(&id) {
            return;
        }
        for (other, (tx, _, route)) in peers.iter() {
            if id != *other && (!route.assist || !skip.contains(other)) {
                let _ = tx.send(Packet::Voice {
                    id,
                    body: body.clone(),
                    queued: Instant::now(),
                });
            }
        }
        if id != 0 {
            self.speaker.play(id, &body);
        }
    }
}

impl OnlineSession {
    #[cfg(test)]
    pub(crate) fn request_moderator(&self) -> Result<(), String> {
        if self.is_host || self.member_id() == u64::MAX {
            return Err("Join a room first".into());
        }
        self.outgoing
            .as_ref()
            .ok_or("Offline")?
            .send(Packet::AskModerator)
            .map_err(|_| "Offline".into())
    }
    pub(crate) fn moderate(&self, id: u64, action: Action) -> Result<(), String> {
        if matches!(action,Action::Message{..}) && (!self.rules.admin_messages || !self.active_admin()) {
            return Err("Admin messages unavailable".into());
        }
        if let Some(host) = &self.host {
            return host.moderate(0, id, action);
        }
        if !self.rules.moderators.contains(&self.member_id()) {
            return Err("Host authorization required".into());
        }
        self.outgoing
            .as_ref()
            .ok_or("Offline")?
            .send(Packet::Control { id, action })
            .map_err(|_| "Offline".into())
    }
    pub(crate) fn switch_mode(&self, mode: OnlineMode) -> Result<(), String> {
        let h = self.host.as_ref().ok_or("Host only")?;
        let _gate = h.edit_order.lock().unwrap();
        *h.mode.lock().unwrap() = mode;
        h.broadcast(&Packet::Mode(mode), None);
        let _ = h.events.send(OnlineEvent::Mode(mode));
        Ok(())
    }
    pub(crate) fn end_session(&self) -> Result<AniProject, String> {
        let h = self.host.as_ref().ok_or("Host only")?;
        let _gate = h.edit_order.lock().unwrap();
        h.transferring.store(true, Ordering::Release);
        for (_, (tx, _, _)) in h.peers.lock().unwrap().drain() {
            let _ = tx.send(Packet::Kicked {
                reason: "Host switched offline / المضيف قفل الغرفة".into(),
            });
        }
        let snapshot = h.project.lock().unwrap().clone();
        self.close();
        Ok(snapshot)
    }
    pub(crate) fn remove_layer(&self, key: u64) -> Result<(), String> {
        let h = self.host.as_ref().ok_or("Host only")?;
        let _gate = h.edit_order.lock().unwrap();
        let mut doc = h.project.lock().unwrap();
        let Some(layer) = doc.layers.iter().find(|l| l.room_key == key) else {
            return Err("Missing layer".into());
        };
        if key == 0
            || doc.layers.len() < 2
            || (!layer.is_guide
                && !layer.is_pose_rig
                && !doc
                    .layers
                    .iter()
                    .any(|l| l.room_key != key && !l.is_guide && !l.is_pose_rig))
        {
            return Err("Keep one drawing layer / لازم يفضل لير رسم واحد".into());
        }
        forget(&mut doc, key);
        drop(doc);
        h.deleted.lock().unwrap().insert(key);
        h.broadcast(&Packet::Removed(key), None);
        let _ = h.events.send(OnlineEvent::Removed(key));
        Ok(())
    }
    pub(crate) fn forget_layer(&self, key: u64) {
        if let Some(doc) = self.baseline.lock().unwrap().as_mut() {
            forget(doc, key);
        }
    }
}

pub(crate) fn forget(p: &mut AniProject, key: u64) {
    p.layers.retain(|l| l.room_key != key);
    p.total_frames = p.content_end();
}
