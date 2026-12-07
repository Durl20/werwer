#include "hmd_driver.hpp"

#include <cmath>
#include <cstring>
#include <mmsystem.h>

#ifndef CREATE_WAITABLE_TIMER_HIGH_RESOLUTION
#define CREATE_WAITABLE_TIMER_HIGH_RESOLUTION 0x00000002
#endif

namespace phonevr {

namespace {

uint64_t NowNs() {
    return static_cast<uint64_t>(
        std::chrono::duration_cast<std::chrono::nanoseconds>(
            std::chrono::steady_clock::now().time_since_epoch()
        ).count()
    );
}

DXGI_FORMAT NormalizeForVideoProcessor(DXGI_FORMAT fmt) {
    switch (fmt) {
        case DXGI_FORMAT_R8G8B8A8_UNORM_SRGB:
        case DXGI_FORMAT_R8G8B8A8_TYPELESS:
            return DXGI_FORMAT_R8G8B8A8_UNORM;
        case DXGI_FORMAT_B8G8R8A8_UNORM_SRGB:
        case DXGI_FORMAT_B8G8R8A8_TYPELESS:
            return DXGI_FORMAT_B8G8R8A8_UNORM;
        default:
            return fmt;
    }
}

} // namespace

PhoneVrHmdDriver::PhoneVrHmdDriver() {
    timeBeginPeriod(1);
    last_vsync_ns_.store(NowNs(), std::memory_order_relaxed);
    vsync_timer_ = CreateWaitableTimerExW(nullptr, nullptr, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS);
    if (!vsync_timer_) {
        vsync_timer_ = CreateWaitableTimerW(nullptr, FALSE, nullptr);
    }
}

PhoneVrHmdDriver::~PhoneVrHmdDriver() {
    Deactivate();
    if (vsync_timer_) {
        CloseHandle(vsync_timer_);
        vsync_timer_ = nullptr;
    }
    timeEndPeriod(1);
}

bool PhoneVrHmdDriver::InitIpc() {
    if (ipc_ && frame_ready_event_) {
        return true;
    }
    if (!ipc_map_handle_) {
        ipc_map_handle_ = CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            nullptr,
            PAGE_READWRITE,
            0,
            sizeof(SharedIpcState),
            kSharedMemName
        );
        if (!ipc_map_handle_) {
            return false;
        }
    }

    const bool already_exists = (GetLastError() == ERROR_ALREADY_EXISTS);
    if (!ipc_) {
        ipc_ = static_cast<SharedIpcState*>(
            MapViewOfFile(ipc_map_handle_, FILE_MAP_ALL_ACCESS, 0, 0, sizeof(SharedIpcState))
        );
        if (!ipc_) {
            CloseHandle(ipc_map_handle_);
            ipc_map_handle_ = nullptr;
            return false;
        }
    }

    if (!already_exists || ipc_->magic != kIpcMagic || ipc_->version != kIpcVersion) {
        ipc_->quat[0] = 0.0f;
        ipc_->quat[1] = 0.0f;
        ipc_->quat[2] = 0.0f;
        ipc_->quat[3] = 1.0f;
        ipc_->render_width = render_width_;
        ipc_->render_height = render_height_;
        ipc_->refresh_hz = refresh_hz_;
        ipc_->ipd_meters = ipd_meters_;
        ipc_->shared_texture_handle = 0;
        ipc_->version = kIpcVersion;
        std::atomic_thread_fence(std::memory_order_release);
        ipc_->magic = kIpcMagic;
    }

    if (!frame_ready_event_) {
        frame_ready_event_ = CreateEventW(nullptr, FALSE, FALSE, kFrameReadyEventName);
        if (!frame_ready_event_) {
            UnmapViewOfFile(ipc_);
            ipc_ = nullptr;
            CloseHandle(ipc_map_handle_);
            ipc_map_handle_ = nullptr;
            return false;
        }
    }
    return true;
}

