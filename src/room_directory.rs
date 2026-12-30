//! Public rendezvous for explicitly listed rooms. Relays receive only a short-lived
//! listing. Projects, chat and authentication remain on the host connection.
use crate::collab::RoomListing;
use nostr_sdk::prelude::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, OnceLock,
};
use std::time::{Duration, Instant};
use tokio::time::{sleep, timeout};

const KIND: Kind = Kind::ApplicationSpecificData;
const TOPIC: &str = "stick-studio-rooms-v8";
pub const TTL: u64 = 105;
// Confirmed listings renew after 34s plus up to 7s relay confirmation.
// A partial browser scan can miss that renewal. Hold until the next scan,
// bounded by the signed expiry, and always apply withdrawals immediately.
const PARTIAL_GRACE: Duration = Duration::from_secs(64);
const RELAYS: [&str; 3] = [
    "wss://relay.damus.io",
    "wss://nos.lol",
    "wss://relay.primal.net",
];

async fn client(keys: &Keys) -> Client {
    let client = Client::new(keys.clone());
    for relay in RELAYS {
        let _ = client.add_relay(relay).await;
    }
    client.connect().await;
    client
}

fn valid_event(event: &Event, now: u64) -> bool {
    let time = event.created_at.as_secs();
    event.kind == KIND
        && event.content.len() <= 6400
        && time <= now + 30
        && now.saturating_sub(time) < TTL
        && event.tags.identifier() == Some(TOPIC)
        && event.verify().is_ok()
}

fn parse_validated(event: &Event) -> Option<RoomListing> {
    let room: RoomListing = serde_json::from_str(&event.content).ok()?;
    (room.displayable() && room.port == 0 && crate::internet::valid(&room.address, None))
        .then_some(room)
}
#[cfg(test)]
fn listing(event: &Event, now: u64) -> Option<RoomListing> {
    valid_event(event, now)
        .then(|| parse_validated(event))
        .flatten()
}

// Only signed, bounded rows reach the UI. Keep one revision per publisher,
// including withdrawals so an older response cannot resurrect hidden rooms.
struct Notice {
    revision: u64,
    expires: Instant,
    seen: Instant,
    room: Option<RoomListing>,
}
type Notices = std::collections::HashMap<PublicKey, Notice>;

impl Notice {
    fn order(&self) -> (u64, bool) {
        (self.revision, self.room.is_none())
    }
}
fn verified(events: Vec<Event>, now: u64, clock: Instant) -> Notices {
    let mut rows = Notices::new();
    for event in events {
        if !valid_event(&event, now) {
            continue;
        }
        let time = event.created_at.as_secs();
        let room = parse_validated(&event);
        if room.is_none() && !event.content.is_empty() {
            continue;
        }
        let entry = Notice {
            revision: time,
            expires: clock + Duration::from_secs(time.saturating_add(TTL).saturating_sub(now)),
            seen: clock,
            room,
        };
        if rows
            .get(&event.pubkey)
            .is_none_or(|prior| entry.order() > prior.order())
        {
            rows.insert(event.pubkey, entry);
        }
    }
    rows
}

