// Makes fixtures/renderdoc/markers.rdc, transforms.rdc, camera.rdc, and pixel.rdc: each is one frame of a D3D11 program
// without a window, drawn by the software renderer of Windows, so any PC can replay it. It is
// captured through the in-application API of the pinned renderdoc.dll. Only
// `build-renderdoc.ps1 -WriteFixture` runs this.
//
//   make_fixture.exe <path without extension> <markers|transforms|camera|pixel>

#define NOMINMAX
#include <winsock2.h>
#include <windows.h>

#include <d3d11_1.h>
#include <d3dcompiler.h>

#include <cstdio>
#include <cstdlib>
#include <cstring>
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

// All numbers are sums of a few powers of two, so that the results are exact.
static const char TRANSFORMS[] = R"(
cbuffer Draw : register(b0) { uint first; float3 offset; };
cbuffer Camera : register(b1) { row_major float4x4 viewProjection; };
struct Object { float4x4 world; float4 tint; };
cbuffer Objects : register(b3) { Object objects[4]; };
// The position is not first, as RenderDoc has it.
struct Vertex { float2 uv : TEXCOORD0; float4 position : SV_Position; float4 tint : COLOR1; };
Vertex vs(float3 p : POSITION, float2 uv : TEXCOORD0, uint i : SV_InstanceID)
{
  Object o = objects[first + i];
  Vertex v;
  v.uv = uv;
  v.position = mul(viewProjection, mul(o.world, float4(p + offset, 1)));
  v.tint = o.tint;
  return v;
}
[maxvertexcount(3)] void gs(triangle Vertex v[3], inout TriangleStream<Vertex> o)
{
  for(int i = 0; i < 3; i++) { v[i].position.x = -v[i].position.x; o.Append(v[i]); }
}
struct Factors { float edge[3] : SV_TessFactor; float inside : SV_InsideTessFactor; };
Factors factors(InputPatch<Vertex, 3> v)
{
  Factors f;
  f.edge[0] = f.edge[1] = f.edge[2] = f.inside = 1;
  return f;
}
[domain("tri")] [partitioning("integer")] [outputtopology("triangle_cw")] [outputcontrolpoints(3)]
[patchconstantfunc("factors")]
Vertex hs(InputPatch<Vertex, 3> v, uint i : SV_OutputControlPointID) { return v[i]; }
[domain("tri")]
Vertex ds(Factors f, float3 at : SV_DomainLocation, const OutputPatch<Vertex, 3> v)
{
  Vertex o;
  o.uv = v[0].uv * at.x + v[1].uv * at.y + v[2].uv * at.z;
  o.position = v[0].position * at.x + v[1].position * at.y + v[2].position * at.z;
  o.tint = v[0].tint;
  return o;
}
cbuffer Light : register(b0) { float4 light; int2 mode; };
float4 ps(Vertex v) : SV_Target { return v.tint * light * mode.y; }
)";

// The camera is used on the other side than the matrices of the objects, so it is the transposed one.
// `model` and `previous` are near misses: the matrix of only the first instance, and another camera.
static const char CAMERA[] = R"(
cbuffer PerDraw : register(b0) { float4x4 model; };
cbuffer Frame : register(b1) { float4x4 previous; float4x4 viewProjection; };
cbuffer Objects : register(b2) { float4x4 objects[4]; };
struct Vertex { float4 color : COLOR; float4 position : SV_Position; };
Vertex vs(float4 p : POSITION, float4 color : COLOR, uint id : OBJECT, uint i : SV_InstanceID)
{
  Vertex v;
  v.color = i == 0 ? color : color.bgra;
  v.position = mul(mul(i == 0 ? model : objects[id], float4(p.xyz, 1)), viewProjection);
  return v;
}
float4 ps(Vertex v) : SV_Target { return v.color; }
)";

// Rectangles in pixels, each of two triangles and behind the one before by `step`.
static const char PIXEL[] = R"(
cbuffer Draw : register(b0) { float4 rect; float depth; float step; float discardFrom; };
static const uint CORNERS[6] = {0, 1, 2, 2, 1, 3};
float4 vs(uint v : SV_VertexID, uint i : SV_InstanceID) : SV_Position
{
  uint corner = CORNERS[v % 6];
  float2 at = float2(corner & 1 ? rect.z : rect.x, corner >> 1 ? rect.w : rect.y);
  return float4(at.x / 8 - 1, 1 - at.y / 8, depth + (v / 6 + i) * step, 1);
}
float4 ps(float4 at : SV_Position) : SV_Target
{
  if(at.x >= discardFrom) discard;
  return float4(depth, 1, 0, 1);
}
)";

