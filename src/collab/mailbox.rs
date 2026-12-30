//! Single consumer, many producers. Replace superseded pointer/ink samples
//! before they can swamp a slow writer or an artist's UI. A reliable packet
//! ends a run, so an edit, clear or handoff can never be moved or discarded.
use super::{mesh, OnlineEvent, Packet};
use std::{
    collections::VecDeque,
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};

const LIVE_LIMIT: usize = 256;
const VOICE_AGE: Duration = Duration::from_millis(180);

pub(super) trait Item {
    fn position_key(&self) -> Option<(u64, bool)>;
    fn audio(&self) -> bool {
        false
    }
}
impl Item for Packet {
    fn position_key(&self) -> Option<(u64, bool)> {
        match self {
            Self::Pointer { position: Some(_) } => Some((0, false)),
            Self::ParticipantPointer {
                id,
                position: Some(_),
            } => Some((*id, false)),
            Self::Sketch(Some(_)) | Self::Sent(_, mesh::Live::Ink(Some(_))) => Some((0, true)),
            Self::ArtistSketch {
                id,
                preview: Some(_),
            } => Some((*id, true)),
            _ => None,
        }
    }
    fn audio(&self) -> bool {
        matches!(
            self,
            Self::Voice { .. } | Self::Sent(_, mesh::Live::Voice(_))
        )
    }
}
impl Item for OnlineEvent {
    fn position_key(&self) -> Option<(u64, bool)> {
        match self {
            Self::Cursor {
                id,
                position: Some(_),
                ..
            } => Some((*id, false)),
            Self::Sketch {
                id,
                preview: Some(_),
            } => Some((*id, true)),
            _ => None,
        }
    }
}

struct Queue<T> {
    items: VecDeque<(Instant, T)>,
    closed: bool,
}
type Shared<T> = Arc<Mutex<Queue<T>>>;
pub(super) struct Sender<T> {
    queue: Shared<T>,
    wake: mpsc::SyncSender<()>,
}
impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Self {
            queue: self.queue.clone(),
            wake: self.wake.clone(),
        }
    }
}
pub(super) struct Receiver<T> {
    queue: Shared<T>,
    wake: mpsc::Receiver<()>,
}
pub(super) fn channel<T>() -> (Sender<T>, Receiver<T>) {
    // One wakeup is enough regardless of the number of messages in flight.
    let (tx, rx) = mpsc::sync_channel(1);
    let queue = Arc::new(Mutex::new(Queue {
        items: VecDeque::new(),
        closed: false,
    }));
    (
        Sender {
            queue: queue.clone(),
            wake: tx,
        },
        Receiver { queue, wake: rx },
    )
}
impl<T: Item> Sender<T> {
    pub(super) fn send(&self, item: T) -> Result<(), ()> {
        let mut q = self.queue.lock().map_err(|_| ())?;
        if q.closed {
            return Err(());
        }
        let items = &mut q.items;
        if let Some(key) = item.position_key() {
            for i in (0..items.len()).rev() {
                match items[i].1.position_key() {
                    None => break,
                    Some(prev) if prev == key => {
                        items.remove(i);
                        break;
                    }
                    _ => {}
                }
            }
        }
        // Under extreme congestion skip only disposable traffic. End-of-
        // stroke, permissions, chat, documents and reliable edits always pass.
        if items.len() >= LIVE_LIMIT && (item.audio() || item.position_key().is_some()) {
            return Ok(());
        }
        let notify = items.is_empty();
        items.push_back((Instant::now(), item));
        drop(q);
        if notify {
            let _ = self.wake.try_send(());
        }
        Ok(())
    }
}
impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        if let Ok(mut q) = self.queue.lock() {
            q.closed = true;
            q.items.clear();
        }
    }
}
impl<T: Item> Receiver<T> {
    pub(super) fn recv_timeout(&self, timeout: Duration) -> Result<T, mpsc::RecvTimeoutError> {
        let start = Instant::now();
        loop {
            let next = self
                .queue
                .lock()
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected)?
                .items
                .pop_front();
            if let Some((at, item)) = next {
                let wait = at.elapsed();
                if item.audio() && wait > VOICE_AGE {
                    continue;
                }
                crate::responsiveness::queue_delay(true, wait);
                return Ok(item);
            }
            self.wake
                .recv_timeout(timeout.saturating_sub(start.elapsed()))?;
        }
    }
    pub(super) fn drain(&self) -> Vec<T> {
        // Take a snapshot in constant time. Concurrent producers can never
        // keep a UI frame busy draining a continuously replenished channel.
        let Ok(mut q) = self.queue.lock() else {
            return Vec::new();
        };
        let pending = std::mem::take(&mut q.items);
        drop(q);
        if let Some((at, _)) = pending.front() {
            crate::responsiveness::queue_delay(false, at.elapsed());
        }
        pending.into_iter().map(|(_, item)| item).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cursor_sync::CursorPosition;
    #[test]
    fn stalled_writer_keeps_only_latest_positions_in_each_run() {
        let (tx, rx) = channel();
        for i in 0..50_000 {
            tx.send(Packet::ParticipantPointer {
                id: i % 16,
                position: Some(CursorPosition {
                    x: i as f32,
                    y: 1.,
                    frame: 1,
                }),
            })
            .unwrap();
        }
        assert_eq!(rx.queue.lock().unwrap().items.len(), 16);
        tx.send(Packet::Order(vec![7])).unwrap();
        tx.send(Packet::Pointer { position: None }).unwrap();
        drop(tx);
        for i in 49984..50000 {
            let pkt = rx.recv_timeout(Duration::from_secs(1)).unwrap();
            assert!(
                matches!(pkt, Packet::ParticipantPointer{position:Some(pos),..} if pos.x==i as f32)
            );
        }
        assert!(matches!(
            rx.recv_timeout(Duration::ZERO),
            Ok(Packet::Order(_))
        ));
        assert!(matches!(
            rx.recv_timeout(Duration::ZERO),
            Ok(Packet::Pointer { position: None })
        ));
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(1)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
    }
    #[test]
    fn stale_mesh_voice_expires_but_handoff_and_clear_stay_in_order() {
        let (tx, rx) = channel();
        for _ in 0..1000 {
            tx.send(Packet::Sent(vec![1], mesh::Live::Voice(String::new())))
                .unwrap();
        }
        {
            let mut q = rx.queue.lock().unwrap();
            assert_eq!(q.items.len(), LIVE_LIMIT);
            for (time, _) in &mut q.items {
                *time -= Duration::from_millis(200);
            }
        }
        tx.send(Packet::Sketch(None)).unwrap();
        tx.send(Packet::Goodbye).unwrap();
        assert!(matches!(
            rx.recv_timeout(Duration::ZERO),
            Ok(Packet::Sketch(None))
        ));
        assert!(matches!(
            rx.recv_timeout(Duration::ZERO),
            Ok(Packet::Goodbye)
        ));
        drop(rx);
        assert!(tx.send(Packet::Refresh).is_err());
    }
}
