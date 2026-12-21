//! Small boundary around the statically linked libwebp lossless encoder.
//! Pixel import and encoding are synchronous on the existing export worker.
use libwebp_sys as ffi;
use std::{
    ffi::c_int,
    mem::MaybeUninit,
    sync::atomic::{AtomicBool, Ordering},
};

pub(super) struct Bytes(ffi::WebPMemoryWriter);
impl Drop for Bytes {
    fn drop(&mut self) {
        // SAFETY: the only constructor initializes this writer once. No C
        // encoder retains a pointer to it after WebPEncode returns.
        unsafe {
            ffi::WebPMemoryWriterClear(&mut self.0);
        }
    }
}
impl std::ops::Deref for Bytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: encode checks the allocation before returning it. The
        // borrow cannot outlive this writer and the buffer is immutable.
        unsafe { std::slice::from_raw_parts(self.0.mem, self.0.size) }
    }
}
struct Picture(ffi::WebPPicture);
impl Drop for Picture {
    fn drop(&mut self) {
        // SAFETY: initialized with the encoder ABI, including error paths.
        unsafe {
            ffi::WebPPictureFree(&mut self.0);
        }
    }
}
unsafe extern "C" fn report(_: c_int, pic: *const ffi::WebPPicture) -> c_int {
    // SAFETY: this callback is only installed below. The borrowed atomic
    // remains live throughout the call, including encoder worker threads.
    let flag = unsafe { &*(*pic).user_data.cast::<AtomicBool>() };
    c_int::from(!flag.load(Ordering::Acquire))
}

pub(super) fn encode(img: &image::RgbaImage, cancel: &AtomicBool) -> Option<Bytes> {
    let (w, h) = img.dimensions();
    if !(1..=16383).contains(&w) || !(1..=16383).contains(&h) || cancel.load(Ordering::Acquire) {
        return None;
    }
    // SAFETY: all structs use their matching C initializers. RgbaImage is
    // contiguous with stride 4*w and valid for the complete import. The
    // writer, config and cancellation flag all outlive the synchronous call.
    unsafe {
        let abi = ffi::WEBP_ENCODER_ABI_VERSION as c_int;
        let mut raw = MaybeUninit::uninit();
        if ffi::WebPConfigInitInternal(
            raw.as_mut_ptr(),
            ffi::WebPPreset::WEBP_PRESET_DEFAULT,
            75.,
            abi,
        ) == 0
        {
            return None;
        }
        let mut config = raw.assume_init();
        config.lossless = 1;
        config.exact = 1;
        config.thread_level = 1;
        config.method = 3;
        let mut raw = MaybeUninit::uninit();
        if ffi::WebPPictureInitInternal(raw.as_mut_ptr(), abi) == 0 {
            return None;
        }
        let mut frame = Picture(raw.assume_init());
        let mut raw = MaybeUninit::uninit();
        ffi::WebPMemoryWriterInit(raw.as_mut_ptr());
        let mut out = Bytes(raw.assume_init());
        frame.0.use_argb = 1;
        frame.0.width = w as c_int;
        frame.0.height = h as c_int;
        if ffi::WebPPictureImportRGBA(&mut frame.0, img.as_ptr(), (4 * w) as c_int) == 0 {
            return None;
        }
        frame.0.custom_ptr = std::ptr::from_mut(&mut out.0).cast();
        frame.0.writer = Some(ffi::WebPMemoryWrite);
        frame.0.progress_hook = Some(report);
        frame.0.user_data = std::ptr::from_ref(cancel).cast_mut().cast();
        if ffi::WebPEncode(&config, &mut frame.0) == 0
            || cancel.load(Ordering::Acquire)
            || out.0.mem.is_null()
            || out.0.size == 0
            || out.0.size > isize::MAX as usize
        {
            return None;
        }
        Some(out)
    }
}
