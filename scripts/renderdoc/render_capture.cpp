// Lists the actions of a RenderDoc capture (.rdc) as JSON, describes one draw of it, or tells what
// became of one draw at one pixel, with the replay API of the pinned renderdoc.dll.
// scripts/build-renderdoc.ps1 compiles this and puts it next to that DLL.
//
//   render_capture.exe <capture> <output.json> <renderdoc log> <after> <limit> <all|draws>
//   render_capture.exe <capture> <output.json> <renderdoc log> draw <event> <instance+instance...>
//     <view> <vs|gs> <after vertex> <vertex limit> <first array element> <array elements> <raw bytes>
//     [vsin]
//   render_capture.exe <capture> <output.json> <renderdoc log> pixel <event> <x> <y> <target slot>
//
// With `vsin`, each mesh also has what the vertex shader read for the same places in the draw.
//
// The output is a file, since RenderDoc logs to stdout and stderr. It has either `result` or
// `error`, and the exit code is 0 for both. Any other exit code means that there is no answer.
//
// Opening a capture replays it on the GPU of this PC. Nothing is captured or injected, no other
// process can be started, and no remote server is used.

#define NOMINMAX
#include <windows.h>

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

#include "renderdoc_replay.h"

// PipeState is only declared in the headers, and the DLL does not export it. Each user compiles it.
template <>
rdcstr DoStringise(const uint32_t &el)
{
  return rdcstr(std::to_string(el).c_str());
}
#include "pipestate.inl"

// Without this export renderdoc.dll takes the process for a game: it hooks the graphics APIs and
// listens on the network.
REPLAY_PROGRAM_MARKER()

namespace
{
const char *const VERSION = "1.47";
const int SCHEMA = 1;

const uint64_t MAX_LIMIT = 200;
const size_t MAX_NAME = 512;
const size_t MAX_PARENTS = 32;
const size_t MAX_MESSAGE = 1000;

// Of `draw`. What is left out because of one of these is counted in the answer.
const size_t MAX_INSTANCES = 16;
const uint64_t MAX_VERTICES = 4096;
const uint64_t MAX_MESH_BYTES = 1 << 20;    // of all instances together
const uint64_t MAX_GAP = 4096;              // between vertices that are read at once
const uint64_t MAX_ELEMENTS = 256;
const size_t MAX_BLOCKS = 128;
const uint64_t MAX_BLOCK_BYTES = 1 << 20;
const uint64_t MAX_RAW_BYTES = 16384;
const uint64_t FALLBACK_RAW_BYTES = 4096;
const size_t MAX_DEPTH = 8;
const size_t MAX_VARIABLES = 16384;
const uint64_t MAX_REFLECTED = 1 << 18;
const uint32_t MAX_VIEWPORTS = 16;

// Of `pixel`. RenderDoc replays each write to the target up to the draw several times.
const size_t MAX_HISTORY = 4096;
const size_t MAX_FRAGMENTS = 64;
const uint64_t MAX_TARGETS = 8;
// RenderDoc counts the fragments of a draw at a pixel in a stencil buffer, which stops here.
const size_t COUNTED_FRAGMENTS = 255;

// Cut at a whole character, with anything that is not UTF-8 replaced, so that it is valid JSON.
std::string quote(const char *data, size_t size, size_t most)
{
  std::string out = "\"";
  const size_t limit = std::min(size, most);
  for(size_t i = 0; i < limit;)
  {
    const unsigned char c = (unsigned char)data[i];
    if(c < 0x80)
    {
      if(c == '"' || c == '\\')
      {
        out += '\\';
        out += (char)c;
      }
      else if(c < 0x20 || c == 0x7f)
      {
        char escaped[8];
        snprintf(escaped, sizeof(escaped), "\\u%04x", c);
        out += escaped;
      }
      else
      {
        out += (char)c;
      }
      i++;
      continue;
    }
    const size_t length = c >= 0xC2 && c <= 0xDF ? 2 : c >= 0xE0 && c <= 0xEF ? 3 : c >= 0xF0 && c <= 0xF4 ? 4 : 0;
    bool valid = length != 0 && i + length <= size;
    for(size_t k = 1; valid && k < length; k++)
      valid = ((unsigned char)data[i + k] & 0xC0) == 0x80;
    if(valid && length > 2)
    {
      // Overlong forms, surrogates, and what is past the last character.
      const unsigned char second = (unsigned char)data[i + 1];
      valid = !(c == 0xE0 && second < 0xA0) && !(c == 0xED && second > 0x9F) &&
              !(c == 0xF0 && second < 0x90) && !(c == 0xF4 && second > 0x8F);
    }
    if(!valid)
    {
      out += "\\ufffd";
      i++;
      continue;
    }
    if(i + length > limit)
      break;
    out.append(data + i, length);
    i += length;
  }
  return out + "\"";
}

std::string quote(const rdcstr &text, size_t most = MAX_NAME)
{
  return quote(text.c_str(), text.size(), most);
}

std::string boolean(bool value)
{
  return value ? "true" : "false";
}

struct Refusal
{
  std::string code, message;
};

Refusal refusal(const ResultDetails &result)
{
  const char *code = "replay_failed";
  switch(result.code)
  {
    case ResultCode::FileUnrecognised:
    case ResultCode::ImageUnsupported: code = "not_capture"; break;
    case ResultCode::FileIncompatibleVersion:
    case ResultCode::APIIncompatibleVersion: code = "version"; break;
    case ResultCode::FileNotFound:
    case ResultCode::FileIOFailed:
    case ResultCode::FileCorrupted:
    case ResultCode::APIDataCorrupted: code = "malformed"; break;
    case ResultCode::APIUnsupported: code = "backend"; break;
    case ResultCode::APIInitFailed:
    case ResultCode::APIHardwareUnsupported:
    case ResultCode::OutOfMemory:
    case ResultCode::DeviceLost: code = "replay_unavailable"; break;
    default: break;
  }
  // Not Message(), which needs the names of the codes, and those are not exported.
  std::string message = "RenderDoc result " + std::to_string((uint32_t)result.code);
  if(result.internal_msg)
    message = result.internal_msg->c_str();
  return {code, message};
}

bool has(ActionFlags flags, ActionFlags flag)
{
  return ((uint32_t)flags & (uint32_t)flag) != 0;
}

bool isDraw(const ActionDescription &action)
{
  // The parent of the draws of one indirect call is not a draw itself.
  return !has(action.flags, ActionFlags::MultiAction) &&
         (has(action.flags, ActionFlags::Drawcall) || has(action.flags, ActionFlags::MeshDispatch));
}

// RenderDoc has 0 for a D3D11 draw that is not instanced, which draws one.
uint32_t instancesOf(const ActionDescription &action)
{
  return has(action.flags, ActionFlags::Instanced) ? action.numInstances
                                                   : std::max(action.numInstances, 1u);
}

bool isMarker(const ActionDescription &action)
{
  return has(action.flags, ActionFlags::PushMarker) || has(action.flags, ActionFlags::SetMarker);
}

const char *kind(const ActionDescription &action)
{
  static const struct
  {
    ActionFlags flag;
    const char *name;
  } KINDS[] = {
      {ActionFlags::MultiAction, "multi_action"},
      {ActionFlags::Drawcall, "draw"},
      {ActionFlags::MeshDispatch, "mesh_dispatch"},
      {ActionFlags::Dispatch, "dispatch"},
      {ActionFlags::DispatchRay, "dispatch_rays"},
      {ActionFlags::BuildAccStruct, "build_acceleration_structure"},
      {ActionFlags::Clear, "clear"},
      {ActionFlags::Copy, "copy"},
      {ActionFlags::Resolve, "resolve"},
      {ActionFlags::GenMips, "generate_mips"},
      {ActionFlags::Present, "present"},
      {ActionFlags::CmdList, "command_list"},
      {ActionFlags::PassBoundary, "pass_boundary"},
      {ActionFlags::CommandBufferBoundary, "command_buffer_boundary"},
      {ActionFlags::PushMarker, "marker_region"},
      {ActionFlags::SetMarker, "marker"},
      {ActionFlags::PopMarker, "marker_end"},
  };
  for(const auto &k : KINDS)
    if(has(action.flags, k.flag))
      return k.name;
  return "other";
}

// An action with the indices, in the list, of what it is in.
struct Flat
{
  const ActionDescription *action;
  size_t parent;
};

const size_t NONE = ~(size_t)0;

// In the order of the capture, parents first. Not recursive, since the file decides how deep it is.
std::vector<Flat> flatten(const rdcarray<ActionDescription> &roots)
{
  std::vector<Flat> all, todo;
  for(size_t i = roots.size(); i > 0; i--)
    todo.push_back({&roots[i - 1], NONE});
  while(!todo.empty())
  {
    const Flat next = todo.back();
    todo.pop_back();
    // Not in the capture: RenderDoc can add these itself.
    if(next.action->IsFakeMarker())
      continue;
    const size_t at = all.size();
    all.push_back(next);
    const rdcarray<ActionDescription> &children = next.action->children;
    for(size_t i = children.size(); i > 0; i--)
      todo.push_back({&children[i - 1], at});
  }
  return all;
}

std::string describe(const std::vector<Flat> &all, size_t at, const SDFile &file)
{
  const ActionDescription &a = *all[at].action;
  uint32_t first = a.eventId;
  for(const APIEvent &event : a.events)
    first = std::min(first, event.eventId);

  std::string out = "{\"position\":" + std::to_string(at);
  out += ",\"event_id\":" + std::to_string(a.eventId);
  out += ",\"first_event_id\":" + std::to_string(first);
  out += ",\"action_id\":" + std::to_string(a.actionId);
  out += ",\"name\":" + quote(a.GetName(file));
  out += ",\"kind\":\"" + std::string(kind(a)) + "\"";
  out += ",\"flags\":" + std::to_string((uint32_t)a.flags);

  if(isDraw(a))
  {
    const bool indexed = has(a.flags, ActionFlags::Indexed);
    out += ",\"draw\":{\"indexed\":" + boolean(indexed);
    out += ",\"instanced\":" + boolean(has(a.flags, ActionFlags::Instanced));
    out += ",\"indirect\":" + boolean(has(a.flags, ActionFlags::Indirect));
    out += ",\"count\":" + std::to_string(a.numIndices);
    out += ",\"instances\":" + std::to_string(instancesOf(a));
    out += ",\"first_index\":" + std::to_string(a.indexOffset);
    out += ",\"base_vertex\":" + std::to_string(a.baseVertex);
    out += ",\"first_vertex\":" + std::to_string(a.vertexOffset);
    out += ",\"first_instance\":" + std::to_string(a.instanceOffset);
    out += ",\"draw_index\":" + std::to_string(a.drawIndex) + "}";
  }
  else
  {
    out += ",\"draw\":null";
  }

  if(has(a.flags, ActionFlags::Dispatch) || has(a.flags, ActionFlags::MeshDispatch) ||
     has(a.flags, ActionFlags::DispatchRay))
  {
    out += ",\"groups\":[" + std::to_string(a.dispatchDimension[0]) + "," +
           std::to_string(a.dispatchDimension[1]) + "," + std::to_string(a.dispatchDimension[2]) + "]";
  }
  else
  {
    out += ",\"groups\":null";
  }
  out += ",\"children\":" + std::to_string(a.children.size());

  // Outermost first. If there are too many, the nearest are kept.
  std::vector<size_t> parents;
  size_t omitted = 0;
  for(size_t p = all[at].parent; p != NONE; p = all[p].parent)
  {
    if(parents.size() < MAX_PARENTS)
      parents.push_back(p);
    else
      omitted++;
  }
  out += ",\"parents_omitted\":" + std::to_string(omitted) + ",\"parents\":[";
  for(size_t i = parents.size(); i > 0; i--)
  {
    const ActionDescription &p = *all[parents[i - 1]].action;
    out += i == parents.size() ? "{" : ",{";
    out += "\"event_id\":" + std::to_string(p.eventId);
    out += ",\"name\":" + quote(p.GetName(file));
    out += ",\"kind\":\"" + std::string(kind(p)) + "\"}";
  }
  return out + "]}";
}

const char *apiName(GraphicsAPI api)
{
  switch(api)
  {
    case GraphicsAPI::D3D11: return "d3d11";
    case GraphicsAPI::D3D12: return "d3d12";
    case GraphicsAPI::OpenGL: return "opengl";
    case GraphicsAPI::Vulkan: return "vulkan";
  }
  return "unknown";
}

// A capture that is open for replay.
struct Session
{
  ICaptureFile *file = RENDERDOC_OpenCaptureFile();
  IReplayController *replay = nullptr;
  rdcstr driver;
  ReplaySupport support = ReplaySupport::Unsupported;
  std::vector<Flat> all;