void PhoneVrHmdDriver::CloseIpc() {
    for (int i = 0; i < 2; ++i) {
        if (shared_tex_[i]) {
            shared_tex_[i]->Release();
            shared_tex_[i] = nullptr;
        }
        shared_tex_handle_[i] = nullptr;
    }
    shared_tex_w_ = 0;
    shared_tex_h_ = 0;
    shared_tex_fmt_ = DXGI_FORMAT_UNKNOWN;

    if (d3d_context_) {
        d3d_context_->Release();
        d3d_context_ = nullptr;
    }
    if (d3d_device_) {
        d3d_device_->Release();
        d3d_device_ = nullptr;
    }
    if (frame_ready_event_) {
        CloseHandle(frame_ready_event_);
        frame_ready_event_ = nullptr;
    }
    if (ipc_) {
        ipc_->shared_texture_handle = 0;
        UnmapViewOfFile(ipc_);
        ipc_ = nullptr;
    }
    if (ipc_map_handle_) {
        CloseHandle(ipc_map_handle_);
        ipc_map_handle_ = nullptr;
    }
}

vr::EVRInitError PhoneVrHmdDriver::Activate(uint32_t unObjectId) {
    object_id_ = unObjectId;
    prop_container_ = vr::VRProperties()->TrackedDeviceToPropertyContainer(object_id_);

    if (vr::IVRSettings* settings = vr::VRSettings()) {
        vr::EVRSettingsError err = vr::VRSettingsError_None;
        int32_t w = settings->GetInt32("driver_phonevr", "renderWidth", &err);
        if (err == vr::VRSettingsError_None && w > 0) render_width_ = static_cast<uint32_t>(w) & ~1u;

        err = vr::VRSettingsError_None;
        int32_t h = settings->GetInt32("driver_phonevr", "renderHeight", &err);
        if (err == vr::VRSettingsError_None && h > 0) render_height_ = static_cast<uint32_t>(h) & ~1u;

        err = vr::VRSettingsError_None;
        float hz = settings->GetFloat("driver_phonevr", "refreshRate", &err);
        if (err == vr::VRSettingsError_None && hz >= 30.0f) refresh_hz_ = hz;

        err = vr::VRSettingsError_None;
        float ipd = settings->GetFloat("driver_phonevr", "ipdMeters", &err);
        if (err == vr::VRSettingsError_None && ipd > 0.04f) ipd_meters_ = ipd;

        err = vr::VRSettingsError_None;
        float vtp = settings->GetFloat("driver_phonevr", "secondsFromVsyncToPhotons", &err);
        if (err == vr::VRSettingsError_None && vtp > 0.0f) vsync_to_photons_ = vtp;
    }

    InitIpc();

    if (ipc_ && ipc_->client_connected.load(std::memory_order_acquire) != 0) {
        if (ipc_->render_width > 0 && ipc_->render_height > 0) {
            render_width_ = ipc_->render_width & ~1u;
            render_height_ = ipc_->render_height & ~1u;
        }
        if (ipc_->refresh_hz >= 30.0f) {
            refresh_hz_ = ipc_->refresh_hz;
        }
        if (ipc_->ipd_meters > 0.04f) {
            ipd_meters_ = ipc_->ipd_meters;
        }
    }

    auto* props = vr::VRProperties();
    props->SetStringProperty(prop_container_, vr::Prop_ModelNumber_String, "PhoneVR HMD");
    props->SetStringProperty(prop_container_, vr::Prop_ManufacturerName_String, "PhoneVR");
    props->SetStringProperty(prop_container_, vr::Prop_SerialNumber_String, "PVR-0001");
    props->SetStringProperty(prop_container_, vr::Prop_RenderModelName_String, "generic_hmd");

    props->SetFloatProperty(prop_container_, vr::Prop_UserIpdMeters_Float, ipd_meters_);
    props->SetFloatProperty(prop_container_, vr::Prop_UserHeadToEyeDepthMeters_Float, 0.0f);
    props->SetFloatProperty(prop_container_, vr::Prop_DisplayFrequency_Float, refresh_hz_);
    props->SetFloatProperty(prop_container_, vr::Prop_SecondsFromVsyncToPhotons_Float, vsync_to_photons_);

    props->SetBoolProperty(prop_container_, vr::Prop_ContainsProximitySensor_Bool, false);
    props->SetBoolProperty(prop_container_, vr::Prop_IsOnDesktop_Bool, false);
    props->SetBoolProperty(prop_container_, vr::Prop_HasDisplayComponent_Bool, true);
    props->SetBoolProperty(prop_container_, vr::Prop_HasVirtualDisplayComponent_Bool, true);
    props->SetUint64Property(prop_container_, vr::Prop_CurrentUniverseId_Uint64, 2);

    if (pose_thread_.joinable()) {
        running_.store(false, std::memory_order_release);
        pose_thread_.join();
    }
    running_.store(true, std::memory_order_release);
    pose_thread_ = std::thread(&PhoneVrHmdDriver::RunPoseThread, this);

    return vr::VRInitError_None;
}

