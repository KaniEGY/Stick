use super::*;
struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        crate::internet::use_loopback(false);
    }
}
fn room() -> Result<(OnlineSession, String, AniProject), String> {
    crate::internet::use_loopback(true);
    let mut doc = AniProject::default();
    let mut stroke: Stroke = serde_json::from_str("{}").unwrap();
    for i in 0..6900 {
        stroke.points.push(crate::project::StrokePoint {
            x: (i % 420) as f32,
            y: (i % 360) as f32,
            pressure: (i % 31 + 1) as f32 / 32.,
        });
    }
    doc.layers[0]
        .keyframes
        .get_mut(&1)
        .unwrap()
        .strokes
        .push(stroke);
    let h = OnlineSession::host_internet(
        "Studio".into(),
        "9876".into(),
        6,
        OnlineMode::Drawing,
        doc.clone(),
        "A".into(),
        1,
    )?;
    let end = Instant::now() + Duration::from_secs(6);
    let addr = loop {
        if let Some(addr) = h.internet_invite.lock().unwrap().clone() {
            break addr;
        }
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(15));
    };
    Ok((h, addr, doc))
}
fn join(target: &str, name: &str, doc: &AniProject) -> Result<OnlineSession, String> {
    let mut s = OnlineSession::join_assisted(
        target.into(),
        "9876".into(),
        name.into(),
        1,
        OnlineMode::Drawing,
        256,
    )?;
    assert_eq!(&connected(&mut s)?, doc);
    Ok(s)
}
fn until(test: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(6);
    while !test() {
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(25));
    }
}
#[test]
fn assisted_join_streams_verified_pieces_and_ink_with_voice_and_revoke() -> Result<(), String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = Reset;
    let (host, target, doc) = room()?;
    let mut a = join(&target, "Ali", &doc)?;
    let b = join(&target, "Mona", &doc)?;
    until(|| a.peer_ping(b.member_id()).is_some() && b.peer_ping(a.member_id()).is_some());
    assert!(
        a.sharing().2 > 0 && b.sharing().3 > 0,
        "no chunks transferred between guests"
    );
    eprintln!("peer snapshot payload {} bytes", b.sharing().3);
    let mut c = OnlineSession::join_room(
        target.clone(),
        "9876".into(),
        "compat".into(),
        1,
        OnlineMode::Drawing,
    )?;
    assert_eq!(connected(&mut c)?, doc);
    assert_eq!(c.sharing().0, 0);
    let before = b.sharing().3;
    let mark = &doc.layers[0].keyframes[&1].strokes[0];
    a.update_ink(0, 0, 1, Some(mark));
    for s in [&host, &b, &c] {
        wait(
            s,
            |e| matches!(e,OnlineEvent::Sketch{id,preview:Some(_)} if *id==a.member_id()),
        )?;
    }
    assert!(b.sharing().3 > before);
    let rx = voice::test_receiver(&b);
    let body = voice::test_voice();
    let live = mesh::Live::Voice(body.clone());
    let ids = a.mesh.send(&live);
    assert_eq!(ids, vec![b.member_id()]);
    a.outgoing
        .as_ref()
        .unwrap()
        .send(Packet::Sent(ids, live.clone()))
        .unwrap();
    let (id, _, _) = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    assert_eq!(id, a.member_id());
    assert!(rx.recv_timeout(Duration::from_millis(150)).is_err());
    host.moderate(a.member_id(), control::Action::Mute(true))?;
    wait(
        &b,
        |e| matches!(e,OnlineEvent::Rules(r) if r.muted.contains(&a.member_id())),
    )?;
    a.mesh.send(&live);
    assert!(rx.recv_timeout(Duration::from_millis(250)).is_err());
    host.kick_member(a.member_id())?;
    until(|| b.sharing().1 == 0);
    assert_eq!(b.backup_id(), None);
    Ok(())
}
// Loopback RTT depends on CI scheduler load. Supply exact clock readings
// when the test needs a particular peer to take over. Messages, membership
// changes, seat redemption and document delivery still use live endpoints.
fn set_latencies(host: &OnlineSession, readings: &[(u64, u64)]) {
    let h = host.host.as_ref().unwrap();
    let mut p = h.peers.lock().unwrap();
    let now = Instant::now();
    for &(who, ms) in readings {
        let q = p.get_mut(&who).unwrap().2.probe.as_mut().unwrap();
        let seq = q.begin(now - Duration::from_millis(ms));
        q.record(seq, now);
    }
    h.reconsider_backup(&p);
}

