// Real encrypted endpoints with local discovery. Only the temporary visitor
// needs an invitation from the host. Administrator commands need no UI reply.
use super::*;
use control::Action;
use mesh_tests::{join, wait_address, Reset};

fn ready_admin(host: &OnlineSession, doc: &AniProject) -> Result<OnlineSession, String> {
    let mut admin = OnlineSession::join_managed(
        wait_address(host),
        "Director".into(),
        1,
        OnlineMode::Drawing,
        managed::test_role(),
        mesh::AUTO_CAP,
    )?;
    assert_eq!(&connected(&mut admin)?, doc);
    let OnlineEvent::Rules(rules) = wait(
        &admin,
        |event| matches!(event, OnlineEvent::Rules(r) if r.active_admin == Some(admin.member_id())),
    )?
    else {
        unreachable!()
    };
    admin.rules = rules;
    Ok(admin)
}

fn expect_direct_transfer(host: &OnlineSession, who: u64) -> Result<OnlineSession, String> {
    wait(host, |e| match e {
        OnlineEvent::TakeOver(id) => *id == who,
        OnlineEvent::ModeratorRequest(_) | OnlineEvent::Visit(_) => {
            panic!("Unexpected host approval")
        }
        _ => false,
    })?;
    host.transfer_to_delegate(who)?;
    match wait(host, |event| {
        matches!(
            event,
            OnlineEvent::ControlError(_) | OnlineEvent::HostHandoff { .. }
        )
    })? {
        OnlineEvent::HostHandoff {
            address,
            project,
            title,
            room_code,
            limit,
            transfer,
            promote: false,
        } => host.continue_room(
            address,
            project,
            title,
            room_code,
            limit,
            *transfer,
            "Original".into(),
            1,
        ),
        OnlineEvent::ControlError(e) => Err(e),
        _ => panic!("Unexpected promotion"),
    }
}

#[test]
fn managed_takeover_keeps_approved_viewer_without_another_prompt() -> Result<(), String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = Reset;
    crate::internet::use_loopback(true);
    let doc = AniProject::default();
    let mode = OnlineMode::Drawing;
    let host = OnlineSession::host_managed(
        "Studio".into(),
        "9876".into(),
        3,
        mode,
        doc.clone(),
        "Original".into(),
        1,
    )?;
    let target = wait_address(&host);
    let mut visitor = OnlineSession::request_visit(target.clone(), "Viewer".into(), 1, mode)?;
    let OnlineEvent::Visit(visit) = wait(&host, |e| matches!(e, OnlineEvent::Visit(_)))? else {
        unreachable!()
    };
    visit.reply.send(true).unwrap();
    connected(&mut visitor)?;
    let viewer = visitor.member_id();
    assert!(!visitor.can_draw());
    let artist = join(&target, "Artist", &doc)?;
    let admin = ready_admin(&host, &doc)?;
    let id = admin.member_id();
    admin.moderate(id, Action::TakeOver)?;
    let mut prior = expect_direct_transfer(&host, id)?;
    let next = follow(admin, true)?;
    let mut visitor = follow(visitor, false)?;
    let mut artist = follow(artist, false)?;
    connected(&mut prior)?;
    connected(&mut artist)?;
    connected(&mut visitor)?;
    assert_eq!(visitor.member_id(), viewer);
    assert!(!visitor.can_draw());
    assert!(
        next.host.as_ref().unwrap().peers.lock().unwrap()[&viewer]
            .2
            .visitor
    );
    assert!(next.moderate(viewer, Action::Delegate(true)).is_err());
    assert_eq!(next.rules.active_admin, Some(0));
    assert!(next.is_host);
    next.end_session()?;
    Ok(())
}

fn apply_next_rules(s: &mut OnlineSession) -> Result<(), String> {
    let OnlineEvent::Rules(rules) = wait(s, |e| matches!(e, OnlineEvent::Rules(_)))? else {
        unreachable!()
    };
    s.rules = rules;
    Ok(())
}