static ID3DBlob *compile(const char *entry, const char *target, const char *source = SHADER)
{
  ID3DBlob *code = nullptr;
  check(SUCCEEDED(D3DCompile(source, strlen(source), "fixture", nullptr, nullptr, entry, target, 0,
                             0, &code, nullptr)),
        entry);
  return code;
}

static ID3D11Buffer *buffer(ID3D11Device *device, UINT bind, const void *data, UINT size)
{
  const D3D11_BUFFER_DESC desc = {size, D3D11_USAGE_DEFAULT, bind};
  const D3D11_SUBRESOURCE_DATA init = {data};
  ID3D11Buffer *made = nullptr;
  check(SUCCEEDED(device->CreateBuffer(&desc, &init, &made)), "buffer");
  return made;
}

// One mesh that is drawn for different objects, through a viewport off the center.
static void transforms(RENDERDOC_API_1_6_0 *rdoc, ID3D11Device *device, ID3D11DeviceContext *context,
                       ID3DUserDefinedAnnotation *mark, ID3D11RenderTargetView *target)
{
  ID3DBlob *vsCode = compile("vs", "vs_5_0", TRANSFORMS), *gsCode = compile("gs", "gs_5_0", TRANSFORMS),
           *hsCode = compile("hs", "hs_5_0", TRANSFORMS), *dsCode = compile("ds", "ds_5_0", TRANSFORMS),
           *psCode = compile("ps", "ps_5_0", TRANSFORMS);
  ID3D11VertexShader *vs = nullptr;
  ID3D11GeometryShader *gs = nullptr;
  ID3D11HullShader *hs = nullptr;
  ID3D11DomainShader *ds = nullptr;
  ID3D11PixelShader *ps = nullptr;
  ID3D11InputLayout *layout = nullptr;
  const D3D11_INPUT_ELEMENT_DESC elements[] = {
      {"POSITION", 0, DXGI_FORMAT_R32G32B32_FLOAT, 0, 0, D3D11_INPUT_PER_VERTEX_DATA, 0},
      {"TEXCOORD", 0, DXGI_FORMAT_R32G32_FLOAT, 0, 12, D3D11_INPUT_PER_VERTEX_DATA, 0}};
  check(SUCCEEDED(device->CreateVertexShader(vsCode->GetBufferPointer(), vsCode->GetBufferSize(),
                                             nullptr, &vs)) &&
            SUCCEEDED(device->CreateGeometryShader(gsCode->GetBufferPointer(),
                                                   gsCode->GetBufferSize(), nullptr, &gs)) &&
            SUCCEEDED(device->CreateHullShader(hsCode->GetBufferPointer(), hsCode->GetBufferSize(),
                                               nullptr, &hs)) &&
            SUCCEEDED(device->CreateDomainShader(dsCode->GetBufferPointer(), dsCode->GetBufferSize(),
                                                 nullptr, &ds)) &&
            SUCCEEDED(device->CreatePixelShader(psCode->GetBufferPointer(), psCode->GetBufferSize(),
                                                nullptr, &ps)) &&
            SUCCEEDED(device->CreateInputLayout(elements, 2, vsCode->GetBufferPointer(),
                                                vsCode->GetBufferSize(), &layout)),
        "shaders");

  // The draws start at the second vertex.
  const float vertexData[5][5] = {{9, 9, 9, 9, 9},
                                  {-1, -1, 0, 0, 1},
                                  {-1, 1, 0, 0, 0},
                                  {1, -1, 0, 1, 1},
                                  {1, 1, 0, 1, 0}};
  const unsigned short indexData[6] = {0, 1, 2, 2, 1, 3};
  struct Draw
  {
    UINT first;
    float offset[3];
  };
  const Draw drawData[2] = {{0, {0, 0, 0}}, {2, {0.5f, 0, 1}}};
  const float cameraData[4][4] = {
      {0.5f, 0, 0, 0}, {0, 0.5f, 0, 0.125f}, {0, 0, 0.5f, 0.25f}, {0, 0, 1, 2}};
  // Scaled by n / 2, and moved by n, -n, n / 4. HLSL stores matrices in columns.
  float objectData[4][5][4] = {};
  for(int i = 0; i < 4; i++)
  {
    const float n = (float)(i + 1);
    float(&o)[5][4] = objectData[i];
    o[0][0] = o[1][1] = o[2][2] = n / 2;
    o[3][0] = n;
    o[3][1] = -n;
    o[3][2] = n / 4;
    o[3][3] = 1;
    o[4][0] = n / 8;
    o[4][3] = 1;
  }
  struct
  {
    float light[4];
    int mode[4];
  } lightData = {{1, 0.5f, 0.25f, 1}, {-3, 7, 0, 0}};
  ID3D11Buffer *vertices = buffer(device, D3D11_BIND_VERTEX_BUFFER, vertexData, sizeof(vertexData));
  ID3D11Buffer *indices = buffer(device, D3D11_BIND_INDEX_BUFFER, indexData, sizeof(indexData));
  ID3D11Buffer *draws[2], *camera, *objects, *light;
  for(int i = 0; i < 2; i++)
    draws[i] = buffer(device, D3D11_BIND_CONSTANT_BUFFER, &drawData[i], sizeof(Draw));
  camera = buffer(device, D3D11_BIND_CONSTANT_BUFFER, cameraData, sizeof(cameraData));
  objects = buffer(device, D3D11_BIND_CONSTANT_BUFFER, objectData, sizeof(objectData));
  light = buffer(device, D3D11_BIND_CONSTANT_BUFFER, &lightData, sizeof(lightData));
  D3D11_RASTERIZER_DESC rasterDesc = {D3D11_FILL_SOLID, D3D11_CULL_NONE};
  rasterDesc.DepthClipEnable = TRUE;
  rasterDesc.ScissorEnable = TRUE;
  ID3D11RasterizerState *raster = nullptr;
  check(SUCCEEDED(device->CreateRasterizerState(&rasterDesc, &raster)), "rasterizer state");

  rdoc->StartFrameCapture(nullptr, nullptr);
  const float black[4] = {0, 0, 0, 1};
  const D3D11_VIEWPORT viewport = {3, 2, 10, 6.5f, 0.25f, 0.75f};
  const D3D11_RECT scissor = {4, 3, 12, 8};
  const UINT stride = sizeof(vertexData[0]), offset = 0;
  context->OMSetRenderTargets(1, &target, nullptr);
  context->RSSetState(raster);
  context->RSSetViewports(1, &viewport);
  context->RSSetScissorRects(1, &scissor);
  context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
  context->IASetInputLayout(layout);
  context->IASetVertexBuffers(0, 1, &vertices, &stride, &offset);
  context->IASetIndexBuffer(indices, DXGI_FORMAT_R16_UINT, 0);
  context->VSSetShader(vs, nullptr, 0);
  context->PSSetShader(ps, nullptr, 0);
  context->VSSetConstantBuffers(1, 1, &camera);
  context->VSSetConstantBuffers(3, 1, &objects);
  context->PSSetConstantBuffers(0, 1, &light);
  context->ClearRenderTargetView(target, black);
  mark->BeginEvent(L"Crowd");
  for(int i = 0; i < 2; i++)
  {
    context->VSSetConstantBuffers(0, 1, &draws[i]);
    context->DrawIndexedInstanced(6, 2, 0, 1, 0);
  }
  mark->EndEvent();
  context->GSSetShader(gs, nullptr, 0);
  context->DrawIndexedInstanced(6, 2, 0, 1, 0);
  context->GSSetShader(nullptr, nullptr, 0);
  context->HSSetShader(hs, nullptr, 0);
  context->DSSetShader(ds, nullptr, 0);
  context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_3_CONTROL_POINT_PATCHLIST);
  context->DrawIndexedInstanced(6, 2, 0, 1, 0);
}

