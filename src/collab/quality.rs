//! Optional protocol-12 telemetry. Round trips are measured by the host clock
//! and include transport queues. Older guests never receive these packets.
use super::*;

const PERIOD: Duration = Duration::from_secs(3);
const STALE: Duration = Duration::from_secs(12);
#[derive(Default)]
pub(super) struct Probe {
    seq: u32,
    pending: Option<Instant>,
    last: Option<(Instant, u16)>,
}
impl Probe {
    pub(super) fn begin(&mut self, now: Instant) -> u32 {
        self.seq = self.seq.wrapping_add(1);
        self.pending = Some(now);
        self.seq
    }
    pub(super) fn record(&mut self, seq: u32, now: Instant) {
        if self.seq != seq {
            return;
        }
        let Some(sent) = self.pending.take() else {
            return;
        };
        let elapsed = now.saturating_duration_since(sent);
        if elapsed < STALE {
            self.last = Some((now, elapsed.as_millis().max(1) as u16));
        }
    }
    pub(super) fn value(&self, now: Instant) -> Option<u16> {
        let (when, ms) = self.last?;
        (now.saturating_duration_since(when) < STALE).then_some(ms)
    }
}

#[derive(Default)]
pub(super) struct Report {
    seen: Option<Instant>,
    values: Vec<(u64, u16)>,
}
impl Report {
    pub(super) fn accept(&mut self, values: Vec<(u64, u16)>, now: Instant) -> bool {
        if values.len() > MAX_MEMBERS + 1
            || self
                .seen
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(500))
        {
            return false;
        }
        self.seen = Some(now);
        self.values = values;
        true
    }
    fn get(&self, id: u64, now: Instant) -> Option<u16> {
        if now.saturating_duration_since(self.seen?) >= STALE {
            return None;
        }
        self.values
            .iter()
            .find(|(who, _)| *who == id)
            .map(|(_, ms)| *ms)
    }
}
impl OnlineSession {
    pub(crate) fn ping_ms(&self, id: u64) -> Option<u16> {
        let now = Instant::now();
        if let Some(h) = &self.host {
            h.peers.lock().ok()?.get(&id)?.2.probe.as_ref()?.value(now)
        } else {
            self.report.lock().ok()?.get(id, now)
        }
    }
    pub(super) fn probe_guests(&mut self, now: Instant) {
        let Some(h) = &self.host else { return };
        if self
            .last_ping
            .is_some_and(|t| now.saturating_duration_since(t) < PERIOD)
            || h.transferring.load(Ordering::Acquire)
        {
            return;
        }
        let Ok(mut peers) = h.peers.try_lock() else {
            return;
        };
        self.last_ping = Some(now);
        let values: Vec<_> = peers
            .iter()
            .filter_map(|(&id, (_, _, r))| Some((id, r.probe.as_ref()?.value(now)?)))
            .collect();
        h.reconsider_backup(&peers);
        for (tx, _, route) in peers.values_mut() {
            if let Some(probe) = &mut route.probe {
                // A new connection already got a post-welcome probe. A second
                // one inside the receiver's throttle window would never be echoed.
                if probe.last.is_some_and(|(at,_)| now.saturating_duration_since(at)<Duration::from_millis(500))
                    || probe.pending
                    .is_some_and(|at| now.saturating_duration_since(at) < STALE)
                {
                    continue;
                }
                let _ = tx.send(Packet::Link {
                    seq: probe.begin(now),
                    values: values.clone(),
                });
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_current_echo_updates_ping_and_stale_results_expire() {
        let now = Instant::now();
        let mut p = Probe::default();
        let first = p.begin(now);
        let second = p.begin(now);
        p.record(first, now);
        assert_eq!(p.value(now), None);
        p.record(second, now + Duration::from_millis(91));
        p.record(second, now + PERIOD);
        assert_eq!(p.value(now + PERIOD), Some(91));
        assert_eq!(p.value(now + PERIOD + STALE), None);
        let mut report = Report::default();
        assert!(report.accept(vec![(7, 91)], now));
        assert!(!report.accept(vec![], now));
        assert_eq!(report.get(7, now), Some(91));
        assert_eq!(report.get(7, now + STALE), None);
    }
    #[test]
    fn legacy_hello_does_not_enable_link_packets() {
        let hello = Packet::Hello {
            name: "Art".into(),
            level: 1,
            protocol: 12,
            mode: OnlineMode::Drawing,
            quality: true, assist:false, compact_holds:true, admin_messages:true,
        };
        let mut json = serde_json::to_value(hello).unwrap();
        json["Hello"].as_object_mut().unwrap().remove("quality");
        json["Hello"].as_object_mut().unwrap().remove("admin_messages");
        json["Hello"].as_object_mut().unwrap().remove("compact_holds");
        assert!(matches!(
            serde_json::from_value::<Packet>(json),
            Ok(Packet::Hello { quality: false, compact_holds: false, admin_messages: false, .. })
        ));
    }
}