#[test]
fn normal_admission_then_direct_control_and_room_operations() -> Result<(), String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = Reset;
    crate::internet::use_loopback(true);
    let mut doc = AniProject::default();
    doc.layers.push(doc.layers[0].clone());
    owned_layers::start(&mut doc);
    let host = OnlineSession::host_managed(
        "Studio".into(),
        "9876".into(),
        4,
        OnlineMode::Drawing,
        doc.clone(),
        "Original".into(),
        1,
    )?;
    let target = wait_address(&host);
    let mut member = join(&target, "Member", &doc)?;
    let artist = join(&target, "Other", &doc)?;
    let id = member.member_id();
    apply_next_rules(&mut member)?;
    assert!(member.can_activate_here());
    assert!(member.take_control(None).is_err());
    member.take_control(Some(&managed::test_role()))?;
    let mut prior = expect_direct_transfer(&host, id)?;
    let next = follow(member, true)?;
    let mut other = follow(artist, false)?;
    let transferred = connected(&mut prior)?;
    assert_eq!(connected(&mut other)?, transferred);
    assert!(next.is_host && !prior.is_host);
    assert_eq!(next.rules.active_admin, Some(0));
    let old = prior.member_id();
    assert!(!next.rules.moderators.contains(&old));
    assert!(prior.take_control(None).is_err());
    assert!(prior.switch_mode(OnlineMode::Animation).is_err());
    assert!(prior.moderate(0, Action::Kick).is_err());
    let peer = other.member_id();
    next.moderate(peer, Action::Moderator(true))?;
    let h = next.host.as_ref().unwrap();
    assert!(h.moderate(peer, 0, Action::Mute(true)).is_err());
    next.moderate(peer, Action::Moderator(false))?;
    next.moderate(old, Action::Mute(true))?;
    next.moderate(old, Action::Chat(false))?;
    next.allow_drawing(old, false)?;
    next.allow_reorder(old, false)?;
    let OnlineEvent::Rules(disabled) = wait(
        &prior,
        |e| matches!(e,OnlineEvent::Rules(r) if r.muted.contains(&old) && r.read_only_chat.contains(&old)),
    )?
    else {
        unreachable!()
    };
    prior.rules = disabled;
    wait(
        &prior,
        |e| matches!(e,OnlineEvent::Roster(r) if r.iter().any(|p|p.id==old && !p.can_draw && !p.can_reorder)),
    )?;
    assert!(!prior.can_draw() && !prior.can_reorder());
    assert!(!prior.send_chat("Blocked".into()));
    // Host-side policy remains authoritative even with an outdated client.
    h.chat(old, "Blocked".into());
    assert!(!next
        .events()
        .iter()
        .any(|e| matches!(e, OnlineEvent::Chat(_))));
    next.moderate(old, Action::Mute(false))?;
    next.moderate(old, Action::Chat(true))?;
    next.allow_drawing(old, true)?;
    next.allow_reorder(old, true)?;
    let OnlineEvent::Rules(enabled) = wait(
        &prior,
        |e| matches!(e,OnlineEvent::Rules(r) if !r.muted.contains(&old) && !r.read_only_chat.contains(&old)),
    )?
    else {
        unreachable!()
    };
    prior.rules = enabled;
    wait(
        &prior,
        |e| matches!(e,OnlineEvent::Roster(r) if r.iter().any(|p|p.id==old && p.can_draw && p.can_reorder)),
    )?;
    assert!(prior.send_chat("Allowed".into()));
    wait(
        &next,
        |e| matches!(e,OnlineEvent::Chat(line) if line.text=="Allowed"),
    )?;
    assert!(prior.can_draw() && prior.can_reorder());
    next.change_member_name(old, "Former host".into())?;
    next.change_member_color(old, [61, 142, 233])?;
    wait(
        &prior,
        |e| matches!(e,OnlineEvent::Roster(r) if r.iter().any(|p|p.id==old && p.name=="Former host" && p.color==[61,142,233])),
    )?;
    next.switch_mode(OnlineMode::Animation)?;
    wait(&other, |e| {
        matches!(e, OnlineEvent::Mode(OnlineMode::Animation))
    })?;
    next.switch_mode(OnlineMode::Drawing)?;
    wait(&prior, |e| {
        matches!(e, OnlineEvent::Mode(OnlineMode::Drawing))
    })?;
    let key = transferred.layers[1].room_key;
    assert_eq!(owned_layers::owner(key), old);
    next.remove_layer(key)?;
    wait(&prior, |e| matches!(e,OnlineEvent::Removed(k) if *k==key))?;
    next.kick_member(old)?;
    assert!(matches!(wait(&prior,|_|false),Err(e) if e.contains("Removed from the room")));
    next.moderate(
        peer,
        Action::Block {
            seconds: 60,
            reason: "Studio rule".into(),
        },
    )?;
    assert!(matches!(wait(&other,|_|false),Err(e) if e.contains("Studio rule")));
    assert_eq!(next.end_session()?.layers.len(), 1);
    Ok(())
}

