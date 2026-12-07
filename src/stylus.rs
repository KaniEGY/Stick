//! Read pressure samples forwarded by the current egui backend.
//!
//! egui 0.29 exposes `Event::Touch { force }`, but NOT pressure for plain
//! mouse-pointer events. On a Windows tablet this is therefore best-effort:
//! if the window backend does not forward pen pressure, the brush remains
//! fully usable as a mouse with pressure 1.0.
//! We do not guess pressure from cursor speed or synthesize pen hardware data.
//! Optional Windows Ink monitoring enriches matching native pen contacts
//! without consuming or replacing the backend's window messages.

use eframe::egui;

use std::time::{Duration,Instant};

const MAX_NATIVE_AGE:Duration=Duration::from_millis(250);
const MAX_NATIVE_MATCH_DISTANCE:f32=16.0;

#[derive(Clone,Copy,Debug)]
pub struct NativePenSample{
    pointer_id:u64,
    position_px:[f32;2],
    received:Instant,
    pub pressure:Option<f32>,
    pub tilt_x:Option<i32>,
    pub tilt_y:Option<i32>,
    pub rotation:Option<u32>,
}
impl NativePenSample{
    fn matches(&self,id:u64,pos:egui::Pos2,pixels_per_point:f32,now:Instant)->bool{
        if id!=self.pointer_id||!pixels_per_point.is_finite()||pixels_per_point<=0.0||
            now.saturating_duration_since(self.received)>MAX_NATIVE_AGE{return false;}
        let sample=egui::pos2(self.position_px[0]/pixels_per_point,self.position_px[1]/pixels_per_point);
        sample.distance(pos)<=MAX_NATIVE_MATCH_DISTANCE
    }
}

#[derive(Default)]
pub struct NativePenMonitor{
    #[cfg(windows)]
    attempted:usize,
    #[cfg(windows)]
    installed:usize,
    pub active:bool,
    pub latest:Option<NativePenSample>,
    #[cfg(windows)]
    pub wintab:WinTabProbe,
    #[cfg(windows)]
    pub wintab_test:WinTabTest,
}
impl NativePenMonitor{
    pub fn update(&mut self,frame:&eframe::Frame,enabled:bool)->Option<NativePenSample>{
        #[cfg(windows)]
        let mut fresh=None;
        #[cfg(not(windows))]
        let fresh=None;
        #[cfg(windows)]
        {
            use raw_window_handle::{HasWindowHandle,RawWindowHandle};
            let hwnd=if enabled{
                frame.window_handle().ok().and_then(|h|match h.as_raw(){
                    RawWindowHandle::Win32(win)=>Some(win.hwnd.get() as usize),_=>None
                }).unwrap_or(0)
            }else{0};
            if hwnd!=self.attempted{
                self.detach();self.attempted=hwnd;
                if hwnd!=0&&native_windows::attach(hwnd){self.installed=hwnd;self.active=true;}
            }
            if self.installed!=0{
                let (active,sample)=native_windows::take_sample(self.installed);
                self.active=active;
                if !active{self.installed=0;self.latest=None;}
                if let Some(sample)=sample{self.latest=Some(sample);fresh=Some(sample);}
            }
        }
        #[cfg(not(windows))]
        {let _=(frame,enabled);self.active=false;self.latest=None;}
        if self.latest.is_some_and(|s|s.received.elapsed()>MAX_NATIVE_AGE){self.latest=None;}
        fresh.filter(|s|s.received.elapsed()<=MAX_NATIVE_AGE)
    }
    #[cfg(windows)]
    fn detach(&mut self){
        if self.installed!=0{native_windows::detach(self.installed);}
        self.installed=0;self.active=false;self.latest=None;
    }
}
#[cfg(windows)]
impl Drop for NativePenMonitor{fn drop(&mut self){self.detach();}}

// WinTab discovery is explicit and independent of Windows Ink. Discovery
// itself never opens a context and runs on a worker. Packet testing is separate.
#[cfg(windows)]
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub enum WinTabStatus {
    #[default]
    NotChecked,
    Checking,
    LibraryUnavailable,
    MissingExports,
    InterfaceUnavailable,
    InterfaceAvailable,
    WorkerFailed,
}

#[cfg(windows)]
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct WinTabAxis {
    pub min: i32,
    pub max: i32,
}
#[cfg(windows)]
#[derive(Debug,Default)]
pub struct WinTabDevice {
    pub index: u32,
    pub rate_hz: Option<u32>,
    pub packet_mask: Option<u32>,
    pub pressure: Option<WinTabAxis>,
    pub x: Option<WinTabAxis>,
    pub y: Option<WinTabAxis>,
    pub orientation: Option<bool>,
    pub rotation: Option<bool>,
}
#[cfg(windows)]
#[derive(Debug,Default)]
pub struct WinTabCapabilities {
    pub version: Option<u16>,
    pub device_count: Option<u32>,
    pub devices: Vec<WinTabDevice>,
}
#[cfg(windows)]
#[derive(Default)]
pub struct WinTabProbe {
    status: WinTabStatus,
    pub capabilities: Option<WinTabCapabilities>,
    pending: Option<std::sync::mpsc::Receiver<(WinTabStatus,Option<WinTabCapabilities>)>>,
}