  Session() = default;
  Session(const Session &) = delete;
  Session &operator=(const Session &) = delete;
  ~Session()
  {
    if(replay)
      replay->Shutdown();
    file->Shutdown();
  }

  bool open(const rdcstr &path, Refusal &refused);
  bool healthy(Refusal &refused) const;
  std::string summary() const;
};

// Most of the replay API has no result of its own.
bool Session::healthy(Refusal &refused) const
{
  const ResultDetails result = replay->GetFatalErrorStatus();
  if(!result.OK())
    refused = refusal(result);
  return result.OK();
}

bool Session::open(const rdcstr &path, Refusal &refused)
{
  ResultDetails result = file->OpenFile(path, "rdc", nullptr);
  if(!result.OK())
  {
    refused = refusal(result);
    return false;
  }
  driver = file->DriverName();
  if(driver == "Image")
  {
    refused = {"not_capture", "it is an image, not a capture of a frame"};
    return false;
  }
  if(file->FindSectionByType(SectionType::FrameCapture) < 0)
  {
    refused = {"malformed", "it has no frame"};
    return false;
  }
  support = file->LocalReplaySupport();
  if(support == ReplaySupport::Unsupported)
  {
    refused = {"backend", "RenderDoc cannot replay " + std::string(driver.c_str()) + " captures on this PC"};
    return false;
  }
  // RenderDoc would write these DLLs to disk and load them, so the capture would run its own code.
  if(file->FindSectionByType(SectionType::D3D12Core) >= 0 ||
     file->FindSectionByType(SectionType::D3D12SDKLayers) >= 0)
  {
    refused = {"embedded_runtime", "it has its own D3D12 runtime DLLs, which are not run"};
    return false;
  }

  ReplayOptions options;
  rdcpair<ResultDetails, IReplayController *> opened = file->OpenCapture(options, nullptr);
  if(!opened.first.OK() || !opened.second)
  {
    refused = refusal(opened.first);
    return false;
  }
  replay = opened.second;
  if(!healthy(refused))
    return false;
  all = flatten(replay->GetRootActions());
  return true;
}

std::string Session::summary() const
{
  const APIProperties api = replay->GetAPIProperties();

  uint64_t draws = 0, instances = 0, dispatches = 0, markers = 0;
  for(const Flat &flat : all)
  {
    const ActionDescription &a = *flat.action;
    if(isDraw(a))
    {
      draws++;
      instances += instancesOf(a);
    }
    if(has(a.flags, ActionFlags::Dispatch))
      dispatches++;
    if(isMarker(a))
      markers++;
  }

  std::string out = "\"capture\":{\"driver\":" + quote(driver);
  out += ",\"api\":\"" + std::string(apiName(api.pipelineType)) + "\"";
  out += ",\"replay_api\":\"" + std::string(apiName(api.localRenderer)) + "\"";
  out += ",\"software_gpu\":" + boolean(api.vendor == GPUVendor::Software);
  out += ",\"degraded\":" + boolean(api.degraded);
  out += ",\"remote_suggested\":" + boolean(support == ReplaySupport::SuggestRemote);
  out += ",\"recorded_on\":" + quote(file->RecordedMachineIdent());
  out += ",\"actions\":" + std::to_string(all.size());
  out += ",\"draws\":" + std::to_string(draws);
  out += ",\"draw_instances\":" + std::to_string(instances);
  out += ",\"dispatches\":" + std::to_string(dispatches);
  out += ",\"markers\":" + std::to_string(markers) + "}";
  return out;
}

bool list(const Session &session, uint64_t after, uint64_t limit, bool drawsOnly, std::string &out)
{
  const SDFile &structured = session.replay->GetStructuredFile();
  const std::vector<Flat> &all = session.all;
  out = session.summary();

  // `after` counts all actions, so a cursor means the same with and without the filter.
  out += ",\"items\":[";
  uint64_t count = 0;
  size_t at = (size_t)std::min<uint64_t>(after, all.size());
  size_t next = NONE;
  for(; at < all.size(); at++)
  {
    if(drawsOnly && !isDraw(*all[at].action))
      continue;
    if(count == limit)
    {
      next = at;
      break;
    }
    out += count ? "," : "";
    out += describe(all, at, structured);
    count++;
  }
  out += "],\"next\":" + (next == NONE || limit == 0 ? "null" : std::to_string(next));
  return true;
}

struct DrawRequest
{
  uint64_t event = 0;
  std::vector<uint32_t> instances;
  uint64_t view = 0;
  bool geometry = false;
  uint64_t after = 0, limit = 0;
  uint64_t firstElement = 0, elements = 0;
  uint64_t rawBytes = 0;
  bool inputs = false;
};

// JSON has no number for these.
std::string real(double value, int digits)
{
  if(std::isnan(value))
    return "\"nan\"";
  if(std::isinf(value))
    return value > 0 ? "\"inf\"" : "\"-inf\"";
  char text[40];
  snprintf(text, sizeof(text), "%.*g", digits, value);
  return text;
}

// Enough digits to get the same float back.
std::string real(float value)
{
  return real((double)value, 9);
}

// RenderDoc prints these as ResourceId::<number>, but does not export how.
uint64_t idOf(ResourceId id)
{
  uint64_t value = 0;
  static_assert(sizeof(id) == sizeof(value), "a ResourceId is a number");
  memcpy(&value, &id, sizeof(value));
  return value;
}

std::string idOrNull(ResourceId id)
{
  return id == ResourceId() ? "null" : std::to_string(idOf(id));
}

const char *typeName(VarType type)
{
  switch(type)
  {
    case VarType::Float: return "float";
    case VarType::Double: return "double";
    case VarType::Half: return "half";
    case VarType::SInt: return "int";
    case VarType::UInt: return "uint";
    case VarType::SShort: return "short";
    case VarType::UShort: return "ushort";
    case VarType::SLong: return "long";
    case VarType::ULong: return "ulong";
    case VarType::SByte: return "byte";
    case VarType::UByte: return "ubyte";
    case VarType::Bool: return "bool";
    case VarType::Enum: return "enum";
    case VarType::Struct: return "struct";
    case VarType::GPUPointer: return "pointer";
    case VarType::ConstantBlock:
    case VarType::ReadOnlyResource:
    case VarType::ReadWriteResource:
    case VarType::Sampler: return "resource";
    default: return "unknown";
  }
}

const char *stageName(ShaderStage stage)
{
  switch(stage)
  {
    case ShaderStage::Vertex: return "vertex";
    case ShaderStage::Hull: return "hull";
    case ShaderStage::Domain: return "domain";
    case ShaderStage::Geometry: return "geometry";
    case ShaderStage::Pixel: return "pixel";
    default: return "other";
  }
}

const char *topologyName(Topology topology)
{
  switch(topology)
  {
    case Topology::PointList: return "point_list";
    case Topology::LineList: return "line_list";
    case Topology::LineStrip: return "line_strip";
    case Topology::LineLoop: return "line_loop";
    case Topology::TriangleList: return "triangle_list";
    case Topology::TriangleStrip: return "triangle_strip";
    case Topology::TriangleFan: return "triangle_fan";
    case Topology::LineList_Adj: return "line_list_adjacency";
    case Topology::LineStrip_Adj: return "line_strip_adjacency";
    case Topology::TriangleList_Adj: return "triangle_list_adjacency";
    case Topology::TriangleStrip_Adj: return "triangle_strip_adjacency";
    default: return "unknown";
  }
}

const char *builtinName(ShaderBuiltin builtin)
{
  switch(builtin)
  {
    case ShaderBuiltin::Undefined: return "null";
    case ShaderBuiltin::Position: return "\"position\"";
    case ShaderBuiltin::PointSize: return "\"point_size\"";
    case ShaderBuiltin::ClipDistance: return "\"clip_distance\"";
    case ShaderBuiltin::CullDistance: return "\"cull_distance\"";
    case ShaderBuiltin::RTIndex: return "\"render_target_index\"";
    case ShaderBuiltin::ViewportIndex: return "\"viewport_index\"";
    default: return "\"other\"";
  }
}

// One output of a shader, where RenderDoc stores it in a vertex.
struct Column
{
  const SigParameter *signature;
  uint32_t components, size;
  uint64_t offset;
};

// The layout is not part of MeshFormat. This is how RenderDoc's own mesh view works it out.
std::vector<Column> columnsOf(const ShaderReflection &shader, const PipeState &pipe,
                              MeshDataStage stage, uint64_t &size)
{
  const uint32_t stream = (uint32_t)std::max(pipe.GetRasterizedStream(), 0);
  std::vector<Column> columns;
  for(const SigParameter &signature : shader.outputSignature)
  {
    if(stage == MeshDataStage::GSOut && signature.stream != stream)
      continue;
    const bool position = signature.systemValue == ShaderBuiltin::Position;
    const Column column = {&signature, position ? 4u : signature.compCount,
                           VarTypeByteSize(signature.varType) > 4 ? 8u : 4u, 0};
    // The position comes first, and the others keep their order.
    columns.insert(position ? columns.begin() : columns.end(), column);
  }
  size = 0;
  for(Column &column : columns)
  {
    if(pipe.HasAlignedPostVSData(stage) && column.components > 1)
    {
      const uint64_t align = (column.components == 2 ? 2 : 4) * column.size;
      size = (size + align - 1) / align * align;
    }
    column.offset = size;
    size += (uint64_t)column.components * column.size;
  }
  return columns;
}

template <typename T>
T load(const byte *data)
{
  T value;
  memcpy(&value, data, sizeof(value));
  return value;
}

// Outputs narrower than 32 bits are stored with 32.
std::string component(VarType type, const byte *data)
{
  switch(type)
  {
    case VarType::Double: return real(load<double>(data), 17);
    case VarType::SLong: return std::to_string(load<int64_t>(data));
    case VarType::ULong:
    case VarType::GPUPointer: return std::to_string(load<uint64_t>(data));
    case VarType::SInt:
    case VarType::SShort:
    case VarType::SByte: return std::to_string(load<int32_t>(data));
    case VarType::UInt:
    case VarType::UShort:
    case VarType::UByte:
    case VarType::Bool:
    case VarType::Enum: return std::to_string(load<uint32_t>(data));
    default: return real(load<float>(data));
  }
}

const char *inputType(const ResourceFormat &format)
{
  const uint32_t width = format.compByteWidth;
  if(format.Special() || format.compCount < 1 || format.compCount > 4)
    return nullptr;
  switch(format.compType)
  {
    case CompType::Float: return width == 2 ? "half" : width == 4 ? "float" : width == 8 ? "double" : nullptr;
    case CompType::UNorm: return width == 1 || width == 2 ? "unorm" : nullptr;
    case CompType::SNorm: return width == 1 || width == 2 ? "snorm" : nullptr;
    case CompType::UInt: return width == 1 || width == 2 || width == 4 ? "uint" : nullptr;
    case CompType::SInt: return width == 1 || width == 2 || width == 4 ? "int" : nullptr;
    case CompType::UScaled: return width == 1 || width == 2 ? "uscaled" : nullptr;
    case CompType::SScaled: return width == 1 || width == 2 ? "sscaled" : nullptr;
    default: return nullptr;
  }
}

// As the shader gets it. Only for formats that have an `inputType`.
std::string inputComponent(const ResourceFormat &format, const byte *data)
{
  const uint32_t width = format.compByteWidth;
  if(format.compType == CompType::Float)
    return width == 2   ? real(RENDERDOC_HalfToFloat(load<uint16_t>(data)))
           : width == 4 ? real(load<float>(data))
                        : real(load<double>(data), 17);
  const uint32_t u = width == 1 ? load<uint8_t>(data) : width == 2 ? load<uint16_t>(data) : load<uint32_t>(data);
  const int32_t s = width == 1 ? load<int8_t>(data) : width == 2 ? load<int16_t>(data) : load<int32_t>(data);
  switch(format.compType)
  {
    case CompType::UNorm: return real((float)u / (width == 1 ? 255.0f : 65535.0f));
    case CompType::SNorm: return real(std::max((float)s / (width == 1 ? 127.0f : 32767.0f), -1.0f));
    case CompType::SInt:
    case CompType::SScaled: return std::to_string(s);
    default: return std::to_string(u);
  }
}

// Of all inputs of a vertex that are written out.
uint64_t inputBytes(const PipeState &pipe)
{
  uint64_t size = 16;
  for(const VertexInputAttribute &attribute : pipe.GetVertexInputs())
    size += inputType(attribute.format) ? (uint64_t)attribute.format.compCount * 4 : 4;
  return size;
}

// What the input assembler read for the places [after, after + count) of an instance. `vertices` has
// what the shader made of the same places.
bool inputs(const Session &session, const ActionDescription &action, uint32_t instance, uint64_t after,
            const std::vector<size_t> &vertices, std::string &out, Refusal &refused)
{
  IReplayController *replay = session.replay;
  const PipeState &pipe = replay->GetPipelineState();
  const size_t count = vertices.size();
  const std::string where = "instance " + std::to_string(instance) + ": ";

  std::vector<int64_t> indices(count);
  if(has(action.flags, ActionFlags::Indexed) && count != 0)
  {
    const BoundVBuffer buffer = pipe.GetIBuffer();
    const uint64_t width = buffer.byteStride;
    bytebuf data;
    if((width == 1 || width == 2 || width == 4) && buffer.resourceId != ResourceId())
      data = replay->GetBufferData(buffer.resourceId, buffer.byteOffset + (action.indexOffset + after) * width,
                                   count * width);
    if(!session.healthy(refused))
      return false;
    if(data.empty() || data.size() < count * width)
    {
      refused = {"mesh_data", where + "the indices of its inputs cannot be read"};
      return false;
    }
    for(size_t i = 0; i < count; i++)
    {
      uint32_t index = 0;
      memcpy(&index, data.data() + i * width, (size_t)width);
      indices[i] = (int64_t)index + action.baseVertex;
    }
  }
  else
  {
    for(size_t i = 0; i < count; i++)
      indices[i] = (int64_t)(action.vertexOffset + after + i);
  }

  const rdcarray<VertexInputAttribute> attributes = pipe.GetVertexInputs();
  const rdcarray<BoundVBuffer> buffers = pipe.GetVBuffers();
  // For each attribute and place. Empty for what is past the end of the buffer.
  std::vector<std::vector<std::string>> values(attributes.size(), std::vector<std::string>(count));
  out += ",\"vsin\":{\"attributes\":[";
  for(size_t a = 0; a < attributes.size(); a++)
  {
    const VertexInputAttribute &attribute = attributes[a];
    const ResourceFormat &format = attribute.format;
    const char *type = inputType(format);
    out += a ? ",{" : "{";
    out += "\"name\":" + quote(attribute.name);
    out += ",\"type\":" + (type ? "\"" + std::string(type) + "\"" : std::string("null"));
    out += ",\"components\":" + std::to_string(type ? format.compCount : 0);
    out += ",\"used\":" + boolean(attribute.used);
    out += ",\"per_instance\":" + boolean(attribute.perInstance);
    const bool bound = !attribute.genericEnabled && attribute.vertexBuffer >= 0 &&
                       (size_t)attribute.vertexBuffer < buffers.size() &&
                       buffers[attribute.vertexBuffer].resourceId != ResourceId();
    const BoundVBuffer buffer = bound ? buffers[attribute.vertexBuffer] : BoundVBuffer();
    out += ",\"buffer\":" + idOrNull(buffer.resourceId);
    out += ",\"byte_offset\":" + std::to_string(bound ? buffer.byteOffset + attribute.byteOffset : 0);
    out += ",\"byte_stride\":" + std::to_string(buffer.byteStride) + "}";
    if(!type || !bound)
      continue;

    // The record for each place. A rate of 0 is one for all instances.
    std::vector<int64_t> records = indices;
    if(attribute.perInstance)
      std::fill(records.begin(), records.end(),
                (int64_t)action.instanceOffset +
                    (attribute.instanceRate > 0 ? instance / (uint32_t)attribute.instanceRate : 0));
    std::vector<int64_t> wanted;
    for(size_t i = 0; i < count; i++)
      if(vertices[i] != NONE && records[i] >= 0)
        wanted.push_back(records[i]);
    std::sort(wanted.begin(), wanted.end());
    wanted.erase(std::unique(wanted.begin(), wanted.end()), wanted.end());
    const uint64_t size = (uint64_t)format.compCount * format.compByteWidth;
    std::vector<std::string> read(wanted.size());
    for(size_t from = 0; from < wanted.size();)
    {
      size_t to = from + 1;
      while(to < wanted.size() && (uint64_t)(wanted[to] - wanted[to - 1]) * buffer.byteStride <= MAX_GAP)
        to++;
      const uint64_t begin = (uint64_t)wanted[from] * buffer.byteStride + attribute.byteOffset;
      uint64_t length = (uint64_t)(wanted[to - 1] - wanted[from]) * buffer.byteStride + size;
      length = begin < buffer.byteSize ? std::min(length, buffer.byteSize - begin) : 0;
      bytebuf data;
      if(length != 0)
        data = replay->GetBufferData(buffer.resourceId, buffer.byteOffset + begin, length);
      if(!session.healthy(refused))
        return false;
      for(size_t i = from; i < to; i++)
      {
        const uint64_t at = (uint64_t)(wanted[i] - wanted[from]) * buffer.byteStride;
        if(at + size > data.size())
          continue;
        for(uint32_t c = 0; c < format.compCount; c++)
        {
          // Stored as blue, green, red.
          const uint32_t stored = format.BGRAOrder() && c < 3 ? 2 - c : c;
          read[i] += (c ? "," : "[") +
                     inputComponent(format, data.data() + at + (uint64_t)stored * format.compByteWidth);
        }
        read[i] += "]";
      }
      from = to;
    }
    for(size_t i = 0; i < count; i++)
      if(vertices[i] != NONE && records[i] >= 0)
        values[a][i] = read[std::lower_bound(wanted.begin(), wanted.end(), records[i]) - wanted.begin()];
  }

  out += "],\"vertices\":[";
  for(size_t i = 0; i < count; i++)
  {
    out += i ? ",{" : "{";
    out += "\"element\":" + std::to_string(after + i);
    if(vertices[i] == NONE)
    {
      out += ",\"index\":null,\"values\":[]}";
      continue;
    }
    out += ",\"index\":" + std::to_string(indices[i]) + ",\"values\":[";
    for(size_t a = 0; a < attributes.size(); a++)
      out += (a ? "," : "") + (values[a][i].empty() ? "null" : values[a][i]);
    out += "]}";
  }
  out += "]}";
  return true;
}

bool mesh(const Session &session, const DrawRequest &request, const ActionDescription &action,
          uint32_t instance, std::string &out, Refusal &refused)
{
  IReplayController *replay = session.replay;
  const PipeState &pipe = replay->GetPipelineState();
  const MeshDataStage stage = request.geometry ? MeshDataStage::GSOut : MeshDataStage::VSOut;
  const MeshFormat format = replay->GetPostVSData(instance, (uint32_t)request.view, stage);
  if(!session.healthy(refused))
    return false;
  const std::string where = "instance " + std::to_string(instance) + ": ";
  if(format.vertexResourceId == ResourceId())
  {
    refused = {"mesh_data", where + (format.status.empty() ? "RenderDoc has no vertices for it"
                                                           : std::string(format.status.c_str()))};
    return false;
  }

  const ShaderReflection *shader =
      pipe.GetShaderReflection(request.geometry ? ShaderStage::Geometry : ShaderStage::Vertex);
  uint64_t size = 0;
  std::vector<Column> columns;
  if(shader)
    columns = columnsOf(*shader, pipe, stage, size);
  const uint64_t stride = format.vertexByteStride;
  const uint64_t budget = MAX_MESH_BYTES / request.instances.size();
  if(columns.empty() || size > stride || stride > budget)
  {
    refused = {"mesh_data", where + "the outputs of the shader do not match a vertex of " +
                                std::to_string(stride) + " bytes"};
    return false;
  }

  const uint64_t total = format.numIndices;
  const uint64_t after = std::min(request.after, total);
  const uint64_t each = stride + (request.inputs ? inputBytes(pipe) : 0);
  if(each > budget)
  {
    refused = {"mesh_data", where + "its vertices are too large"};
    return false;
  }
  // Otherwise the places of the two are not the same.
  if(request.inputs && total != action.numIndices)
  {
    refused = {"mesh_data", where + "the shader has " + std::to_string(total) + " vertices for " +
                                std::to_string(action.numIndices) + " inputs"};
    return false;
  }
  const uint64_t count = std::min({total - after, request.limit, budget / each});

  // The vertex for each place in the draw, or NONE where a strip starts again.
  std::vector<size_t> vertices((size_t)count);
  const uint64_t width = format.indexResourceId == ResourceId() ? 0 : format.indexByteStride;
  if(width != 0 && count != 0)
  {
    const bytebuf data =
        replay->GetBufferData(format.indexResourceId, format.indexByteOffset + after * width, count * width);
    if(!session.healthy(refused))
      return false;
    if((width != 1 && width != 2 && width != 4) || data.size() < count * width)
    {
      refused = {"mesh_data", where + "its indices cannot be read"};
      return false;
    }
    const uint32_t restart = pipe.GetRestartIndex() & (uint32_t)((1ull << (8 * width)) - 1);
    for(size_t i = 0; i < count; i++)
    {
      uint32_t index = 0;
      memcpy(&index, data.data() + i * width, (size_t)width);
      const int64_t vertex = (int64_t)index + format.baseVertex;
      if(pipe.IsRestartEnabled() && index == restart)
        vertices[i] = NONE;
      else if(vertex >= 0)
        vertices[i] = (size_t)vertex;
      else
      {
        refused = {"mesh_data", where + "it has an index before its first vertex"};
        return false;
      }
    }
  }
  else
  {
    for(size_t i = 0; i < count; i++)
      vertices[i] = (size_t)after + i;
  }

  // Each vertex is read once, with its neighbours.
  std::vector<size_t> wanted;
  for(size_t vertex : vertices)
    if(vertex != NONE)
      wanted.push_back(vertex);
  std::sort(wanted.begin(), wanted.end());
  wanted.erase(std::unique(wanted.begin(), wanted.end()), wanted.end());
  std::vector<byte> read(wanted.size() * (size_t)stride);
  for(size_t from = 0; from < wanted.size();)
  {
    size_t to = from + 1;
    while(to < wanted.size() && (wanted[to] - wanted[to - 1] - 1) * stride <= MAX_GAP)
      to++;
    const uint64_t length = (wanted[to - 1] - wanted[from] + 1) * stride;
    const uint64_t offset = wanted[from] * stride;
    bytebuf data;
    if(offset <= format.vertexByteSize && length <= format.vertexByteSize - offset)
      data = replay->GetBufferData(format.vertexResourceId, format.vertexByteOffset + offset, length);
    if(!session.healthy(refused))
      return false;
    if(data.size() < length)
    {
      refused = {"mesh_data", where + "its vertices cannot be read"};
      return false;
    }
    for(size_t i = from; i < to; i++)
      memcpy(&read[i * (size_t)stride], data.data() + (wanted[i] - wanted[from]) * stride, (size_t)stride);
    from = to;
  }

  out += "{\"event_id\":" + std::to_string(request.event);
  out += ",\"instance\":" + std::to_string(instance);
  out += ",\"view\":" + std::to_string(request.view);
  out += ",\"stage\":\"" + std::string(request.geometry ? "gs" : "vs") + "\"";
  out += ",\"topology\":\"" + std::string(topologyName(format.topology)) + "\"";
  out += ",\"vertex_count\":" + std::to_string(total);
  out += ",\"attributes\":[";
  for(size_t i = 0; i < columns.size(); i++)
  {
    const SigParameter &signature = *columns[i].signature;
    out += i ? ",{" : "{";
    out += "\"name\":" + quote(signature.varName.empty() ? signature.semanticName : signature.varName);
    out += ",\"semantic_index\":" + std::to_string(signature.semanticIndex);
    out += ",\"system_value\":" + std::string(builtinName(signature.systemValue));
    out += ",\"type\":\"" + std::string(typeName(signature.varType)) + "\"";
    out += ",\"components\":" + std::to_string(columns[i].components) + "}";
  }
  out += "],\"vertices\":[";
  for(size_t i = 0; i < count; i++)
  {
    out += i ? ",{" : "{";
    out += "\"element\":" + std::to_string(after + i);
    if(vertices[i] == NONE)
    {
      out += ",\"vertex\":null,\"values\":[]}";
      continue;
    }
    out += ",\"vertex\":" + std::to_string(vertices[i]) + ",\"values\":[";
    const size_t at = std::lower_bound(wanted.begin(), wanted.end(), vertices[i]) - wanted.begin();
    const byte *vertex = &read[at * (size_t)stride];
    for(size_t k = 0; k < columns.size(); k++)
    {
      out += k ? ",[" : "[";
      for(uint32_t c = 0; c < columns[k].components; c++)
      {
        out += c ? "," : "";
        out += component(columns[k].signature->varType,
                         vertex + columns[k].offset + (uint64_t)c * columns[k].size);
      }
      out += "]";
    }
    out += "]}";
  }
  const bool more = request.limit != 0 && after + count < total;
  out += "],\"next\":" + (more ? std::to_string(after + count) : "null");
  if(request.inputs && !inputs(session, action, instance, after, vertices, out, refused))
    return false;
  out += "}";
  return true;
}

// How many values a block has with all its arrays, or more than MAX_REFLECTED.
uint64_t reflected(const rdcarray<ShaderConstant> &constants, size_t depth = 0)
{
  uint64_t count = 0;
  for(const ShaderConstant &constant : constants)
  {
    uint64_t each = 1;
    if(!constant.type.members.empty())
      each += depth == 32 ? MAX_REFLECTED : reflected(constant.type.members, depth + 1);
    count += each * std::max(constant.type.elements, 1u);
    if(count > MAX_REFLECTED)
      return MAX_REFLECTED + 1;
  }
  return count;
}

std::string constant(const ShaderVariable &variable, size_t at)
{
  const ShaderValue &value = variable.value;
  switch(variable.type)
  {
    case VarType::Float: return real(value.f32v[at]);
    case VarType::Double: return real(value.f64v[at], 17);
    case VarType::Half: return real((float)value.f16v[at]);
    case VarType::SInt: return std::to_string(value.s32v[at]);
    case VarType::SShort: return std::to_string(value.s16v[at]);
    case VarType::UShort: return std::to_string(value.u16v[at]);
    case VarType::SLong: return std::to_string(value.s64v[at]);
    case VarType::ULong:
    case VarType::GPUPointer: return std::to_string(value.u64v[at]);
    case VarType::SByte: return std::to_string((int)value.s8v[at]);
    case VarType::UByte: return std::to_string((unsigned)value.u8v[at]);
    default: return std::to_string(value.u32v[at]);
  }
}

// `left` is how many more variables the answer can have. Only the outermost array on the way to a
// variable starts at the element that was asked for, since that is the one that is per instance.
void describe(const ShaderVariable &variable, const DrawRequest &request, size_t depth, bool inArray,
              size_t &left, std::string &out)
{
  left--;
  const bool isMatrix = variable.rows > 1 && variable.columns > 1;
  out += "{\"name\":" + quote(variable.name);
  out += ",\"type\":\"" + std::string(typeName(variable.type)) + "\"";
  out += ",\"rows\":" + std::to_string(variable.rows);
  out += ",\"columns\":" + std::to_string(variable.columns);
  out += ",\"row_major\":" + (isMatrix ? boolean(variable.RowMajor()) : std::string("null"));

  // In rows, whichever way the matrix is stored. Nothing if it is past the end of the buffer.
  const size_t count = (size_t)variable.rows * variable.columns;
  const bool truncated = ((uint32_t)variable.flags & (uint32_t)ShaderVariableFlags::Truncated) != 0;
  const std::string type = typeName(variable.type);
  if(count == 0 || count > 16 || truncated || type == "resource" || type == "unknown" || type == "struct")
  {
    out += ",\"values\":null";
  }
  else
  {
    out += ",\"values\":[";
    for(size_t i = 0; i < count; i++)
      out += (i ? "," : "") + constant(variable, i);
    out += "]";
  }

  const size_t size = variable.members.size();
  const bool isArray = size != 0 && variable.members[0].name == variable.name + "[0]";
  size_t at = isArray && !inArray ? (size_t)std::min<uint64_t>(request.firstElement, size) : 0;
  const size_t end = isArray ? at + (size_t)std::min<uint64_t>(request.elements, size - at) : size;
  out += ",\"elements\":" + (isArray ? std::to_string(size) : std::string("null"));
  out += ",\"members\":[";
  size_t shown = 0;
  for(; at < end && depth + 1 < MAX_DEPTH && left != 0; at++, shown++)
  {
    out += shown ? "," : "";
    describe(variable.members[at], request, depth + 1, inArray || isArray, left, out);
  }
  out += "],\"members_omitted\":" + std::to_string(size - shown) + "}";
}

std::string hex(const bytebuf &data, size_t most)
{
  static const char DIGITS[] = "0123456789abcdef";
  std::string out;
  for(size_t i = 0; i < std::min((size_t)data.size(), most); i++)
  {
    out += DIGITS[data[i] >> 4];
    out += DIGITS[data[i] & 15];
  }
  return out;
}

// `used` is null for a block that the shader declares and nothing is known to be bound to.
bool block(const Session &session, const DrawRequest &request, const ShaderReflection &shader,
           ShaderStage stage, uint32_t slot, const UsedDescriptor *used, size_t &left, std::string &out,
           Refusal &refused)
{
  IReplayController *replay = session.replay;
  const PipeState &pipe = replay->GetPipelineState();
  const ConstantBlock &declared = shader.constantBlocks[slot];
  const Descriptor descriptor = used ? used->descriptor : Descriptor();
  const bool bound = descriptor.resource != ResourceId();
  // The binding can be larger than the block, and the block than the binding.
  const uint64_t length =
      !bound ? 0
             : declared.byteSize ? std::min<uint64_t>(descriptor.byteSize, declared.byteSize)
                                 : descriptor.byteSize;

  const char *undecoded = nullptr;
  rdcarray<ShaderVariable> variables;
  if(!bound && declared.bufferBacked)
    undecoded = "unbound";
  else if(declared.variables.empty())
    undecoded = "no_reflection";
  else if(length > MAX_BLOCK_BYTES || reflected(declared.variables) > MAX_REFLECTED)
    undecoded = "too_large";
  else
    variables = replay->GetCBufferVariableContents(pipe.GetGraphicsPipelineObject(), shader.resourceId,
                                                   stage, pipe.GetShaderEntryPoint(stage), slot,
                                                   descriptor.resource, descriptor.byteOffset, length);
  if(!session.healthy(refused))
    return false;
  if(!undecoded && variables.empty())
    undecoded = "no_reflection";

  out += "{\"stage\":\"" + std::string(stageName(stage)) + "\"";
  out += ",\"shader\":" + std::to_string(idOf(shader.resourceId));
  out += ",\"slot\":" + std::to_string(slot);
  out += ",\"name\":" + quote(declared.name);
  out += ",\"register\":" + std::to_string(declared.fixedBindNumber);
  out += ",\"space\":" + std::to_string(declared.fixedBindSetOrSpace);
  out += ",\"array_element\":" + std::to_string(used ? used->access.arrayElement : 0);
  out += ",\"used\":" + boolean(used && !used->access.staticallyUnused);
  out += ",\"buffer\":" + idOrNull(descriptor.resource);
  out += ",\"byte_offset\":" + std::to_string(bound ? descriptor.byteOffset : 0);
  out += ",\"declared_bytes\":" + std::to_string(declared.byteSize);
  out += ",\"undecoded\":" + (undecoded ? "\"" + std::string(undecoded) + "\"" : std::string("null"));
  out += ",\"variables\":[";
  size_t shown = 0;
  for(; shown < variables.size() && left != 0; shown++)
  {
    out += shown ? "," : "";
    describe(variables[shown], request, 0, false, left, out);
  }
  out += "],\"variables_omitted\":" + std::to_string(variables.size() - shown);

  const uint64_t most = undecoded ? std::max(request.rawBytes, FALLBACK_RAW_BYTES) : request.rawBytes;
  const uint64_t size = std::min(length, most);
  if(size != 0)
  {
    const bytebuf data = replay->GetBufferData(descriptor.resource, descriptor.byteOffset, size);
    if(!session.healthy(refused))
      return false;
    out += ",\"raw\":{\"hex\":\"" + hex(data, (size_t)size) + "\"";
    out += ",\"truncated\":" + boolean(length > size) + "}}";
  }
  else
  {
    out += ",\"raw\":null}";
  }
  return true;
}

bool constants(const Session &session, const DrawRequest &request, std::string &out, Refusal &refused)
{
  const PipeState &pipe = session.replay->GetPipelineState();
  size_t count = 0, omitted = 0, left = MAX_VARIABLES;
  out += ",\"constants\":[";
  for(ShaderStage stage : {ShaderStage::Vertex, ShaderStage::Hull, ShaderStage::Domain,
                           ShaderStage::Geometry, ShaderStage::Pixel})
  {
    const ShaderReflection *shader = pipe.GetShaderReflection(stage);
    if(!shader)
      continue;
    const rdcarray<UsedDescriptor> used = pipe.GetConstantBlocks(stage);
    for(uint32_t slot = 0; slot < shader->constantBlocks.size(); slot++)
    {
      std::vector<const UsedDescriptor *> bindings;
      for(const UsedDescriptor &descriptor : used)
        if(descriptor.access.index == slot)
          bindings.push_back(&descriptor);
      if(bindings.empty())
        bindings.push_back(nullptr);
      for(const UsedDescriptor *binding : bindings)
      {
        if(count == MAX_BLOCKS)
        {
          omitted++;
          continue;
        }
        out += count ? "," : "";
        if(!block(session, request, *shader, stage, slot, binding, left, out, refused))
          return false;
        count++;
      }
    }
  }
  out += "],\"constants_omitted\":" + std::to_string(omitted);
  return true;
}

// Those that are set. There is no count that all APIs have, but the rest are empty.
std::string viewports(const PipeState &pipe)
{
  std::string out = ",\"viewports\":[";
  bool first = true;
  for(uint32_t i = 0; i < MAX_VIEWPORTS; i++)
  {
    const Viewport viewport = pipe.GetViewport(i);
    if(viewport.width == 0 && viewport.height == 0)
      continue;
    const Scissor scissor = pipe.GetScissor(i);
    out += first ? "{" : ",{";
    first = false;
    out += "\"index\":" + std::to_string(i);
    out += ",\"enabled\":" + boolean(viewport.enabled);
    out += ",\"x\":" + real(viewport.x) + ",\"y\":" + real(viewport.y);
    out += ",\"width\":" + real(viewport.width) + ",\"height\":" + real(viewport.height);
    out += ",\"min_depth\":" + real(viewport.minDepth) + ",\"max_depth\":" + real(viewport.maxDepth);
    out += ",\"scissor\":{\"enabled\":" + boolean(scissor.enabled);
    out += ",\"x\":" + std::to_string(scissor.x) + ",\"y\":" + std::to_string(scissor.y);
    out += ",\"width\":" + std::to_string(scissor.width);
    out += ",\"height\":" + std::to_string(scissor.height) + "}}";
  }
  return out + "]";
}

// Finds a draw that has vertices.
bool find(const Session &session, uint64_t id, size_t &at, Refusal &refused)
{
  at = 0;
  while(at < session.all.size() && session.all[at].action->eventId != id)
    at++;
  const std::string event = "event " + std::to_string(id);
  if(at == session.all.size())
  {
    refused = {"no_event", "no action has the " + event};
    return false;
  }
  const ActionDescription &action = *session.all[at].action;
  if(!isDraw(action))
  {
    refused = {"not_draw", event + " is of the kind " + kind(action) + ", not a draw"};
    return false;
  }
  if(has(action.flags, ActionFlags::MeshDispatch))
  {
    refused = {"mesh_shader", event + " is drawn with mesh shaders"};
    return false;
  }
  return true;
}

// Replays up to a draw, and with it.
bool seek(const Session &session, uint64_t id, Refusal &refused)
{
  session.replay->SetFrameEvent((uint32_t)id, true);
  if(!session.healthy(refused))
    return false;
  if(session.replay->GetPipelineState().IsTessellationEnabled())
  {
    refused = {"tessellation", "event " + std::to_string(id) + " is drawn with tessellation"};
    return false;
  }
  return true;
}

bool draw(const Session &session, const DrawRequest &request, std::string &out, Refusal &refused)
{
  size_t at = 0;
  if(!find(session, request.event, at, refused))
    return false;
  const std::string event = "event " + std::to_string(request.event);
  const ActionDescription &action = *session.all[at].action;
  for(uint32_t instance : request.instances)
  {
    if(instance >= instancesOf(action))
    {
      refused = {"instance_range", event + " has " + std::to_string(instancesOf(action)) +
                                       " instances, and no instance " + std::to_string(instance)};
      return false;
    }
  }

  if(!seek(session, request.event, refused))
    return false;
  const PipeState &pipe = session.replay->GetPipelineState();
  if(request.view >= pipe.MultiviewBroadcastCount())
  {
    refused = {"view_range", event + " has " + std::to_string(pipe.MultiviewBroadcastCount()) +
                                 " views, and no view " + std::to_string(request.view)};
    return false;
  }
  if(request.geometry && pipe.GetShader(ShaderStage::Geometry) == ResourceId())
  {
    refused = {"stage_missing", event + " has no geometry shader"};
    return false;
  }

  out = session.summary();
  out += ",\"action\":" + describe(session.all, at, session.replay->GetStructuredFile());
  out += viewports(pipe);
  // Before the mesh, since that is made with draws of its own.
  if(!constants(session, request, out, refused))
    return false;
  out += ",\"meshes\":[";
  for(size_t i = 0; i < request.instances.size(); i++)
  {
    out += i ? "," : "";
    if(!mesh(session, request, action, request.instances[i], out, refused))
      return false;
  }
  out += "]";
  return true;
}

struct PixelRequest
{
  uint64_t event = 0, x = 0, y = 0, slot = 0;
};

// From the one that gets least far to the one that gets furthest.
enum Visibility
{
  NotSubmitted,
  Clipped,
  ShaderDiscarded,
  DepthRejected,
  StencilRejected,
  Visible,
  VisibilityCount
};

const char *const VISIBILITIES[VisibilityCount] = {"not_submitted",  "clipped",
                                                   "shader_discarded", "depth_rejected",
                                                   "stencil_rejected", "visible"};

// `failed` gets each test that RenderDoc has as failed. The first of them in the order that RenderDoc
// tries them decides.
Visibility classify(const PixelModification &m, std::string &failed)
{
  const struct
  {
    bool failed;
    const char *name;
    Visibility visibility;
  } TESTS[] = {
      {m.predicationSkipped, "predication", NotSubmitted},
      {m.sampleMasked, "sample_mask", Clipped},
      {m.backfaceCulled, "backface_cull", Clipped},
      {m.depthClipped, "depth_clip", Clipped},
      {m.viewClipped, "viewport", Clipped},
      {m.scissorClipped, "scissor", Clipped},
      {m.shaderDiscarded, "shader_discard", ShaderDiscarded},
      {m.depthBoundsFailed, "depth_bounds", DepthRejected},
      {m.depthTestFailed, "depth_test", DepthRejected},
      {m.stencilTestFailed, "stencil_test", StencilRejected},
  };
  Visibility visibility = Visible;
  for(const auto &test : TESTS)
  {
    if(!test.failed)
      continue;
    if(visibility == Visible)
      visibility = test.visibility;
    failed += failed.empty() ? "\"" : ",\"";
    failed += std::string(test.name) + "\"";
  }
  return visibility;
}

// What PixelHistory goes through.
bool writes(ResourceUsage usage)
{
  switch(usage)
  {
    case ResourceUsage::ColorTarget:
    case ResourceUsage::DepthStencilTarget:
    case ResourceUsage::StreamOut:
    case ResourceUsage::Clear:
    case ResourceUsage::Discard:
    case ResourceUsage::GenMips:
    case ResourceUsage::Resolve:
    case ResourceUsage::ResolveDst:
    case ResourceUsage::Copy:
    case ResourceUsage::CopyDst: return true;
    default: return usage >= ResourceUsage::VS_RWResource && usage <= ResourceUsage::All_RWResource;
  }
}

// Whether the draw has a color for the slot, and the blend state lets it through.
bool writesColor(const PipeState &pipe, const D3D11Pipe::State &state, uint32_t slot)
{
  const D3D11Pipe::BlendState &blend = state.outputMerger.blendState;
  const size_t at = blend.independentBlend ? slot : 0;
  if(at < blend.blends.size() && (blend.blends[at].writeMask & 0xf) == 0)
    return false;
  const ShaderReflection *shader = pipe.GetShaderReflection(ShaderStage::Pixel);
  if(!shader)
    return false;
  for(const SigParameter &output : shader->outputSignature)
    if(output.systemValue == ShaderBuiltin::ColorOutput && output.semanticIndex == slot)
      return true;
  return false;
}

// RenderDoc tries the stencil test for a whole draw at once. It is the same for all its fragments at a
// pixel unless they change the stencil buffer, or face to different sides.
bool stencilVaries(const D3D11Pipe::State &state)
{
  const D3D11Pipe::DepthStencilState &depth = state.outputMerger.depthStencilState;
  if(!depth.stencilEnable || state.outputMerger.depthTarget.resource == ResourceId())
    return false;
  const StencilFace &front = depth.frontFace, &back = depth.backFace;
  if(front.function == CompareFunction::AlwaysTrue && back.function == CompareFunction::AlwaysTrue)
    return false;
  const auto keeps = [](const StencilFace &face) {
    return face.writeMask == 0 ||
           (face.failOperation == StencilOperation::Keep &&
            face.depthFailOperation == StencilOperation::Keep &&
            face.passOperation == StencilOperation::Keep);
  };
  return front.function != back.function || !keeps(front) || !keeps(back);
}

bool pixel(const Session &session, const PixelRequest &request, std::string &out, Refusal &refused)
{
  size_t at = 0;
  if(!find(session, request.event, at, refused))
    return false;
  const std::string event = "event " + std::to_string(request.event);
  const ActionDescription &action = *session.all[at].action;
  IReplayController *replay = session.replay;
  // An empty history only means that nothing was drawn there if the backend leaves out nothing else.
  // That is known of the one of D3D11.
  const APIProperties api = replay->GetAPIProperties();
  if(!api.pixelHistory || api.pipelineType != GraphicsAPI::D3D11)
  {
    refused = {"pixel_backend", std::string("the history of a pixel is not read from ") +
                                    apiName(api.pipelineType) + " captures"};
    return false;
  }
  if(!seek(session, request.event, refused))
    return false;
  const PipeState &pipe = replay->GetPipelineState();
  const D3D11Pipe::State &state = *replay->GetD3D11PipelineState();

  // PixelHistory has an empty answer for all that it cannot do, which would look like a pixel that
  // nothing was drawn to. So all of that is refused before.
  const std::string slot = "the color target " + std::to_string(request.slot) + " of " + event;
  const rdcarray<Descriptor> targets = pipe.GetOutputTargets();
  if(request.slot >= targets.size() || targets[(size_t)request.slot].resource == ResourceId())
  {
    refused = {"target_missing", slot + " is not bound"};
    return false;
  }
  const Descriptor target = targets[(size_t)request.slot];
  if(!writesColor(pipe, state, (uint32_t)request.slot))
  {
    refused = {"target_unwritten", slot + " gets no color from it"};
    return false;
  }
  const rdcarray<TextureDescription> textures = replay->GetTextures();
  const TextureDescription *texture = nullptr;
  for(const TextureDescription &t : textures)
    if(t.resourceId == target.resource)
      texture = &t;
  if(!texture || texture->dimension != 2 || texture->msSamp > 1 || target.numSlices > 1 ||
     target.firstMip >= texture->mips || target.firstSlice >= texture->arraysize)
  {
    refused = {"target_unsupported", slot + " is not a single 2D image with one sample per pixel"};
    return false;
  }
  const uint32_t width = std::max(texture->width >> target.firstMip, 1u);
  const uint32_t height = std::max(texture->height >> target.firstMip, 1u);
  if(request.x >= width || request.y >= height)
  {
    refused = {"pixel_range", slot + " is " + std::to_string(width) + " by " + std::to_string(height) +
                                  ", and has no pixel " + std::to_string(request.x) + ", " +
                                  std::to_string(request.y)};
    return false;
  }

  size_t history = 0;
  bool listed = false, cleared = false;
  for(const EventUsage &usage : replay->GetUsage(target.resource))
  {
    if(usage.eventId > request.event || !writes(usage.usage))
      continue;
    history++;
    listed |= usage.eventId == request.event && usage.usage == ResourceUsage::ColorTarget;
    cleared |= usage.usage == ResourceUsage::Clear;
  }
  if(history > MAX_HISTORY)
  {
    refused = {"history_limit", slot + " is written " + std::to_string(history) +
                                    " times up to it, which is more than the limit of " +
                                    std::to_string(MAX_HISTORY)};
    return false;
  }

  Subresource subresource;
  subresource.mip = target.firstMip;
  subresource.slice = target.firstSlice;
  subresource.sample = 0;
  const rdcarray<PixelModification> modifications =
      replay->PixelHistory(target.resource, (uint32_t)request.x, (uint32_t)request.y, subresource,
                           target.format.compType);
  if(!session.healthy(refused))
    return false;
  // A clear of the only image of a texture is in the history of each pixel.
  const bool whole = texture->mips == 1 && texture->arraysize == 1;
  if(!listed || (modifications.empty() && cleared && whole))
  {
    refused = {"pixel_data", "RenderDoc has no history of " + slot};
    return false;
  }

  std::vector<const PixelModification *> fragments;
  bool stencilFailed = false;
  for(const PixelModification &m : modifications)
  {
    if(m.eventId != request.event || m.directShaderWrite)
      continue;
    fragments.push_back(&m);
    stencilFailed |= m.stencilTestFailed;
  }
  // RenderDoc finds a fragment by its primitive, and a geometry shader need not pass that on.
  const bool geometry = pipe.GetShader(ShaderStage::Geometry) != ResourceId();
  if(fragments.size() > 1 && (geometry || (stencilVaries(state) && !stencilFailed)))
  {
    refused = {"pixel_ambiguous", event + " has " + std::to_string(fragments.size()) +
                                      " fragments at the pixel, which cannot be told apart " +
                                      (geometry ? "after a geometry shader" : "by the stencil test")};
    return false;
  }

  size_t counts[VisibilityCount] = {};
  Visibility furthest = NotSubmitted;
  std::string shown;
  for(size_t i = 0; i < fragments.size(); i++)
  {
    const PixelModification &m = *fragments[i];
    std::string failed;
    const Visibility visibility = classify(m, failed);
    counts[visibility]++;
    furthest = std::max(furthest, visibility);
    if(i >= MAX_FRAGMENTS)
      continue;
    // RenderDoc draws again to find the primitive, and what is clipped is not drawn then either.
    const bool primitive = !geometry && visibility != Clipped && visibility != NotSubmitted;
    shown += i ? ",{" : "{";
    shown += "\"index\":" + std::to_string(i);
    shown += ",\"event_id\":" + std::to_string(m.eventId);
    shown += ",\"action_id\":" + std::to_string(action.actionId);
    shown += ",\"primitive\":" + (primitive ? std::to_string(m.primitiveID) : std::string("null"));
    // RenderDoc does not tell instances apart.
    shown += ",\"instance\":" + std::string(instancesOf(action) == 1 ? "0" : "null");
    shown += ",\"visibility\":\"" + std::string(VISIBILITIES[visibility]) + "\"";
    shown += ",\"failed\":[" + failed + "]}";
  }

  out = session.summary();
  out += ",\"action\":" + describe(session.all, at, replay->GetStructuredFile());
  out += ",\"pixel\":[" + std::to_string(request.x) + "," + std::to_string(request.y) + "]";
  out += ",\"target\":{\"slot\":" + std::to_string(request.slot);
  out += ",\"texture\":" + std::to_string(idOf(target.resource));
  out += ",\"mip\":" + std::to_string(target.firstMip);
  out += ",\"slice\":" + std::to_string(target.firstSlice);
  out += ",\"width\":" + std::to_string(width) + ",\"height\":" + std::to_string(height) + "}";
  out += ",\"history\":" + std::to_string(history);
  out += ",\"visibility\":\"" + std::string(VISIBILITIES[furthest]) + "\"";
  out += ",\"counts\":{";
  for(size_t i = 0; i < VisibilityCount; i++)
    out += (i ? ",\"" : "\"") + std::string(VISIBILITIES[i]) + "\":" + std::to_string(counts[i]);
  out += "},\"saturated\":" + boolean(fragments.size() >= COUNTED_FRAGMENTS);
  out += ",\"fragments\":[" + shown + "]";
  out += ",\"fragments_omitted\":" +
         std::to_string(fragments.size() - std::min(fragments.size(), MAX_FRAGMENTS));
  return true;
}

std::string utf8(const wchar_t *text)
{
  const int size = WideCharToMultiByte(CP_UTF8, 0, text, -1, nullptr, 0, nullptr, nullptr);
  std::string out((size_t)std::max(size, 1), '\0');
  WideCharToMultiByte(CP_UTF8, 0, text, -1, &out[0], size, nullptr, nullptr);
  out.pop_back();
  return out;
}

bool number(const wchar_t *text, uint64_t &value)
{
  if(*text < L'0' || *text > L'9')
    return false;
  wchar_t *end = nullptr;
  errno = 0;
  value = _wcstoui64(text, &end, 10);
  return *end == 0 && errno == 0;
}

bool parseDraw(int argc, wchar_t **argv, DrawRequest &request)
{
  if((argc != 14 && argc != 15) || std::wstring(argv[4]) != L"draw")
    return false;
  const std::wstring stage = argv[8];
  request.geometry = stage == L"gs";
  request.inputs = argc == 15;
  // A geometry shader has other vertices than the draw.
  if(request.inputs && (request.geometry || std::wstring(argv[14]) != L"vsin"))
    return false;
  std::wstring rest = argv[6];
  for(bool last = false; !last;)
  {
    const size_t plus = rest.find(L'+');
    last = plus == std::wstring::npos;
    uint64_t instance = 0;
    if(!number(rest.substr(0, plus).c_str(), instance) || instance > UINT32_MAX)
      return false;
    request.instances.push_back((uint32_t)instance);
    rest = last ? L"" : rest.substr(plus + 1);
  }
  return (request.geometry || stage == L"vs") && request.instances.size() <= MAX_INSTANCES &&
         number(argv[5], request.event) && request.event <= UINT32_MAX &&
         number(argv[7], request.view) && request.view <= UINT32_MAX &&
         number(argv[9], request.after) && number(argv[10], request.limit) &&
         request.limit <= MAX_VERTICES && number(argv[11], request.firstElement) &&
         number(argv[12], request.elements) && request.elements <= MAX_ELEMENTS &&
         number(argv[13], request.rawBytes) && request.rawBytes <= MAX_RAW_BYTES;
}

bool parsePixel(int argc, wchar_t **argv, PixelRequest &request)
{
  return argc == 9 && std::wstring(argv[4]) == L"pixel" && number(argv[5], request.event) &&
         request.event <= UINT32_MAX && number(argv[6], request.x) && request.x <= UINT32_MAX &&
         number(argv[7], request.y) && request.y <= UINT32_MAX && number(argv[8], request.slot) &&
         request.slot < MAX_TARGETS;
}

// RenderDoc starts renderdoccmd.exe for crashes and compilers for shaders. None of that is wanted.
bool forbidChildren()
{
  HANDLE job = CreateJobObjectW(nullptr, nullptr);
  JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits = {};
  limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
  limits.BasicLimitInformation.ActiveProcessLimit = 1;
  return job &&
         SetInformationJobObject(job, JobObjectExtendedLimitInformation, &limits, sizeof(limits)) &&
         AssignProcessToJobObject(job, GetCurrentProcess());
}
}    // namespace

