// Makes fixtures/renderdoc/markers.rdc: one frame of a D3D11 program without a window, drawn by the
// software renderer of Windows, so any PC can replay it. It is captured through the in-application
// API of the pinned renderdoc.dll. Only `build-renderdoc.ps1 -WriteFixture` runs this.
//
//   make_fixture.exe <path without extension>

#define NOMINMAX
#include <winsock2.h>
#include <windows.h>

#include <d3d11_1.h>
#include <d3dcompiler.h>

#include <cstdio>
#include <cstdlib>
#include <string>

#include "renderdoc_app.h"

static void check(bool ok, const char *what)
{
  if(ok)
    return;
  fprintf(stderr, "%s failed (%lu)\n", what, GetLastError());
  exit(1);
}

static const char SHADER[] = R"(
float4 vs(uint v : SV_VertexID, uint i : SV_InstanceID) : SV_Position
{
  return float4((v & 1) * 0.5 - i * 0.1, (v >> 1) * 0.5, 0, 1);
}
float4 ps() : SV_Target { return float4(1, 0.5, 0, 1); }
RWBuffer<uint> o : register(u0);
[numthreads(1, 1, 1)] void cs(uint3 id : SV_DispatchThreadID) { o[id.x] = id.x; }
)";

static ID3DBlob *compile(const char *entry, const char *target)
{
  ID3DBlob *code = nullptr;
  check(SUCCEEDED(D3DCompile(SHADER, sizeof(SHADER) - 1, "fixture", nullptr, nullptr, entry, target,
                             0, 0, &code, nullptr)),
        entry);
  return code;
}