void PhoneVrHmdDriver::Deactivate() {
    running_.store(false, std::memory_order_release);
    if (pose_thread_.joinable()) {
        pose_thread_.join();
    }
    CloseIpc();
    object_id_ = vr::k_unTrackedDeviceIndexInvalid;
}

void PhoneVrHmdDriver::EnterStandby() {}

void* PhoneVrHmdDriver::GetComponent(const char* pchComponentNameAndVersion) {
    if (!pchComponentNameAndVersion) {
        return nullptr;
    }
    if (std::strcmp(pchComponentNameAndVersion, vr::IVRDisplayComponent_Version) == 0) {
        return static_cast<vr::IVRDisplayComponent*>(this);
    }
    if (std::strcmp(pchComponentNameAndVersion, vr::IVRVirtualDisplay_Version) == 0) {
        return static_cast<vr::IVRVirtualDisplay*>(this);
    }
    return nullptr;
}

void PhoneVrHmdDriver::DebugRequest(const char*, char* pchResponseBuffer, uint32_t unResponseBufferSize) {
    if (pchResponseBuffer && unResponseBufferSize >= 1) {
        pchResponseBuffer[0] = '\0';
    }
}

vr::DriverPose_t PhoneVrHmdDriver::GetPose() {
    vr::DriverPose_t pose{};
    pose.poseIsValid = true;
    pose.result = vr::TrackingResult_Running_OK;
    pose.deviceIsConnected = true;

    pose.qWorldFromDriverRotation = { 1.0, 0.0, 0.0, 0.0 };
    pose.qDriverFromHeadRotation = { 1.0, 0.0, 0.0, 0.0 };

    pose.vecPosition[0] = 0.0;
    pose.vecPosition[1] = 1.65;
    pose.vecPosition[2] = 0.0;

    float qx = 0.0f, qy = 0.0f, qz = 0.0f, qw = 1.0f;
    float wx = 0.0f, wy = 0.0f, wz = 0.0f;
    float px = 0.0f, py = 0.0f, pz = 0.0f;

    bool pose_ok = false;
    if (ipc_) {
        for (int attempt = 0; attempt < 8; ++attempt) {
            uint64_t seq_before = ipc_->pose_seq.load(std::memory_order_acquire);
            if ((seq_before & 1u) != 0) {
                continue;
            }
            std::atomic_thread_fence(std::memory_order_acquire);
            qx = ipc_->quat[0];
            qy = ipc_->quat[1];
            qz = ipc_->quat[2];
            qw = ipc_->quat[3];
            wx = ipc_->angular_vel[0];
            wy = ipc_->angular_vel[1];
            wz = ipc_->angular_vel[2];
            px = ipc_->linear_accel[0];
            py = ipc_->linear_accel[1];
            pz = ipc_->linear_accel[2];
            std::atomic_thread_fence(std::memory_order_acquire);
            uint64_t seq_after = ipc_->pose_seq.load(std::memory_order_acquire);
            if (seq_before == seq_after) {
                pose_ok = true;
                break;
            }
        }
    }

    if (pose_ok && std::isfinite(px) && std::isfinite(py) && std::isfinite(pz)) {
        pose.vecPosition[0] = px;
        pose.vecPosition[1] = 1.65 + py;
        pose.vecPosition[2] = pz;
    }

    const float norm = pose_ok ? std::sqrt(qx * qx + qy * qy + qz * qz + qw * qw) : 0.0f;
    if (!pose_ok || !std::isfinite(norm) || norm < 1e-5f) {
        pose.qRotation = { 1.0, 0.0, 0.0, 0.0 };
    } else {
        const float inv = 1.0f / norm;
        pose.qRotation = { qw * inv, qx * inv, qy * inv, qz * inv };
    }

    if (pose_ok && std::isfinite(wx) && std::isfinite(wy) && std::isfinite(wz)) {
        const float w_norm = std::sqrt(wx * wx + wy * wy + wz * wz);
        if (w_norm > 0.04f) {
            pose.vecAngularVelocity[0] = wx * 0.5;
            pose.vecAngularVelocity[1] = wy * 0.5;
            pose.vecAngularVelocity[2] = wz * 0.5;
        }
    }
    pose.poseTimeOffset = -0.004;
    return pose;
}

