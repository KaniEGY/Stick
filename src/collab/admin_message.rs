//! Directed, in-room notices. Only the transport's authenticated admin seat
//! can issue one. A room can never write directly into an artist's profile.
use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct AdminMessage {
    pub(crate) actor: u64,
    pub(crate) target: u64,
    pub(crate) text: String,
    pub(crate) levels: Option<(u32, u32)>,
}
impl AdminMessage {
    pub(super) fn valid(&self) -> bool {
        self.actor != self.target
            && (crate::room_chat::valid(&self.text)
                || (self.text.is_empty() && self.levels.is_some()))
            && self.levels.is_none_or(|(before, after)| {
                before != after && before <= 1000 && after <= crate::profile::max_artist_level()
            })
    }
}
impl OnlineSession {
    pub(crate) fn active_admin(&self) -> bool {
        self.internet && self.rules.managed && self.rules.active_admin == Some(self.member_id())
    }
    // Staff can only be constructed by successful local activation. A creator
    // need not disconnect and rejoin their own supervised room to use the panel.
    pub(crate) fn claim_host_admin(&self, _staff: &Staff) -> Result<(), String> {
        let h = self.host.as_ref().ok_or("Host only")?;
        let _gate = h.edit_order.lock().map_err(|_| "Room unavailable")?;
        if h.transferring.load(Ordering::Acquire) || !h.running.load(Ordering::Acquire) {
            return Err("Room is moving".into());
        }
        {
            let mut rules = h.rules.lock().map_err(|_| "Room unavailable")?;
            if !self.internet
                || !rules.managed
                || rules.active_admin.is_some()
                || rules.delegate.is_some()
            {
                return Err("No authorized admin seat".into());
            }
            rules.active_admin = Some(0);
        }
        h.publish_rules();
        h.announce_members();
        Ok(())
    }
}
impl HostShared {
    pub(super) fn deliver_admin_message(
        &self,
        actor: u64,
        target: u64,
        text: String,
        levels: Option<(u32, u32)>,
    ) -> Result<(), String> {
        let _gate = self.edit_order.lock().map_err(|_| "Room unavailable")?;
        let mut peers = self.peers.lock().map_err(|_| "Room unavailable")?;
        let rules = self.rules.lock().map_err(|_| "Room unavailable")?;
        if self.transferring.load(Ordering::Acquire) || !self.running.load(Ordering::Acquire) {
            return Err("Room is moving".into());
        }
        if !rules.managed
            || !rules.admin_messages
            || rules.active_admin != Some(actor)
            || (actor != 0
                && (!rules.moderators.contains(&actor)
                    || !peers
                        .get(&actor)
                        .is_some_and(|(_, _, r)| r.admin_messages && !r.visitor)))
        {
            return Err("Admin only".into());
        }
        let note = AdminMessage {
            actor,
            target,
            text,
            levels,
        };
        if !note.valid() {
            return Err("Invalid admin message".into());
        }
        let changed = |level: u32| levels.is_some_and(|(before, _)| before != level);
        if target == 0 {
            if changed(self.local_level.load(Ordering::Relaxed)) {
                return Err("Level changed".into());
            }
            self.events
                .send(OnlineEvent::AdminMessage(note))
                .map_err(|_| "Host unavailable")?;
            if let Some((_, next)) = levels {
                self.local_level.store(next, Ordering::Relaxed);
            }
        } else {
            let (tx, member, route) = peers.get_mut(&target).ok_or("Member left")?;
            if !route.admin_messages {
                return Err("Member needs update".into());
            }
            if changed(member.level) {
                return Err("Level changed".into());
            }
            // Queue only on this member's connection. The room roster contains
            // the new level but never the accompanying text.
            tx.send(Packet::AdminMessage(note))
                .map_err(|_| "Member left")?;
            if let Some((_, next)) = levels {
                member.level = next;
            }
        }
        drop(rules);
        drop(peers);
        if levels.is_some() {
            self.announce_members();
        }
        if target == 0 {
            if let Some(wake) = self.cursor_wake.get() {
                wake();
            }
        }
        Ok(())
    }
}