#[cfg(windows)]
impl WinTabProbe {
    pub fn status(&mut self) -> WinTabStatus {
        if let Some(receiver) = &self.pending {
            match receiver.try_recv() {
                Ok((status,capabilities)) => {
                    self.status = status; self.capabilities = capabilities; self.pending = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.status = WinTabStatus::WorkerFailed;
                    self.pending = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        self.status
    }

    pub fn request(&mut self, ctx: &egui::Context) {
        if self.status() == WinTabStatus::Checking { return; }
        self.capabilities = None;
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        match std::thread::Builder::new().name("stick-wintab-probe".into()).spawn(move || {
            let _ = tx.send(wintab_probe::detect());
            ctx.request_repaint();
        }) {
            Ok(_) => {
                self.pending = Some(rx);
                self.status = WinTabStatus::Checking;
            }
            Err(_) => { self.status = WinTabStatus::WorkerFailed; }
        }
    }
}

#[cfg(windows)]
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub enum WinTabTestState{
    #[default]
    Idle,
    Running,
    Finished,
    Failed,
}
#[cfg(windows)]
#[derive(Default)]
pub struct WinTabTest{
    session:Option<wintab_probe::Session>,
    pub state:WinTabTestState,
    pub latest:Option<wintab_probe::Packet>,
    pub normalized:Option<wintab_probe::NormalizedPacket>,
    pub position:Option<wintab_probe::WindowPosition>,
    pub tip_down:Option<bool>,
    pub arbitration:WinTabArbitration,
    pub live:bool,
    pub persistent_session:bool,
    pub persistent_failed:bool,
    persistent_requested:bool,
    pub live_pressure:Option<f32>,
    pub orientation:Option<crate::project::PenPose>,
    pub orientation_enabled:bool,
    pub orientation_fallback:bool,
    idle_polls:u32,
    next_poll:Option<Instant>,
    // Hold a recent pressure only while the pointer stays stationary.
    last_candidate:Option<(u32,f32,egui::Pos2,Instant)>,
    pub matched_batches:u64,
    pub unmatched_batches:u64,
    pub rejected_timing_batches:u64,
    pub packet_age_ms:Option<u32>,
    pub packets:u64,
}
#[cfg(windows)]
impl WinTabTest{
    pub fn start(&mut self,frame:&eframe::Frame,live:bool){
        if self.persistent_requested{return;}
        self.start_mode(frame,live,false);
    }
    fn start_mode(&mut self,frame:&eframe::Frame,live:bool,persistent:bool){
        // Do not reset a previously selected contact until release.
        if self.session.is_some()||self.arbitration.live_selected{return;}
        self.latest=None;self.normalized=None;self.position=None;self.tip_down=None;
        self.persistent_session=persistent;
        self.orientation=None;self.orientation_enabled=false;self.orientation_fallback=false;
        self.idle_polls=0;self.next_poll=None;
        self.arbitration=Default::default();
        self.live_pressure=None;self.last_candidate=None;
        self.live=live;
        self.matched_batches=0;self.unmatched_batches=0;self.rejected_timing_batches=0;
        self.packet_age_ms=None;self.packets=0;
        self.session=window_handle(frame).and_then(wintab_probe::Session::open);
        if let Some(session)=&self.session{
            self.orientation_enabled=session.orientation_enabled();
            self.orientation_fallback=session.orientation_fallback();
        }
        self.state=if self.session.is_some(){WinTabTestState::Running}else{WinTabTestState::Failed};
        if self.session.is_none(){
            self.live=false;self.persistent_session=false;
            if persistent{self.persistent_failed=true;}
        }
    }

    /// One persistent context at a time. Failure is latched until opt-out,
    /// not retried on every frame. Focus loss pauses rather than latches.
    pub fn maintain(&mut self,frame:&eframe::Frame,requested:bool,focused:bool,idle:bool,probe_busy:bool){
        if requested!=self.persistent_requested{
            if self.persistent_session||requested{self.stop();}
            self.persistent_requested=requested;
            self.persistent_failed=false;
        }
        if !requested{return;}
        let hwnd=window_handle(frame);
        let foreground=focused&&hwnd.is_some_and(wintab_probe::is_foreground);
        if self.session.as_ref().is_some_and(|session|
            !foreground||Some(session.window())!=hwnd){
            self.stop();
        }
        if can_open_persistent(requested,foreground,idle,probe_busy,
            self.persistent_failed,self.session.is_some(),self.arbitration.live_selected){
            self.start_mode(frame,true,true);
        }
    }
    pub fn stop(&mut self){
        if self.session.take().is_some(){self.state=WinTabTestState::Finished;}
        self.position=None;self.tip_down=None;self.live=false;self.last_candidate=None;
        self.persistent_session=false;
        self.orientation=None;self.orientation_enabled=false;self.orientation_fallback=false;
        self.idle_polls=0;self.next_poll=None;
        self.packet_age_ms=None;
    }
    pub fn update(&mut self,ctx:&egui::Context,interaction:bool){
        let Some(session)=self.session.as_mut() else{return;};
        if !session.is_current(self.persistent_session){
            self.stop();return;
        }
        // Even a skipped poll must not present a previous packet as fresh.
        self.position=None;self.tip_down=None;self.orientation=None;self.packet_age_ms=None;
        let now=Instant::now();
        if !interaction{
            if let Some(wait)=self.next_poll.and_then(|due|due.checked_duration_since(now)).filter(|d|!d.is_zero()){
                ctx.request_repaint_after(wait);return;
            }
        }
        match session.poll(){
            Ok(batch)=>{
                let (count,packet,normalized)=(batch.count,batch.last,batch.normalized);
                self.packet_age_ms=batch.age_ms;
                if count>0&&!batch.timing_ok{
                    self.rejected_timing_batches=self.rejected_timing_batches.saturating_add(1);
                }
                self.packets=self.packets.saturating_add(count as u64);
                self.position=None;self.tip_down=None;self.orientation=None;
                if let Some(packet)=packet{
                    self.last_candidate=None;
                    self.latest=Some(packet);
                    self.normalized=normalized;
                    self.position=session.window_position(packet,ctx.pixels_per_point());
                    self.tip_down=session.tip_down(packet);
                    if batch.timing_ok&&count<64&&self.tip_down==Some(true)&&
                        self.position.is_some_and(|p|p.matches_cursor){
                        self.orientation=batch.pose;
                    }
                    // A saturated batch may still have a queued backlog.
                    // Exclude it from live selection, even if its final point matches.
                    if count<64&&batch.timing_ok&&self.tip_down==Some(true){
                        if let Some((p,position))=normalized.and_then(|n|n.pressure).zip(self.position){
                            if p>0.001&&position.matches_cursor{
                                // The hold budget includes time already spent in the driver queue.
                                if let Some(when)=batch.age_ms.and_then(|age|Instant::now().checked_sub(Duration::from_millis(u64::from(age)))){
                                    self.last_candidate=Some((packet.cursor,p,
                                        egui::pos2(position.client_points[0],position.client_points[1]),when));
                                }
                            }
                        }
                    }
                    if self.position.is_some_and(|p|p.matches_cursor){
                        self.matched_batches=self.matched_batches.saturating_add(1);
                    }else{
                        self.unmatched_batches=self.unmatched_batches.saturating_add(1);
                    }
                }
                self.idle_polls=if interaction||count>0{0}else{self.idle_polls.saturating_add(1)};
                let delay=poll_delay(self.idle_polls);
                self.next_poll=Instant::now().checked_add(delay);
                ctx.request_repaint_after(delay);
            }
            Err(())=>{
                self.session=None;
                if self.persistent_session{self.persistent_failed=true;}
                self.persistent_session=false;
                self.position=None;self.tip_down=None;self.live=false;self.last_candidate=None;
                self.packet_age_ms=None;self.orientation=None;
                self.orientation_enabled=false;self.orientation_fallback=false;
                self.idle_polls=0;self.next_poll=None;
                self.state=WinTabTestState::Failed;
            }
        }
    }
}
#[cfg(windows)]
fn poll_delay(idle_polls:u32)->Duration{
    Duration::from_millis(match idle_polls{0..=3=>16,4..=15=>32,_=>64})
}
#[cfg(windows)]
fn window_handle(frame:&eframe::Frame)->Option<usize>{
    use raw_window_handle::{HasWindowHandle,RawWindowHandle};
    frame.window_handle().ok().and_then(|h|match h.as_raw(){
        RawWindowHandle::Win32(win)=>Some(win.hwnd.get() as usize),_=>None,
    })
}
#[cfg(windows)]
fn can_open_persistent(requested:bool,foreground:bool,idle:bool,probe_busy:bool,
    failed:bool,has_session:bool,selected_contact:bool)->bool{
    requested&&foreground&&idle&&!probe_busy&&!failed&&!has_session&&!selected_contact
}
#[cfg(windows)]
#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub enum TrialSource{
    #[default]
    Idle,
    Existing,
    WinTab(u32),
}
#[cfg(windows)]
#[derive(Default)]
pub struct WinTabArbitration{
    pub source:TrialSource,
    pub pressure:Option<f32>,
    interrupted:bool,
    live_selected:bool,
}
#[cfg(windows)]
impl WinTabArbitration{
    #[cfg(test)]
    fn update(&mut self,pressed:bool,down:bool,existing:bool,candidate:Option<(u32,f32)>){
        self.update_mode(pressed,down,existing,candidate,candidate,false);
    }
    // The pressure source is locked at the start of a primary contact.
    // Live selection is never recovered mid-contact after an interruption.
    fn update_mode(&mut self,pressed:bool,down:bool,existing:bool,
        fresh:Option<(u32,f32)>,continuing:Option<(u32,f32)>,live:bool)->Option<f32>{
        if !down{
            let release=self.live_selected.then_some(0.0);
            *self=Self::default();
            return release;
        }
        if self.source==TrialSource::Idle{
            self.source=if pressed&&!existing{
                fresh.map_or(TrialSource::Existing,|(id,_)|TrialSource::WinTab(id))
            }else{TrialSource::Existing};
            self.live_selected=live&&matches!(self.source,TrialSource::WinTab(_));
        }else if pressed&&self.live_selected{
            // A second press in a coalesced frame is ambiguous: fail closed.
            self.interrupted=true;
        }
        self.pressure=match self.source{
            TrialSource::WinTab(id) if !self.interrupted&&!existing&&(!self.live_selected||live)=>{
                match continuing{
                    Some((cursor,p)) if cursor==id=>Some(p),
                    _=>{self.interrupted=true;None}
                }
            }
            TrialSource::WinTab(_)=>{self.interrupted=true;None}
            _=>None,
        };
        self.live_selected.then_some(self.pressure.unwrap_or(0.0))
    }
}
#[cfg(windows)]
impl WinTabTest{
    pub fn compare_sources(&mut self,pressed:bool,down:bool,existing:bool,pointer:Option<egui::Pos2>,
        allow_live:bool,unambiguous:bool){
        let active=self.state==WinTabTestState::Running;
        let live=active&&self.live&&allow_live&&unambiguous;
        let fresh=if active&&self.tip_down==Some(true)&&self.position.is_some(){
            self.last_candidate.zip(pointer).and_then(|((id,p,pos,when),pointer)|
                (when.elapsed()<=Duration::from_millis(120)&&pos.distance(pointer)<=16.0).then_some((id,p)))
        }else{None};
        let held=if active&&self.position.is_none()&&self.tip_down.is_none(){
            self.last_candidate.zip(pointer).and_then(|((id,p,pos,when),pointer)|
                (when.elapsed()<=Duration::from_millis(80)&&pos.distance(pointer)<=1.0).then_some((id,p)))
        }else{None};
        self.live_pressure=self.arbitration.update_mode(pressed,down,existing,
            if self.live&&!live{None}else{fresh},
            if self.live&&!live{None}else{fresh.or(held)},live);
    }
    pub fn pose_for(&self,pos:egui::Pos2)->Option<crate::project::PenPose>{
        if !self.live_pressure.is_some_and(|p|p>0.001){return None;}
        let (cursor,_,candidate,when)=self.last_candidate?;
        if self.arbitration.source!=TrialSource::WinTab(cursor)||
            when.elapsed()>Duration::from_millis(120)||candidate.distance(pos)>16.0{return None;}
        self.orientation
    }
}
#[cfg(windows)]
mod wintab_probe {
    use super::{WinTabStatus,WinTabAxis,WinTabDevice,WinTabCapabilities};
    use std::ffi::c_void;
    use windows_sys::Win32::{
        Foundation::{FreeLibrary, HMODULE, HWND, POINT, RECT},
        Graphics::Gdi::ScreenToClient,
        System::{LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
            SystemInformation::GetTickCount},
        UI::WindowsAndMessaging::{GetForegroundWindow,GetCursorPos,GetClientRect},
    };

    // Only search the Windows system directory, never the project's current
    // directory or an arbitrary PATH location. No driver is bundled.
    struct Module(HMODULE);
    impl Drop for Module {
        fn drop(&mut self) { unsafe { FreeLibrary(self.0); } }
    }

    const REQUIRED: &[&[u8]] = &[
        b"WTInfoA\0", b"WTOpenA\0", b"WTClose\0", b"WTPacketsGet\0", b"WTEnable\0",
    ];

    fn classify(
        mut has_export: impl FnMut(&[u8]) -> bool,
        query_interface: impl FnOnce() -> bool,
    ) -> WinTabStatus {
        if !REQUIRED.iter().all(|name| has_export(name)) {
            return WinTabStatus::MissingExports;
        }
        if query_interface() { WinTabStatus::InterfaceAvailable }
        else { WinTabStatus::InterfaceUnavailable }
    }

    type Query = unsafe extern "system" fn(u32,u32,*mut c_void)->u32;
    const MAX_INFO_BYTES:usize=1024*1024;
    const MAX_DEVICES:u32=16;
    const WTI_INTERFACE:u32=1;
    const WTI_DEVICES:u32=100;
    const IFC_SPECVERSION:u32=2;
    const IFC_NDEVICES:u32=4;
    const DVC_NCSRTYPES:u32=3;
    const DVC_FIRSTCSR:u32=4;
    const DVC_PKTRATE:u32=5;
    const DVC_PKTDATA:u32=6;
    const DVC_X:u32=12;
    const DVC_Y:u32=13;
    const DVC_NPRESSURE:u32=15;
    const DVC_ORIENTATION:u32=17;
    const DVC_ROTATION:u32=18;

    // Decode the documented fixed-width AXIS layout without unaligned reads.
    fn axis(bytes:&[u8])->Option<WinTabAxis>{
        if bytes.len()!=16{return None;}
        let min=i32::from_le_bytes(bytes[0..4].try_into().ok()?);
        let max=i32::from_le_bytes(bytes[4..8].try_into().ok()?);
        (max>min).then_some(WinTabAxis{min,max})
    }
    fn u32_value(bytes:Option<Vec<u8>>)->Option<u32>{
        Some(u32::from_le_bytes(bytes?.as_slice().try_into().ok()?))
    }
    fn u16_value(bytes:Option<Vec<u8>>)->Option<u16>{
        Some(u16::from_le_bytes(bytes?.as_slice().try_into().ok()?))
    }
    fn axis_array(bytes:Option<Vec<u8>>)->Option<bool>{
        let b=bytes?;
        if b.len()!=48{return None;}
        Some(b.chunks_exact(16).any(|part|axis(part).is_some()))
    }
    fn collect(mut read:impl FnMut(u32,u32,usize)->Option<Vec<u8>>)->WinTabCapabilities{
        let version=u16_value(read(WTI_INTERFACE,IFC_SPECVERSION,2));
        let device_count=u32_value(read(WTI_INTERFACE,IFC_NDEVICES,4));
        let mut devices=Vec::new();
        for index in 0..device_count.unwrap_or(0).min(MAX_DEVICES){
            let category=WTI_DEVICES+index;
            devices.push(WinTabDevice{
                index,
                rate_hz:u32_value(read(category,DVC_PKTRATE,4)).filter(|&v|v>0),
                packet_mask:u32_value(read(category,DVC_PKTDATA,4)),
                pressure:read(category,DVC_NPRESSURE,16).as_deref().and_then(axis)
                    .filter(|a|a.min>=0),
                x:read(category,DVC_X,16).as_deref().and_then(axis),
                y:read(category,DVC_Y,16).as_deref().and_then(axis),
                orientation:axis_array(read(category,DVC_ORIENTATION,48)),
                rotation:axis_array(read(category,DVC_ROTATION,48)),
            });
        }
        WinTabCapabilities{version,device_count,devices}
    }

    // WTInfo has no buffer length parameter. The trusted installed driver
    // reports the largest category size; allocate an aligned buffer of that
    // size and accept only the expected fixed-width result. A broken native
    // driver can still violate its ABI, so this is not a sandbox.
    fn read_info(query:Query,category:u32,index:u32,expected:usize)->Option<Vec<u8>>{
        let largest=unsafe{query(0,0,std::ptr::null_mut())} as usize;
        let required=unsafe{query(category,index,std::ptr::null_mut())} as usize;
        if required!=expected||largest<required||largest>MAX_INFO_BYTES{return None;}
        let mut buffer=vec![0u32;largest.div_ceil(4)];
        let written=unsafe{query(category,index,buffer.as_mut_ptr().cast())} as usize;
        if written!=expected{return None;}
        let bytes=unsafe{std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(),expected)};
        Some(bytes.to_vec())
    }

    pub(super) fn detect() -> (WinTabStatus,Option<WinTabCapabilities>) {
        let name: Vec<u16> = "Wintab32.dll".encode_utf16().chain(Some(0)).collect();
        let handle = unsafe {
            LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32)
        };
        if handle.is_null() { return (WinTabStatus::LibraryUnavailable,None); }
        let module = Module(handle);
        let status=classify(
            |name| unsafe { GetProcAddress(module.0, name.as_ptr()).is_some() },
            || {
                let Some(raw) = (unsafe { GetProcAddress(module.0, b"WTInfoA\0".as_ptr()) })
                    else { return false; };
                // WinTab reference: UINT WINAPI WTInfoA(UINT, UINT, LPVOID).
                // WTInfoA(0, 0, NULL) queries availability without writing a buffer.
                let query: Query = unsafe { std::mem::transmute(raw) };
                unsafe { query(0, 0, std::ptr::null_mut()) != 0 }
            },
        );
        if status!=WinTabStatus::InterfaceAvailable{return (status,None);}
        let Some(raw)=(unsafe{GetProcAddress(module.0,b"WTInfoA\0".as_ptr())})
            else{return (WinTabStatus::MissingExports,None);};
        let query:Query=unsafe{std::mem::transmute(raw)};
        (status,Some(collect(|cat,idx,size|read_info(query,cat,idx,size))))
    }