void PhoneVrHmdDriver::RunPoseThread() {
    uint64_t last_seq = 0;
    while (running_.load(std::memory_order_acquire)) {
        if (ipc_ && object_id_ != vr::k_unTrackedDeviceIndexInvalid) {
            uint64_t seq = ipc_->pose_seq.load(std::memory_order_acquire);
            if ((seq & 1u) == 0 && seq != last_seq) {
                last_seq = seq;
                vr::VRServerDriverHost()->TrackedDevicePoseUpdated(
                    object_id_,
                    GetPose(),
                    sizeof(vr::DriverPose_t)
                );
            }
        }
        std::this_thread::sleep_for(std::chrono::milliseconds(1));
    }
}

void PhoneVrHmdDriver::GetWindowBounds(int32_t* pnX, int32_t* pnY, uint32_t* pnWidth, uint32_t* pnHeight) {
    if (pnX) *pnX = 0;
    if (pnY) *pnY = 0;
    if (pnWidth) *pnWidth = render_width_;
    if (pnHeight) *pnHeight = render_height_;
}

bool PhoneVrHmdDriver::IsDisplayOnDesktop() { return false; }
bool PhoneVrHmdDriver::IsDisplayRealDisplay() { return false; }

void PhoneVrHmdDriver::GetRecommendedRenderTargetSize(uint32_t* pnWidth, uint32_t* pnHeight) {
    if (pnWidth) *pnWidth = render_width_ / 2;
    if (pnHeight) *pnHeight = render_height_;
}

void PhoneVrHmdDriver::GetEyeOutputViewport(vr::EVREye eEye, uint32_t* pnX, uint32_t* pnY, uint32_t* pnWidth, uint32_t* pnHeight) {
    if (pnY) *pnY = 0;
    if (pnWidth) *pnWidth = render_width_ / 2;
    if (pnHeight) *pnHeight = render_height_;
    if (pnX) *pnX = (eEye == vr::Eye_Left) ? 0 : (render_width_ / 2);
}

void PhoneVrHmdDriver::GetProjectionRaw(vr::EVREye, float* pfLeft, float* pfRight, float* pfTop, float* pfBottom) {
    if (pfLeft) *pfLeft = -1.0f;
    if (pfRight) *pfRight = 1.0f;
    if (pfTop) *pfTop = -1.0f;
    if (pfBottom) *pfBottom = 1.0f;
}

vr::DistortionCoordinates_t PhoneVrHmdDriver::ComputeDistortion(vr::EVREye, float fU, float fV) {
    vr::DistortionCoordinates_t coords{};
    coords.rfRed[0] = fU;
    coords.rfRed[1] = fV;
    coords.rfGreen[0] = fU;
    coords.rfGreen[1] = fV;
    coords.rfBlue[0] = fU;
    coords.rfBlue[1] = fV;
    return coords;
}

bool PhoneVrHmdDriver::ComputeInverseDistortion(vr::HmdVector2_t* pResult, vr::EVREye, uint32_t, float fU, float fV) {
    if (pResult) {
        pResult->v[0] = fU;
        pResult->v[1] = fV;
    }
    return true;
}

