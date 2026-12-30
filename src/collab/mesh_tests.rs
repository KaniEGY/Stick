use super::*;
pub(super) struct Reset;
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
pub(super) fn join(target: &str, name: &str, doc: &AniProject) -> Result<OnlineSession, String> {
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
    let a = join(&target, "First", &doc)?;
    let b = join(&target, "Second", &doc)?;
    let (first, second) = (a.member_id(), b.member_id());
    until(|| host.ping_ms(first).is_some() && host.ping_ms(second).is_some());
    set_latencies(&host, &[(first, 145), (second, 15)]);
    assert_eq!(host.backup_id(), Some(first));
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
fn automatic_recovery_also_works_for_a_single_guest() -> Result<(), String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = Reset;
    let (host, target, doc) = room()?;
    let guest = join(&target, "First", &doc)?;
    set_latencies(&host, &[(guest.member_id(), 25)]);
    until(|| guest.backup_id() == Some(guest.member_id()));
    host.close();
    drop(host);
    wait_bounded(&guest, |e| matches!(e, OnlineEvent::HostHandoff {promote:true,..}), 85)?;
    Ok(())
}

#[test]
fn assisted_host_loss_needs_unanimous_guests_and_retains_seats() -> Result<(), String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = Reset;
    let (host, target, doc) = room()?;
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
pub(super) fn wait_address(host:&OnlineSession) -> String {
    until(||host.internet_invite.lock().unwrap().is_some());
    let url=host.internet_invite.lock().unwrap().clone().unwrap();
    url
}

#[test]
fn managed_admission_announcement_transfer_return_and_password() -> Result<(), String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard=Reset;
    crate::internet::use_loopback(true);
    let doc=AniProject::default();
    let host=OnlineSession::host_managed("Studio".into(),"9876".into(),6,OnlineMode::Drawing,doc.clone(),"Original".into(),1)?;
    let target=wait_address(&host);
    let observer=join(&target,"Artist",&doc)?;
    let mut staff=OnlineSession::join_managed(target,"Director".into(),1,OnlineMode::Drawing,managed::test_role(),mesh::AUTO_CAP)?;
    assert_eq!(connected(&mut staff)?,doc);
    let id=staff.member_id();
    for session in [&host,&observer,&staff] {
        wait(session,|e|matches!(e,OnlineEvent::Rules(r) if r.managed && r.delegate==Some(id) && r.moderators.contains(&id)))?;
    }
    assert!(observer.give_host(id,&doc).is_err());
    let h=host.host.as_ref().unwrap();
    assert!(h.moderate(observer.member_id(),id,control::Action::TakeOver).is_err());
    h.moderate(id,id,control::Action::TakeOver)?;
    wait(&host,|e|matches!(e,OnlineEvent::TakeOver(who) if *who==id))?;
    host.transfer_to_delegate(id)?;
    let next=follow(staff,true)?;
    let mut prior=follow(host,false)?;
    let mut artist=follow(observer,false)?;
    assert_eq!(connected(&mut prior)?,doc);
    assert_eq!(connected(&mut artist)?,doc);
    assert!(next.is_host && !prior.is_host);
    assert_eq!(next.rules.former_host,Some(prior.member_id()));
    assert_eq!(next.rules.active_admin,Some(0));
    let new_host=next.host.as_ref().unwrap();
    assert_ne!(new_host.local.color,new_host.peers.lock().unwrap()[&prior.member_id()].1.color);
    let mut duplicate=OnlineSession::join_managed(wait_address(&next),"Other".into(),1,OnlineMode::Drawing,managed::test_role(),mesh::AUTO_CAP)?;
    assert!(connected(&mut duplicate).unwrap_err().contains("authorized"));
    assert!(!next.rules.moderators.contains(&prior.member_id()));
    let target=wait_address(&next);
    let mut wrong=OnlineSession::join_room(target.clone(),"wrong".into(),"Visitor".into(),1,OnlineMode::Drawing)?;
    assert!(connected(&mut wrong).unwrap_err().contains("password"));
    let newcomer=join(&target,"More",&doc)?;
    next.give_host(prior.member_id(),&doc)?;
    let restored=follow(prior,true)?;
    let mut old_admin=follow(next,false)?;
    let mut artist=follow(artist,false)?;
    let mut newcomer=follow(newcomer,false)?;
    for s in [&mut old_admin,&mut artist,&mut newcomer] {assert_eq!(connected(s)?,doc);}
    assert!(restored.is_host && !old_admin.is_host);
    assert!(restored.host.as_ref().unwrap().join_key.is_some());
    assert_eq!(restored.rules.active_admin,Some(old_admin.member_id()));
    assert_eq!(restored.rules.delegate,restored.rules.active_admin);
    assert!(restored.rules.valid());
    restored.end_session()?;
    Ok(())
}