// One mesh with depth in two draws of two objects each, seen by a camera that is turned and off the
// center. The second draw starts at the third object.
static void camera(RENDERDOC_API_1_6_0 *rdoc, ID3D11Device *device, ID3D11DeviceContext *context,
                   ID3D11RenderTargetView *target)
{
  ID3DBlob *vsCode = compile("vs", "vs_5_0", CAMERA), *psCode = compile("ps", "ps_5_0", CAMERA);
  ID3D11VertexShader *vs = nullptr;
  ID3D11PixelShader *ps = nullptr;
  ID3D11InputLayout *layout = nullptr;
  const D3D11_INPUT_ELEMENT_DESC elements[] = {
      {"POSITION", 0, DXGI_FORMAT_R16G16B16A16_FLOAT, 0, 0, D3D11_INPUT_PER_VERTEX_DATA, 0},
      {"COLOR", 0, DXGI_FORMAT_B8G8R8A8_UNORM, 0, 8, D3D11_INPUT_PER_VERTEX_DATA, 0},
      {"OBJECT", 0, DXGI_FORMAT_R32_UINT, 1, 0, D3D11_INPUT_PER_INSTANCE_DATA, 1}};
  check(SUCCEEDED(device->CreateVertexShader(vsCode->GetBufferPointer(), vsCode->GetBufferSize(),
                                             nullptr, &vs)) &&
            SUCCEEDED(device->CreatePixelShader(psCode->GetBufferPointer(), psCode->GetBufferSize(),
                                                nullptr, &ps)) &&
            SUCCEEDED(device->CreateInputLayout(elements, 3, vsCode->GetBufferPointer(),
                                                vsCode->GetBufferSize(), &layout)),
        "shaders");

  // Half floats: 0x3C00 is 1, 0xBC00 is -1, and 0x4000 is 2. The draws start at the second vertex.
  struct Point
  {
    unsigned short position[4];
    unsigned char bgra[4];
  };
  const Point vertexData[5] = {{{0x4000, 0x4000, 0x4000, 0x3C00}, {9, 9, 9, 9}},
                               {{0xBC00, 0xBC00, 0, 0x3C00}, {0, 0, 255, 255}},
                               {{0xBC00, 0x3C00, 0, 0x3C00}, {0, 255, 0, 255}},
                               {{0x3C00, 0xBC00, 0, 0x3C00}, {255, 0, 0, 255}},
                               {{0, 0, 0x4000, 0x3C00}, {255, 255, 255, 0}}};
  const unsigned short indexData[15] = {4, 4, 4, 0, 1, 2, 2, 1, 3, 1, 0, 3, 0, 2, 3};
  const UINT ids[4] = {0, 1, 2, 3};
  // Each row has what one of x, y, z, and w is made of. HLSL stores matrices in columns and the shader
  // has the vector on the left, so this is how it is in memory.
  const float cameras[2][4][4] = {
      {{0.5f, 0, 0.25f, 0.5f}, {0, 0.75f, 0, -0.5f}, {0.25f, 0, 0.5f, 2}, {0.5f, 0, 1, 8}},
      {{0.5f, 0, 0.25f, 1}, {0, 0.75f, 0, -0.5f}, {0.25f, 0, 0.5f, 2}, {0.5f, 0, 1, 8}}};
  // Scaled by n / 2, and moved by n, -n, n / 4, like those of `transforms`.
  float objectData[4][4][4] = {};
  for(int i = 0; i < 4; i++)
  {
    const float n = (float)(i + 1);
    float(&o)[4][4] = objectData[i];
    o[0][0] = o[1][1] = o[2][2] = n / 2;
    o[3][0] = n;
    o[3][1] = -n;
    o[3][2] = n / 4;
    o[3][3] = 1;
  }
  ID3D11Buffer *vertices[2] = {buffer(device, D3D11_BIND_VERTEX_BUFFER, vertexData, sizeof(vertexData)),
                               buffer(device, D3D11_BIND_VERTEX_BUFFER, ids, sizeof(ids))};
  ID3D11Buffer *indices = buffer(device, D3D11_BIND_INDEX_BUFFER, indexData, sizeof(indexData));
  ID3D11Buffer *models[2] = {
      buffer(device, D3D11_BIND_CONSTANT_BUFFER, objectData[0], sizeof(objectData[0])),
      buffer(device, D3D11_BIND_CONSTANT_BUFFER, objectData[2], sizeof(objectData[2]))};
  ID3D11Buffer *shared[2] = {buffer(device, D3D11_BIND_CONSTANT_BUFFER, cameras, sizeof(cameras)),
                             buffer(device, D3D11_BIND_CONSTANT_BUFFER, objectData, sizeof(objectData))};

  rdoc->StartFrameCapture(nullptr, nullptr);
  const float black[4] = {0, 0, 0, 1};
  const D3D11_VIEWPORT viewport = {3, 2, 10, 6.5f, 0.25f, 0.75f};
  const UINT strides[2] = {sizeof(Point), sizeof(UINT)}, offsets[2] = {0, 0};
  context->OMSetRenderTargets(1, &target, nullptr);
  context->RSSetViewports(1, &viewport);
  context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
  context->IASetInputLayout(layout);
  context->IASetVertexBuffers(0, 2, vertices, strides, offsets);
  context->IASetIndexBuffer(indices, DXGI_FORMAT_R16_UINT, 0);
  context->VSSetShader(vs, nullptr, 0);
  context->PSSetShader(ps, nullptr, 0);
  context->VSSetConstantBuffers(1, 2, shared);
  context->ClearRenderTargetView(target, black);
  for(UINT i = 0; i < 2; i++)
  {
    context->VSSetConstantBuffers(0, 1, &models[i]);
    context->DrawIndexedInstanced(12, 2, 3, 1, i * 2);
  }
}