    // The ANSI LOGCONTEXT ABI contains only 32-bit integers after its
    // 40-byte name. Explicit fields preserve the driver's default mapping.
    #[repr(C)]
    #[derive(Clone,Copy)]
    struct LogContext{
        name:[u8;40],
        options:u32,status:u32,locks:u32,message_base:u32,device:u32,
        rate:u32,packet_data:u32,packet_mode:u32,move_mask:u32,
        buttons_down:u32,buttons_up:u32,
        in_origin:[i32;3],in_extent:[i32;3],
        out_origin:[i32;3],out_extent:[i32;3],
        sensitivity:[u32;3],
        system_mode:i32,system_origin:[i32;2],system_extent:[i32;2],
        system_sensitivity:[u32;2],
    }
    const _:()=assert!(std::mem::size_of::<LogContext>()==172);
    // Absolute packet fields in ascending PK bit order. No pointers or
    // variable-size extension fields are requested.
    const PACKET_MASK:u32=0x0002|0x0004|0x0010|0x0020|0x0040|0x0080|0x0100|0x0400;
    const PK_ORIENTATION:u32=0x1000;
    const TU_CIRCLE:u32=3;
    const BASE_WORDS:usize=8;
    const ORIENTATION_WORDS:usize=11;
    const CXO_SYSTEM:u32=0x0001;
    const CXO_MESSAGES:u32=0x0004;
    const WTI_DEFSYSCTX:u32=4;
    const MAX_PACKETS:usize=64;
    #[repr(C)]
    #[derive(Clone,Copy,Debug,Default)]
    pub struct Packet{
        pub status:u32,pub time:u32,pub serial:u32,pub cursor:u32,pub buttons:u32,
        pub x:i32,pub y:i32,pub pressure:u32,
    }
    const _:()=assert!(std::mem::size_of::<Packet>()==32);

    #[derive(Clone,Copy,Debug,PartialEq)]
    struct AngularAxis{range:WinTabAxis,per_turn:f64}
    impl AngularAxis{
        fn parse(bytes:&[u8])->Option<Self>{
            let range=axis(bytes)?;
            let units=u32::from_le_bytes(bytes[8..12].try_into().ok()?);
            let resolution=u32::from_le_bytes(bytes[12..16].try_into().ok()?);
            if units!=TU_CIRCLE||resolution==0{return None;}
            Some(Self{range,per_turn:f64::from(resolution)/65536.0})
        }
        fn degrees(self,value:i32)->Option<f64>{
            if !(self.range.min..=self.range.max).contains(&value){return None;}
            Some(f64::from(value)*360.0/self.per_turn)
        }
    }
    #[derive(Clone,Copy,Debug,Default)]
    struct OrientationAxes{azimuth:Option<AngularAxis>,altitude:Option<AngularAxis>,twist:Option<AngularAxis>}
    impl OrientationAxes{
        fn parse(bytes:&[u8])->Self{
            if bytes.len()!=48{return Self::default();}
            Self{azimuth:AngularAxis::parse(&bytes[..16]),altitude:AngularAxis::parse(&bytes[16..32]),
                twist:AngularAxis::parse(&bytes[32..48])}
        }
        fn available(self)->bool{(self.azimuth.is_some()&&self.altitude.is_some())||self.twist.is_some()}
        fn pose(self,raw:[i32;3])->Option<crate::project::PenPose>{
            let tilt=self.azimuth.and_then(|a|a.degrees(raw[0])).zip(self.altitude.and_then(|a|a.degrees(raw[1])))
                .and_then(|(az,alt)|{
                    // Reject inverted/flat or impossible altitude; do not turn
                    // eraser orientation into a normal pen tilt. Screen axes
                    // are positive right/down, azimuth zero points upward.
                    if !(0.0..=360.0).contains(&az)||!(0.0..=90.0).contains(&alt)||alt==0.0{return None;}
                    let az=az.to_radians();
                    let slope=(90.0-alt).to_radians().tan();
                    Some(((slope*az.sin()).atan().to_degrees() as f32,
                        (-slope*az.cos()).atan().to_degrees() as f32))
                });
            let rotation=self.twist.and_then(|a|a.degrees(raw[2]))
                .filter(|v|(-360.0..=360.0).contains(v)).map(|v|v.rem_euclid(360.0) as f32);
            crate::project::PenPose{tilt_x:tilt.map(|v|v.0),tilt_y:tilt.map(|v|v.1),
                rotation,speed_px_s:None}.normalized()
        }
    }
    fn decode_packet(words:&[u32])->Option<(Packet,Option<[i32;3]>)>{
        if words.len()!=BASE_WORDS&&words.len()!=ORIENTATION_WORDS{return None;}
        let packet=Packet{status:words[0],time:words[1],serial:words[2],cursor:words[3],
            buttons:words[4],x:words[5] as i32,y:words[6] as i32,pressure:words[7]};
        let orientation=(words.len()==ORIENTATION_WORDS).then(||[words[8] as i32,words[9] as i32,words[10] as i32]);
        Some((packet,orientation))
    }

    // Some drivers use a different time base. Reject such samples from the
    // experimental live path; diagnostics still expose the raw packet.
    const MAX_PACKET_AGE_MS:u32=120;
    const CLOCK_LEAD_TOLERANCE_MS:u32=32;
    fn packet_age(now:u32,then:u32)->Option<u32>{
        let age=now.wrapping_sub(then);
        if age<=MAX_PACKET_AGE_MS{return Some(age);}
        let lead=then.wrapping_sub(now);
        if lead<=CLOCK_LEAD_TOLERANCE_MS{return Some(0);}
        None
    }
    #[derive(Default)]
    struct PacketSequence{last:Option<(u32,u32)>}
    impl PacketSequence{
        fn observe(&mut self,p:Packet)->bool{
            let Some((serial,time))=self.last else{
                self.last=Some((p.serial,p.time));return true;
            };
            let step=p.serial.wrapping_sub(serial);
            // Serial may wrap at 2^32. Repeated/backward serials cannot
            // move the baseline; equal timestamps on distinct packets are valid.
            if step==0||step>=0x8000_0000{return false;}
            let forward_time=p.time.wrapping_sub(time)<0x8000_0000;
            self.last=Some((p.serial,p.time));
            step==1&&forward_time
        }
        fn validate(&mut self,packets:&[Packet],now:u32)->(bool,Option<u32>){
            let mut ok=true;
            for &p in packets{
                let ordered=self.observe(p);
                ok &= ordered&&packet_age(now,p.time).is_some()&&p.status&INVALID_PACKET_STATUS==0;
            }
            (ok,packets.last().and_then(|p|packet_age(now,p.time)))
        }
    }
    pub(super) struct PolledBatch{
        pub count:usize,pub last:Option<Packet>,pub normalized:Option<NormalizedPacket>,
        pub timing_ok:bool,pub age_ms:Option<u32>,pub pose:Option<crate::project::PenPose>,
    }
    const WTI_CURSORS:u32=200;
    const CSR_PKTDATA:u32=3;
    const CSR_BUTTONMAP:u32=7;
    const CSR_NPBUTTON:u32=9;
    const MAX_CURSOR_TYPES:u32=32;
    const INVALID_PACKET_STATUS:u32=0x0001|0x0002|0x0004|0x0008;
    fn tip_mask(physical:u8,map:&[u8])->Option<u32>{
        if map.len()!=32{return None;}
        let logical=*map.get(usize::from(physical))?;
        1u32.checked_shl(u32::from(logical))
    }
    fn cursor_tip_masks(query:Query,category:u32)->Vec<(u32,u32,bool)>{
        let Some(first)=u32_value(read_info(query,category,DVC_FIRSTCSR,4))else{return Vec::new();};
        let Some(count)=u32_value(read_info(query,category,DVC_NCSRTYPES,4))else{return Vec::new();};
        let mut masks=Vec::new();
        for offset in 0..count.min(MAX_CURSOR_TYPES){
            let Some(cursor)=first.checked_add(offset).filter(|&v|v<100)else{break;};
            let cat=WTI_CURSORS+cursor;
            let supported=u32_value(read_info(query,cat,CSR_PKTDATA,4)).unwrap_or(0);
            if supported&(0x0040|0x0400)!=(0x0040|0x0400){continue;}
            let Some(button)=read_info(query,cat,CSR_NPBUTTON,1)else{continue;};
            let Some(map)=read_info(query,cat,CSR_BUTTONMAP,32)else{continue;};
            if let Some(mask)=tip_mask(button[0],&map){masks.push((cursor,mask,supported&PK_ORIENTATION!=0));}
        }
        masks
    }

