cmake_minimum_required(VERSION 3.20)
project(driver_phonevr LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

# Point OPENVR_SDK_DIR to your local OpenVR SDK checkout (https://github.com/ValveSoftware/openvr)
set(OPENVR_SDK_DIR "$ENV{OPENVR_SDK_DIR}" CACHE PATH "Path to OpenVR SDK root")

if(NOT EXISTS "${OPENVR_SDK_DIR}/headers/openvr_driver.h")
    message(FATAL_ERROR "OPENVR_SDK_DIR not set or invalid. Set -DOPENVR_SDK_DIR=<path/to/openvr>")
endif()

add_library(driver_phonevr SHARED
    src/driver_factory.cpp
    src/hmd_driver.cpp
    src/hmd_driver.hpp
    src/ipc_ring.hpp
)

target_include_directories(driver_phonevr PRIVATE
    "${OPENVR_SDK_DIR}/headers"
    "${CMAKE_CURRENT_SOURCE_DIR}/src"
)

target_link_libraries(driver_phonevr PRIVATE
    d3d11
    dxgi
    winmm
)

# SteamVR requires the DLL to be named driver_phonevr.dll (no 'lib' prefix)
set_target_properties(driver_phonevr PROPERTIES
    PREFIX ""
    OUTPUT_NAME "driver_phonevr"
    RUNTIME_OUTPUT_DIRECTORY_RELEASE "${CMAKE_CURRENT_SOURCE_DIR}/resources/phonevr/bin/win64"
    RUNTIME_OUTPUT_DIRECTORY_DEBUG "${CMAKE_CURRENT_SOURCE_DIR}/resources/phonevr/bin/win64"
)

add_executable(phonevr-capture
    src/steamvr_capture.cpp
    src/ipc_ring.hpp
)

target_include_directories(phonevr-capture PRIVATE
    "${CMAKE_CURRENT_SOURCE_DIR}/src"
)

target_link_libraries(phonevr-capture PRIVATE
    d3d11
    dxgi
)

set_target_properties(phonevr-capture PROPERTIES
    RUNTIME_OUTPUT_DIRECTORY_RELEASE "${CMAKE_CURRENT_SOURCE_DIR}/resources/phonevr/bin/win64"
    RUNTIME_OUTPUT_DIRECTORY_DEBUG "${CMAKE_CURRENT_SOURCE_DIR}/resources/phonevr/bin/win64"
)
