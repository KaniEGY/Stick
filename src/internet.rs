//! Opt-in, per-room Iroh transport. No global discovery or saved endpoint key.
//! The LAN protocol runs over a private in-process socket pair. Neither side
//! exposes a local TCP forwarding service or accepts arbitrary destinations.
use crate::collab::mesh::{Channels,Mesh,PEER};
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

// The guest keeps its authenticated endpoint alive. Only a promotion from the
// current host starts the accept loop. No private key ever changes machines.
struct Service {
    running:Arc<AtomicBool>,
    link:Invite,
    accept:Arc<dyn Fn(TcpStream,String)+Send+Sync>,
    failed:Box<dyn FnOnce(String)+Send>,
}
#[derive(Default,Clone)]
pub struct Standby(Arc<Mutex<Option<tokio::sync::oneshot::Sender<Service>>>>);

pub fn valid(target:&str,remote:Option<&str>)->bool {
    parse(target).is_some_and(|addr|remote.is_none_or(|id|addr.id.to_string()==id))
}

async fn endpoint(peer:bool) -> Result<(Endpoint,String),String> {
    let mut protocols=vec![ALPN.to_vec()];if peer{protocols.push(PEER.to_vec());}
    let builder=Endpoint::builder(presets::Minimal).alpns(protocols);
    #[cfg(test)]
    if LOCAL_TEST.load(Ordering::Relaxed) {
        let ep=builder.relay_mode(RelayMode::Disabled).bind().await.map_err(|e|e.to_string())?;
        let port=ep.bound_sockets().into_iter().find(|a|a.is_ipv4()).unwrap().port();
        local_ports().lock().unwrap().insert(ep.id().to_string(),port);
        let id=format!("iroh-0-{}",ep.id());
        return Ok((ep,id));
    }
    let ep=builder.relay_mode(RelayMode::Default).bind().await.map_err(|e|e.to_string())?;
    ep.online().await;
    let address=ticket(&ep.addr()).ok_or("No supported relay available")?;
    Ok((ep,address))
}

#[cfg(test)]
static LOCAL_TEST: AtomicBool=AtomicBool::new(false);
#[cfg(test)]
fn local_ports()->&'static Mutex<std::collections::HashMap<String,u16>>{
    static PORTS:std::sync::OnceLock<Mutex<std::collections::HashMap<String,u16>>>=std::sync::OnceLock::new();
    PORTS.get_or_init(Default::default)
}
#[cfg(test)]
pub fn use_loopback(on:bool){LOCAL_TEST.store(on,Ordering::Relaxed);}

async fn serve(ep:Endpoint,address:String,service:Service){
    let Service{running,link,accept,failed}=service;
    let slots=Arc::new(tokio::sync::Semaphore::new(16));
    let mut tick=tokio::time::interval(Duration::from_secs(3));
    if let Ok(mut target)=link.lock(){*target=Some(address);}
    let shutdown=stopped(running);
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _=&mut shutdown=>{
                // Give pending final notices a chance to drain, then explicitly
                // signal transport closure to all remaining peers together.
                sleep(Duration::from_millis(350)).await;
                let _=timeout(Duration::from_secs(2),ep.close()).await;
                return;
            },
            _=tick.tick()=>{
                if let Some(addr)=ticket(&ep.addr()) {
                    if let Ok(mut target)=link.lock(){*target=Some(addr);}
                }
            }
            incoming=ep.accept()=>{
                let Some(incoming)=incoming else {failed("Room endpoint closed".into());return};
                let Ok(permit)=slots.clone().try_acquire_owned() else {continue};
                let accept=accept.clone();
                tokio::spawn(async move {
                    let _permit=permit;
                    let Ok(Ok(conn))=timeout(SETUP,async move {incoming.await}).await else {return};
                    if conn.alpn()!=ALPN{return;}
                    let Ok((local,bridge))=pair() else {return};
                    (accept)(local,conn.remote_id().to_string());
                    let _=pipe(bridge,conn,true).await;
                });
            }
        }
    }
}