int wmain(int argc, wchar_t **argv)
{
  uint64_t after = 0, limit = 0;
  const std::wstring filter = argc == 7 ? argv[6] : L"";
  const bool isList = argc == 7 && number(argv[4], after) && number(argv[5], limit) &&
                      limit <= MAX_LIMIT && (filter == L"all" || filter == L"draws");
  DrawRequest request;
  PixelRequest pixelRequest;
  const bool isPixel = parsePixel(argc, argv, pixelRequest);
  if(!isList && !isPixel && !parseDraw(argc, argv, request))
  {
    fprintf(stderr,
            "usage: render_capture <capture> <output> <log> <after> <limit> <all|draws>\n"
            "       render_capture <capture> <output> <log> draw <event> <instance+instance...> "
            "<view> <vs|gs> <after> <limit> <first element> <elements> <raw bytes> [vsin]\n"
            "       render_capture <capture> <output> <log> pixel <event> <x> <y> <target slot>\n");
    return 2;
  }
  // A crash ends the process, without a window that waits for somebody.
  SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
  if(!forbidChildren())
  {
    fprintf(stderr, "could not forbid child processes: %lu\n", GetLastError());
    return 3;
  }
  if(std::string(RENDERDOC_GetCommitHash()) != RENDERDOC_COMMIT)
  {
    fprintf(stderr, "renderdoc.dll is not the pinned one\n");
    return 4;
  }

  RENDERDOC_SetDebugLogFile(rdcstr(utf8(argv[3]).c_str()));
  GlobalEnvironment environment;
  environment.enumerateGPUs = false;
  RENDERDOC_InitialiseReplay(environment, rdcarray<rdcstr>());

  std::string body;
  Refusal refused;
  bool ok = false;
  {
    Session session;
    ok = session.open(rdcstr(utf8(argv[1]).c_str()), refused) &&
         (isList    ? list(session, after, limit, filter == L"draws", body)
          : isPixel ? pixel(session, pixelRequest, body, refused)
                    : draw(session, request, body, refused));
  }

  std::string out = "{\"schema\":" + std::to_string(SCHEMA);
  out += ",\"tool\":\"renderdoc-" + std::string(VERSION) + "-" + RENDERDOC_COMMIT + "\"";
  if(ok)
    out += ",\"result\":{" + body + "}}\n";
  else
    out += ",\"error\":{\"code\":\"" + refused.code + "\",\"message\":" +
           quote(refused.message.data(), refused.message.size(), MAX_MESSAGE) + "}}\n";

  FILE *file = nullptr;
  bool written = _wfopen_s(&file, argv[2], L"wb") == 0 && file;
  if(written)
  {
    written = fwrite(out.data(), 1, out.size(), file) == out.size();
    written = fclose(file) == 0 && written;
  }
  RENDERDOC_ShutdownReplay();
  if(!written)
  {
    fprintf(stderr, "could not write the output\n");
    return 5;
  }
  return 0;
}