bool PhoneVrHmdDriver::EnsureSharedTexture(ID3D11Device* device, const D3D11_TEXTURE2D_DESC& srcDesc) {
    const DXGI_FORMAT target_fmt = NormalizeForVideoProcessor(srcDesc.Format);
    if (shared_tex_[0] && shared_tex_[1] &&
        shared_tex_w_ == srcDesc.Width &&
        shared_tex_h_ == srcDesc.Height &&
        shared_tex_fmt_ == target_fmt) {
        return true;
    }

    for (int i = 0; i < 2; ++i) {
        if (shared_tex_[i]) {
            shared_tex_[i]->Release();
            shared_tex_[i] = nullptr;
        }
        shared_tex_handle_[i] = nullptr;
    }
    shared_tex_w_ = 0;
    shared_tex_h_ = 0;
    shared_tex_fmt_ = DXGI_FORMAT_UNKNOWN;

    D3D11_TEXTURE2D_DESC desc = srcDesc;
    desc.Format = target_fmt;
    desc.MipLevels = 1;
    desc.ArraySize = 1;
    desc.SampleDesc.Count = 1;
    desc.SampleDesc.Quality = 0;
    desc.Usage = D3D11_USAGE_DEFAULT;
    // CreateVideoProcessorInputView requires RENDER_TARGET/DECODER/UNORDERED_ACCESS/0 (not SHADER_RESOURCE alone)
    desc.BindFlags = D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET;
    desc.CPUAccessFlags = 0;
    desc.MiscFlags = D3D11_RESOURCE_MISC_SHARED;

    for (int i = 0; i < 2; ++i) {
        if (FAILED(device->CreateTexture2D(&desc, nullptr, &shared_tex_[i]))) {
            for (int j = 0; j < i; ++j) {
                shared_tex_[j]->Release();
                shared_tex_[j] = nullptr;
                shared_tex_handle_[j] = nullptr;
            }
            return false;
        }
        IDXGIResource* dxgi_res = nullptr;
        if (FAILED(shared_tex_[i]->QueryInterface(__uuidof(IDXGIResource), reinterpret_cast<void**>(&dxgi_res)))) {
            for (int j = 0; j <= i; ++j) {
                shared_tex_[j]->Release();
                shared_tex_[j] = nullptr;
                shared_tex_handle_[j] = nullptr;
            }
            return false;
        }
        HANDLE handle = nullptr;
        HRESULT hr = dxgi_res->GetSharedHandle(&handle);
        dxgi_res->Release();
        if (FAILED(hr) || !handle) {
            for (int j = 0; j <= i; ++j) {
                shared_tex_[j]->Release();
                shared_tex_[j] = nullptr;
                shared_tex_handle_[j] = nullptr;
            }
            return false;
        }
        shared_tex_handle_[i] = handle;
    }

    shared_tex_w_ = desc.Width;
    shared_tex_h_ = desc.Height;
    shared_tex_fmt_ = target_fmt;
    return true;
}

void PhoneVrHmdDriver::Present(const vr::PresentInfo_t* pPresentInfo, uint32_t unPresentInfoSize) {
    if (!pPresentInfo || unPresentInfoSize < sizeof(vr::PresentInfo_t) || !pPresentInfo->backbufferTextureHandle) {
        return;
    }
    if (!InitIpc()) {
        return;
    }

    // Sync refresh rate from IPC (since Activate() does not run in vrcompositor.exe)
    if (ipc_->refresh_hz >= 30.0f && ipc_->refresh_hz <= 240.0f) {
        refresh_hz_ = ipc_->refresh_hz;
    }

    if (!d3d_device_) {
        D3D_FEATURE_LEVEL fl{};
        if (FAILED(D3D11CreateDevice(
                nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr, 0,
                nullptr, 0, D3D11_SDK_VERSION, &d3d_device_, &fl, &d3d_context_))) {
            return;
        }
    }
    if (!d3d_device_ || !d3d_context_) {
        return;
    }

    ID3D11Texture2D* src_tex = nullptr;
    HANDLE src_handle = reinterpret_cast<HANDLE>(pPresentInfo->backbufferTextureHandle);
    if (FAILED(d3d_device_->OpenSharedResource(src_handle, __uuidof(ID3D11Texture2D), reinterpret_cast<void**>(&src_tex))) || !src_tex) {
        return;
    }

    IDXGIKeyedMutex* keyed_mutex = nullptr;
    if (SUCCEEDED(src_tex->QueryInterface(__uuidof(IDXGIKeyedMutex), reinterpret_cast<void**>(&keyed_mutex))) && keyed_mutex) {
        if (keyed_mutex->AcquireSync(0, 10) != S_OK) {
            keyed_mutex->Release();
            src_tex->Release();
            return;
        }
    }

    D3D11_TEXTURE2D_DESC src_desc{};
    src_tex->GetDesc(&src_desc);
    if (EnsureSharedTexture(d3d_device_, src_desc)) {
        const uint32_t idx = shared_tex_idx_ & 1u;
        shared_tex_idx_ ^= 1u;
        d3d_context_->CopyResource(shared_tex_[idx], src_tex);
        d3d_context_->Flush();

        ipc_->shared_texture_handle = reinterpret_cast<uint64_t>(shared_tex_handle_[idx]);
        ipc_->texture_width = shared_tex_w_;
        ipc_->texture_height = shared_tex_h_;
        ipc_->texture_format = static_cast<uint32_t>(shared_tex_fmt_);
        ipc_->frame_pose_seq.store(ipc_->pose_seq.load(std::memory_order_acquire), std::memory_order_release);
        ipc_->frame_timestamp_ns.store(NowNs(), std::memory_order_release);
        ipc_->frame_id.fetch_add(1, std::memory_order_acq_rel);

        if (frame_ready_event_) {
            SetEvent(frame_ready_event_);
        }
    }

    if (keyed_mutex) {
        keyed_mutex->ReleaseSync(0);
        keyed_mutex->Release();
    }
    src_tex->Release();
}