    /// Coordinates are in the effective context's output space, not window
    /// pixels. Extent sign specifies orientation, not a negative interval.
    #[derive(Clone,Copy,Debug,PartialEq,Eq)]
    struct Mapping{
        device:u32, origin:[i32;2], extent:[i32;2], pressure:Option<WinTabAxis>,
        system_mode:i32,system_origin:[i32;2],system_extent:[i32;2],
        input_origin:[i32;2],input_extent:[i32;2],
    }
    /// A diagnostic correspondence, not proof of pen contact or identity.
    #[derive(Clone,Copy,Debug)]
    pub struct WindowPosition{
        pub client_points:[f32;2],
        pub distance_points:f32,
        pub matches_cursor:bool,
    }
    fn compare_client(packet:[i32;2],cursor:[i32;2],size:[i32;2],scale:f32)->Option<WindowPosition>{
        if !scale.is_finite()||scale<=0.0||size.iter().any(|&v|v<=0){return None;}
        if (0..2).any(|i|packet[i]<0||packet[i]>=size[i]||cursor[i]<0||cursor[i]>=size[i]){
            return None;
        }
        let xy=packet.map(|v|v as f64/f64::from(scale));
        let dx=(f64::from(packet[0])-f64::from(cursor[0]))/f64::from(scale);
        let dy=(f64::from(packet[1])-f64::from(cursor[1]))/f64::from(scale);
        let distance=dx.hypot(dy);
        if xy.iter().any(|v|!v.is_finite()||*v>f64::from(f32::MAX))||
            !distance.is_finite()||distance>f64::from(f32::MAX){return None;}
        Some(WindowPosition{client_points:xy.map(|v|v as f32),
            distance_points:distance as f32,matches_cursor:distance<=16.0})
    }
    #[derive(Clone,Copy,Debug,PartialEq)]
    pub struct NormalizedPacket{
        pub x:Option<f32>,pub y:Option<f32>,pub pressure:Option<f32>,
    }
    fn unit_axis(value:i64,origin:i64,extent:i64)->Option<f32>{
        if extent==0{return None;}
        let value=(value-origin) as f64/extent as f64;
        if !(0.0..=1.0).contains(&value){return None;}
        Some(value as f32)
    }
    fn screen_axis(value:i32,origin:i32,extent:i32,sys_origin:i32,sys_extent:i32)->Option<i32>{
        let span=i64::from(extent).abs();
        if span==0||sys_extent==0{return None;}
        let mut fraction=(f64::from(value)-f64::from(origin))/span as f64;
        if !(0.0..=1.0).contains(&fraction){return None;}
        if extent.signum()!=sys_extent.signum(){fraction=1.0-fraction;}
        let result=(f64::from(sys_origin)+fraction*i64::from(sys_extent).abs() as f64).round();
        if result<f64::from(i32::MIN)||result>f64::from(i32::MAX){return None;}
        Some(result as i32)
    }
    impl Mapping{
        fn from_context(lc:&LogContext,pressure:Option<WinTabAxis>)->Self{
            Self{device:lc.device,origin:[lc.out_origin[0],lc.out_origin[1]],
                extent:[lc.out_extent[0],lc.out_extent[1]],pressure,
                system_mode:lc.system_mode,system_origin:lc.system_origin,system_extent:lc.system_extent,
                input_origin:[lc.in_origin[0],lc.in_origin[1]],input_extent:[lc.in_extent[0],lc.in_extent[1]]}
        }
        fn normalize(&self,p:Packet)->NormalizedPacket{
            let coordinate=|v:i32,i:usize|unit_axis(i64::from(v),i64::from(self.origin[i]),i64::from(self.extent[i]).abs());
            NormalizedPacket{x:coordinate(p.x,0),y:coordinate(p.y,1),
                pressure:self.pressure.and_then(|a|{
                    let extent=i64::from(a.max)-i64::from(a.min);
                    if a.min<0||extent<=0{return None;}
                    unit_axis(i64::from(p.pressure),i64::from(a.min),extent)
                })}
        }
    }

    type ContextHandle=*mut c_void;
    type Open=unsafe extern "system" fn(HWND,*mut LogContext,i32)->ContextHandle;
    type Close=unsafe extern "system" fn(ContextHandle)->i32;
    type Get=unsafe extern "system" fn(ContextHandle,*mut LogContext)->i32;
    type Enable=unsafe extern "system" fn(ContextHandle,i32)->i32;
    type Packets=unsafe extern "system" fn(ContextHandle,i32,*mut c_void)->i32;