// The third draw has pixels of each kind. The first two are what hides it: one with depth, and one
// that only sets the stencil buffer. The others have several fragments at a pixel, or are behind the
// far plane.
static void pixel(RENDERDOC_API_1_6_0 *rdoc, ID3D11Device *device, ID3D11DeviceContext *context,
                  ID3D11RenderTargetView *target)
{
  ID3DBlob *vsCode = compile("vs", "vs_5_0", PIXEL), *psCode = compile("ps", "ps_5_0", PIXEL);
  ID3D11VertexShader *vs = nullptr;
  ID3D11PixelShader *ps = nullptr;
  check(SUCCEEDED(device->CreateVertexShader(vsCode->GetBufferPointer(), vsCode->GetBufferSize(),
                                             nullptr, &vs)) &&
            SUCCEEDED(device->CreatePixelShader(psCode->GetBufferPointer(), psCode->GetBufferSize(),
                                                nullptr, &ps)),
        "shaders");

  const D3D11_TEXTURE2D_DESC depthDesc = {16, 16, 1, 1, DXGI_FORMAT_D24_UNORM_S8_UINT, {1, 0},
                                          D3D11_USAGE_DEFAULT, D3D11_BIND_DEPTH_STENCIL, 0, 0};
  ID3D11Texture2D *depthTexture = nullptr;
  ID3D11DepthStencilView *depth = nullptr;
  check(SUCCEEDED(device->CreateTexture2D(&depthDesc, nullptr, &depthTexture)) &&
            SUCCEEDED(device->CreateDepthStencilView(depthTexture, nullptr, &depth)),
        "depth target");

  const D3D11_DEPTH_STENCILOP_DESC keep = {D3D11_STENCIL_OP_KEEP, D3D11_STENCIL_OP_KEEP,
                                           D3D11_STENCIL_OP_KEEP, D3D11_COMPARISON_EQUAL};
  const D3D11_DEPTH_STENCILOP_DESC replace = {D3D11_STENCIL_OP_KEEP, D3D11_STENCIL_OP_KEEP,
                                              D3D11_STENCIL_OP_REPLACE, D3D11_COMPARISON_ALWAYS};
  const D3D11_DEPTH_STENCIL_DESC testDesc = {TRUE, D3D11_DEPTH_WRITE_MASK_ALL, D3D11_COMPARISON_LESS,
                                             TRUE, 0xff, 0xff, keep, keep};
  const D3D11_DEPTH_STENCIL_DESC maskDesc = {FALSE, D3D11_DEPTH_WRITE_MASK_ZERO, D3D11_COMPARISON_ALWAYS,
                                             TRUE, 0xff, 0xff, replace, replace};
  ID3D11DepthStencilState *test = nullptr, *mask = nullptr;
  const D3D11_BLEND_DESC noColorDesc = {};
  ID3D11BlendState *noColor = nullptr;
  D3D11_RASTERIZER_DESC rasterDesc = {D3D11_FILL_SOLID, D3D11_CULL_BACK};
  rasterDesc.DepthClipEnable = TRUE;
  rasterDesc.ScissorEnable = TRUE;
  ID3D11RasterizerState *raster = nullptr;
  check(SUCCEEDED(device->CreateDepthStencilState(&testDesc, &test)) &&
            SUCCEEDED(device->CreateDepthStencilState(&maskDesc, &mask)) &&
            SUCCEEDED(device->CreateBlendState(&noColorDesc, &noColor)) &&
            SUCCEEDED(device->CreateRasterizerState(&rasterDesc, &raster)),
        "states");

  struct Draw
  {
    float rect[4];
    float depth, step, discardFrom, unused;
  };
  const Draw drawData[6] = {
      {{4, 0, 8, 16}, 0.25f, 0, 99},       // hides by depth
      {{8, 0, 12, 16}, 0, 0, 99},          // hides by stencil
      {{0, 0, 14, 12}, 0.5f, 0, 12},       // the scissor ends at 8
      {{0, 0, 4, 4}, 0.25f, 0.125f, 99},   // the second rectangle is behind the first
      {{0, 4, 4, 8}, 0.375f, -0.125f, 99}, // the second instance is before the first
      {{0, 0, 16, 16}, 1.5f, 0, 99},       // behind the far plane
  };
  ID3D11Buffer *draws[6];
  for(int i = 0; i < 6; i++)
    draws[i] = buffer(device, D3D11_BIND_CONSTANT_BUFFER, &drawData[i], sizeof(Draw));

  rdoc->StartFrameCapture(nullptr, nullptr);
  const float black[4] = {0, 0, 0, 1};
  const D3D11_VIEWPORT viewport = {0, 0, 16, 16, 0, 1};
  const D3D11_RECT everything = {0, 0, 16, 16}, top = {0, 0, 16, 8};
  context->OMSetRenderTargets(1, &target, depth);
  context->RSSetState(raster);
  context->RSSetViewports(1, &viewport);
  context->RSSetScissorRects(1, &everything);
  context->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
  context->VSSetShader(vs, nullptr, 0);
  context->PSSetShader(ps, nullptr, 0);
  context->ClearRenderTargetView(target, black);
  context->ClearDepthStencilView(depth, D3D11_CLEAR_DEPTH | D3D11_CLEAR_STENCIL, 1, 0);
  const auto use = [&](int i) {
    context->VSSetConstantBuffers(0, 1, &draws[i]);
    context->PSSetConstantBuffers(0, 1, &draws[i]);
  };
  context->OMSetDepthStencilState(test, 0);
  use(0);
  context->Draw(6, 0);
  context->OMSetDepthStencilState(mask, 1);
  context->OMSetBlendState(noColor, nullptr, 0xffffffff);
  use(1);
  context->Draw(6, 0);
  context->OMSetDepthStencilState(test, 0);
  context->OMSetBlendState(nullptr, nullptr, 0xffffffff);
  context->RSSetScissorRects(1, &top);
  use(2);
  context->Draw(6, 0);
  context->RSSetScissorRects(1, &everything);
  use(3);
  context->Draw(12, 0);
  use(4);
  context->DrawInstanced(6, 2, 0, 0);
  use(5);
  context->Draw(6, 0);
}

