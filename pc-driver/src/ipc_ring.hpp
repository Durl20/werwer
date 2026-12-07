#pragma once

#include <atomic>
#include <cstddef>
#include <cstdint>

namespace phonevr {

inline constexpr wchar_t kSharedMemName[] = L"Local\\PhoneVR_SharedIPC_v1";
inline constexpr wchar_t kFrameReadyEventName[] = L"Local\\PhoneVR_FrameReady_v1";

/// Shared memory layout between driver_phonevr.dll (vrserver.exe & vrcompositor.exe),
/// phonevr-capture.exe, and phonevr-server.exe.
struct alignas(64) SharedIpcState {
    uint32_t magic;            // 0x50565231 ('PVR1')
    uint32_t version;          // 1

    // --- Written by phonevr-server.exe (from phone IMU) ---
    std::atomic<uint64_t> pose_seq;
    std::atomic<uint64_t> pose_timestamp_ns;
    float quat[4];             // [x, y, z, w]
    float angular_vel[3];      // [wx, wy, wz] rad/s
    float linear_accel[3];     // [ax, ay, az] m/s^2

    // --- Client display config (written by phonevr-server.exe) ---
    uint32_t render_width;     // Total SBS width (e.g. 2880)
    uint32_t render_height;    // Height (e.g. 1440)
    float refresh_hz;          // e.g. 60.0 or 120.0
    float ipd_meters;          // e.g. 0.063
    std::atomic<uint32_t> client_connected;

    // --- Written by driver_phonevr.dll (vrcompositor.exe) on each Present() ---
    std::atomic<uint64_t> frame_id;
    std::atomic<uint64_t> frame_pose_seq;     // Pose seq used for this frame
    std::atomic<uint64_t> frame_timestamp_ns;
    uint64_t shared_texture_handle;           // DXGI shared HANDLE cast to uint64_t
    uint32_t texture_width;
    uint32_t texture_height;
    uint32_t texture_format;                  // DXGI_FORMAT
};

static_assert(sizeof(SharedIpcState) == 192, "SharedIpcState must be 192 bytes");
static_assert(offsetof(SharedIpcState, frame_id) == 88, "frame_id offset mismatch");
static_assert(offsetof(SharedIpcState, shared_texture_handle) == 112, "shared_texture_handle offset mismatch");

inline constexpr uint32_t kIpcMagic = 0x50565231;
inline constexpr uint32_t kIpcVersion = 1;

} // namespace phonevr