int main(int argc, char **argv)
{
  check(argc == 2, "usage");

  // A program that is captured listens for RenderDoc on the first free one of these ports. Here all
  // of them are taken, and since nothing listens on them, the firewall does not ask either.
  WSADATA wsa;
  check(WSAStartup(MAKEWORD(2, 2), &wsa) == 0, "WSAStartup");
  for(u_short port = 38920; port <= 38927; port++)
  {
    SOCKET s = socket(AF_INET, SOCK_STREAM, 0);
    BOOL exclusive = TRUE;
    setsockopt(s, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, (const char *)&exclusive, sizeof(exclusive));
    sockaddr_in address = {};
    address.sin_family = AF_INET;
    address.sin_port = htons(port);
    check(bind(s, (const sockaddr *)&address, sizeof(address)) == 0, "bind");
  }

  // Before D3D11 is used, so that its functions are hooked. Hence no import of d3d11.dll.
  HMODULE renderdoc = LoadLibraryW(L"renderdoc.dll");
  check(renderdoc != nullptr, "renderdoc.dll");
  RENDERDOC_API_1_6_0 *rdoc = nullptr;
  auto getApi = (pRENDERDOC_GetAPI)GetProcAddress(renderdoc, "RENDERDOC_GetAPI");
  check(getApi && getApi(eRENDERDOC_API_Version_1_6_0, (void **)&rdoc) == 1, "RENDERDOC_GetAPI");
  rdoc->SetCaptureFilePathTemplate(argv[1]);

  HMODULE d3d11 = LoadLibraryW(L"d3d11.dll");
  auto create = (PFN_D3D11_CREATE_DEVICE)GetProcAddress(d3d11, "D3D11CreateDevice");
  ID3D11Device *device = nullptr;
  ID3D11DeviceContext *context = nullptr;
  const D3D_FEATURE_LEVEL level = D3D_FEATURE_LEVEL_11_0;
  check(create && SUCCEEDED(create(nullptr, D3D_DRIVER_TYPE_WARP, nullptr, 0, &level, 1,
                                   D3D11_SDK_VERSION, &device, nullptr, &context)),
        "D3D11CreateDevice");
  ID3DUserDefinedAnnotation *mark = nullptr;
  check(SUCCEEDED(context->QueryInterface(__uuidof(ID3DUserDefinedAnnotation), (void **)&mark)),
        "ID3DUserDefinedAnnotation");

  ID3DBlob *vsCode = compile("vs", "vs_5_0"), *psCode = compile("ps", "ps_5_0"),
           *csCode = compile("cs", "cs_5_0");
  ID3D11VertexShader *vs = nullptr;
  ID3D11PixelShader *ps = nullptr;
  ID3D11ComputeShader *cs = nullptr;
  check(SUCCEEDED(device->CreateVertexShader(vsCode->GetBufferPointer(), vsCode->GetBufferSize(),
                                             nullptr, &vs)) &&
            SUCCEEDED(device->CreatePixelShader(psCode->GetBufferPointer(), psCode->GetBufferSize(),
                                                nullptr, &ps)) &&
            SUCCEEDED(device->CreateComputeShader(csCode->GetBufferPointer(),
                                                  csCode->GetBufferSize(), nullptr, &cs)),
        "shaders");

  D3D11_TEXTURE2D_DESC color = {16, 16, 1, 1, DXGI_FORMAT_R8G8B8A8_UNORM, {1, 0},
                                D3D11_USAGE_DEFAULT, D3D11_BIND_RENDER_TARGET, 0, 0};
  ID3D11Texture2D *texture = nullptr;
  ID3D11RenderTargetView *target = nullptr;
  check(SUCCEEDED(device->CreateTexture2D(&color, nullptr, &texture)) &&
            SUCCEEDED(device->CreateRenderTargetView(texture, nullptr, &target)),
        "render target");

  const unsigned short indexData[12] = {0, 1, 2, 2, 1, 3, 0, 1, 2, 2, 1, 3};
  D3D11_BUFFER_DESC indexDesc = {sizeof(indexData), D3D11_USAGE_DEFAULT, D3D11_BIND_INDEX_BUFFER};
  const D3D11_SUBRESOURCE_DATA indexInit = {indexData};
  // DrawInstancedIndirect: vertices, instances, first vertex, first instance.
  const UINT argData[4] = {3, 5, 1, 2};
  D3D11_BUFFER_DESC argDesc = {sizeof(argData), D3D11_USAGE_DEFAULT, 0, 0,
                               D3D11_RESOURCE_MISC_DRAWINDIRECT_ARGS};
  const D3D11_SUBRESOURCE_DATA argInit = {argData};
  D3D11_BUFFER_DESC outDesc = {64, D3D11_USAGE_DEFAULT, D3D11_BIND_UNORDERED_ACCESS};
  D3D11_UNORDERED_ACCESS_VIEW_DESC uavDesc = {DXGI_FORMAT_R32_UINT, D3D11_UAV_DIMENSION_BUFFER};
  uavDesc.Buffer.NumElements = 16;
  ID3D11Buffer *indices = nullptr, *args = nullptr, *output = nullptr;
  ID3D11UnorderedAccessView *uav = nullptr;
  check(SUCCEEDED(device->CreateBuffer(&indexDesc, &indexInit, &indices)) &&
            SUCCEEDED(device->CreateBuffer(&argDesc, &argInit, &args)) &&
            SUCCEEDED(device->CreateBuffer(&outDesc, nullptr, &output)) &&
            SUCCEEDED(device->CreateUnorderedAccessView(output, &uavDesc, &uav)),
        "buffers");

  rdoc->StartFrameCapture(nullptr, nullptr);
  const float black[4] = {0, 0, 0, 1};
  const D3D11_VIEWPORT viewport = {0, 0, 16, 16, 0, 1};
  context->OMSetRenderTargets(1, &target, nullptr);
  context->RSSetViewports(1, &viewport);
  context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
  context->IASetIndexBuffer(indices, DXGI_FORMAT_R16_UINT, 0);
  context->VSSetShader(vs, nullptr, 0);
  context->PSSetShader(ps, nullptr, 0);
  context->ClearRenderTargetView(target, black);
  mark->BeginEvent(L"Scene");
  mark->BeginEvent(L"Characters \u00e9\"");
  // Two draws that only differ by their instances.
  context->DrawIndexedInstanced(6, 3, 6, 1, 0);
  context->DrawIndexedInstanced(6, 4, 6, 1, 3);
  mark->EndEvent();
  mark->SetMarker(L"Checkpoint");
  context->DrawInstancedIndirect(args, 0);
  mark->EndEvent();
  mark->BeginEvent(L"Compute");
  context->CSSetShader(cs, nullptr, 0);
  context->CSSetUnorderedAccessViews(0, 1, &uav, nullptr);
  context->Dispatch(4, 2, 1);
  mark->EndEvent();
  context->Draw(3, 0);
  check(rdoc->EndFrameCapture(nullptr, nullptr) == 1, "EndFrameCapture");

  char path[1024];
  uint32_t size = sizeof(path);
  check(rdoc->GetNumCaptures() == 1 && rdoc->GetCapture(0, path, &size, nullptr) == 1, "GetCapture");
  printf("%s\n", path);
  return 0;
}
