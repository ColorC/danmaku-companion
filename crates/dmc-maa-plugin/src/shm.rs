use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering, fence};

use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS,
    MapViewOfFile, OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile,
};
use windows::core::PCWSTR;

use crate::protocol::{FrameRoi, MaaFrameRef, now_unix_ms};

pub const SHM_MAGIC: u32 = 0x444D_4346; // "DMCF"
pub const SHM_VERSION: u32 = 1;
pub const SHM_SLOT_COUNT: u32 = 2;
/// 12 MiB per slot (covers up to 2560x1440 BGR = 11.06 MiB and 1920x1080 BGRA = 8.29 MiB).
pub const SHM_SLOT_CAPACITY: usize = 12 * 1024 * 1024;

#[repr(C, align(64))]
struct ShmHeader {
    magic: u32,
    version: u32,
    slot_count: u32,
    slot_capacity: u32,
    latest_seq: AtomicU64,
    _reserved: [u8; 40],
}

#[repr(C, align(64))]
struct SlotHeader {
    /// Set to `seq` BEFORE writing payload; reader verifies `seq_begin == seq_end == expected_seq`.
    seq_begin: AtomicU64,
    /// Set to `seq` AFTER writing payload with Release ordering.
    seq_end: AtomicU64,
    timestamp_ms: u64,
    width: u32,
    height: u32,
    channels: u32,
    cv_type: i32,
    byte_len: u32,
    roi_x: u32,
    roi_y: u32,
    src_width: u32,
    src_height: u32,
    _reserved: u32,
}

const HEADER_SIZE: usize = std::mem::size_of::<ShmHeader>();
const SLOT_HEADER_SIZE: usize = std::mem::size_of::<SlotHeader>();
const SLOT_STRIDE: usize = SLOT_HEADER_SIZE + SHM_SLOT_CAPACITY;
const TOTAL_SHM_BYTES: usize = HEADER_SIZE + (SHM_SLOT_COUNT as usize) * SLOT_STRIDE;

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// Fast 64-point sampled FNV-1a fingerprint over raw image bytes (< 2 microseconds).
pub fn sample_fingerprint(data: &[u8], width: u32, height: u32, channels: u32) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, v: u64| {
        *h ^= v;
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    mix(&mut hash, width as u64);
    mix(&mut hash, height as u64);
    mix(&mut hash, channels as u64);
    mix(&mut hash, data.len() as u64);

    if data.is_empty() {
        return hash;
    }

    let samples = 64usize.min(data.len());
    let step = (data.len() / samples).max(1);
    let mut idx = 0usize;
    for _ in 0..samples {
        let end = (idx + 8).min(data.len());
        let mut chunk = [0u8; 8];
        let slice = &data[idx..end];
        chunk[..slice.len()].copy_from_slice(slice);
        mix(&mut hash, u64::from_le_bytes(chunk));
        idx = (idx + step) % data.len();
    }
    hash
}

struct MappingGuard {
    handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
}

unsafe impl Send for MappingGuard {}
unsafe impl Sync for MappingGuard {}

impl MappingGuard {
    fn create_or_open(name: &str, read_only: bool) -> Result<Self, String> {
        let wide = to_wide_null(name);
        let handle = unsafe {
            if read_only {
                OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(wide.as_ptr()))
            } else {
                let high = ((TOTAL_SHM_BYTES as u64) >> 32) as u32;
                let low = (TOTAL_SHM_BYTES as u64 & 0xFFFF_FFFF) as u32;
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    None,
                    PAGE_READWRITE,
                    high,
                    low,
                    PCWSTR(wide.as_ptr()),
                )
            }
        }
        .map_err(|e| format!("file mapping `{name}` failed: {e}"))?;

        if handle.is_invalid() || handle.0.is_null() {
            return Err(format!("file mapping `{name}` returned invalid handle"));
        }

        let access = if read_only {
            FILE_MAP_READ
        } else {
            FILE_MAP_ALL_ACCESS
        };
        let view = unsafe { MapViewOfFile(handle, access, 0, 0, TOTAL_SHM_BYTES) };
        if view.Value.is_null() {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(format!("MapViewOfFile `{name}` failed"));
        }

        Ok(Self { handle, view })
    }

    fn base_ptr(&self) -> *mut u8 {
        self.view.Value as *mut u8
    }
}