pub fn host(running:Arc<AtomicBool>,link:Invite,standby:Option<Standby>,
            accept:impl Fn(TcpStream,String)+Send+Sync+'static,
            failed:impl FnOnce(String)+Send+'static)->Result<(),String>{
    let service=Service{running:running.clone(),link,accept:Arc::new(accept),failed:Box::new(failed)};
    if let Some(guest)=standby {
        let tx=guest.0.lock().map_err(|_|"Internet session busy")?.take().ok_or("Session expired")?;
        return tx.send(service).map_err(|_|"Guest endpoint unavailable".into());
    }
    let rt=runtime()?;
    thread::Builder::new().stack_size(8*1024*1024).name("Stick Internet room".into()).spawn(move ||{
        rt.block_on(async move {
            tokio::select! {
                _=stopped(running)=>{},
                result=timeout(SETUP,endpoint(false))=>match result {
                    Ok(Ok((ep,addr)))=>serve(ep,addr,service).await,
                    Ok(Err(err))=>(service.failed)(err),
                    Err(_)=>(service.failed)("Internet relay unavailable. Try LAN.".into()),
                }
            }
        });
    }).map_err(|e|e.to_string())?;
    Ok(())
}

pub(crate) fn destination(target:&str)->Result<EndpointAddr,String>{
    let addr=parse(target).ok_or("Invalid Stick internet invitation")?;
    #[cfg(test)]
    if LOCAL_TEST.load(Ordering::Relaxed) {
        let port=*local_ports().lock().unwrap().get(&addr.id.to_string()).ok_or("Unknown local endpoint")?;
        return Ok(EndpointAddr::new(addr.id).with_ip_addr((Ipv4Addr::LOCALHOST,port).into()));
    }
    Ok(addr)
}

pub fn dial(target:&str,running:Arc<AtomicBool>,standby:Standby,peers:Option<(Arc<Mesh>,Channels)>)->Result<(TcpStream,String),String>{
    let addr=destination(target)?;
    let rt=runtime()?;
    let (local,bridge)=pair().map_err(|e|e.to_string())?;
    let (tx,rx)=std::sync::mpsc::channel();
    let (promote,promotion)=tokio::sync::oneshot::channel();
    *standby.0.lock().map_err(|_|"Internet session busy")?=Some(promote);
    thread::Builder::new().stack_size(8*1024*1024).name("Stick Internet guest".into()).spawn(move ||{
        rt.block_on(async move {
            let result=tokio::select! {
                _=stopped(running.clone())=>return,
                result=timeout(SETUP,async {
                    let (ep,home)=endpoint(peers.is_some()).await?;
                    let conn=ep.connect(addr,ALPN).await.map_err(|e|e.to_string())?;
                    Ok::<_,String>((ep,home,conn))
                })=>result
            };
            if let Ok(Ok((ep,home,conn)))=result {
                if tx.send(Ok(home.clone())).is_err(){return;}
                // Continue pumping the final receipt while egui adopts this endpoint.
                let bridge_task=tokio::spawn(pipe(bridge,conn,false));
                let task=peers.as_ref().map(|(m,io)|tokio::spawn(m.clone().run(ep.clone(),io.clone(),running.clone())));
                let result=promotion.await;
                if let Some(task)=task{task.abort();let _=task.await;}
                if let Some((m,_))=peers{m.shutdown();}
                if let Ok(service)=result {
                    serve(ep,home,service).await;
                }else{
                    let _=timeout(Duration::from_millis(500),bridge_task).await;
                }
            }else{
                let _=tx.send(Err("Internet room unreachable. Ask for a fresh invitation or try LAN.".to_string()));
            }
        });
    }).map_err(|e|e.to_string())?;
    let home=rx.recv_timeout(SETUP+Duration::from_secs(2)).map_err(|_|"Connection cancelled or timed out")??;
    Ok((local,home))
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
