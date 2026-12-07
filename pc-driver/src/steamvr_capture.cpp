#include <d3d11.h>
#include <dxgi1_2.h>
#include <windows.h>

#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <io.h>
#include <vector>

#include "ipc_ring.hpp"

int main(int argc, char** argv) {
    if (_setmode(_fileno(stdout), _O_BINARY) == -1) {
        std::fprintf(stderr, "[phonevr-capture] Failed to set stdout to binary mode\n");
        return 1;
    }
    std::setvbuf(stdout, nullptr, _IONBF, 0);

    long req_w = (argc >= 2) ? std::atol(argv[1]) : 2560;
    long req_h = (argc >= 3) ? std::atol(argv[2]) : 1440;
    if (req_w < 64) req_w = 2560;
    if (req_h < 64) req_h = 1440;
    const uint32_t out_w = static_cast<uint32_t>(req_w) & ~1u;
    const uint32_t out_h = static_cast<uint32_t>(req_h) & ~1u;

    HANDLE map_handle = OpenFileMappingW(FILE_MAP_READ, FALSE, phonevr::kSharedMemName);
    while (!map_handle) {
        Sleep(200);
        map_handle = OpenFileMappingW(FILE_MAP_READ, FALSE, phonevr::kSharedMemName);
    }

    auto* ipc = static_cast<const phonevr::SharedIpcState*>(
        MapViewOfFile(map_handle, FILE_MAP_READ, 0, 0, sizeof(phonevr::SharedIpcState))
    );
    if (!ipc) {
        std::fprintf(stderr, "[phonevr-capture] MapViewOfFile failed\n");
        CloseHandle(map_handle);
        return 1;
    }

    HANDLE frame_event = CreateEventW(nullptr, FALSE, FALSE, phonevr::kFrameReadyEventName);
    if (!frame_event) {
        std::fprintf(stderr, "[phonevr-capture] CreateEventW failed\n");
        UnmapViewOfFile(ipc);
        CloseHandle(map_handle);
        return 1;
    }

    ID3D11Device* device = nullptr;
    ID3D11DeviceContext* ctx = nullptr;
    D3D_FEATURE_LEVEL fl{};
    if (FAILED(D3D11CreateDevice(
            nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr, 0,
            nullptr, 0, D3D11_SDK_VERSION, &device, &fl, &ctx))) {
        std::fprintf(stderr, "[phonevr-capture] D3D11CreateDevice failed\n");
        return 2;
    }

    ID3D11VideoDevice* vid_dev = nullptr;
    ID3D11VideoContext* vid_ctx = nullptr;
    if (FAILED(device->QueryInterface(__uuidof(ID3D11VideoDevice), reinterpret_cast<void**>(&vid_dev))) ||
        FAILED(ctx->QueryInterface(__uuidof(ID3D11VideoContext), reinterpret_cast<void**>(&vid_ctx)))) {
        std::fprintf(stderr, "[phonevr-capture] ID3D11VideoDevice/Context not supported\n");
        return 3;
    }

    D3D11_TEXTURE2D_DESC nv12_desc{};
    nv12_desc.Width = out_w;
    nv12_desc.Height = out_h;
    nv12_desc.MipLevels = 1;
    nv12_desc.ArraySize = 1;
    nv12_desc.Format = DXGI_FORMAT_NV12;
    nv12_desc.SampleDesc.Count = 1;
    nv12_desc.Usage = D3D11_USAGE_DEFAULT;
    nv12_desc.BindFlags = D3D11_BIND_RENDER_TARGET;

    ID3D11Texture2D* nv12_tex = nullptr;
    if (FAILED(device->CreateTexture2D(&nv12_desc, nullptr, &nv12_tex))) {
        std::fprintf(stderr, "[phonevr-capture] CreateTexture2D NV12 failed\n");
        return 4;
    }

    D3D11_TEXTURE2D_DESC stg_desc = nv12_desc;
    stg_desc.Usage = D3D11_USAGE_STAGING;
    stg_desc.BindFlags = 0;
    stg_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;

    ID3D11Texture2D* stg_tex = nullptr;
    if (FAILED(device->CreateTexture2D(&stg_desc, nullptr, &stg_tex))) {
        std::fprintf(stderr, "[phonevr-capture] CreateTexture2D staging failed\n");
        return 5;
    }

    ID3D11VideoProcessorEnumerator* vp_enum = nullptr;
    ID3D11VideoProcessor* vp = nullptr;
    ID3D11VideoProcessorOutputView* vp_out = nullptr;

    uint64_t opened_handle = 0;
    ID3D11Texture2D* src_tex = nullptr;
    ID3D11VideoProcessorInputView* vp_in = nullptr;

    const size_t frame_bytes = static_cast<size_t>(out_w) * static_cast<size_t>(out_h) * 3 / 2;
    std::vector<uint8_t> frame_buf(frame_bytes);
    uint64_t last_frame_id = 0;

    while (true) {
        DWORD wait_res = WaitForSingleObject(frame_event, 50);
        if (wait_res == WAIT_FAILED) {
            Sleep(5);
            continue;
        }

        if (ipc->magic != phonevr::kIpcMagic || ipc->version != phonevr::kIpcVersion) {
            continue;
        }
        uint64_t fid = ipc->frame_id.load(std::memory_order_acquire);
        uint64_t h = ipc->shared_texture_handle;
        if (fid == last_frame_id || h == 0) {
            continue;
        }

        if (h != opened_handle) {
            if (vp_in) { vp_in->Release(); vp_in = nullptr; }
            if (src_tex) { src_tex->Release(); src_tex = nullptr; }
            if (vp_out) { vp_out->Release(); vp_out = nullptr; }
            if (vp) { vp->Release(); vp = nullptr; }
            if (vp_enum) { vp_enum->Release(); vp_enum = nullptr; }
            opened_handle = 0;

            HANDLE shared_h = reinterpret_cast<HANDLE>(h);
            HRESULT hr = device->OpenSharedResource(shared_h, __uuidof(ID3D11Texture2D), reinterpret_cast<void**>(&src_tex));
            if (FAILED(hr) || !src_tex) {
                std::fprintf(stderr, "[phonevr-capture] OpenSharedResource failed: 0x%08lX\n", static_cast<unsigned long>(hr));
                Sleep(10);
                continue;
            }
            D3D11_TEXTURE2D_DESC sd{};
            src_tex->GetDesc(&sd);

            D3D11_VIDEO_PROCESSOR_CONTENT_DESC content{};
            content.InputFrameFormat = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
            content.InputWidth = sd.Width;
            content.InputHeight = sd.Height;
            content.OutputWidth = out_w;
            content.OutputHeight = out_h;
            content.Usage = D3D11_VIDEO_USAGE_OPTIMAL_SPEED;

            if (FAILED(vid_dev->CreateVideoProcessorEnumerator(&content, &vp_enum)) ||
                FAILED(vid_dev->CreateVideoProcessor(vp_enum, 0, &vp))) {
                std::fprintf(stderr, "[phonevr-capture] CreateVideoProcessor failed\n");
                return 6;
            }

            D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC out_desc{};
            out_desc.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
            if (FAILED(vid_dev->CreateVideoProcessorOutputView(nv12_tex, vp_enum, &out_desc, &vp_out))) {
                std::fprintf(stderr, "[phonevr-capture] CreateVideoProcessorOutputView failed\n");
                return 7;
            }

            D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC in_desc{};
            in_desc.ViewDimension = D3D11_VPIV_DIMENSION_TEXTURE2D;
            hr = vid_dev->CreateVideoProcessorInputView(src_tex, vp_enum, &in_desc, &vp_in);
            if (FAILED(hr)) {
                std::fprintf(stderr, "[phonevr-capture] CreateVideoProcessorInputView failed (fmt=%u): 0x%08lX\n",
                             static_cast<unsigned>(sd.Format), static_cast<unsigned long>(hr));
                return 8;
            }
            opened_handle = h;
        }

        if (!vp || !vp_in || !vp_out) continue;

        D3D11_VIDEO_PROCESSOR_STREAM stream{};
        stream.Enable = TRUE;
        stream.pInputSurface = vp_in;
        if (FAILED(vid_ctx->VideoProcessorBlt(vp, vp_out, 0, 1, &stream))) {
            continue;
        }
        ctx->CopyResource(stg_tex, nv12_tex);

        D3D11_MAPPED_SUBRESOURCE mapped{};
        if (SUCCEEDED(ctx->Map(stg_tex, 0, D3D11_MAP_READ, 0, &mapped)) && mapped.RowPitch >= out_w) {
            const uint8_t* p = static_cast<const uint8_t*>(mapped.pData);
            uint8_t* dst = frame_buf.data();
            const size_t pitch = static_cast<size_t>(mapped.RowPitch);
            const size_t w = static_cast<size_t>(out_w);
            const size_t h_sz = static_cast<size_t>(out_h);
            for (size_t y = 0; y < h_sz; ++y) {
                std::memcpy(dst + y * w, p + y * pitch, w);
            }
            const uint8_t* uv_src = p + h_sz * pitch;
            uint8_t* uv_dst = dst + w * h_sz;
            for (size_t y = 0; y < h_sz / 2; ++y) {
                std::memcpy(uv_dst + y * w, uv_src + y * pitch, w);
            }
            ctx->Unmap(stg_tex, 0);

            last_frame_id = fid;
            if (std::fwrite(frame_buf.data(), 1, frame_buf.size(), stdout) != frame_buf.size()) {
                break;
            }
        }
    }

    return 0;
}