#[test]
fn inline_admin_is_unavailable_in_private_rooms_and_rejects_invalid_proof() -> Result<(), String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = Reset;
    crate::internet::use_loopback(true);
    for managed_room in [false, true] {
        let doc = AniProject::default();
        let start = if managed_room {
            OnlineSession::host_managed
        } else {
            OnlineSession::host_internet
        };
        let host = start(
            "Studio".into(),
            "9876".into(),
            4,
            OnlineMode::Drawing,
            doc.clone(),
            "Host".into(),
            1,
        )?;
        let mut guest = join(&wait_address(&host), "Artist", &doc)?;
        apply_next_rules(&mut guest)?;
        assert_eq!(guest.can_activate_here(), managed_room);
        if !managed_room {
            assert!(guest.take_control(Some(&managed::test_role())).is_err());
        }
        guest
            .outgoing
            .as_ref()
            .unwrap()
            .send(Packet::ActivateStaff {
                response: "invalid".into(),
            })
            .unwrap();
        wait(&guest, |e| matches!(e, OnlineEvent::ControlError(_)))?;
        assert!(host
            .host
            .as_ref()
            .unwrap()
            .rules
            .lock()
            .unwrap()
            .active_admin
            .is_none());
        assert!(!host.events().iter().any(|e| matches!(
            e,
            OnlineEvent::TakeOver(_) | OnlineEvent::ModeratorRequest(_)
        )));
        host.end_session()?;
    }
    Ok(())
}

#[test]
fn missing_admin_returns_expire_and_release_the_role_and_seat() -> Result<(), String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = Reset;
    crate::internet::use_loopback(true);
    let doc = AniProject::default();
    let host = OnlineSession::host_managed(
        "Studio".into(),
        "9876".into(),
        2,
        OnlineMode::Drawing,
        doc.clone(),
        "Host".into(),
        1,
    )?;
    let admin = ready_admin(&host, &doc)?;
    let id = admin.member_id();
    admin.take_control(None)?;
    let mut prior = expect_direct_transfer(&host, id)?;
    let next = follow(admin, true)?;
    connected(&mut prior)?;
    next.give_host(prior.member_id(), &doc)?;
    let restored = follow(prior, true)?;
    wait(&next, |e| matches!(e, OnlineEvent::HostHandoff { .. }))?;
    next.close();
    let h = restored.host.as_ref().unwrap();
    assert!(h.rules.lock().unwrap().active_admin.is_some());
    assert_eq!(h.seats.lock().unwrap().len(), 1);
    h.release_expired_seats(Instant::now() + Duration::from_secs(61));
    assert!(h.rules.lock().unwrap().active_admin.is_none());
    assert!(h.seats.lock().unwrap().is_empty());
    let returned = ready_admin(&restored, &doc)?;
    assert!(returned.rules.active_admin == Some(returned.member_id()));
    restored.end_session()?;
    Ok(())
}

#[test]
fn failed_promotion_does_not_disconnect_other_artists() -> Result<(), String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = Reset;
    crate::internet::use_loopback(true);
    let doc = AniProject::default();
    let host = OnlineSession::host_managed(
        "Studio".into(),
        "9876".into(),
        4,
        OnlineMode::Drawing,
        doc.clone(),
        "Host".into(),
        1,
    )?;
    let target = wait_address(&host);
    let guest = join(&target, "Artist", &doc)?;
    let h = host.host.as_ref().unwrap();
    // Model the connection closing just after the election and before send.
    let (tx, rx) = mailbox::channel();
    drop(rx);
    let mut member = h.local.clone();
    member.id = 7;
    member.name = "Departed".into();
    h.peers.lock().unwrap().insert(
        7,
        (
            tx,
            member,
            Route {
                compact_holds: false,
                admin_messages: false,
                assist: false,
                target,
                visitor: false,
                alias: String::new(),
                probe: None,
            },
        ),
    );
    assert!(OnlineSession::handoff(h, Some(7), true).is_err());
    h.peers.lock().unwrap().remove(&7);
    assert!(!h.transferring.load(Ordering::Acquire));
    assert!(host.send_chat("Room intact".into()));
    wait(&guest, |e| match e {
        OnlineEvent::HostHandoff { .. } => panic!("artist redirected to failed successor"),
        OnlineEvent::Chat(line) => line.text == "Room intact",
        _ => false,
    })?;
    host.end_session()?;
    Ok(())
}