    fn configure_context(mut lc:LogContext)->LogContext{
        lc.options=(lc.options|CXO_SYSTEM)&!CXO_MESSAGES;
        lc.packet_data=PACKET_MASK;
        lc.packet_mode=0;
        lc.move_mask=PACKET_MASK;
        lc.buttons_up=lc.buttons_down;
        lc
    }
    #[cfg(test)]
    fn layout_matches(lc:&LogContext)->bool{layout_matches_mask(lc,PACKET_MASK)}
    fn layout_matches_mask(lc:&LogContext,mask:u32)->bool{
        (mask==PACKET_MASK||mask==PACKET_MASK|PK_ORIENTATION)&&
            lc.packet_data==mask&&lc.packet_mode&mask==0&&
            lc.options&CXO_SYSTEM!=0&&lc.options&CXO_MESSAGES==0
    }
    // Context belongs to the window/UI thread. The default is off; only
    // an explicit trial or the user's saved experimental opt-in opens it.
    // A faulty native driver can still block or fail.
    pub(super) struct Session{
        handle:ContextHandle,
        hwnd:usize,
        close:Close,
        get:Get,
        packets:Packets,
        mapping:Mapping,
        tip_masks:Vec<(u32,u32,bool)>,
        orientation_axes:OrientationAxes,
        packet_mask:u32,
        orientation_fallback:bool,
        sequence:PacketSequence,
        started:std::time::Instant,
        _module:Module,
    }
    impl Drop for Session{
        fn drop(&mut self){unsafe{(self.close)(self.handle);}}
    }
    pub(super) fn is_foreground(hwnd:usize)->bool{
        hwnd!=0&&unsafe{GetForegroundWindow()} as usize==hwnd
    }
    // Retry the baseline at most once and only if an extended context
    // was actually attempted. A failed attempt drops its context and DLL
    // before the next attempt starts.
    fn open_with_fallback<T>(mut attempt:impl FnMut(bool,&mut bool)->Option<T>)->Option<(T,bool)>{
        let mut extended=false;
        if let Some(session)=attempt(true,&mut extended){return Some((session,false));}
        if !extended{return None;}
        let mut ignored=false;
        attempt(false,&mut ignored).map(|session|(session,true))
    }
    impl Session{
        pub(super) fn open(hwnd:usize)->Option<Self>{
            let (mut session,fallback)=open_with_fallback(|allow,extended|Self::open_mode(hwnd,allow,extended))?;
            session.orientation_fallback=fallback;
            Some(session)
        }
        fn open_mode(hwnd:usize,allow_orientation:bool,extended:&mut bool)->Option<Self>{
            if !is_foreground(hwnd){return None;}
            let name:Vec<u16>="Wintab32.dll".encode_utf16().chain(Some(0)).collect();
            let handle=unsafe{LoadLibraryExW(name.as_ptr(),std::ptr::null_mut(),LOAD_LIBRARY_SEARCH_SYSTEM32)};
            if handle.is_null(){return None;}
            let module=Module(handle);
            // Resolve each symbol with its exact documented ABI.
            macro_rules! proc{
                ($name:literal,$ty:ty)=>{{
                    let raw=unsafe{GetProcAddress(module.0,concat!($name,"\0").as_ptr())}?;
                    unsafe{std::mem::transmute::<_, $ty>(raw)}
                }};
            }
            let query=proc!("WTInfoA",Query);
            let open=proc!("WTOpenA",Open);
            let close=proc!("WTClose",Close);
            let get=proc!("WTGetA",Get);
            let enable=proc!("WTEnable",Enable);
            let packets=proc!("WTPacketsGet",Packets);
            let bytes=read_info(query,WTI_DEFSYSCTX,0,std::mem::size_of::<LogContext>())?;
            // All fields are integer types with no invalid bit patterns.
            let mut lc=unsafe{std::ptr::read_unaligned(bytes.as_ptr().cast::<LogContext>())};
            // Unknown/virtual device masks are not assumed to be compatible.
            let category=WTI_DEVICES.checked_add(lc.device)?;
            if lc.device>=MAX_DEVICES{return None;}
            let supported=u32_value(read_info(query,category,DVC_PKTDATA,4))?;
            if supported&PACKET_MASK!=PACKET_MASK{return None;}
            let pressure=read_info(query,category,DVC_NPRESSURE,16).as_deref().and_then(axis)
                .filter(|a|a.min>=0);
            let requested_device=lc.device;
            let tip_masks=cursor_tip_masks(query,category);
            let orientation_axes=read_info(query,category,DVC_ORIENTATION,48)
                .as_deref().map(OrientationAxes::parse).unwrap_or_default();
            let mut packet_mask=PACKET_MASK;
            if allow_orientation&&supported&PK_ORIENTATION!=0&&orientation_axes.available()&&tip_masks.iter().any(|v|v.2){
                packet_mask|=PK_ORIENTATION;
                *extended=true;
            }
            lc=configure_context(lc);
            lc.packet_data=packet_mask;lc.move_mask=packet_mask;
            let handle=unsafe{open(hwnd as HWND,&mut lc,0)};
            if handle.is_null(){return None;}
            // Install RAII before further calls so all failure paths close it.
            let mut session=Self{handle,hwnd,close,get,packets,mapping:Mapping::from_context(&lc,pressure),
                tip_masks,orientation_axes,packet_mask,orientation_fallback:false,
                sequence:Default::default(),started:std::time::Instant::now(),_module:module};
            let effective=session.effective_context()?;
            if effective.device!=requested_device{return None;}
            session.mapping=Mapping::from_context(&effective,pressure);
            if unsafe{enable(handle,1)}==0{return None;}
            Some(session)
        }
        fn effective_context(&self)->Option<LogContext>{
            // Zero is a valid initial bit pattern for this integer-only struct.
            let mut lc:LogContext=unsafe{std::mem::zeroed()};
            ((unsafe{(self.get)(self.handle,&mut lc)!=0})&&layout_matches_mask(&lc,self.packet_mask)).then_some(lc)
        }
        pub(super) fn orientation_enabled(&self)->bool{self.packet_mask&PK_ORIENTATION!=0}
        pub(super) fn orientation_fallback(&self)->bool{self.orientation_fallback}
        pub(super) fn window(&self)->usize{self.hwnd}
        pub(super) fn is_current(&self,persistent:bool)->bool{
            (persistent||self.started.elapsed()<std::time::Duration::from_secs(15))&&
                is_foreground(self.hwnd)
        }
        pub(super) fn tip_down(&self,packet:Packet)->Option<bool>{
            if packet.status&INVALID_PACKET_STATUS!=0{return None;}
            let mask=self.tip_masks.iter().find(|(id,_,_)|*id==packet.cursor)?.1;
            Some(packet.buttons&mask!=0)
        }
        pub(super) fn window_position(&self,packet:Packet,scale:f32)->Option<WindowPosition>{
            // Packet output scaling and system cursor scaling are independent.
            if self.mapping.system_mode!=0||self.mapping.input_extent.contains(&0)||
                packet.status&INVALID_PACKET_STATUS!=0{return None;}
            let hwnd=self.hwnd as HWND;
            let map=|v,i:usize|screen_axis(v,self.mapping.origin[i],self.mapping.extent[i],
                self.mapping.system_origin[i],self.mapping.system_extent[i]);
            let mut point=POINT{x:map(packet.x,0)?,y:map(packet.y,1)?};
            let mut cursor=POINT{x:0,y:0};
            let mut rect=RECT{left:0,top:0,right:0,bottom:0};
            if unsafe{GetCursorPos(&mut cursor)==0||ScreenToClient(hwnd,&mut point)==0||
                ScreenToClient(hwnd,&mut cursor)==0||GetClientRect(hwnd,&mut rect)==0}{return None;}
            compare_client([point.x,point.y],[cursor.x,cursor.y],
                [rect.right.checked_sub(rect.left)?,rect.bottom.checked_sub(rect.top)?],scale)
        }
        pub(super) fn poll(&mut self)->Result<PolledBatch,()>{
            // Never normalize queued packets with a different coordinate
            // mapping or pressure calibration after a driver context change.
            let lc=self.effective_context().ok_or(())?;
            if Mapping::from_context(&lc,self.mapping.pressure)!=self.mapping{return Err(());}
            // Allocate for the largest supported layout; the driver packs
            // records contiguously with the verified context's actual stride.
            let stride=if self.packet_mask&PK_ORIENTATION!=0{ORIENTATION_WORDS}else{BASE_WORDS};
            let mut buffer=[0u32;MAX_PACKETS*ORIENTATION_WORDS];
            let n=unsafe{(self.packets)(self.handle,MAX_PACKETS as i32,buffer.as_mut_ptr().cast())};
            let n=usize::try_from(n).map_err(|_|())?;
            if n>MAX_PACKETS{return Err(());}
            let mut packets=[Packet::default();MAX_PACKETS];
            let mut pose=None;
            for (i,words) in buffer[..n*stride].chunks_exact(stride).enumerate(){
                let (packet,raw)=decode_packet(words).ok_or(())?;
                packets[i]=packet;
                pose=raw.filter(|_|self.tip_masks.iter().any(|v|v.0==packet.cursor&&v.2))
                    .and_then(|raw|self.orientation_axes.pose(raw));
            }
            let (timing_ok,age_ms)=self.sequence.validate(&packets[..n],unsafe{GetTickCount()});
            let last=n.checked_sub(1).map(|index|packets[index]);
            Ok(PolledBatch{count:n,last,normalized:last.map(|packet|self.mapping.normalize(packet)),
                timing_ok,age_ms,pose})
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn orientation_open_fallback_is_single_and_only_after_extended_attempt(){
            let mut calls=Vec::new();
            let result=open_with_fallback(|allow,extended|{
                calls.push(allow);
                *extended=allow;
                (!allow).then_some(42)
            });
            assert_eq!(result,Some((42,true)));
            assert_eq!(calls,vec![true,false]);
            calls.clear();
            let result=open_with_fallback(|allow,_|{calls.push(allow);None::<i32>});
            assert_eq!(result,None);
            assert_eq!(calls,vec![true]);
            calls.clear();
            let result=open_with_fallback(|allow,extended|{calls.push(allow);*extended=true;Some(7)});
            assert_eq!(result,Some((7,false)));
            assert_eq!(calls,vec![true]);
            calls.clear();
            let result=open_with_fallback(|allow,extended|{calls.push(allow);*extended=allow;None::<i32>});
            assert_eq!(result,None);
            assert_eq!(calls,vec![true,false]);
        }
        #[test]
        fn idle_poll_delay_is_bounded_and_resets_on_activity(){
            use super::super::poll_delay;
            assert_eq!(poll_delay(0).as_millis(),16);
            assert_eq!(poll_delay(3).as_millis(),16);
            assert_eq!(poll_delay(4).as_millis(),32);
            assert_eq!(poll_delay(15).as_millis(),32);
            assert_eq!(poll_delay(16).as_millis(),64);
            assert_eq!(poll_delay(u32::MAX).as_millis(),64);
        }
        #[test]
        fn optional_orientation_layout_decodes_without_changing_base_stride(){
            let base=[1,2,3,4,5,6,7,8];
            let (packet,pose)=decode_packet(&base).unwrap();
            assert_eq!(packet.pressure,8);assert_eq!(pose,None);
            let extended=[1,2,3,4,5,6,7,8,900,450,(-20i32) as u32];
            assert_eq!(decode_packet(&extended).unwrap().1,Some([900,450,-20]));
            assert!(decode_packet(&extended[..10]).is_none());
        }
        #[test]
        fn angular_resolution_and_unavailable_twist_are_respected(){
            let descriptor=|min:i32,max:i32,res:u32|{
                let mut a=[0u8;16];
                a[..4].copy_from_slice(&min.to_le_bytes());a[4..8].copy_from_slice(&max.to_le_bytes());
                a[8..12].copy_from_slice(&TU_CIRCLE.to_le_bytes());a[12..].copy_from_slice(&res.to_le_bytes());a
            };
            let mut raw=[0u8;48];
            raw[..16].copy_from_slice(&descriptor(0,3600,3600<<16));
            raw[16..32].copy_from_slice(&descriptor(-900,900,3600<<16));
            let axes=OrientationAxes::parse(&raw);
            let p=axes.pose([900,450,0]).unwrap();
            assert!((p.tilt_x.unwrap()-45.0).abs()<0.001);
            assert!(p.tilt_y.unwrap().abs()<0.001);
            assert_eq!(p.rotation,None);
            assert!(axes.pose([900,-450,0]).is_none());
            raw[32..].copy_from_slice(&descriptor(0,3600,3600<<16));
            let p=OrientationAxes::parse(&raw).pose([0,900,1800]).unwrap();
            assert_eq!(p.tilt_x,Some(0.0));assert_eq!(p.rotation,Some(180.0));
        }
        #[test]
        fn persistent_open_requires_opt_in_focus_idle_and_no_failure(){
            use super::super::can_open_persistent;
            assert!(can_open_persistent(true,true,true,false,false,false,false));
            assert!(!can_open_persistent(false,true,true,false,false,false,false));
            assert!(!can_open_persistent(true,false,true,false,false,false,false));
            assert!(!can_open_persistent(true,true,false,false,false,false,false));
            assert!(!can_open_persistent(true,true,true,true,false,false,false));
            assert!(!can_open_persistent(true,true,true,false,true,false,false));
            assert!(!can_open_persistent(true,true,true,false,false,true,false));
            assert!(!can_open_persistent(true,true,true,false,false,false,true));
        }
        #[test]
        fn packet_age_rejects_stale_and_incompatible_clocks_and_handles_wrap(){
            assert_eq!(packet_age(1000,900),Some(100));
            assert_eq!(packet_age(1000,879),None);
            assert_eq!(packet_age(1000,1032),Some(0));
            assert_eq!(packet_age(1000,1033),None);
            assert_eq!(packet_age(10,u32::MAX-4),Some(15));
            assert_eq!(packet_age(u32::MAX-4,10),Some(0));
        }
        #[test]
        fn sequence_checks_duplicates_gaps_and_timestamp_order(){
            let mut seq=PacketSequence::default();
            let p=|serial,time|Packet{serial,time,..Default::default()};
            assert!(seq.observe(p(u32::MAX,100)));
            assert!(seq.observe(p(0,100)));
            assert!(!seq.observe(p(0,100)));
            assert!(!seq.observe(p(u32::MAX,99)));
            assert!(seq.observe(p(1,101)));
            assert!(!seq.observe(p(3,102)));
            assert!(seq.observe(p(4,103)));
            assert!(!seq.observe(p(5,102)));
        }
        #[test]
        fn batch_validation_rejects_hidden_stale_or_invalid_packets(){
            let mut seq=PacketSequence::default();
            let p=|serial,time,status|Packet{serial,time,status,..Default::default()};
            assert_eq!(seq.validate(&[p(1,100,0),p(2,101,0)],110),(true,Some(9)));
            assert_eq!(seq.validate(&[p(3,102,2),p(4,103,0)],110),(false,Some(7)));
            assert_eq!(seq.validate(&[p(5,104,0),p(6,299,0)],300),(false,Some(1)));
            assert_eq!(seq.validate(&[],300),(true,None));
            assert_eq!(seq.validate(&[p(7,301,0)],301),(true,Some(0)));
        }
        #[test]
        fn output_and_system_scaling_respects_reversed_axes(){
            assert_eq!(screen_axis(250,0,1000,-1920,1920),Some(-1440));
            assert_eq!(screen_axis(250,0,-1000,0,1080),Some(810));
            assert_eq!(screen_axis(250,0,-1000,0,-1080),Some(270));
            assert_eq!(screen_axis(-1,0,1000,0,1920),None);
            assert_eq!(screen_axis(1,0,0,0,1920),None);
        }
        #[test]
        fn tip_mapping_does_not_assume_button_zero(){
            let mut map=[255u8;32];map[2]=5;
            assert_eq!(tip_mask(2,&map),Some(32));
            assert_eq!(tip_mask(0,&map),None);
            assert_eq!(tip_mask(32,&map),None);
        }
        #[test]
        fn live_override_stops_without_mouse_fallback_and_clears_after_release(){
            use super::super::WinTabArbitration;
            let mut a=WinTabArbitration::default();
            assert_eq!(a.update_mode(true,true,false,Some((1,0.3)),Some((1,0.3)),true),Some(0.3));
            assert_eq!(a.update_mode(false,true,false,None,Some((1,0.4)),true),Some(0.4));
            assert_eq!(a.update_mode(false,true,true,None,None,true),Some(0.0));
            assert_eq!(a.update_mode(false,true,false,Some((1,0.9)),Some((1,0.9)),true),Some(0.0));
            assert_eq!(a.update_mode(false,false,false,None,None,false),Some(0.0));
            assert_eq!(a.update_mode(true,true,false,None,None,false),None);
        }
        #[test]
        fn live_override_is_opt_in_and_never_promotes_existing_contact(){
            use super::super::WinTabArbitration;
            let mut a=WinTabArbitration::default();
            assert_eq!(a.update_mode(true,true,false,Some((1,0.2)),Some((1,0.2)),false),None);
            assert_eq!(a.update_mode(false,true,false,Some((1,0.2)),Some((1,0.2)),true),None);
            a.update_mode(false,false,false,None,None,false);
            assert_eq!(a.update_mode(true,true,true,Some((1,0.2)),Some((1,0.2)),true),None);
        }
        #[test]
        fn trial_arbitration_locks_source_and_never_recovers_mid_press(){
            use super::super::{TrialSource,WinTabArbitration};
            let mut a=WinTabArbitration::default();
            a.update(true,true,true,Some((3,0.5)));
            assert_eq!(a.source,TrialSource::Existing);
            a.update(false,true,false,Some((3,0.5)));
            assert_eq!(a.source,TrialSource::Existing);
            a.update(false,false,false,None);
            a.update(true,true,false,Some((3,0.5)));
            assert_eq!(a.source,TrialSource::WinTab(3));
            assert_eq!(a.pressure,Some(0.5));
            a.update(false,true,false,Some((4,0.9)));
            assert_eq!(a.pressure,None);
            a.update(false,true,false,Some((3,0.8)));
            assert_eq!(a.pressure,None);
            a.update(false,false,false,None);
            assert_eq!(a.source,TrialSource::Idle);
        }
        #[test]
        fn client_comparison_checks_dpi_bounds_and_cursor_distance(){
            let matched=compare_client([200,100],[220,100],[800,600],2.0).unwrap();
            assert_eq!(matched.client_points,[100.0,50.0]);
            assert_eq!(matched.distance_points,10.0);
            assert!(matched.matches_cursor);
            let far=compare_client([200,100],[280,100],[800,600],2.0).unwrap();
            assert!(!far.matches_cursor);
            assert!(compare_client([-1,0],[0,0],[800,600],1.0).is_none());
            assert!(compare_client([0,0],[800,0],[800,600],1.0).is_none());
            assert!(compare_client([0,0],[0,0],[800,600],f32::NAN).is_none());
        }
        #[test]
        fn system_mapping_changes_are_distinct_from_device_coordinates(){
            let mut lc:LogContext=unsafe{std::mem::zeroed()};
            lc.system_extent=[1920,1080];
            let before=Mapping::from_context(&lc,None);
            lc.system_origin=[-1920,0];
            assert_ne!(before,Mapping::from_context(&lc,None));
            lc.system_origin=[0,0];lc.system_mode=1;
            assert_ne!(before,Mapping::from_context(&lc,None));
        }
        #[test]
        fn normalize_context_coordinates_and_pressure_without_guessing(){
            let mapping=Mapping{device:0,origin:[100,500],extent:[1000,-400],
                pressure:Some(WinTabAxis{min:100,max:8100}),system_mode:0,
                system_origin:[0,0],system_extent:[1920,1080],input_origin:[0,0],input_extent:[1000,400]};
            let p=Packet{x:600,y:600,pressure:4100,..Default::default()};
            assert_eq!(mapping.normalize(p),NormalizedPacket{x:Some(0.5),y:Some(0.25),pressure:Some(0.5)});
            let invalid=Packet{x:99,y:499,pressure:8101,..p};
            assert_eq!(mapping.normalize(invalid),NormalizedPacket{x:None,y:None,pressure:None});
            let unknown=Mapping{extent:[0,0],pressure:None,..mapping};
            assert_eq!(unknown.normalize(p),NormalizedPacket{x:None,y:None,pressure:None});
        }
        #[test]
        fn normalization_respects_extreme_ranges_and_zero_pressure(){
            assert_eq!(unit_axis(i64::from(i32::MAX),i64::from(i32::MIN),i64::from(u32::MAX)),Some(1.0));
            assert_eq!(unit_axis(0,0,8191),Some(0.0));
            assert_eq!(unit_axis(8191,0,8191),Some(1.0));
            assert_eq!(unit_axis(10,10,0),None);
        }
        #[test]
        fn context_packet_layout_is_explicit_and_keeps_system_cursor(){
            let mut lc:LogContext=unsafe{std::mem::zeroed()};
            lc.options=CXO_MESSAGES;lc.packet_mode=u32::MAX;lc.buttons_down=3;
            let mut lc=configure_context(lc);
            assert!(layout_matches(&lc));
            assert_eq!(lc.buttons_up,3);
            assert_eq!(lc.move_mask,PACKET_MASK);
            lc.packet_data|=0x800;
            assert!(!layout_matches(&lc));
            lc.packet_data=PACKET_MASK;lc.packet_mode=0x400;
            assert!(!layout_matches(&lc));
        }
        #[test]
        fn packet_layout_is_fixed_width_in_native_field_order(){
            assert_eq!(std::mem::size_of::<Packet>(),32);
            assert_eq!(std::mem::offset_of!(Packet,serial),8);
            assert_eq!(std::mem::offset_of!(Packet,pressure),28);
            assert_eq!(std::mem::offset_of!(Packet,x),20);
            assert_eq!(std::mem::offset_of!(LogContext,packet_data),64);
        }
        #[test]
        fn capability_ranges_reject_truncated_or_degenerate_axes(){
            let mut raw=vec![0u8;16];
            raw[4..8].copy_from_slice(&8191i32.to_le_bytes());
            assert_eq!(axis(&raw),Some(WinTabAxis{min:0,max:8191}));
            assert!(axis(&raw[..15]).is_none());
            assert!(axis(&[0;16]).is_none());
            assert_eq!(axis_array(Some(vec![0;48])),Some(false));
            assert_eq!(axis_array(None),None);
        }
        #[test]
        fn capability_collection_preserves_missing_and_bounds_device_count(){
            let result=collect(|cat,idx,_|{
                if (cat,idx)==(WTI_INTERFACE,IFC_NDEVICES){
                    Some(u32::MAX.to_le_bytes().to_vec())
                }else{None}
            });
            assert_eq!(result.device_count,Some(u32::MAX));
            assert_eq!(result.devices.len(),MAX_DEVICES as usize);
            assert!(result.devices[0].pressure.is_none());
            assert!(result.devices[0].rate_hz.is_none());
            assert!(result.version.is_none());
        }
        #[test]
        fn missing_exports_never_call_driver_query() {
            assert_eq!(classify(|name| name != b"WTClose\0", || panic!("must not query")),
                WinTabStatus::MissingExports);
        }
        #[test]
        fn interface_availability_is_not_inferred_from_exports_alone() {
            assert_eq!(classify(|_| true, || false), WinTabStatus::InterfaceUnavailable);
            assert_eq!(classify(|_| true, || true), WinTabStatus::InterfaceAvailable);
        }
    }
}

#[cfg(windows)]
mod native_windows{
    use super::NativePenSample;
    use std::{cell::Cell,mem::MaybeUninit,time::Instant};
    use windows_sys::Win32::{
        Foundation::{HWND,LPARAM,LRESULT,WPARAM},
        Graphics::Gdi::ScreenToClient,
        UI::{
            Input::Pointer::{GetPointerPenInfo,POINTER_PEN_INFO},
            Shell::{DefSubclassProc,RemoveWindowSubclass,SetWindowSubclass},
            WindowsAndMessaging::{WM_NCDESTROY,WM_POINTERDOWN,WM_POINTERUPDATE,WM_POINTERUP,
                WM_POINTERCAPTURECHANGED,WM_KILLFOCUS},
        },
    };
    const SUBCLASS_ID:usize=0x53544943;
    const CONTACT:u32=0x4;
    const CANCELED:u32=0x8000;
    const PRIMARY:u32=0x2000;
    const PRESSURE:u32=1;
    const ROTATION:u32=2;
    const TILT_X:u32=4;
    const TILT_Y:u32=8;
    thread_local!{
        static WINDOW:Cell<usize>=const{Cell::new(0)};
        static SAMPLE:Cell<Option<NativePenSample>>=const{Cell::new(None)};
    }
    // All calls are on the owning UI thread. No heap pointer is passed
    // through dwRefData, and every message continues to the original chain.
    unsafe extern "system" fn observe(hwnd:HWND,msg:u32,w:WPARAM,l:LPARAM,_id:usize,_data:usize)->LRESULT{
        if msg==WM_NCDESTROY{
            let _=RemoveWindowSubclass(hwnd,Some(observe),SUBCLASS_ID);
            let _=WINDOW.try_with(|cell|cell.set(0));
            let _=SAMPLE.try_with(|cell|cell.set(None));
        }else if matches!(msg,WM_POINTERUP|WM_POINTERCAPTURECHANGED|WM_KILLFOCUS){
            let _=SAMPLE.try_with(|cell|cell.set(None));
        }else if matches!(msg,WM_POINTERDOWN|WM_POINTERUPDATE){
            let id=(w&0xffff) as u32;
            let mut raw=MaybeUninit::<POINTER_PEN_INFO>::uninit();
            if GetPointerPenInfo(id,raw.as_mut_ptr())!=0{
                let pen=raw.assume_init();
                let flags=pen.pointerInfo.pointerFlags;
                if flags&CONTACT!=0&&flags&CANCELED==0&&flags&PRIMARY!=0{
                    let mut pos=pen.pointerInfo.ptPixelLocation;
                    if ScreenToClient(hwnd,&mut pos)!=0{
                        let mask=pen.penMask;
                        let sample=NativePenSample{pointer_id:u64::from(id),
                            position_px:[pos.x as f32,pos.y as f32],received:Instant::now(),
                            pressure:(mask&PRESSURE!=0&&pen.pressure<=1024).then_some(pen.pressure as f32/1024.0),
                            tilt_x:(mask&TILT_X!=0&&(-90..=90).contains(&pen.tiltX)).then_some(pen.tiltX),
                            tilt_y:(mask&TILT_Y!=0&&(-90..=90).contains(&pen.tiltY)).then_some(pen.tiltY),
                            rotation:(mask&ROTATION!=0&&pen.rotation<360).then_some(pen.rotation),
                        };
                        let _=SAMPLE.try_with(|cell|cell.set(Some(sample)));
                    }
                }else{let _=SAMPLE.try_with(|cell|cell.set(None));}
            }
        }
        DefSubclassProc(hwnd,msg,w,l)
    }
    pub fn attach(hwnd:usize)->bool{
        let ok=unsafe{SetWindowSubclass(hwnd as HWND,Some(observe),SUBCLASS_ID,0)!=0};
        if ok{WINDOW.with(|cell|cell.set(hwnd));SAMPLE.with(|cell|cell.set(None));}
        ok
    }
    pub fn detach(hwnd:usize){
        if WINDOW.try_with(|cell|cell.get()==hwnd).unwrap_or(false){
            unsafe{RemoveWindowSubclass(hwnd as HWND,Some(observe),SUBCLASS_ID);}
            let _=WINDOW.try_with(|cell|cell.set(0));
            let _=SAMPLE.try_with(|cell|cell.set(None));
        }
    }
    pub fn take_sample(hwnd:usize)->(bool,Option<NativePenSample>){
        let active=WINDOW.with(|cell|cell.get()==hwnd);
        (active,if active{SAMPLE.with(Cell::take)}else{None})
    }
}

const MAX_TOUCH_POINTER_DISTANCE: f32 = 64.0;
const MAX_STALE_PRESSURE_DISTANCE: f32 = 256.0;
const PRESSURE_NEW_SAMPLE_WEIGHT: f32 = 0.45;

#[derive(Default, Debug)]
pub struct TouchPressureTracker {
    // Keep the selected touch contact for the entire primary-pointer press.
    // A second finger or pen must not overwrite its pressure or end it.
    active_touch:Option<(u64,u64)>,
    matched_pose:Option<NativePenSample>,
    pressure: Option<f32>,
    sample_position: Option<egui::Pos2>,
    /// Latched only for the current contact. Once a real pressure sample
    /// has appeared, a later missing/zero sample is pen lift, not a mouse.
    sensed_this_contact: bool,
    /// True only for the frame where a pressure-capable contact ended.
    lifted_this_frame: bool,
}

impl TouchPressureTracker {
    pub fn pose_for(&self,pos:egui::Pos2,pixels_per_point:f32)->Option<crate::project::PenPose>{
        let sample=self.matched_pose?;
        if !sample.matches(sample.pointer_id,pos,pixels_per_point,Instant::now()){return None;}
        crate::project::PenPose{tilt_x:sample.tilt_x.map(|v|v as f32),
            tilt_y:sample.tilt_y.map(|v|v as f32),rotation:sample.rotation.map(|v|v as f32),speed_px_s:None}.normalized()
    }
    pub fn pressure_is_available(&self) -> bool {
        self.sensed_this_contact || self.lifted_this_frame
    }