#[test]
fn private_rooms_never_offer_a_staff_seat() -> Result<(),String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard=Reset;
    let (host,target,_)=room()?;
    let mut staff=OnlineSession::join_managed(target,"Director".into(),1,OnlineMode::Drawing,managed::test_role(),mesh::AUTO_CAP)?;
    assert!(connected(&mut staff).unwrap_err().contains("authorized"));
    assert_eq!(host.host.as_ref().unwrap().member_count(),1);
    host.end_session()?;
    Ok(())
}

#[test]
fn admin_notice_waits_for_roster_and_does_not_repeat() -> Result<(),String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e|e.into_inner());
    let _guard=Reset;
    let (mut host,_,_)=room()?;
    let mut member=host.host.as_ref().unwrap().local.clone();
    member.id=4;
    member.name="Director".into();
    host.rules.managed=true;
    host.rules.moderators.insert(4);
    host.rules.delegate=Some(4);
    let mut app=crate::StickApp::new(&egui::Context::default());
    app.online_session=Some(host);
    app.online_participants=vec![member.clone()];
    app.announce_admin();
    assert!(app.room_tools.notice.is_none()); // A regular delegate isn't a code holder.
    for (lang,word) in [(crate::AppLang::Arabic,"أدمن"),(crate::AppLang::English,"admin")] {
        app.config.lang=lang;
        app.room_tools=Default::default();
        app.online_participants.clear();
        app.online_session.as_mut().unwrap().rules.active_admin=Some(4);
        app.announce_admin();
        assert!(app.room_tools.notice.is_none());
        app.online_participants.push(member.clone());
        app.announce_admin();
        let message=app.room_tools.notice.take().unwrap();
        assert!(message.contains(word) && message.contains("Director"));
        app.announce_admin();
        assert!(app.room_tools.notice.is_none());
    }
    app.online_session.take().unwrap().end_session()?;
    Ok(())
}

#[test]
fn sixteen_person_room_keeps_all_seats_and_rejects_overflow() -> Result<(),String> {
    let _lock=TRANSPORT.lock().unwrap_or_else(|e|e.into_inner());
    let _guard=Reset;
    crate::internet::use_loopback(true);
    let doc=AniProject::default();
    let host=OnlineSession::host_internet("Full studio".into(),"9876".into(),16,OnlineMode::Drawing,doc.clone(),"Host".into(),1)?;
    let target=wait_address(&host);
    let mut guests=Vec::new();
    for n in 1..=16 {
        let mut guest=OnlineSession::join_room(target.clone(),"9876".into(),format!("Artist {n}"),1,OnlineMode::Drawing)?;
        if n==16 {
            assert!(connected(&mut guest).unwrap_err().contains("full"));
        }else{
            assert_eq!(connected(&mut guest)?,doc);
            guests.push(guest);
        }
    }
    assert_eq!(host.host.as_ref().unwrap().member_count(),16);
    let OnlineEvent::Roster(people)=wait(&guests[0],|e| matches!(e,OnlineEvent::Roster(r) if r.len()==16))?
        else {unreachable!()};
    assert_eq!(people.iter().map(|p|p.color).collect::<std::collections::HashSet<_>>().len(),16);
    host.end_session()?;
    Ok(())
}

#[test]
fn exposure_updates_follow_the_connected_receivers_wire_format() -> Result<(), String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = Reset;
    crate::internet::use_loopback(true);
    let mut doc = AniProject::default();
    owned_layers::start(&mut doc);
    doc.total_frames = 5;
    doc.layers[0].exposure_end = 5;
    doc.layers[0].keyframes.entry(5).or_default().label = "Last".into();
    let host = OnlineSession::host_internet(
        "Studio".into(), "9876".into(), 3, OnlineMode::Drawing, doc.clone(), "Host".into(), 1,
    )?;
    host.set_baseline(&doc);
    let guest = join(&wait_address(&host), "Artist", &doc)?;
    let mut received = doc.clone();
    for supported in [true, false, true] {
        // Simulate an old receiver by changing only the negotiated capability.
        let h = host.host.as_ref().unwrap();
        h.peers.lock().unwrap().get_mut(&guest.member_id()).unwrap().2.compact_holds = supported;
        crate::timeline_ops::apply_frame_edit(
            &mut doc, 0, 1, crate::timeline_ops::FrameAction::ExtendHold,
        )?;
        host.sync_local_changes(&doc)?;
        let OnlineEvent::Layers { user, delta } = wait(&guest,
            |e| matches!(e, OnlineEvent::Layers { .. }))? else { unreachable!() };
        assert_eq!(delta.compact_hold(), supported);
        if supported {
            // The baseline can accept this edit but the local view is stale.
            // Neither copy may advance if the incoming operation is rejected.
            let mut stale = received.clone();
            stale.layers[0].exposure_end += 2;
            let before = stale.clone();
            assert!(guest.ingest_layers(&mut stale, user, &delta).is_err());
            assert_eq!(stale, before);
            assert_eq!(guest.restore_known().as_ref(), Some(&received));
        }
        guest.ingest_layers(&mut received, user, &delta)?;
        assert_eq!(doc, received);
        assert_eq!(*h.project.lock().unwrap(), doc);
    }
    host.end_session()?;
    Ok(())
}