impl Drop for MappingGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Lock-free seqlock frame writer used by `dmc_maa_plugin.dll`.
pub struct ShmFrameWriter {
    name: String,
    mapping: MappingGuard,
    last_ref: Option<MaaFrameRef>,
}

impl ShmFrameWriter {
    pub fn create_or_open(name: &str) -> Result<Self, String> {
        let mapping = MappingGuard::create_or_open(name, false)?;
        unsafe {
            let hdr = &mut *(mapping.base_ptr() as *mut ShmHeader);
            if hdr.magic != SHM_MAGIC || hdr.version != SHM_VERSION {
                hdr.magic = SHM_MAGIC;
                hdr.version = SHM_VERSION;
                hdr.slot_count = SHM_SLOT_COUNT;
                hdr.slot_capacity = SHM_SLOT_CAPACITY as u32;
                hdr.latest_seq.store(0, Ordering::Release);
            }
        }
        Ok(Self {
            name: name.to_string(),
            mapping,
            last_ref: None,
        })
    }

    /// Write raw BGR/BGRA/Gray frame (or optional ROI crop) into shared memory.
    /// Deduplicates unchanged cached frames via fast sampled fingerprint.
    pub fn write_frame(
        &mut self,
        raw: &[u8],
        src_width: u32,
        src_height: u32,
        channels: u32,
        cv_type: i32,
        roi: Option<FrameRoi>,
    ) -> Option<MaaFrameRef> {
        if src_width == 0 || src_height == 0 || channels == 0 {
            return None;
        }
        let expected_src_bytes = (src_width as usize)
            .checked_mul(src_height as usize)?
            .checked_mul(channels as usize)?;
        if raw.len() < expected_src_bytes {
            return None;
        }

        let effective_roi = match roi {
            Some(r) => r.clamp(src_width, src_height)?,
            None => FrameRoi {
                x: 0,
                y: 0,
                width: src_width,
                height: src_height,
            },
        };

        let out_bytes = (effective_roi.width as usize)
            .checked_mul(effective_roi.height as usize)?
            .checked_mul(channels as usize)?;
        if out_bytes == 0 || out_bytes > SHM_SLOT_CAPACITY {
            return None;
        }

        let is_full = effective_roi.x == 0
            && effective_roi.y == 0
            && effective_roi.width == src_width
            && effective_roi.height == src_height;

        // Fast fingerprint on source bytes to avoid copying identical cached frames.
        let fp = sample_fingerprint(&raw[..expected_src_bytes], src_width, src_height, channels);
        if let Some(prev) = &self.last_ref
            && prev.fingerprint == fp
                && prev.width == effective_roi.width
                && prev.height == effective_roi.height
                && prev.roi_x == effective_roi.x
                && prev.roi_y == effective_roi.y
                && prev.channels == channels
            {
                let mut reused = prev.clone();
                reused.reused = true;
                return Some(reused);
            }

        let base = self.mapping.base_ptr();
        let hdr = unsafe { &*(base as *const ShmHeader) };
        let seq = hdr.latest_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let slot_idx = ((seq - 1) % SHM_SLOT_COUNT as u64) as u32;

        let slot_base = unsafe { base.add(HEADER_SIZE + (slot_idx as usize) * SLOT_STRIDE) };
        let slot_hdr = unsafe { &mut *(slot_base as *mut SlotHeader) };
        let payload_ptr = unsafe { slot_base.add(SLOT_HEADER_SIZE) };

        // Seqlock begin: publish new seq before writing payload so readers detect concurrent overwrite.
        slot_hdr.seq_begin.store(seq, Ordering::Release);
        fence(Ordering::SeqCst);

        slot_hdr.timestamp_ms = now_unix_ms();
        slot_hdr.width = effective_roi.width;
        slot_hdr.height = effective_roi.height;
        slot_hdr.channels = channels;
        slot_hdr.cv_type = cv_type;
        slot_hdr.byte_len = out_bytes as u32;
        slot_hdr.roi_x = effective_roi.x;
        slot_hdr.roi_y = effective_roi.y;
        slot_hdr.src_width = src_width;
        slot_hdr.src_height = src_height;

        unsafe {
            if is_full {
                ptr::copy_nonoverlapping(raw.as_ptr(), payload_ptr, out_bytes);
            } else {
                let src_row_bytes = (src_width as usize) * (channels as usize);
                let dst_row_bytes = (effective_roi.width as usize) * (channels as usize);
                let x_byte_off = (effective_roi.x as usize) * (channels as usize);
                for row in 0..(effective_roi.height as usize) {
                    let src_off = ((effective_roi.y as usize) + row) * src_row_bytes + x_byte_off;
                    let dst_off = row * dst_row_bytes;
                    ptr::copy_nonoverlapping(
                        raw.as_ptr().add(src_off),
                        payload_ptr.add(dst_off),
                        dst_row_bytes,
                    );
                }
            }
        }

        // Seqlock end: publish matching seq_end after payload is visible.
        fence(Ordering::Release);
        slot_hdr.seq_end.store(seq, Ordering::Release);

        let frame_ref = MaaFrameRef {
            shm_name: self.name.clone(),
            seq,
            slot: slot_idx,
            width: effective_roi.width,
            height: effective_roi.height,
            channels,
            cv_type,
            byte_len: out_bytes as u32,
            roi_x: effective_roi.x,
            roi_y: effective_roi.y,
            src_width,
            src_height,
            fingerprint: fp,
            reused: false,
        };
        self.last_ref = Some(frame_ref.clone());
        Some(frame_ref)
    }
}

