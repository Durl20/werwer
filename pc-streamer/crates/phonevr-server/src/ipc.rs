//! Windows Named Shared Memory IPC matching `pc-driver/src/ipc_ring.hpp`.

use std::ffi::c_void;
use std::ptr::{addr_of, addr_of_mut, null_mut};
use std::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering};

pub const IPC_MAGIC: u32 = 0x5056_5231; // 'PVR1'
pub const IPC_VERSION: u32 = 1;

#[repr(C, align(64))]
pub struct SharedIpcState {
    pub magic: u32,
    pub version: u32,

    // Phone IMU -> Driver
    pub pose_seq: AtomicU64,
    pub pose_timestamp_ns: AtomicU64,
    pub quat: [f32; 4],
    pub angular_vel: [f32; 3],
    pub linear_accel: [f32; 3],

    // Client config -> Driver
    pub render_width: u32,
    pub render_height: u32,
    pub refresh_hz: f32,
    pub ipd_meters: f32,
    pub client_connected: AtomicU32,

    // Driver -> Streamer
    pub frame_id: AtomicU64,
    pub frame_pose_seq: AtomicU64,
    pub frame_timestamp_ns: AtomicU64,
    pub shared_texture_handle: u64,
    pub texture_width: u32,
    pub texture_height: u32,
    pub texture_format: u32,
}

const _: () = {
    assert!(std::mem::size_of::<SharedIpcState>() == 192);
    assert!(std::mem::offset_of!(SharedIpcState, frame_id) == 88);
    assert!(std::mem::offset_of!(SharedIpcState, shared_texture_handle) == 112);
};

#[cfg(windows)]
mod win32 {
    use super::*;

    pub const PAGE_READWRITE: u32 = 0x04;
    pub const FILE_MAP_ALL_ACCESS: u32 = 0x000F_001F;
    pub const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;

    #[link(name = "kernel32")]
    extern "system" {
        pub fn CreateFileMappingW(
            hFile: *mut c_void,
            lpFileMappingAttributes: *mut c_void,
            flProtect: u32,
            dwMaximumSizeHigh: u32,
            dwMaximumSizeLow: u32,
            lpName: *const u16,
        ) -> *mut c_void;

        pub fn MapViewOfFile(
            hFileMappingObject: *mut c_void,
            dwDesiredAccess: u32,
            dwFileOffsetHigh: u32,
            dwFileOffsetLow: u32,
            dwNumberOfBytesToMap: usize,
        ) -> *mut c_void;

        pub fn UnmapViewOfFile(lpBaseAddress: *const c_void) -> i32;
        pub fn CloseHandle(hObject: *mut c_void) -> i32;
        pub fn GetLastError() -> u32;
    }

    pub fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
}

pub struct IpcBridge {
    #[cfg(windows)]
    map_handle: *mut c_void,
    state: *mut SharedIpcState,
    #[cfg(not(windows))]
    _owned: Box<SharedIpcState>,
}

unsafe impl Send for IpcBridge {}
unsafe impl Sync for IpcBridge {}

