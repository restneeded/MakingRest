// Lists the actions of a RenderDoc capture (.rdc) as JSON, with the replay API of the pinned
// renderdoc.dll. scripts/build-renderdoc.ps1 compiles this and puts it next to that DLL.
//
//   render_capture.exe <capture> <output.json> <renderdoc log> <after> <limit> <all|draws>
//
// The output is a file, since RenderDoc logs to stdout and stderr. It has either `result` or
// `error`, and the exit code is 0 for both. Any other exit code means that there is no answer.
//
// Opening a capture replays it on the GPU of this PC. Nothing is captured or injected, no other
// process can be started, and no remote server is used.

#define NOMINMAX
#include <windows.h>

#include <algorithm>
#include <cstdio>
#include <string>
#include <vector>

#include "renderdoc_replay.h"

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

bool list(const rdcstr &path, uint64_t after, uint64_t limit, bool drawsOnly, std::string &out,
          Refusal &refused)
{
  ICaptureFile *file = RENDERDOC_OpenCaptureFile();
  struct CloseFile
  {
    ICaptureFile *file;
    ~CloseFile() { file->Shutdown(); }
  } closeFile{file};

  ResultDetails result = file->OpenFile(path, "rdc", nullptr);
  if(!result.OK())
  {
    refused = refusal(result);
    return false;
  }
  const rdcstr driver = file->DriverName();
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
  const ReplaySupport support = file->LocalReplaySupport();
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
  IReplayController *replay = opened.second;
  struct CloseReplay
  {
    IReplayController *replay;
    ~CloseReplay() { replay->Shutdown(); }
  } closeReplay{replay};

  result = replay->GetFatalErrorStatus();
  if(!result.OK())
  {
    refused = refusal(result);
    return false;
  }

  const APIProperties api = replay->GetAPIProperties();
  const SDFile &structured = replay->GetStructuredFile();
  const std::vector<Flat> all = flatten(replay->GetRootActions());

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

  out = "\"capture\":{\"driver\":" + quote(driver);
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
  if(argc != 7 || !number(argv[4], after) || !number(argv[5], limit) || limit > MAX_LIMIT ||
     (filter != L"all" && filter != L"draws"))
  {
    fprintf(stderr, "usage: render_capture <capture> <output> <log> <after> <limit> <all|draws>\n");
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
  const bool ok = list(rdcstr(utf8(argv[1]).c_str()), after, limit, filter == L"draws", body, refused);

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