static void markers(RENDERDOC_API_1_6_0 *rdoc, ID3D11DeviceContext *context,
                    ID3DUserDefinedAnnotation *mark, ID3D11VertexShader *vs, ID3D11PixelShader *ps,
                    ID3D11ComputeShader *cs, ID3D11RenderTargetView *target, ID3D11Buffer *indices,
                    ID3D11Buffer *args, ID3D11UnorderedAccessView *uav)
{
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
}

int main(int argc, char **argv)
{
  check(argc == 3, "usage");
  const bool isTransforms = strcmp(argv[2], "transforms") == 0;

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

  if(isTransforms)
    transforms(rdoc, device, context, mark, target);
  else if(strcmp(argv[2], "camera") == 0)
    camera(rdoc, device, context, target);
  else if(strcmp(argv[2], "pixel") == 0)
    pixel(rdoc, device, context, target);
  else
    markers(rdoc, context, mark, vs, ps, cs, target, indices, args, uav);
  check(rdoc->EndFrameCapture(nullptr, nullptr) == 1, "EndFrameCapture");

  char path[1024];
  uint32_t size = sizeof(path);
  check(rdoc->GetNumCaptures() == 1 && rdoc->GetCapture(0, path, &size, nullptr) == 1, "GetCapture");
  printf("%s\n", path);
  return 0;
}