#[derive(Default)]
pub(crate) struct Cache(Notices);
impl Cache {
    pub fn accept(&mut self, result: Search, now: Instant) {
        let partial = result.responding < result.total;
        // A complete empty scan is authoritative. A partial response, even
        // when nonempty, says nothing about other publishers.
        self.0.retain(|key, old| {
            old.expires > now && (old.room.is_none() || partial || result.rows.contains_key(key))
        });
        for (key, row) in result.rows {
            if self
                .0
                .get(&key)
                .is_none_or(|old| row.order() >= old.order())
            {
                self.0.insert(key, row);
            }
        }
        self.expire(now);
        if self.0.len() > 1024 {
            let mut by_age: Vec<_> = self.0.iter().map(|(k, row)| (row.seen, *k)).collect();
            by_age.sort_unstable();
            for (_, key) in by_age.iter().take(self.0.len() - 1024) {
                self.0.remove(key);
            }
        }
    }
    pub fn expire(&mut self, now: Instant) -> bool {
        let before = self.0.len();
        self.0.retain(|_, r| {
            r.expires > now
                && (r.room.is_none()
                    || now.saturating_duration_since(r.seen) < PARTIAL_GRACE)
        });
        self.0.len() != before
    }
    pub fn rooms(&self) -> Vec<RoomListing> {
        let mut entries: Vec<_> = self
            .0
            .values()
            .filter_map(|r| r.room.as_ref().map(|room| (r.revision, room)))
            .collect();
        entries.sort_by_key(|(time, _)| std::cmp::Reverse(*time));
        let mut addresses = std::collections::HashSet::new();
        let mut rows: Vec<_> = entries
            .into_iter()
            .filter_map(|(_, room)| addresses.insert(room.address.as_str()).then_some(room))
            .take(128)
            .cloned()
            .collect();
        rows.sort_by(|a, b| (&a.title, &a.room_code).cmp(&(&b.title, &b.room_code)));
        rows
    }
}
#[cfg(test)]
fn merge(events: Vec<Event>, now: u64) -> Vec<RoomListing> {
    Cache(verified(events, now, Instant::now())).rooms()
}

// Use the original d index for v8 compatibility and t for relays that
// only index hashtags. Search text, invite links and passwords never leave the UI.
fn filters(now: u64) -> Vec<Filter> {
    let base = Filter::new()
        .kind(KIND)
        .since(Timestamp::from_secs(now.saturating_sub(TTL)))
        .limit(128);
    vec![base.clone().identifier(TOPIC), base.hashtag(TOPIC)]
}