void PhoneVrHmdDriver::WaitForPresent() {
    const float hz = (refresh_hz_ >= 30.0f && refresh_hz_ <= 240.0f) ? refresh_hz_ : 60.0f;
    const auto frame_period = std::chrono::nanoseconds(
        static_cast<int64_t>(1'000'000'000.0 / static_cast<double>(hz))
    );

    const auto now = std::chrono::steady_clock::now();
    if (!has_present_deadline_) {
        next_present_deadline_ = now + frame_period;
        has_present_deadline_ = true;
    } else {
        next_present_deadline_ += frame_period;
        if (next_present_deadline_ < now - frame_period) {
            next_present_deadline_ = now + frame_period;
        }
    }

    if (next_present_deadline_ > now) {
        const auto wait_ns = std::chrono::duration_cast<std::chrono::nanoseconds>(next_present_deadline_ - now).count();
        if (vsync_timer_ && wait_ns > 100'000) {
            LARGE_INTEGER due{};
            due.QuadPart = -(wait_ns / 100); // 100-ns intervals, negative = relative
            if (SetWaitableTimer(vsync_timer_, &due, 0, nullptr, nullptr, FALSE)) {
                WaitForSingleObject(vsync_timer_, 50);
            }
        }
        while (std::chrono::steady_clock::now() < next_present_deadline_) {
            std::this_thread::yield();
        }
    }

    last_vsync_ns_.store(NowNs(), std::memory_order_release);
    frame_counter_.fetch_add(1, std::memory_order_relaxed);
}

bool PhoneVrHmdDriver::GetTimeSinceLastVsync(float* pfSecondsSinceLastVsync, uint64_t* pulFrameCounter) {
    const uint64_t now = NowNs();
    const uint64_t last = last_vsync_ns_.load(std::memory_order_acquire);
    if (pfSecondsSinceLastVsync) {
        *pfSecondsSinceLastVsync = (now >= last) ? static_cast<float>(now - last) / 1e9f : 0.0f;
    }
    if (pulFrameCounter) {
        *pulFrameCounter = frame_counter_.load(std::memory_order_relaxed);
    }
    return true;
}

vr::EVRInitError PhoneVrServerProvider::Init(vr::IVRDriverContext* pDriverContext) {
    if (!pDriverContext) {
        return vr::VRInitError_Init_InvalidInterface;
    }
    VR_INIT_SERVER_DRIVER_CONTEXT(pDriverContext);
    if (!vr::VRServerDriverHost()) {
        return vr::VRInitError_Init_InvalidInterface;
    }

    if (hmd_) {
        delete hmd_;
        hmd_ = nullptr;
    }
    hmd_ = new PhoneVrHmdDriver();
    if (!vr::VRServerDriverHost()->TrackedDeviceAdded(
            "PhoneVR_HMD_001",
            vr::TrackedDeviceClass_HMD,
            hmd_)) {
        delete hmd_;
        hmd_ = nullptr;
        return vr::VRInitError_Driver_Failed;
    }
    return vr::VRInitError_None;
}

void PhoneVrServerProvider::Cleanup() {
    delete hmd_;
    hmd_ = nullptr;
    VR_CLEANUP_SERVER_DRIVER_CONTEXT();
}

void PhoneVrServerProvider::RunFrame() {}

} // namespace phonevr
