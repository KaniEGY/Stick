//! Opt-in, per-room Iroh transport. No global discovery or saved endpoint key.
//! The LAN protocol runs over a private in-process socket pair. Neither side
//! exposes a local TCP forwarding service or accepts arbitrary destinations.
use iroh::{defaults::prod, endpoint::{presets,Connection}, Endpoint, EndpointAddr, RelayMode, RelayUrl};
use std::{io, net::{Ipv4Addr,TcpListener,TcpStream}, sync::{Arc,Mutex,atomic::{AtomicBool,Ordering}}, thread, time::Duration};
use tokio::time::{sleep,timeout};

const ALPN: &[u8] = b"stick/room/1";
const SETUP: Duration = Duration::from_secs(30);
pub type Invite = Arc<Mutex<Option<String>>>;

fn relay(index: usize) -> Option<RelayUrl> {
    let hosts = [prod::EU_RELAY_HOSTNAME, prod::NA_EAST_RELAY_HOSTNAME,
                 prod::NA_WEST_RELAY_HOSTNAME, prod::AP_RELAY_HOSTNAME];
    format!("https://{}", hosts.get(index)?).parse().ok()
}

fn ticket(addr: &EndpointAddr) -> Option<String> {
    let home=addr.relay_urls().next()?;
    let n=(0..4).find(|&i| relay(i).as_ref()==Some(home))?;
    Some(format!("iroh-{n}-{}",addr.id))
}

fn parse(value: &str) -> Option<EndpointAddr> {
    let (region, key)=value.strip_prefix("iroh-")?.split_once('-')?;
    if region.len()!=1 || key.len()!=64 || !key.bytes().all(|b|b.is_ascii_hexdigit()) {return None;}
    let home=relay(region.parse().ok()?)?;
    Some(EndpointAddr::new(key.parse().ok()?).with_relay_url(home))
}

fn pair() -> io::Result<(TcpStream,TcpStream)> {
    let listener=TcpListener::bind((Ipv4Addr::LOCALHOST,0))?;
    let local=TcpStream::connect(listener.local_addr()?)?;
    let (bridge,peer)=listener.accept()?;
    if peer!=local.local_addr()? {return Err(io::Error::other("Local transport mismatch"));}
    bridge.set_nodelay(true)?;
    bridge.set_nonblocking(true)?;
    Ok((local,bridge))
}

async fn stopped(flag:Arc<AtomicBool>) {
    while flag.load(Ordering::Acquire) {sleep(Duration::from_millis(150)).await;}
}

async fn pipe(socket:TcpStream, conn:Connection, host:bool) -> Result<(),String> {
    let mut tcp=tokio::net::TcpStream::from_std(socket).map_err(|e|e.to_string())?;
    let (send,recv)=timeout(SETUP,async {
        if host {conn.accept_bi().await.map_err(|e|e.to_string())}
        else {conn.open_bi().await.map_err(|e|e.to_string())}
    }).await.map_err(|_|"Internet stream timed out")??;
    let mut stream=tokio::io::join(recv,send);
    tokio::io::copy_bidirectional(&mut tcp,&mut stream).await.map_err(|e|e.to_string())?;
    Ok(())
}

fn runtime() -> Result<tokio::runtime::Runtime,String> {
    tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e|e.to_string())
}

pub fn host(running:Arc<AtomicBool>, link:Invite, accept:impl Fn(TcpStream)+Send+Sync+'static,
            failed:impl FnOnce(String)+Send+'static) -> Result<(),String> {
    let rt=runtime()?;
    let accept=Arc::new(accept);
    thread::Builder::new().name("Stick Internet room".into()).spawn(move ||{
        rt.block_on(async move {
            let serve=async move {
                let endpoint=Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Default)
                    .alpns(vec![ALPN.to_vec()]).bind().await.map_err(|e|e.to_string())?;
                timeout(SETUP,endpoint.online()).await.map_err(|_|"Internet relay unavailable. Try again or use LAN.")?;
                let slots=Arc::new(tokio::sync::Semaphore::new(16));
                let mut tick=tokio::time::interval(Duration::from_secs(3));
                loop {
                    tokio::select! {
                        _=tick.tick()=>{
                            *link.lock().map_err(|_|"Room invite unavailable")?=ticket(&endpoint.addr());
                        }
                        incoming=endpoint.accept()=>{
                            let Some(incoming)=incoming else {return Err::<(),String>("Room endpoint closed".into())};
                            let Ok(permit)=slots.clone().try_acquire_owned() else {continue};
                            let accept=accept.clone();
                            tokio::spawn(async move {
                                let _permit=permit;
                                let Ok(Ok(conn))=timeout(SETUP,async move {incoming.await}).await else {return};
                                let Ok((local,bridge))=pair() else {return};
                                (accept)(local);
                                let _=pipe(bridge,conn,true).await;
                            });
                        }
                    }
                }
            };
            tokio::select! {
                _=stopped(running)=>{},
                result=serve=>if let Err(err)=result {failed(err);}
            }
        });
    }).map_err(|e|e.to_string())?;
    Ok(())
}