impl IpcBridge {
    #[cfg(windows)]
    pub fn open_or_create() -> Result<Self, String> {
        use win32::*;
        let mem_name = to_wide("Local\\PhoneVR_SharedIPC_v1");
        let size = std::mem::size_of::<SharedIpcState>() as u32;
        let map_handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                null_mut(),
                PAGE_READWRITE,
                0,
                size,
                mem_name.as_ptr(),
            )
        };
        if map_handle.is_null() {
            return Err("CreateFileMappingW failed".into());
        }

        let already_exists = unsafe { GetLastError() } == 183;
        let ptr = unsafe {
            MapViewOfFile(
                map_handle,
                FILE_MAP_ALL_ACCESS,
                0,
                0,
                std::mem::size_of::<SharedIpcState>(),
            )
        };
        if ptr.is_null() {
            unsafe { CloseHandle(map_handle) };
            return Err("MapViewOfFile failed".into());
        }

        let state = ptr as *mut SharedIpcState;
        unsafe {
            let magic = std::ptr::read_volatile(addr_of!((*state).magic));
            let ver = std::ptr::read_volatile(addr_of!((*state).version));
            if !already_exists || magic != IPC_MAGIC || ver != IPC_VERSION {
                std::ptr::write_volatile(addr_of_mut!((*state).quat), [0.0, 0.0, 0.0, 1.0]);
                std::ptr::write_volatile(addr_of_mut!((*state).render_width), 2880);
                std::ptr::write_volatile(addr_of_mut!((*state).render_height), 1440);
                std::ptr::write_volatile(addr_of_mut!((*state).refresh_hz), 60.0);
                std::ptr::write_volatile(addr_of_mut!((*state).ipd_meters), 0.063);
                (*state).client_connected.store(0, Ordering::Release);
                std::ptr::write_volatile(addr_of_mut!((*state).version), IPC_VERSION);
                fence(Ordering::Release);
                std::ptr::write_volatile(addr_of_mut!((*state).magic), IPC_MAGIC);
            } else {
                (*state).client_connected.store(0, Ordering::Release);
            }
        }

        Ok(Self { map_handle, state })
    }

    #[cfg(not(windows))]
    pub fn open_or_create() -> Result<Self, String> {
        let mut boxed = Box::new(unsafe { std::mem::zeroed::<SharedIpcState>() });
        boxed.magic = IPC_MAGIC;
        boxed.version = IPC_VERSION;
        boxed.quat = [0.0, 0.0, 0.0, 1.0];
        boxed.render_width = 2880;
        boxed.render_height = 1440;
        boxed.refresh_hz = 60.0;
        boxed.ipd_meters = 0.063;
        let ptr = &mut *boxed as *mut SharedIpcState;
        Ok(Self {
            state: ptr,
            _owned: boxed,
        })
    }

    pub fn update_pose(
        &self,
        seq: u64,
        timestamp_ns: u64,
        quat: [f32; 4],
        angular_vel: [f32; 3],
        linear_accel: [f32; 3],
    ) {
        unsafe {
            // Write odd sentinel first so GetPose() detects in-flight writes
            let cur = (*self.state).pose_seq.load(Ordering::Relaxed);
            (*self.state).pose_seq.store(cur | 1, Ordering::Release);
            fence(Ordering::SeqCst);
            std::ptr::write_volatile(addr_of_mut!((*self.state).quat), quat);
            std::ptr::write_volatile(addr_of_mut!((*self.state).angular_vel), angular_vel);
            std::ptr::write_volatile(addr_of_mut!((*self.state).linear_accel), linear_accel);
            (*self.state)
                .pose_timestamp_ns
                .store(timestamp_ns, Ordering::Release);
            // Publish even sequence number
            (*self.state).pose_seq.store(seq << 1, Ordering::Release);
        }
    }

    pub fn update_client_config(
        &self,
        width: u32,
        height: u32,
        refresh_hz: f32,
        ipd_meters: f32,
        connected: bool,
    ) {
        unsafe {
            std::ptr::write_volatile(addr_of_mut!((*self.state).render_width), width);
            std::ptr::write_volatile(addr_of_mut!((*self.state).render_height), height);
            std::ptr::write_volatile(addr_of_mut!((*self.state).refresh_hz), refresh_hz);
            std::ptr::write_volatile(addr_of_mut!((*self.state).ipd_meters), ipd_meters);
            (*self.state)
                .client_connected
                .store(u32::from(connected), Ordering::Release);
        }
    }

    pub fn snapshot_frame_info(&self) -> (u64, u64, u64, u64, u32, u32) {
        unsafe {
            let fid = (*self.state).frame_id.load(Ordering::Acquire);
            let fpseq = (*self.state).frame_pose_seq.load(Ordering::Acquire);
            let fts = (*self.state).frame_timestamp_ns.load(Ordering::Acquire);
            let tex = std::ptr::read_volatile(addr_of!((*self.state).shared_texture_handle));
            let w = std::ptr::read_volatile(addr_of!((*self.state).texture_width));
            let h = std::ptr::read_volatile(addr_of!((*self.state).texture_height));
            // frame_pose_seq stores (seq << 1) from update_pose; decode back to client pose_seq
            (fid, fpseq >> 1, fts, tex, w, h)
        }
    }
}

impl Drop for IpcBridge {
    fn drop(&mut self) {
        unsafe {
            if !self.state.is_null() {
                (*self.state).client_connected.store(0, Ordering::Release);
            }
        }
        #[cfg(windows)]
        unsafe {
            if !self.state.is_null() {
                win32::UnmapViewOfFile(self.state as *const c_void);
            }
            if !self.map_handle.is_null() {
                win32::CloseHandle(self.map_handle);
            }
        }
    }
}
