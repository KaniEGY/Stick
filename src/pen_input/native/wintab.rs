//! Optional WinTab 1.4 ANSI ABI. Use only the installed system driver.
use libloading::os::windows::Library;
use std::{ffi::c_void, mem::size_of, ptr::null_mut};
use windows_sys::Win32::{Foundation::HWND, System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32};

type Handle = *mut c_void;
type Info = unsafe extern "system" fn(u32, u32, *mut c_void) -> u32;
type Open = unsafe extern "system" fn(HWND, *mut Context, i32) -> Handle;
type Get = unsafe extern "system" fn(Handle, *mut Context) -> i32;
type Close = unsafe extern "system" fn(Handle) -> i32;
type Packets = unsafe extern "system" fn(Handle, i32, *mut c_void) -> i32;
const PK_NORMAL_PRESSURE: u32 = 0x400;
// Request X and Y changes even if a pen is moving at constant pressure.
// System context coordinates follow egui's primary pointer.
const PACKET: u32 = 0x80 | 0x100 | PK_NORMAL_PRESSURE;
const WTI_DEFSYSCTX: u32 = 4;
const WTI_DEVICES: u32 = 100;
const DVC_NPRESSURE: u32 = 15;
const CXO_SYSTEM: u32 = 1;
const CXO_MESSAGES: u32 = 4;
#[repr(C)]
struct Context {
    name: [u8; 40],
    options: u32,
    status: u32,
    locks: u32,
    message: u32,
    device: u32,
    rate: u32,
    data: u32,
    mode: u32,
    movement: u32,
    down: u32,
    up: u32,
    // Input/output coordinates and system-cursor mapping retain driver defaults.
    mapping: [u32; 22],
}
#[repr(C)]
struct Axis {
    min: i32,
    max: i32,
    units: u32,
    resolution: u32,
}
const _: () = assert!(size_of::<Context>() == 172 && size_of::<Axis>() == 16);

pub(super) struct Tablet {
    ctx: Handle,
    packets: Packets,
    close: Close,
    axis: Axis,
    _library: Library,
}
impl Tablet {
    pub fn open(hwnd: HWND) -> Option<Self> {
        // Safety: fixed C-layout buffers, checked driver sizes, no system-wide
        // context changes. The module outlives its context and all function pointers.
        unsafe {
            let lib =
                Library::load_with_flags("Wintab32.dll", LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let info = *lib.get::<Info>(b"WTInfoA\0").ok()?;
            let open = *lib.get::<Open>(b"WTOpenA\0").ok()?;
            let get = *lib.get::<Get>(b"WTGetA\0").ok()?;
            let close = *lib.get::<Close>(b"WTClose\0").ok()?;
            let packets = *lib.get::<Packets>(b"WTPacketsGet\0").ok()?;
            let mut context: Context = std::mem::zeroed();
            let mut axis: Axis = std::mem::zeroed();
            if info(WTI_DEFSYSCTX, 0, null_mut()) as usize != size_of::<Context>()
                || info(WTI_DEFSYSCTX, 0, (&mut context as *mut Context).cast()) as usize
                    != size_of::<Context>()
            {
                return None;
            }
            let device = WTI_DEVICES.checked_add(context.device)?;
            if info(device, DVC_NPRESSURE, null_mut()) as usize != size_of::<Axis>()
                || info(device, DVC_NPRESSURE, (&mut axis as *mut Axis).cast()) as usize
                    != size_of::<Axis>()
                || axis.max <= axis.min
            {
                return None;
            }
            context.options = (context.options | CXO_SYSTEM) & !CXO_MESSAGES;
            context.data = PACKET;
            context.mode = 0;
            context.movement = PACKET;
            let ctx = open(hwnd, &mut context, 1);
            if ctx.is_null() {
                return None;
            }
            let driver = Self {
                ctx,
                packets,
                close,
                axis,
                _library: lib,
            };
            // Packet layout is determined by the accepted mask, not our request.
            if get(ctx, &mut context) == 0
                || context.data != PACKET
                || context.mode & PK_NORMAL_PRESSURE != 0
            {
                return None;
            }
            Some(driver)
        }
    }
    pub fn poll(&mut self) -> Option<f32> {
        let mut data = [[0u32; 3]; 64];
        // WinTab packet order is X, Y, absolute pressure. Only keep the most
        // recent packet because the cursor position comes from the same UI tick.
        let count =
            unsafe { (self.packets)(self.ctx, data.len() as i32, data.as_mut_ptr().cast()) };
        if !(1..=64).contains(&count) {
            return None;
        }
        super::normalized(
            data[count as usize - 1][2] as i32,
            self.axis.min,
            self.axis.max,
        )
    }
}
impl Drop for Tablet {
    fn drop(&mut self) {
        unsafe {
            (self.close)(self.ctx);
        }
    }
}
