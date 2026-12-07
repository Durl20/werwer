#include "hmd_driver.hpp"
#include <cstring>

namespace {
phonevr::PhoneVrServerProvider g_server_provider;
}

extern "C" __declspec(dllexport) void* HmdDriverFactory(const char* pInterfaceName, int* pReturnCode) {
    if (pInterfaceName && std::strcmp(pInterfaceName, vr::IServerTrackedDeviceProvider_Version) == 0) {
        if (pReturnCode) {
            *pReturnCode = vr::VRInitError_None;
        }
        return &g_server_provider;
    }
    if (pReturnCode) {
        *pReturnCode = vr::VRInitError_Init_InterfaceNotFound;
    }
    return nullptr;
}