pub fn dial(target:&str,running:Arc<AtomicBool>) -> Result<TcpStream,String> {
    let addr=parse(target).ok_or("Invalid Stick internet invitation")?;
    let rt=runtime()?;
    let (local,bridge)=pair().map_err(|e|e.to_string())?;
    let (tx,rx)=std::sync::mpsc::channel();
    thread::Builder::new().name("Stick Internet guest".into()).spawn(move ||{
        rt.block_on(async move {
            let work=async {
                let result=timeout(SETUP,async {
                    let ep=Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Default)
                        .bind().await.map_err(|e|e.to_string())?;
                    let conn=ep.connect(addr,ALPN).await.map_err(|e|e.to_string())?;
                    Ok::<_,String>((ep,conn))
                }).await;
                match result {
                    Ok(Ok((_ep,conn)))=>{
                        if tx.send(Ok(())).is_ok(){let _=pipe(bridge,conn,false).await;}
                    }
                    _=>{let _=tx.send(Err("Internet room unreachable. Ask the host for a fresh invitation.".to_string()));}
                }
            };
            tokio::select!{ _=stopped(running)=>{}, _=work=>{} }
        });
    }).map_err(|e|e.to_string())?;
    rx.recv_timeout(SETUP+Duration::from_secs(2)).map_err(|_|"Internet connection cancelled or timed out")??;
    Ok(local)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read,Write};
    #[test]
    fn invitation_only_accepts_builtin_relay_and_endpoint() {
        let id=iroh::SecretKey::from_bytes(&[71;32]).public();
        let addr=EndpointAddr::new(id).with_relay_url(relay(0).unwrap());
        let text=ticket(&addr).unwrap();
        let invite=crate::online_invite::make_invite(&text,"01234567",true).unwrap();
        let parsed=crate::online_invite::parse_invite(&invite).unwrap();
        assert!(parsed.animation);
        assert_eq!(parse(&parsed.address).unwrap().id,id);
        assert!(parse(&text.replace("iroh-0-","iroh-9-")).is_none());
        assert!(parse("iroh-http://localhost/").is_none());
        assert!(parse("iroh-0-test").is_none());
    }

    #[test]
    fn encrypted_stream_carries_messages_in_both_directions() {
        runtime().unwrap().block_on(async {
            timeout(Duration::from_secs(20),async {
                let server=Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
                    .alpns(vec![ALPN.to_vec()]).bind().await.unwrap();
                let client=Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
                    .bind().await.unwrap();
                let port=server.bound_sockets().into_iter().find(|a|a.is_ipv4()).unwrap().port();
                let addr=EndpointAddr::new(server.id()).with_ip_addr((Ipv4Addr::LOCALHOST,port).into());
                let (a,b)=tokio::join!(client.connect(addr,ALPN),async{server.accept().await.unwrap().await});
                let (mut guest,gs)=pair().unwrap();
                let (mut host,hs)=pair().unwrap();
                let ga=tokio::spawn(pipe(gs,a.unwrap(),false));
                let ha=tokio::spawn(pipe(hs,b.unwrap(),true));
                tokio::task::spawn_blocking(move || {
                    let mut bytes=[0;5];
                    for socket in [&host,&guest] {
                        socket.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                    }
                    guest.write_all(b"paint").unwrap();host.read_exact(&mut bytes).unwrap();
                    assert_eq!(&bytes,b"paint");
                    host.write_all(b"frame").unwrap();guest.read_exact(&mut bytes).unwrap();
                    assert_eq!(&bytes,b"frame");
                }).await.unwrap();
                ga.abort();ha.abort();
            }).await.unwrap()
        });
    }
}