#[test]
fn system_notes_reach_only_the_target_and_only_admin_can_change_room_level() -> Result<(),String> {
    let _lock = TRANSPORT.lock().unwrap_or_else(|e| e.into_inner());
    let _guard = Reset;
    crate::internet::use_loopback(true);
    let mut doc=AniProject::default();
    owned_layers::start(&mut doc);
    let mut host=OnlineSession::host_managed("Studio".into(),"9876".into(),5,OnlineMode::Drawing,doc.clone(),"Original".into(),2)?;
    let target=wait_address(&host);
    let artist=join(&target,"Artist",&doc)?;
    let observer=join(&target,"Observer",&doc)?;
    let person=artist.member_id();
    let admin=ready_admin(&host,&doc)?;
    let id=admin.member_id();
    // Inspect the actual toolbar in both languages, even with a narrow window.
    let ctx=egui::Context::default();
    let mut tools=crate::room_tools::Tools::default();
    for lang in [crate::AppLang::English,crate::AppLang::Arabic] {
        for (room,role,expected) in [(&artist,None,false),(&admin,None,true),(&host,None,false),
            (&artist,Some(managed::test_role()),true)] {
            let out=ctx.run(egui::RawInput{
                screen_rect:Some(egui::Rect::from_min_size(egui::Pos2::ZERO,egui::vec2(365.,420.))),
                ..Default::default()
            },|ctx|{egui::TopBottomPanel::top("room-toolbar").show(ctx,|ui|{
                ui.horizontal_wrapped(|ui|tools.button(ui,lang,room,&[],role.as_ref()));
            });});
            let caption=crate::tr(lang,"Admin","الأدمن");
            assert_eq!(out.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.job.text==caption)),expected);
        }
    }
    let cmd=|levels|Action::Message{text:"شغلك اتطور!".into(),levels};
    let h=host.host.as_ref().unwrap();
    host.moderate(observer.member_id(),Action::Moderator(true))?;
    assert!(h.moderate(0,person,cmd(Some((1,9)))).is_err());
    assert!(h.moderate(observer.member_id(),person,cmd(Some((1,20)))).is_err());
    assert!(h.moderate(person,person,cmd(Some((1,10)))).is_err());
    assert!(h.moderate(id,person,cmd(Some((1,u32::MAX)))).is_err());
    assert!(h.moderate(id,person,Action::Message{text:"\n".into(),levels:None}).is_err());
    assert!(h.moderate(id,person,Action::Message{text:"x".repeat(401),levels:None}).is_err());
    assert!(h.moderate(id,person,cmd(Some((5,6)))).is_err());
    h.peers.lock().unwrap().get_mut(&person).unwrap().2.admin_messages=false;
    assert!(h.moderate(id,person,cmd(Some((1,4)))).is_err());
    h.peers.lock().unwrap().get_mut(&person).unwrap().2.admin_messages=true;
    admin.moderate(person,cmd(Some((1,6))))?;
    let seen=wait(&artist,|e|matches!(e,OnlineEvent::AdminMessage(_)))?;
    assert!(matches!(seen, OnlineEvent::AdminMessage(note) if note.actor==id && note.target==person && note.text=="شغلك اتطور!" && note.levels==Some((1,6))));
    wait(&observer,|e|match e{
        OnlineEvent::AdminMessage(_)|OnlineEvent::Chat(_)=>panic!("Private text leaked"),
        OnlineEvent::Roster(p)=>p.iter().any(|m|m.id==person && m.level==6),
        _=>false
    })?;
    admin.moderate(person,cmd(None))?;
    wait(&artist,|e|matches!(e,OnlineEvent::AdminMessage(n) if n.levels.is_none()))?;
    admin.moderate(person,Action::Message{text:String::new(),levels:Some((6,0))})?;
    wait(&observer,|e|match e{
        OnlineEvent::AdminMessage(_)|OnlineEvent::Chat(_)=>panic!("Private text leaked"),
        OnlineEvent::Roster(p)=>p.iter().any(|m|m.id==person && m.level==0),
        _=>false
    })?;
    // The creator can be the target even before the administrative handoff.
    admin.moderate(0,cmd(Some((2,3))))?;
    wait(&host,|e|matches!(e,OnlineEvent::AdminMessage(n) if n.target==0 && n.levels==Some((2,3))))?;
    assert_eq!(h.local_level.load(Ordering::Relaxed),3);
    assert!(host.claim_host_admin(&managed::test_role()).is_err());
    admin.close();
    wait(&host, |e| matches!(e,OnlineEvent::Roster(p) if p.iter().all(|m|m.id!=id)))?;
    host.claim_host_admin(&managed::test_role())?;
    apply_next_rules(&mut host)?;
    assert!(host.active_admin());
    host.moderate(person,cmd(Some((0,1))))?;
    wait(&artist,|e|matches!(e,OnlineEvent::AdminMessage(n) if n.actor==0 && n.levels==Some((0,1))))?;
    Ok(())
}