/// Owned frame read safely out of shared memory.
#[derive(Debug, Clone)]
pub struct ShmFrame {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub width: u32,
    pub height: u32,
    pub channels: u32,
    pub cv_type: i32,
    pub roi_x: u32,
    pub roi_y: u32,
    pub src_width: u32,
    pub src_height: u32,
    /// Raw pixel bytes (BGR8 when channels == 3 from MaaFramework/OpenCV).
    pub data: Vec<u8>,
}

/// Lock-free seqlock frame reader used by external consumers (`dmc-signal-probe`, `dmc.exe`).
pub struct ShmFrameReader {
    mapping: MappingGuard,
}

impl ShmFrameReader {
    /// Creates (or opens) the shared memory mapping so the consumer can initialize it before the plugin connects.
    pub fn create_or_open(name: &str) -> Result<Self, String> {
        let mapping = MappingGuard::create_or_open(name, false)?;
        unsafe {
            let hdr = &mut *(mapping.base_ptr() as *mut ShmHeader);
            if hdr.magic != SHM_MAGIC || hdr.version != SHM_VERSION {
                hdr.magic = SHM_MAGIC;
                hdr.version = SHM_VERSION;
                hdr.slot_count = SHM_SLOT_COUNT;
                hdr.slot_capacity = SHM_SLOT_CAPACITY as u32;
                hdr.latest_seq.store(0, Ordering::Release);
            }
        }
        Ok(Self { mapping })
    }