// A connected websocket alone doesn't mean the relay served a search.
// Require an end-of-stored-events reply or keep partial verified results.
async fn query(relay: Relay, now: u64) -> (bool, Vec<Event>) {
    let mut events = Vec::new();
    let complete = timeout(Duration::from_secs(6), async {
        relay.wait_for_connection(Duration::from_secs(3)).await;
        if !relay.is_connected() {
            return false;
        }
        let mut notifications = relay.notifications();
        let id = SubscriptionId::generate();
        if relay
            .subscribe_with_id(id.clone(), filters(now), SubscribeOptions::default())
            .await
            .is_err()
        {
            return false;
        }
        while let Ok(notification) = notifications.recv().await {
            if let RelayNotification::Message { message } = notification {
                match message {
                    RelayMessage::Event {
                        subscription_id,
                        event,
                    } if subscription_id.as_ref() == &id => {
                        if event.content.len() <= 6400 {
                            events.push(event.into_owned());
                        }
                        if events.len() >= 256 {
                            break;
                        }
                    }
                    RelayMessage::EndOfStoredEvents(sub) if sub.as_ref() == &id => return true,
                    RelayMessage::Closed {
                        subscription_id, ..
                    } if subscription_id.as_ref() == &id => break,
                    _ => {}
                }
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    (complete, events)
}

pub struct Search {
    rows: Notices,
    pub responding: usize,
    pub total: usize,
}

#[cfg(test)]
pub(crate) fn test_search(rooms: Vec<RoomListing>, responding: usize, clock: Instant) -> Search {
    let rows = rooms
        .into_iter()
        .map(|room| {
            (
                Keys::generate().public_key(),
                Notice {
                    revision: 1,
                    expires: clock + Duration::from_secs(TTL),
                    seen: clock,
                    room: Some(room),
                },
            )
        })
        .collect();
    Search {
        rows,
        responding,
        total: 2,
    }
}
pub fn discover() -> Result<Search, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async {
        let c = client(&Keys::generate()).await;
        let now = Timestamp::now().as_secs();
        let mut jobs = tokio::task::JoinSet::new();
        for relay in c.relays().await.into_values() {
            jobs.spawn(query(relay, now));
        }
        let mut responding = 0;
        let mut events = Vec::new();
        while let Some(result) = jobs.join_next().await {
            if let Ok((complete, rows)) = result {
                responding += usize::from(complete);
                events.extend(rows);
            }
        }
        c.shutdown().await;
        let rows = verified(events, Timestamp::now().as_secs(), Instant::now());
        if responding == 0 && rows.is_empty() {
            return Err("Public directory unavailable".into());
        }
        Ok(Search {
            rows,
            responding,
            total: RELAYS.len(),
        })
    })
}

fn replacement(content: String) -> EventBuilder {
    EventBuilder::new(KIND, content)
        .tag(Tag::identifier(TOPIC))
        .tag(Tag::hashtag(TOPIC))
        .tag(Tag::expiration(Timestamp::from_secs(
            Timestamp::now().as_secs() + TTL,
        )))
}

fn announcement(room: &RoomListing) -> EventBuilder {
    replacement(serde_json::to_string(room).expect("serializable listing"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    Private,
    Publishing,
    Listed,
    Unconfirmed,
}

#[derive(Default)]
pub struct Publisher {
    status: Arc<Mutex<Status>>,
    started: OnceLock<()>,
}

impl Publisher {
    pub fn status(&self) -> Status {
        *self.status.lock().unwrap()
    }

    // One worker and one ephemeral key per host, including retries and visibility changes.
    // An invite-only session never contacts the directory.
    pub fn set(
        &self,
        public: bool,
        running: Arc<AtomicBool>,
        make: impl Fn() -> Option<RoomListing> + Send + 'static,
    ) -> bool {
        *self.status.lock().unwrap() = if public {
            Status::Publishing
        } else {
            Status::Private
        };
        if !public || self.started.set(()).is_err() {
            return false;
        }
        let status = self.status.clone();
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                report(&status, Status::Unconfirmed);
                return;
            };
            rt.block_on(async{
                let keys=Keys::generate();
                let mut last=0;
                while running.load(Ordering::Acquire){
                    if *status.lock().unwrap()==Status::Private || make().is_none(){
                        sleep(Duration::from_millis(250)).await;
                        continue;
                    }
                    let c=client(&keys).await;
                    let mut sent=false;
                    let mut next=std::time::Instant::now();
                    let active=async{
                        loop {
                            if std::time::Instant::now()>=next || *status.lock().unwrap()==Status::Publishing{
                                let Some(room)=make() else{sleep(Duration::from_millis(250)).await;continue};
                                // Nostr replacements use second-resolution timestamps.
                                if Timestamp::now().as_secs()<=last {sleep(Duration::from_millis(250)).await;continue;}
                                last=Timestamp::now().as_secs();
                                sent=true;
                                let verified=publish(&c,&keys,&room).await;
                                report(&status,if verified{Status::Listed}else{Status::Unconfirmed});
                                next=std::time::Instant::now()+Duration::from_secs(if verified{34}else{10});
                            }
                            sleep(Duration::from_millis(250)).await;
                        }
                    };
                    tokio::select!{
                        _=active=>{},
                        _=async{while running.load(Ordering::Acquire) && *status.lock().unwrap()!=Status::Private{sleep(Duration::from_millis(150)).await;}}=>{}
                    }
                    if sent{
                        last=Timestamp::now().as_secs().max(last+1);
                        let event=replacement(String::new()).custom_created_at(Timestamp::from_secs(last));
                        let _=timeout(Duration::from_secs(2),c.send_event_builder(event)).await;
                    }
                    c.shutdown().await;
                }
            });
        });
        true
    }
}

fn report(status: &Mutex<Status>, result: Status) {
    let mut status = status.lock().unwrap();
    if *status != Status::Private {
        *status = result;
    }
}

// Check write acknowledgement and read the signed ID back. A hung or
// write-restricted relay must not mask successful publication elsewhere.
async fn publish(c: &Client, keys: &Keys, room: &RoomListing) -> bool {
    let Ok(event) = announcement(room).sign_with_keys(keys) else {
        return false;
    };
    let mut jobs = tokio::task::JoinSet::new();
    for relay in c.relays().await.into_values() {
        let event = event.clone();
        jobs.spawn(async move {
            timeout(Duration::from_secs(7), async {
                relay.wait_for_connection(Duration::from_secs(3)).await;
                if !relay.is_connected() || relay.send_event(&event).await.is_err() {
                    return false;
                }
                let filter = Filter::new()
                    .kind(KIND)
                    .author(event.pubkey)
                    .identifier(TOPIC)
                    .limit(1);
                relay
                    .fetch_events(filter, Duration::from_secs(2), ReqExitPolicy::ExitOnEOSE)
                    .await
                    .is_ok_and(|rows| rows.into_iter().any(|e| e.id == event.id))
            })
            .await
            .unwrap_or(false)
        });
    }
    let mut ok = false;
    while let Some(result) = jobs.join_next().await {
        ok |= result.unwrap_or(false);
    }
    ok
}
#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> RoomListing {
        RoomListing {
            managed:false,
            title: "مرسم".into(),
            address: format!("iroh-0-{}", iroh::SecretKey::from_bytes(&[6; 32]).public()),
            mode: crate::collab::OnlineMode::Drawing,
            members: 1,
            limit: 3,
            locked: false,
            port: 0,
            protocol: crate::collab::PROTOCOL,
            room_code: "12345678".into(),
            cover: String::new(),
        }
    }
    #[test]
    fn signed_listings_expire_and_cannot_redirect_to_tcp() {
        let keys = Keys::generate();
        let mut room = sample();
        let event = announcement(&room).sign_with_keys(&keys).unwrap();
        let now = event.created_at.as_secs();
        assert_eq!(listing(&event, now).unwrap().title, room.title);
        assert!(listing(&event, now + TTL + 1).is_none());
        room.address = "localhost:47554".into();
        assert!(listing(&announcement(&room).sign_with_keys(&keys).unwrap(), now).is_none());
    }

    #[test]
    fn a_partial_scan_keeps_missing_hosts_briefly_and_respects_withdrawals() {
        let a = Keys::generate();
        let b = Keys::generate();
        let first = announcement(&sample()).sign_with_keys(&a).unwrap();
        let mut other = sample();
        other.address = format!("iroh-0-{}", iroh::SecretKey::from_bytes(&[9; 32]).public());
        other.title = "Other".into();
        let second = announcement(&other).sign_with_keys(&b).unwrap();
        let now = first.created_at.as_secs();
        let hide = replacement(String::new())
            .custom_created_at(Timestamp::from_secs(now + 4))
            .sign_with_keys(&a)
            .unwrap();
        let clock = Instant::now();
        let mut cache = Cache::default();
        let at = |s| clock + Duration::from_secs(s);
        let scan = |events, s| Search {
            rows: verified(events, now + s, at(s)),
            total: 3,
            responding: 1,
        };
        cache.accept(scan(vec![first.clone()], 0), at(0));
        cache.accept(scan(vec![second.clone()], 2), at(2));
        assert_eq!(cache.rooms().len(), 2);
        cache.accept(scan(vec![hide], 4), at(4));
        assert_eq!(cache.rooms().len(), 1);
        cache.accept(scan(vec![first], 5), at(5));
        assert_eq!(cache.rooms()[0].title, "Other");
        assert_eq!(cache.rooms().len(), 1);
        cache.accept(scan(vec![], 25), at(25));
        assert_eq!(cache.rooms().len(), 1);
        cache.accept(scan(vec![], 44), at(44));
        assert_eq!(cache.rooms().len(), 1, "one missed renewal must not hide a listed room");
        cache.expire(at(66));
        assert!(cache.rooms().is_empty());
        cache.accept(scan(vec![second], 67), at(67));
        assert_eq!(cache.rooms().len(), 1);
        cache.accept(
            Search {
                rows: Notices::new(),
                total: 3,
                responding: 3,
            },
            at(68),
        );
        assert!(cache.rooms().is_empty());
    }
    #[test]
    fn newest_per_host_including_withdrawals_takes_precedence() {
        let keys = Keys::generate();
        let other = Keys::generate();
        let room = sample();
        let event = announcement(&room).sign_with_keys(&keys).unwrap();
        let now = event.created_at.as_secs();
        let hide = |key: &Keys| {
            replacement(String::new())
                .custom_created_at(Timestamp::from_secs(now + 1))
                .sign_with_keys(key)
                .unwrap()
        };
        assert_eq!(
            merge(vec![event.clone(), event.clone(), hide(&other)], now + 2).len(),
            1
        );
        assert!(merge(vec![hide(&keys), event.clone()], now + 2).is_empty());
        assert!(merge(vec![event.clone(), hide(&keys)], now + 2).is_empty());
        assert!(merge(vec![event], now + TTL).is_empty());
    }

    #[test]
    fn old_v8_announcement_without_hashtag_is_still_discoverable() {
        let keys = Keys::generate();
        let mut legacy = sample();
        legacy.protocol = 8;
        let event = EventBuilder::new(KIND, serde_json::to_string(&legacy).unwrap())
            .tag(Tag::identifier(TOPIC))
            .sign_with_keys(&keys)
            .unwrap();
        let now = event.created_at.as_secs();
        assert!(filters(now)
            .iter()
            .any(|f| f.match_event(&event, Default::default())));
        assert_eq!(merge(vec![event], now).len(), 1);
    }

    #[test]
    fn invite_only_starts_no_directory_worker() {
        let publisher = Publisher::default();
        assert!(!publisher.set(false, Arc::new(AtomicBool::new(true)), || panic!("private")));
        assert!(publisher.started.get().is_none());
        report(&publisher.status, Status::Listed);
        assert_eq!(publisher.status(), Status::Private);
    }

    #[test]
    fn relay_must_serve_the_listing_and_complete_the_query() {
        use futures_util::{SinkExt, StreamExt};
        use serde_json::{json, Value};
        use tokio_tungstenite::tungstenite::Message;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                for accept in [true, false] {
                    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                    let url = format!("ws://{}", listener.local_addr().unwrap());
                    let server = tokio::spawn(async move {
                        let (stream, _) = listener.accept().await.unwrap();
                        let mut sock = tokio_tungstenite::accept_async(stream).await.unwrap();
                        let mut event = Value::Null;
                        while let Some(Ok(message)) = sock.next().await {
                            let Message::Text(text) = message else {
                                continue;
                            };
                            let msg: Value = serde_json::from_str(&text).unwrap();
                            let response = match msg[0].as_str().unwrap() {
                                "EVENT" => {
                                    event = msg[1].clone();
                                    let row: Value =
                                        serde_json::from_str(event["content"].as_str().unwrap())
                                            .unwrap();
                                    assert!(
                                        row.get("password").is_none()
                                            && row.get("project").is_none()
                                    );
                                    json!(["OK", event["id"], true, ""])
                                }
                                "REQ" if accept => {
                                    assert_eq!(msg[2]["#d"], json!([TOPIC]));
                                    let stored = json!(["EVENT", msg[1], event]);
                                    sock.send(Message::Text(stored.to_string().into()))
                                        .await
                                        .unwrap();
                                    json!(["EOSE", msg[1]])
                                }
                                "REQ" => json!(["CLOSED", msg[1], "restricted: directory offline"]),
                                _ => continue,
                            };
                            if sock
                                .send(Message::Text(response.to_string().into()))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    });
                    let keys = Keys::generate();
                    let c = Client::new(keys.clone());
                    c.add_relay(url).await.unwrap();
                    c.connect().await;
                    assert_eq!(publish(&c, &keys, &sample()).await, accept);
                    let relay = c.relays().await.into_values().next().unwrap();
                    let now = Timestamp::now().as_secs();
                    let (complete, events) = query(relay, now).await;
                    assert_eq!(complete, accept);
                    assert_eq!(merge(events, now).len(), usize::from(accept));
                    c.shutdown().await;
                    server.abort();
                }
            })
    }
}