    pub fn reset(&mut self) {
        self.matched_pose=None;
        self.active_touch=None;
        self.pressure = None;
        self.sample_position = None;
        self.sensed_this_contact = false;
        self.lifted_this_frame = false;
    }

    fn apply_touch_event(
        &mut self,
        phase: egui::TouchPhase,
        pos: egui::Pos2,
        force: Option<f32>,
        pointer_pos: egui::Pos2,
    ) {
        // Ignore unrelated touches. The pen is typically also emitted as
        // the primary pointer; pressure may be missing on some platforms.
        if !pos.x.is_finite()
            || !pos.y.is_finite()
            || pos.distance(pointer_pos) > MAX_TOUCH_POINTER_DISTANCE
        {
            return;
        }
        match phase {
            egui::TouchPhase::Start | egui::TouchPhase::Move => match force {
                Some(value) if value.is_finite() && (0.0..=1.0).contains(&value) => {
                    self.sensed_this_contact = true;
                    self.sample_position = Some(pos);
                    if value <= 0.001 {
                        // A real zero means the stylus is leaving the surface.
                        // Keep the pressure channel active but do not turn the
                        // missing sample into a full-pressure mouse dab.
                        self.pressure = Some(0.0);
                    } else {
                        let raw = value.clamp(0.02, 1.0);
                        let filtered = self.pressure
                            .filter(|previous| *previous > 0.0)
                            .map(|previous| previous * (1.0 - PRESSURE_NEW_SAMPLE_WEIGHT)
                                + raw * PRESSURE_NEW_SAMPLE_WEIGHT)
                            .unwrap_or(raw);
                        self.pressure = Some(filtered.clamp(0.02, 1.0));
                    }
                }
                // Windows/driver stacks can drop the final pressure reading
                // while the pointer is still technically down. Once this
                // contact has proven it is pressure-capable, absence means
                // lift-off rather than "mouse at pressure 1".
                None if self.sensed_this_contact => {
                    self.pressure = Some(0.0);
                    self.sample_position = Some(pos);
                }
                _ if self.sensed_this_contact => {
                    self.pressure = Some(0.0);
                    self.sample_position = Some(pos);
                }
                _ => {}
            },
            egui::TouchPhase::End | egui::TouchPhase::Cancel => {
                if self.sensed_this_contact {
                    self.pressure = Some(0.0);
                    self.sample_position = Some(pos);
                } else {
                    self.reset();
                }
            },
        }
    }