#[test]
fn backup_is_reselected_at_151_ms_and_suspended_when_all_are_slow() -> Result<(), String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = Reset;
    let (host, target, doc) = room()?;
    host.backup_enabled(true);
    let a = join(&target, "First", &doc)?;
    let b = join(&target, "Second", &doc)?;
    let (first, second) = (a.member_id(), b.member_id());
    until(|| host.ping_ms(first).is_some() && host.ping_ms(second).is_some());
    set_latencies(&host, &[(first, 30), (second, 150)]);
    until(|| a.backup_id() == Some(first) && b.backup_id() == Some(first));
    set_latencies(&host, &[(first, 151), (second, 150)]);
    until(|| a.backup_id() == Some(second) && b.backup_id() == Some(second));
    set_latencies(&host, &[(first, 151), (second, 181)]);
    until(|| a.backup_id().is_none() && b.backup_id().is_none());
    set_latencies(&host, &[(first, 90), (second, 180)]);
    until(|| a.backup_id() == Some(first) && b.backup_id() == Some(first));
    host.end_session()?;
    Ok(())
}

#[test]
fn assisted_host_loss_needs_unanimous_guests_and_retains_seats() -> Result<(), String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = Reset;
    let (host, target, doc) = room()?;
    host.backup_enabled(true);
    let a = join(&target, "First", &doc)?;
    let b = join(&target, "Second", &doc)?;
    set_latencies(&host, &[(a.member_id(), 15), (b.member_id(), 85)]);
    until(|| {
        a.backup_id() == Some(a.member_id())
            && b.backup_id() == a.backup_id()
            && b.sharing().1 == 1
            && a.sharing().1 == 1
    });
    host.close();
    drop(host);
    let OnlineEvent::HostHandoff {
        address,
        limit,
        title,
        room_code,
        transfer,
        promote,
        ..
    } = wait_bounded(&a, |e| matches!(e, OnlineEvent::HostHandoff { .. }), 85)?
    else {
        unreachable!()
    };
    assert!(promote);
    let next = a.continue_room(
        address,
        Some(doc.clone()),
        title,
        room_code,
        limit,
        *transfer,
        "First".into(),
        1,
    )?;
    let id = b.member_id();
    let mut follower = follow(b, false)?;
    assert_eq!(connected(&mut follower)?, doc);
    assert_eq!(follower.member_id(), id);
    assert!(next.is_host);
    Ok(())
}

#[test]
fn assisted_snapshot_uses_two_guests_and_host_for_changed_data() -> Result<(), String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = Reset;
    let (host, target, mut doc) = room()?;
    let a = join(&target, "Mona", &doc)?;
    let b = join(&target, "Salma", &doc)?;
    let uploaded = (a.sharing().2, b.sharing().2);
    // No existing guest has the changed part. The host must fill in this gap.
    doc.layers[0].keyframes.get_mut(&1).unwrap().strokes[0].points[6899].x = 19.25;
    *host.host.as_ref().unwrap().project.lock().unwrap() = doc.clone();
    let c = join(&target, "Ayman", &doc)?;
    let u = a.sharing().2 - uploaded.0;
    let v = b.sharing().2 - uploaded.1;
    eprintln!(
        "Two guest uploads: {u} and {v} bytes, new member received {}",
        c.sharing().3
    );
    assert!(u > 0 && v > 0);
    assert_eq!(c.sharing().3, u + v);
    assert!(c.backup_id().is_none());
    host.backup_enabled(true);
    until(|| c.backup_id().is_some());
    let mut classic = OnlineSession::join_room(
        target,
        "9876".into(),
        "Classic".into(),
        1,
        OnlineMode::Drawing,
    )?;
    assert_eq!(connected(&mut classic)?, doc);
    until(|| c.backup_id().is_none());
    Ok(())
}

#[test]
fn graceful_handoff_reuses_peer_endpoint_and_preserves_room_mute() -> Result<(), String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = Reset;
    let (host, target, doc) = room()?;
    let a = join(&target, "First", &doc)?;
    let b = join(&target, "Second", &doc)?;
    let id = b.member_id();
    until(|| a.peer_ping(id).is_some() && b.peer_ping(a.member_id()).is_some());
    set_latencies(&host, &[(a.member_id(), 150), (id, 151)]);
    host.moderate(id, control::Action::Mute(true))?;
    wait(
        &a,
        |e| matches!(e,OnlineEvent::Rules(r) if r.muted.contains(&id)),
    )?;
    assert!(host.handoff_before_leave()?);
    let next = follow(a, true)?;
    let mut follower = follow(b, false)?;
    assert_eq!(connected(&mut follower)?, doc);
    assert_eq!(follower.member_id(), id);
    wait(
        &follower,
        |e| matches!(e,OnlineEvent::Rules(r) if r.muted.contains(&id)),
    )?;
    assert!(next.is_host);
    Ok(())
}

#[test]
fn explicit_offline_with_an_active_backup_closes_the_room_for_everyone() -> Result<(), String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = Reset;
    let (host, target, doc) = room()?;
    host.backup_enabled(true);
    let a = join(&target, "First", &doc)?;
    let b = join(&target, "Second", &doc)?;
    until(|| a.backup_id().is_some() && b.backup_id().is_some() && a.sharing().1 == 1);
    host.end_session()?;
    for guest in [&a, &b] {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            match guest
                .event_rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .map_err(|e| e.to_string())?
            {
                OnlineEvent::Disconnected(note) => {
                    assert!(note.starts_with("Host switched offline"), "{note}");
                    break;
                }
                OnlineEvent::HostHandoff { .. } => panic!("Offline room was reopened"),
                _ => {}
            }
        }
    }
    Ok(())
}

