//! Optional public rendezvous. The ephemeral signing key is per room.
//! Relays receive only the listing. Projects and authentication remain on Iroh.
use crate::collab::RoomListing;
use nostr_sdk::prelude::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

const KIND: Kind = Kind::ApplicationSpecificData;
const TOPIC: &str = "stick-studio-rooms-v7";
const TTL: u64 = 105;
const RELAYS: [&str; 2] = ["wss://relay.damus.io", "wss://nos.lol"];

async fn client() -> Client {
    let client = Client::new(Keys::generate());
    for relay in RELAYS {
        let _ = client.add_relay(relay).await;
    }
    client.connect().await;
    client.wait_for_connection(Duration::from_secs(3)).await;
    client
}

fn listing(event: &Event, now: u64) -> Option<RoomListing> {
    let time = event.created_at.as_secs();
    if event.kind != KIND
        || event.content.len() > 6400
        || time > now + 10
        || now.saturating_sub(time) > TTL
        || event.tags.identifier() != Some(TOPIC)
        || event.verify().is_err()
    {
        return None;
    }
    let room: RoomListing = serde_json::from_str(&event.content).ok()?;
    (room.valid() && crate::internet::valid(&room.address, None)).then_some(room)
}

pub fn discover() -> Result<Vec<RoomListing>, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async {
        let c = client().await;
        if !c.relays().await.values().any(|relay| relay.is_connected()) {
            c.shutdown().await;
            return Err("Public directory is offline".into());
        }
        let now = Timestamp::now().as_secs();
        let filter = Filter::new()
            .kind(KIND)
            .identifier(TOPIC)
            .since(Timestamp::from_secs(now.saturating_sub(TTL)))
            .limit(128);
        let result = c.fetch_events(filter, Duration::from_secs(4)).await;
        c.shutdown().await;
        let mut out = Vec::new();
        let mut addresses = std::collections::HashSet::new();
        for event in result.map_err(|e| e.to_string())?.into_iter().take(128) {
            if let Some(room) = listing(&event, now) {
                if addresses.insert(room.address.clone()) {
                    out.push(room);
                }
            }
        }
        Ok(out)
    })
}

fn announcement(room: &RoomListing) -> EventBuilder {
    EventBuilder::new(
        KIND,
        serde_json::to_string(room).expect("serializable listing"),
    )
    .tag(Tag::identifier(TOPIC))
    .tag(Tag::expiration(Timestamp::from_secs(
        Timestamp::now().as_secs() + TTL,
    )))
}

pub fn advertise(
    running: Arc<AtomicBool>,
    make: impl Fn() -> Option<RoomListing> + Send + 'static,
    error: impl Fn() + Send + 'static,
) {
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            error();
            return;
        };
        rt.block_on(async {
            let c=client().await;
            let publish=async {
                loop {
                    if let Some(room)=make(){
                        if !matches!(tokio::time::timeout(Duration::from_secs(7),c.send_event_builder(announcement(&room))).await,Ok(Ok(_))) {error();}
                        tokio::time::sleep(Duration::from_secs(40)).await;
                    }else{tokio::time::sleep(Duration::from_secs(1)).await;}
                }
            };
            tokio::select!{
                _=publish=>{},
                _=async {while running.load(Ordering::Acquire){tokio::time::sleep(Duration::from_millis(300)).await;}}=>{}
            }
            c.shutdown().await;
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signed_listings_expire_and_cannot_redirect_to_tcp() {
        let keys = Keys::generate();
        let mut room = RoomListing {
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
        };
        let event = announcement(&room).sign_with_keys(&keys).unwrap();
        let now = event.created_at.as_secs();
        assert_eq!(listing(&event, now).unwrap().title, room.title);
        assert!(listing(&event, now + TTL + 1).is_none());
        room.address = "localhost:47554".into();
        assert!(listing(&announcement(&room).sign_with_keys(&keys).unwrap(), now).is_none());
    }
}