    /// Process raw input once per frame, before drawing a brush point.
    /// Only pressure associated with the active primary pointer is accepted.
    /// The fallback remains 1.0 for all mice and unsupported tablets.
    #[cfg(test)]
    pub fn update(&mut self,events:&[egui::Event],pointer_pos:Option<egui::Pos2>,pointer_down:bool)->f32{
        self.update_with_native(events,pointer_pos,pointer_down,None,1.0)
    }
    pub fn update_with_native(
        &mut self,
        events: &[egui::Event],
        pointer_pos: Option<egui::Pos2>,
        pointer_down: bool,
        native:Option<NativePenSample>,
        pixels_per_point:f32,
    ) -> f32 {
        self.matched_pose=None;
        self.lifted_this_frame = false;
        if !pointer_down {
            let was_pressure_contact=self.sensed_this_contact;
            self.active_touch=None;
            self.pressure=None;
            self.sample_position=None;
            self.sensed_this_contact=false;
            self.lifted_this_frame=was_pressure_contact;
            return if was_pressure_contact {0.0} else {1.0};
        }
        let Some(pointer) = pointer_pos.filter(|p| p.x.is_finite() && p.y.is_finite()) else {
            let was_pressure_contact=self.sensed_this_contact;
            self.active_touch=None;
            self.pressure=None;
            self.sample_position=None;
            self.sensed_this_contact=false;
            self.lifted_this_frame=was_pressure_contact;
            return if was_pressure_contact {0.0} else {1.0};
        };

        // Lock the closest eligible contact to the primary pointer once.
        // Subsequent touches, even nearby ones, cannot hijack pressure.
        // Prefer the matching fresh native pen when available.
        let now=Instant::now();
        if self.active_touch.is_none(){
            let mut best:Option<((u64,u64),bool,f32)>=None;
            for event in events{
                if let egui::Event::Touch{device_id,id,phase,pos,..}=event{
                    if !matches!(phase,egui::TouchPhase::Start|egui::TouchPhase::Move)||
                        !pos.x.is_finite()||!pos.y.is_finite(){continue;}
                    let distance=pos.distance(pointer);
                    if distance>MAX_TOUCH_POINTER_DISTANCE{continue;}
                    let native_match=native.is_some_and(|sample|
                        distance<=MAX_NATIVE_MATCH_DISTANCE&&sample.matches(id.0,*pos,pixels_per_point,now));
                    if best.as_ref().is_none_or(|(_,old_native,old_distance)|
                        (native_match&&!*old_native)||(native_match==*old_native&&distance<*old_distance)){
                        best=Some(((device_id.0,id.0),native_match,distance));
                    }
                }
            }
            self.active_touch=best.map(|(contact,_,_)|contact);
        }
        // Use native force only on the latest matching event of the locked
        // contact, never as a substitute for a mouse press or lift event.
        let matched=native.and_then(|sample|events.iter().rposition(|event|{
            match event{
                egui::Event::Touch{device_id,id,phase,pos,..} if matches!(phase,egui::TouchPhase::Start|egui::TouchPhase::Move)=>
                    self.active_touch==Some((device_id.0,id.0))&&sample.matches(id.0,*pos,pixels_per_point,now)&&pos.distance(pointer)<=MAX_NATIVE_MATCH_DISTANCE,
                _=>false,
            }
        }));
        for (index,event) in events.iter().enumerate() {
            if let egui::Event::Touch { device_id,id,phase,pos,force } = event {
                if self.active_touch!=Some((device_id.0,id.0)){continue;}
                if matches!(phase,egui::TouchPhase::End|egui::TouchPhase::Cancel){
                    // A release can be far from the last emulated pointer
                    // (focus loss, capture cancellation). Its identity, not
                    // distance, determines which contact ended.
                    if self.sensed_this_contact{
                        self.pressure=Some(0.0);
                        self.sample_position=Some(pointer);
                    }
                    self.matched_pose=None;
                    // Keep the lock until the primary button is released.
                    // Do not hand off the current stroke to another finger.
                    break;
                }
                if matches!(phase,egui::TouchPhase::Start){
                    self.pressure=None;self.sample_position=None;
                    self.sensed_this_contact=false;
                }
                let force=if matched==Some(index){native.and_then(|s|s.pressure).or(*force)}else{*force};
                self.apply_touch_event(*phase,*pos,force,pointer);
                if matched==Some(index){self.matched_pose=native;}
            }
        }

        // If a pen stops delivering touch events while the emulated cursor
        // keeps moving, drop the old pressure instead of drawing stale-width
        // strokes across the canvas.
        if self
            .sample_position
            .is_some_and(|sample| sample.distance(pointer) > MAX_STALE_PRESSURE_DISTANCE)
        {
            if self.sensed_this_contact {
                self.pressure=Some(0.0);
                self.sample_position=Some(pointer);
            } else {
                self.reset();
            }
        }
        if self.sensed_this_contact {
            self.pressure.unwrap_or(0.0)
        } else {
            1.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(x: f32, y: f32) -> egui::Pos2 {
        egui::pos2(x, y)
    }

    #[test]
    fn native_force_requires_matching_contact_id_position_and_freshness(){
        let now=Instant::now();
        let sample=NativePenSample{pointer_id:7,position_px:[40.0,20.0],received:now,
            pressure:Some(0.25),tilt_x:Some(-10),tilt_y:None,rotation:None};
        assert!(sample.matches(7,pos(20.0,10.0),2.0,now));
        assert!(!sample.matches(8,pos(20.0,10.0),2.0,now));
        assert!(!sample.matches(7,pos(200.0,10.0),2.0,now));
        assert!(!sample.matches(7,pos(20.0,10.0),2.0,now+Duration::from_millis(251)));
        let event=egui::Event::Touch{device_id:egui::TouchDeviceId(0),id:egui::TouchId(7),
            phase:egui::TouchPhase::Start,pos:pos(20.0,10.0),force:None};
        let mut tracker=TouchPressureTracker::default();
        assert_eq!(tracker.update_with_native(&[event],Some(pos(20.0,10.0)),true,Some(sample),2.0),0.25);
        assert_eq!(tracker.pose_for(pos(20.0,10.0),2.0).unwrap().tilt_x,Some(-10.0));
        assert!(tracker.pose_for(pos(200.0,10.0),2.0).is_none());
        tracker.reset();
        assert!(tracker.pose_for(pos(20.0,10.0),2.0).is_none());
        assert_eq!(tracker.update_with_native(&[],Some(pos(20.0,10.0)),true,Some(sample),2.0),1.0);
        assert!(!tracker.pressure_is_available());
    }
    fn touch(device:u64,id:u64,phase:egui::TouchPhase,x:f32,y:f32,force:Option<f32>)->egui::Event{
        egui::Event::Touch{device_id:egui::TouchDeviceId(device),id:egui::TouchId(id),phase,pos:pos(x,y),force}
    }
    #[test]
    fn pressure_contact_is_not_hijacked_by_nearby_fingers_or_devices(){
        use egui::TouchPhase::{Start,Move,End};
        let mut tracker=TouchPressureTracker::default();
        let events=[touch(1,2,Start,14.0,10.0,Some(0.95)),
                    touch(1,7,Start,10.0,10.0,Some(0.25))];
        assert_eq!(tracker.update(&events,Some(pos(10.0,10.0)),true),0.25);
        assert_eq!(tracker.active_touch,Some((1,7)));
        let unrelated=[touch(2,7,Move,10.0,10.0,Some(1.0)),
                       touch(1,2,End,10.0,10.0,None)];
        assert_eq!(tracker.update(&unrelated,Some(pos(10.0,10.0)),true),0.25);
        // The real contact ends far away; a second finger cannot keep the
        // pressure alive during the same primary-pointer press.
        let end=[touch(1,7,End,500.0,500.0,None),
                 touch(1,2,Move,10.0,10.0,Some(1.0))];
        assert_eq!(tracker.update(&end,Some(pos(10.0,10.0)),true),0.0);
        assert_eq!(tracker.update(&[],Some(pos(10.0,10.0)),false),0.0);
        assert!(tracker.active_touch.is_none());
        assert_eq!(tracker.update(&[],Some(pos(10.0,10.0)),true),1.0);
    }
    #[test]
    fn fresh_matching_native_pen_wins_over_closer_unrelated_touch(){
        use egui::TouchPhase::Start;
        let sample=NativePenSample{pointer_id:7,position_px:[12.0,10.0],received:Instant::now(),
            pressure:Some(0.4),tilt_x:None,tilt_y:None,rotation:None};
        let events=[touch(1,2,Start,10.0,10.0,Some(0.9)),touch(1,7,Start,12.0,10.0,None)];
        let mut tracker=TouchPressureTracker::default();
        assert_eq!(tracker.update_with_native(&events,Some(pos(10.0,10.0)),true,Some(sample),1.0),0.4);
        assert_eq!(tracker.active_touch,Some((1,7)));
    }

    #[test]
    fn mouse_defaults_to_full_pressure() {
        let mut tracker = TouchPressureTracker::default();
        assert_eq!(tracker.update(&[], Some(pos(10.0, 10.0)), true), 1.0);
        assert!(!tracker.pressure_is_available());
    }

    #[test]
    fn nearby_touch_samples_change_pressure() {
        let mut tracker = TouchPressureTracker::default();
        tracker.apply_touch_event(
            egui::TouchPhase::Start,
            pos(10.0, 10.0),
            Some(0.25),
            pos(12.0, 11.0),
        );
        assert_eq!(tracker.update(&[], Some(pos(12.0, 11.0)), true), 0.25);
        tracker.apply_touch_event(
            egui::TouchPhase::Move,
            pos(16.0, 10.0),
            Some(0.75),
            pos(16.0, 10.0),
        );
        let smoothed = tracker.update(&[], Some(pos(16.0, 10.0)), true);
        assert!(smoothed > 0.25 && smoothed < 0.75);
    }

    #[test]
    fn far_or_invalid_touch_cannot_modify_pressure() {
        let mut tracker = TouchPressureTracker::default();
        tracker.apply_touch_event(egui::TouchPhase::Move, pos(200.0, 200.0), Some(0.1), pos(0.0, 0.0));
        assert_eq!(tracker.update(&[], Some(pos(0.0, 0.0)), true), 1.0);
        tracker.apply_touch_event(egui::TouchPhase::Start, pos(0.0, 0.0), Some(f32::NAN), pos(0.0, 0.0));
        assert_eq!(tracker.update(&[], Some(pos(0.0, 0.0)), true), 1.0);
        tracker.apply_touch_event(egui::TouchPhase::Move, pos(0.0, 0.0), Some(1.5), pos(0.0, 0.0));
        assert_eq!(tracker.update(&[], Some(pos(0.0, 0.0)), true), 1.0);
    }

    #[test]
    fn pressure_samples_are_smoothed_instead_of_width_jumping() {
        let mut tracker = TouchPressureTracker::default();
        tracker.apply_touch_event(
            egui::TouchPhase::Start, pos(10.0,10.0), Some(0.2), pos(10.0,10.0));
        tracker.apply_touch_event(
            egui::TouchPhase::Move, pos(12.0,10.0), Some(1.0), pos(12.0,10.0));
        let value = tracker.update(&[], Some(pos(12.0,10.0)), true);
        assert!(value > 0.2 && value < 1.0);
    }

    #[test]
    fn missing_pressure_after_real_pen_sample_is_lift_not_full_mouse_pressure() {
        let mut tracker=TouchPressureTracker::default();
        tracker.apply_touch_event(
            egui::TouchPhase::Start,pos(10.0,10.0),Some(0.45),pos(10.0,10.0));
        assert!(tracker.pressure_is_available());
        tracker.apply_touch_event(
            egui::TouchPhase::Move,pos(12.0,10.0),None,pos(12.0,10.0));
        assert_eq!(tracker.update(&[],Some(pos(12.0,10.0)),true),0.0);
        assert!(tracker.pressure_is_available());
    }

    #[test]
    fn a_new_mouse_contact_after_pen_lift_returns_to_full_pressure() {
        let mut tracker=TouchPressureTracker::default();
        tracker.apply_touch_event(
            egui::TouchPhase::Start,pos(4.0,4.0),Some(0.3),pos(4.0,4.0));
        assert_eq!(tracker.update(&[],Some(pos(4.0,4.0)),false),0.0);
        assert!(tracker.pressure_is_available());
        assert_eq!(tracker.update(&[],Some(pos(8.0,8.0)),true),1.0);
        assert!(!tracker.pressure_is_available());
    }

    #[test]
    fn lifting_pen_or_moving_away_never_becomes_full_pressure() {
        let mut tracker = TouchPressureTracker::default();
        tracker.apply_touch_event(egui::TouchPhase::Start, pos(3.0, 3.0), Some(0.2), pos(3.0, 3.0));
        assert_eq!(tracker.update(&[], Some(pos(400.0, 400.0)), true), 0.0);
        tracker.apply_touch_event(egui::TouchPhase::Move, pos(3.0, 3.0), Some(0.5), pos(3.0, 3.0));
        tracker.apply_touch_event(egui::TouchPhase::End, pos(3.0, 3.0), None, pos(3.0, 3.0));
        assert_eq!(tracker.update(&[], Some(pos(3.0, 3.0)), true), 0.0);
        tracker.apply_touch_event(egui::TouchPhase::Start, pos(3.0, 3.0), Some(0.5), pos(3.0, 3.0));
        assert_eq!(tracker.update(&[], Some(pos(3.0, 3.0)), false), 0.0);
    }
}