#[test]
fn leaving_member_releases_the_seat_and_clears_policy_for_everyone() -> Result<(), String> {
    use control::Action;
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = Reset;
    let (host, target, doc) = room()?;
    let a = join(&target, "A2", &doc)?;
    let b = join(&target, "B", &doc)?;
    let id = a.member_id();
    host.moderate(id, Action::Delegate(true))?;
    host.moderate(id, Action::Mute(true))?;
    host.moderate(id, Action::Chat(false))?;
    for s in [&host, &b] {
        wait(s, |e| matches!(e,OnlineEvent::Rules(r) if r.delegate==Some(id) && r.muted.contains(&id) && r.read_only_chat.contains(&id)))?;
    }
    a.close();
    for s in [&host, &b] {
        wait(s, |e| matches!(e,OnlineEvent::Rules(r) if r.delegate.is_none() && !r.moderators.contains(&id) && !r.muted.contains(&id) && !r.read_only_chat.contains(&id)))?;
    }
    until(|| host.host.as_ref().unwrap().member_count() == 2);
    Ok(())
}

#[test]
fn delegated_takeover_returns_host_as_guest_and_keeps_chat_policy() -> Result<(), String> {
    use control::Action;
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = Reset;
    let (host, target, doc) = room()?;
    let mut a = join(&target, "Admin", &doc)?;
    let b = join(&target, "B", &doc)?;
    let id = a.member_id();
    let other = b.member_id();
    let h = host.host.as_ref().unwrap();
    assert!(h.moderate(id, id, Action::TakeOver).is_err());
    host.moderate(id, Action::Moderator(true))?;
    assert!(h.moderate(id, id, Action::Delegate(true)).is_err());
    assert!(h.moderate(id, id, Action::TakeOver).is_err());
    host.moderate(id, Action::Delegate(true))?;
    assert!(h.moderate(other, id, Action::TakeOver).is_err());
    let OnlineEvent::Rules(r) = wait(
        &a,
        |e| matches!(e,OnlineEvent::Rules(r) if r.delegate==Some(id)),
    )?
    else {
        unreachable!()
    };
    a.rules = r;
    a.moderate(other, Action::Chat(false))?;
    wait(
        &host,
        |e| matches!(e,OnlineEvent::Rules(r) if r.read_only_chat.contains(&other)),
    )?;
    // Simulate a client with a stale UI. The host still drops its text.
    h.chat(other, "blocked".into());
    h.chat(0, "sentinel".into());
    let OnlineEvent::Chat(line) = wait(&host, |e| matches!(e, OnlineEvent::Chat(_)))? else {
        unreachable!()
    };
    assert_eq!(line.text, "sentinel");
    a.moderate(id, Action::TakeOver)?;
    wait(
        &host,
        |e| matches!(e,OnlineEvent::TakeOver(who) if *who==id),
    )?;
    host.transfer_to_delegate(id)?;
    let next = follow(a, true)?;
    let mut prior = follow(host, false)?;
    let mut second = follow(b, false)?;
    assert_eq!(connected(&mut prior)?, doc);
    assert_eq!(connected(&mut second)?, doc);
    assert_eq!(prior.member_id(), id);
    assert!(!prior.is_host && next.is_host);
    assert!(next.rules.read_only_chat.contains(&other));
    assert_eq!(next.rules.delegate, None);
    assert!(!next.rules.moderators.contains(&id));
    next.moderate(id, Action::Mute(true))?;
    next.moderate(id, Action::Draw(false))?;
    next.moderate(id, Action::Chat(false))?;
    wait(
        &prior,
        |e| matches!(e,OnlineEvent::Rules(r) if r.muted.contains(&id) && r.read_only_chat.contains(&id)),
    )?;
    next.moderate(id, Action::Kick)?;
    assert!(matches!(wait(&prior,|_|false), Err(e) if e.contains("Removed from the room")));
    next.end_session()?;
    Ok(())
}

#[test]
fn swap_hosts_preserves_distinct_drawing_ownership() {
    let mut p = AniProject::default();
    p.layers = vec![p.layers[0].clone(); 3];
    for (i, l) in p.layers.iter_mut().enumerate() {
        l.room_key = ((i as u64 + 1) << 32) | 123;
    }
    let original = p.clone();
    owned_layers::swap_host(&mut p, 2);
    assert_eq!(
        p.layers
            .iter()
            .map(|l| owned_layers::owner(l.room_key))
            .collect::<Vec<_>>(),
        [2, 1, 0]
    );
    owned_layers::swap_host(&mut p, 2);
    assert_eq!(p, original);
}
