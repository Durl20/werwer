#pragma once

#include <openvr_driver.h>
#include <d3d11.h>
#include <dxgi1_2.h>
#include <windows.h>

#include <atomic>
#include <chrono>
#include <cstdint>
#include <thread>

#include "ipc_ring.hpp"

namespace phonevr {

class PhoneVrHmdDriver final
    : public vr::ITrackedDeviceServerDriver
    , public vr::IVRDisplayComponent
    , public vr::IVRVirtualDisplay {
public:
    PhoneVrHmdDriver();
    ~PhoneVrHmdDriver();

    // --- ITrackedDeviceServerDriver ---
    vr::EVRInitError Activate(uint32_t unObjectId) override;
    void Deactivate() override;
    void EnterStandby() override;
    void* GetComponent(const char* pchComponentNameAndVersion) override;
    void DebugRequest(const char* pchRequest, char* pchResponseBuffer, uint32_t unResponseBufferSize) override;
    vr::DriverPose_t GetPose() override;

    // --- IVRDisplayComponent ---
    void GetWindowBounds(int32_t* pnX, int32_t* pnY, uint32_t* pnWidth, uint32_t* pnHeight) override;
    bool IsDisplayOnDesktop() override;
    bool IsDisplayRealDisplay() override;
    void GetRecommendedRenderTargetSize(uint32_t* pnWidth, uint32_t* pnHeight) override;
    void GetEyeOutputViewport(vr::EVREye eEye, uint32_t* pnX, uint32_t* pnY, uint32_t* pnWidth, uint32_t* pnHeight) override;
    void GetProjectionRaw(vr::EVREye eEye, float* pfLeft, float* pfRight, float* pfTop, float* pfBottom) override;
    vr::DistortionCoordinates_t ComputeDistortion(vr::EVREye eEye, float fU, float fV) override;
    bool ComputeInverseDistortion(vr::HmdVector2_t* pResult, vr::EVREye eEye, uint32_t unChannel, float fU, float fV) override;

    // --- IVRVirtualDisplay ---
    void Present(const vr::PresentInfo_t* pPresentInfo, uint32_t unPresentInfoSize) override;
    void WaitForPresent() override;
    bool GetTimeSinceLastVsync(float* pfSecondsSinceLastVsync, uint64_t* pulFrameCounter) override;

    void RunPoseThread();

private:
    bool InitIpc();
    void CloseIpc();
    bool EnsureSharedTexture(ID3D11Device* device, const D3D11_TEXTURE2D_DESC& srcDesc);

    uint32_t object_id_ = vr::k_unTrackedDeviceIndexInvalid;
    vr::PropertyContainerHandle_t prop_container_ = vr::k_ulInvalidPropertyContainer;

    uint32_t render_width_ = 2880;
    uint32_t render_height_ = 1440;
    float refresh_hz_ = 60.0f;
    float ipd_meters_ = 0.063f;
    float vsync_to_photons_ = 0.025f;

    HANDLE ipc_map_handle_ = nullptr;
    SharedIpcState* ipc_ = nullptr;
    HANDLE frame_ready_event_ = nullptr;
    HANDLE vsync_timer_ = nullptr;

    ID3D11Device* d3d_device_ = nullptr;
    ID3D11DeviceContext* d3d_context_ = nullptr;
    ID3D11Texture2D* shared_tex_[2] = { nullptr, nullptr };
    HANDLE shared_tex_handle_[2] = { nullptr, nullptr };
    uint32_t shared_tex_idx_ = 0;
    uint32_t shared_tex_w_ = 0;
    uint32_t shared_tex_h_ = 0;
    DXGI_FORMAT shared_tex_fmt_ = DXGI_FORMAT_UNKNOWN;

    std::atomic<uint64_t> last_vsync_ns_{0};
    std::chrono::steady_clock::time_point next_present_deadline_;
    bool has_present_deadline_ = false;
    std::atomic<uint64_t> frame_counter_{0};

    std::atomic<bool> running_{false};
    std::thread pose_thread_;
};

class PhoneVrServerProvider final : public vr::IServerTrackedDeviceProvider {
public:
    vr::EVRInitError Init(vr::IVRDriverContext* pDriverContext) override;
    void Cleanup() override;
    const char* const* GetInterfaceVersions() override { return vr::k_InterfaceVersions; }
    void RunFrame() override;
    bool ShouldBlockStandbyMode() override { return false; }
    void EnterStandby() override {}
    void LeaveStandby() override {}

private:
    PhoneVrHmdDriver* hmd_ = nullptr;
};

} // namespace phonevr