    /// Reads the frame referenced by `frame_ref` if the slot has not been overwritten yet.
    pub fn read_frame(&self, frame_ref: &MaaFrameRef) -> Option<ShmFrame> {
        if frame_ref.slot >= SHM_SLOT_COUNT {
            return None;
        }
        let base = self.mapping.base_ptr();
        let hdr = unsafe { &*(base as *const ShmHeader) };
        if hdr.magic != SHM_MAGIC || hdr.version != SHM_VERSION {
            return None;
        }

        let slot_base = unsafe { base.add(HEADER_SIZE + (frame_ref.slot as usize) * SLOT_STRIDE) };
        let slot_hdr = unsafe { &*(slot_base as *const SlotHeader) };
        let payload_ptr = unsafe { slot_base.add(SLOT_HEADER_SIZE) };

        for _ in 0..3 {
            let end1 = slot_hdr.seq_end.load(Ordering::Acquire);
            if end1 != frame_ref.seq || end1 == 0 {
                return None;
            }
            let begin1 = slot_hdr.seq_begin.load(Ordering::Acquire);
            if begin1 != end1 {
                continue;
            }

            let byte_len = slot_hdr.byte_len as usize;
            if byte_len == 0 || byte_len > SHM_SLOT_CAPACITY {
                return None;
            }

            let width = slot_hdr.width;
            let height = slot_hdr.height;
            let channels = slot_hdr.channels;
            let cv_type = slot_hdr.cv_type;
            let timestamp_ms = slot_hdr.timestamp_ms;
            let roi_x = slot_hdr.roi_x;
            let roi_y = slot_hdr.roi_y;
            let src_width = slot_hdr.src_width;
            let src_height = slot_hdr.src_height;

            let mut data = vec![0u8; byte_len];
            unsafe {
                ptr::copy_nonoverlapping(payload_ptr, data.as_mut_ptr(), byte_len);
            }

            fence(Ordering::Acquire);
            let begin2 = slot_hdr.seq_begin.load(Ordering::Acquire);
            let end2 = slot_hdr.seq_end.load(Ordering::Acquire);
            if begin2 == frame_ref.seq && end2 == frame_ref.seq {
                return Some(ShmFrame {
                    seq: frame_ref.seq,
                    timestamp_ms,
                    width,
                    height,
                    channels,
                    cv_type,
                    roi_x,
                    roi_y,
                    src_width,
                    src_height,
                    data,
                });
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shm_seqlock_roundtrip_and_roi_crop() {
        let shm_name = format!("Local\\dmc-maa-test-{}", std::process::id());
        let reader = ShmFrameReader::create_or_open(&shm_name).expect("create reader");
        let mut writer = ShmFrameWriter::create_or_open(&shm_name).expect("open writer");

        // 4x3 BGR synthetic frame
        let mut bgr = Vec::with_capacity(4 * 3 * 3);
        for y in 0..3u8 {
            for x in 0..4u8 {
                bgr.extend_from_slice(&[x * 10, y * 20, x + y]);
            }
        }

        // Full frame write
        let fref = writer.write_frame(&bgr, 4, 3, 3, 16, None).expect("write full");
        assert!(!fref.reused);
        let frame = reader.read_frame(&fref).expect("read full");
        assert_eq!(frame.width, 4);
        assert_eq!(frame.height, 3);
        assert_eq!(frame.data, bgr);

        // Identical frame should be deduplicated (reused = true)
        let fref2 = writer.write_frame(&bgr, 4, 3, 3, 16, None).expect("write reused");
        assert!(fref2.reused);
        assert_eq!(fref2.seq, fref.seq);

        // ROI crop (x=1, y=1, w=2, h=2)
        let roi = FrameRoi {
            x: 1,
            y: 1,
            width: 2,
            height: 2,
        };
        let fref_roi = writer
            .write_frame(&bgr, 4, 3, 3, 16, Some(roi))
            .expect("write roi");
        assert!(!fref_roi.reused);
        let crop = reader.read_frame(&fref_roi).expect("read roi");
        assert_eq!(crop.width, 2);
        assert_eq!(crop.height, 2);
        assert_eq!(crop.roi_x, 1);
        assert_eq!(crop.roi_y, 1);
        // Row y=1, x=1..3 -> (10,20,2), (20,20,3); Row y=2, x=1..3 -> (10,40,3), (20,40,4)
        assert_eq!(
            crop.data,
            vec![10, 20, 2, 20, 20, 3, 10, 40, 3, 20, 40, 4]
        );
    }
}
