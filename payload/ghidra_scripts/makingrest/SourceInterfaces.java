// The virtual methods of the interfaces that modules of the Source engine ask each other for, by
// the versioned name they ask with. `SourceEngine.java` uses it.
//
// A program only holds the name, as in `VEngineClient015`. Which methods are behind it comes from
// the public Source SDK headers of the branches of the engine. The table keeps just the facts:
// the name of each method, in the order of the table a compiler makes of the class, and the
// kinds of its result and parameters. Where the headers for Garry's Mod disagree with the tables
// in the engine as it ships, the table follows the latter, and leaves open what is not certain.
//
// One name can mean different tables, as branches changed interfaces without a new version. So
// a method only has a name here when all branches the program could belong to agree on it.
//
// All of this is Source 1. The headers of Source 2 are not public, and its interfaces change
// from one update to the next, so nothing here speaks for them.
import java.util.*;
import java.util.regex.Pattern;

class SourceInterfaces {
    /** What is known of the method in one slot. */
    static class Method {
        final String name;
        /**
         * The kind of the result and then those of the parameters, or empty if unknown: `v`oid,
         * `b`ool, `c`har, `h` unsigned char, `s`hort, `t` unsigned short, `i`nt, `u`nsigned,
         * `l`ong long, `m` unsigned long long, `f`loat, `d`ouble, `p`ointer, `z` char *,
         * `w`char_t *, `V`ector register, and `S` with its size for a structure. A `.` at the end
         * stands for `...`.
         */
        final String kinds;
        Method(String name, String kinds) {
            this.name = name;
            this.kinds = kinds;
        }
        @Override
        public boolean equals(Object o) {
            return o instanceof Method && ((Method) o).name.equals(name) && ((Method) o).kinds.equals(kinds);
        }
        @Override
        public int hashCode() {
            return Objects.hash(name, kinds);
        }
    }

    /** The class behind a name, with the methods in each of its tables; null for an open one. */
    static class Interface {
        final String name;
        final List<List<Method>> tables;
        Interface(String name, List<List<Method>> tables) {
            this.name = name;
            this.tables = tables;
        }
    }

    private static final Pattern SOURCE_2 = Pattern.compile("(SchemaSystem_|Source2\\w*)\\d{3}");

    /** The interfaces of each branch, by versioned name. */
    private final Map<String, Map<String, Interface>> branches = new TreeMap<>();

    SourceInterfaces(int pointerSize) {
        String bits = pointerSize == 8 ? "64" : "32";
        List<List<Method>> rows = new ArrayList<>();
        for (String row : ROWS) {
            String[] words = row.split(" ");
            List<Method> all = new ArrayList<>();
            List<List<Method>> tables = new ArrayList<>();
            int start = 0;
            for (int i = 3; i < words.length; i++) {
                if (words[i].startsWith("*")) {
                    // Part of an earlier row: its number, where the part starts, and its length.
                    String[] part = words[i].substring(1).split("[+x]");
                    int from = Integer.parseInt(part[1]);
                    all.addAll(rows.get(Integer.parseInt(part[0])).subList(from, from + Integer.parseInt(part[2])));
                    continue;
                }
                int colon = words[i].indexOf(':');
                all.add(words[i].equals("-") ? null : colon < 0 ? new Method(words[i], "")
                    : new Method(words[i].substring(0, colon), words[i].substring(colon + 1)));
            }
            rows.add(all);
            // A `|` starts the table of the next base class.
            for (int i = 0; i <= all.size(); i++) {
                if (i < all.size() && (all.get(i) == null || !all.get(i).name.equals("|"))) continue;
                tables.add(all.subList(start, i));
                start = i + 1;
            }
            for (String branch : words[2].split(",")) {
                int dot = branch.indexOf('.');
                if (dot >= 0 && !branch.endsWith(bits)) continue;
                branches.computeIfAbsent(dot < 0 ? branch : branch.substring(0, dot), k -> new HashMap<>())
                    .put(words[0], new Interface(words[1], tables));
            }
        }
    }

    /**
     * Whether a program with these names is for Source 2. Some of its interfaces have a name
     * from before, as `InputSystemVersion001`, but other methods.
     */
    static boolean isSource2(Set<String> versions) {
        return versions.stream().anyMatch(name -> SOURCE_2.matcher(name).matches());
    }

    boolean isKnown(String version) {
        return branches.values().stream().anyMatch(all -> all.containsKey(version));
    }

    /**
     * The branches a program that has these names can belong to. One that lacks a name is out, as
     * a program gets all of them from the headers of one engine.
     */
    Set<String> branchesWith(Set<String> versions) {
        if (isSource2(versions)) return Set.of();
        Set<String> known = new HashSet<>(versions);
        known.removeIf(version -> !isKnown(version));
        Set<String> out = new TreeSet<>();
        branches.forEach((branch, all) -> {
            if (all.keySet().containsAll(known)) out.add(branch);
        });
        // A branch that is not here, so it could be like any of them.
        return out.isEmpty() ? branches.keySet() : out;
    }

    /** What all of the branches agree on about an interface, or null if none has it. */
    Interface find(String version, Set<String> among) {
        Interface out = null;
        for (String branch : among) {
            Interface next = branches.get(branch).get(version);
            if (next == null) continue;
            out = out == null ? next : common(out, next);
        }
        return out;
    }

    private static Interface common(Interface a, Interface b) {
        if (a == b) return a;
        List<List<Method>> tables = new ArrayList<>();
        for (int t = 0; t < Math.min(a.tables.size(), b.tables.size()); t++) {
            List<Method> one = a.tables.get(t);
            List<Method> two = b.tables.get(t);
            List<Method> out = new ArrayList<>();
            // Beyond the end of the shorter one they disagree too.
            for (int i = 0; i < Math.min(one.size(), two.size()); i++) {
                Method x = one.get(i);
                Method y = two.get(i);
                out.add(x == null || y == null || !x.name.equals(y.name) ? null
                    : x.equals(y) ? x : new Method(x.name, ""));
            }
            tables.add(out);
        }
        // The headers number the class of an older version themselves, as `IVEngineClient013`.
        return new Interface(a.name.length() <= b.name.length() ? a.name : b.name, tables);
    }

    /** Version, class, branches, and slots. A branch can differ between 32 and 64 bits. */
    private static final String[] ROWS = {
        "BotManager001 IBotManager "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2,swarm,portal2,csgo "
            + "GetBotController:pp CreateBot:pz",
        "DebugTextureInfo001 IDebugTextureInfo "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2,swarm,portal2 "
            + "EnableDebugTextureList:vb EnableGetAllTextures:vb GetDebugTextureList:p GetTextureMemoryUsed:ii "
            + "IsDebugTextureListFresh:bi SetDebugTextureRendering:bb",
        "DebugTextureInfo001 IDebugTextureInfo csgo EnableDebugTextureList:vb EnableGetAllTextures:vb "
            + "LockDebugTextureList:p UnlockDebugTextureList:v GetTextureMemoryUsed:ii IsDebugTextureListFresh:bi "
            + "SetDebugTextureRendering:bb",
        "DebugTextureInfo001 IDebugTextureInfo episode1 EnableDebugTextureList:vb EnableGetAllTextures:vb "
            + "GetDebugTextureList:p GetTextureMemoryUsedLastFrame:i",
        "EngineReplay001 IEngineReplay gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms destructor "
            + "IsSupportedModAndPlatform:b GetHostTime:f GetHostTickCount:i TimeToTicks:if TicksToTime:fi "
            + "ReadDemoHeader:bzp GetGameDir:z Cbuf_AddText:vz Cbuf_Execute:v Host_Disconnect:vb "
            + "HostState_Shutdown:v GetModDir:z CopyFile:bzz LZSS_Compress:bzpzu LZSS_Decompress:bzpzu "
            + "MD5_HashBuffer:bppip GetReplayServer:p GetReplayServerAsIServer:p GetGameServer:p "
            + "GetSessionRecordBuffer:bpp IsDedicated:b ResetReplayRecordBuffer:v GetReplayDemoHeader:p "
            + "RecalculateTags:v NET_GetHostnameAsIP:bzzi",
        "EngineTraceClient003 IEngineTrace gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,orangebox,episode1 "
            + "GetPointContents:ipp GetPointContents_Collideable:ipp ClipRayToEntity:vpupp "
            + "ClipRayToCollideable:vpupp TraceRay:vpupp SetupLeafAndEntityListRay:vpp "
            + "SetupLeafAndEntityListBox:vppp TraceRayAgainstLeafAndEntityList:vppupp SweepCollideable:vppppupp "
            + "EnumerateEntities:vppp EnumerateEntities:vpbp GetCollideable:pp GetStatByIndex:iib "
            + "GetBrushesInAABB:vpppi GetCollidableFromDisplacementsInAABB:ppp GetBrushInfo:bipp "
            + "PointOutsideWorld:bp GetLeafContainingPoint:ip",
        "EngineTraceClient003 IEngineTrace l4d,l4d2 GetPointContents:ipip GetPointContents_WorldOnly:ipi "
            + "*5+1x17 AllocTraceListData:p FreeTraceListData:vp",
        "EngineTraceClient004 IEngineTrace bms,swarm,portal2 *6+0x16 GetNumDisplacements:i "
            + "GetDisplacementMesh:vip *6+16x5 GetSetDebugTraceCounter:iii",
        "EngineTraceClient004 IEngineTrace csgo *6+0x14 GetBrushesInAABB:vpppii "
            + "GetCollidableFromDisplacementsInAABB:ppp GetNumDisplacements:i GetDisplacementMesh:vip "
            + "GetBrushInfo:iippi *7+19x5",
        "EngineTraceServer003 IEngineTrace gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,orangebox,episode1 *5+0x18",
        "EngineTraceServer003 IEngineTrace l4d,l4d2 *6+0x21",
        "EngineTraceServer004 IEngineTrace bms,swarm,portal2 *7+0x24",
        "EngineTraceServer004 IEngineTrace csgo *8+0x24",
        "GAMEEVENTSMANAGER001 IGameEventManager "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2,swarm,portal2,csgo,episode1 "
            + "destructor LoadEventsFromFile:iz Reset:v GetEvent:pz AddListener:bpb AddListener:bpzb "
            + "RemoveListener:vp FireEvent:bp FireEventServerOnly:bp FireEventClientOnly:bp "
            + "SerializeKeyValues:bppp UnserializeKeyValue:pp",
        "GAMEEVENTSMANAGER002 IGameEventManager2 "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,episode1 destructor LoadEventsFromFile:iz "
            + "Reset:v AddListener:bpzb FindListener:bpz RemoveListener:vp CreateEvent:pzb FireEvent:bpb "
            + "FireEventClientSide:bp DuplicateEvent:pp FreeEvent:vp SerializeEvent:bpp UnserializeEvent:pp",
        "GAMEEVENTSMANAGER002 IGameEventManager2 l4d,l4d2,swarm,portal2 *14+0x6 CreateEvent:pzbp *14+7x6",
        "GAMEEVENTSMANAGER002 IGameEventManager2 csgo *14+0x6 AddListenerGlobal:vpb *15+6x7 "
            + "GetEventDataTypes:pp",
        "GameUI011 IGameUI gmod Initialize:vp PostInit:v Connect:vp Start:v Shutdown:v RunFrame:v "
            + "OnGameUIActivated:v OnGameUIHidden:v OLD_OnConnectToServer:vzii OnDisconnectFromServer_OLD:vhz "
            + "OnLevelLoadingStarted:vb OnLevelLoadingFinished:vbzz UpdateProgressBar:bfz SetShowProgressText:bb "
            + "ShowNewGameDialog:vi - - - - - - - - BonusMapUnlock:vzz BonusMapComplete:vzz "
            + "BonusMapChallengeUpdate:vzzzi BonusMapChallengeNames:vzzz BonusMapChallengeObjectives:vppp "
            + "BonusMapDatabaseSave:v BonusMapNumAdvancedCompleted:i",
        "GameUI011 IGameUI gmod64.32,valve.32,tf2.32,css.32,hl2dm.32,sdk2013,bms *17+0x15 "
            + "SessionNotification:vii SystemNotification:vi ShowMessageDialog:vup UpdatePlayerInfo:vmzihib "
            + "SessionSearchResult:vippi OnCreditsFinished:v SetLoadingBackgroundDialog:vu *17+23x7 "
            + "BonusMapNumMedals:vp OnConnectToServer2:vziii ValidateStorageDevice:bp SetProgressOnStart:v "
            + "OnDisconnectFromServer:vh OnConfirmQuit:v IsMainMenuVisible:b SetMainMenuOverride:vu "
            + "SendMainMenuCommand:vz",
        "GameUI011 IGameUI gmod64.64,valve.64,tf2.64,css.64,hl2dm.64 *18+0x21 SetLoadingBackgroundDialog:vm "
            + "*18+22x14 SetMainMenuOverride:vm SendMainMenuCommand:vz",
        "GameUI011 IGameUI orangebox,l4d,l4d2 *18+0x34",
        "GameUI011 IGameUI swarm,portal2,csgo *17+0x10 OnLevelLoadingStarted:vzb OnLevelLoadingFinished:vbzz "
            + "UpdateProgressBar:bfz SetShowProgressText:bb SetProgressLevelName:vz SetLoadingBackgroundDialog:vu "
            + "OnConnectToServer2:vziii SetProgressOnStart:v OnDisconnectFromServer:vh "
            + "NeedConnectionProblemWaitScreen:v ShowPasswordUI:vz",
        "HapticsInterface001 IHaptics gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms Initialize:bpppppppppp "
            + "HasDevice:b ShutdownHaptics:v CalculateMove:vppf OnPlayerChanged:v SetNavigationClass:vz "
            + "GetNavigationClass:z GameProcess:v MenuProcess:v ProcessHapticEvent:vi. "
            + "ProcessHapticWeaponActivity:vzi HapticsPunch:vfp ApplyDamageEffect:vfip UpdateAvatarVelocity:vp "
            + "RemoveAvatarEffect:v SetConstantForce:vp GetConstantForce:S12 SetDrag:vf SetShake:vff SetHeld:vf "
            + "SetMoveSurface:vi GetMoveSurface:i SetDangling:vf LocalPlayerReset:v UpdatePlayerFOV:vf "
            + "WorldPrecache:v",
        "IEngineSoundClient003 IEngineSound gmod PrecacheSound:bzbb IsSoundPrecached:bz PrefetchSound:vz "
            + "GetSoundDuration:fz EmitSound:vpiizfiiiipppbdi EmitSound:vpiizffiiipppbdi "
            + "EmitSentenceByIndex:vpiiifiiiipppbdi StopSound:viiz StopAllSounds:vb SetRoomType:vpi "
            + "SetPlayerDSP:vpib EmitAmbientSound:vzfiid GetDistGainFromSoundLevel:fif "
            + "GetGuidForLastSoundEmitted:i IsSoundStillPlaying:bi StopSoundByGuid:vi SetVolumeByGuid:vif "
            + "GetActiveSounds:vp PrecacheSentenceGroup:vz NotifyBeginMoviePlayback:v NotifyEndMoviePlayback:v",
        "IEngineSoundClient003 IEngineSound gmod64,sdk2013,bms *23+0x4 EmitSound:vpiizfiiiipppbfi "
            + "EmitSound:vpiizffiiipppbfi EmitSentenceByIndex:vpiiifiiiipppbfi *23+7x4 EmitAmbientSound:vzfiif "
            + "*23+12x9",
        "IEngineSoundClient003 IEngineSound valve,tf2,css,hl2dm *24+0x21 CreateOutputStream:puuu "
            + "DestroyOutputStream:vp ManualUpdate:vp ExtraUpdate:v",
        "IEngineSoundClient003 IEngineSound orangebox *23+0x4 EmitSound:vpiizfiiipppbfi "
            + "EmitSound:vpiizffiipppbfi EmitSentenceByIndex:vpiiifiiipppbfi *24+7x14",
        "IEngineSoundClient003 IEngineSound l4d,l4d2,swarm PrecacheSound:bzbb IsSoundPrecached:bz "
            + "PrefetchSound:vz IsLoopingSound:bz *26+3x18 GetSoundChannelVolume:bzpp GetElapsedTimeByGuid:fi",
        "IEngineSoundClient003 IEngineSound portal2 *27+0x5 EmitSound:ipiizuzfiiiipppbfi "
            + "EmitSound:ipiizuzffiiipppbfi EmitSentenceByIndex:vpiiifiiiipppbfi StopSound:viizu StopAllSounds:vb "
            + "SetRoomType:vpi SetPlayerDSP:vpib EmitAmbientSound:izfiif GetDistGainFromSoundLevel:fif "
            + "GetGuidForLastSoundEmitted:i IsSoundStillPlaying:bi StopSoundByGuid:vib *27+17x7",
        "IEngineSoundClient003 IEngineSound csgo *27+0x5 EmitSound:ipiizuzfiiiipppbfip "
            + "EmitSound:ipiizuzffiiipppbfip EmitSentenceByIndex:vpiiifiiiipppbfip *28+8x14 IsMoviePlaying:b "
            + "GetSoundChannelVolume:bzpp GetElapsedTimeByGuid:fi GetPreventSound:b SetReplaySoundFade:vf "
            + "GetReplaySoundFade:f",
        "IEngineSoundClient003 IEngineSound episode1 PrecacheSound:bzb *26+1x18",
        "IEngineSoundServer003 IEngineSound gmod *23+0x21",
        "IEngineSoundServer003 IEngineSound gmod64,sdk2013,bms *24+0x21",
        "IEngineSoundServer003 IEngineSound valve,tf2,css,hl2dm *25+0x25",
        "IEngineSoundServer003 IEngineSound orangebox *26+0x21",
        "IEngineSoundServer003 IEngineSound l4d,l4d2,swarm *27+0x24",
        "IEngineSoundServer003 IEngineSound portal2 *28+0x24",
        "IEngineSoundServer003 IEngineSound csgo *29+0x28",
        "IEngineSoundServer003 IEngineSound episode1 *30+0x19",
        "IEngineVoice001 IEngineVoice gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms IsHeadsetPresent:bi "
            + "IsLocalPlayerTalking:bi AddPlayerToVoiceList:vmi RemovePlayerFromVoiceList:vmi GetRemoteTalkers:vpp "
            + "VoiceUpdateData:bi GetVoiceData:vipp VoiceResetLocalData:vi SetPlaybackPriority:vmii "
            + "PlayIncomingVoiceData:vmpup RemoveAllTalkers:v",
        "IGMHTML001 IGMHTML gmod,gmod64 Init:ipp Shutdown:v Update:v GetWebView:p KillWebView:vp",
        "IGModAudio001 IGMod_Audio gmod,gmod64 destructor Init:bp Shutdown:v Update:vu CreateAudioStream:pp "
            + "SetEar:vpppp PlayURL:pzzp PlayFile:pzzp SetGlobalVolume:vf StopAllPlayback:v GetErrorString:zi",
        "IQuickTime002 IQuickTime gmod,valve,tf2,css,hl2dm,sdk2013 Connect:bp Disconnect:v QueryInterface:pz "
            + "Init:i Shutdown:v IsVideoSystemAvailable:b GetVideoSystemStatus:i GetVideoSystemFeatures:i "
            + "CreateMaterial:tzzz DestroyMaterial:vt CreateMovieMaker:p DestroyMovieMaker:vp Update:bt "
            + "GetMaterial:pt GetTexCoordRange:vtpp GetFrameSize:vtpp GetFrameRate:it SetFrame:vtf "
            + "GetFrameCount:it SetSoundDevice:bp PlayQuicktimeVideo:vzpiiiibf EstimateMovieSize:bpiiifiii",
        "IQuickTime002 IQuickTime gmod64 *42+0x5 GetDependencies:p GetTier:i Reconnect:vpz IsSingleton:b "
            + "*42+5x17",
        "IQuickTime002 IQuickTime bms *43+0x8 *42+5x17",
        "IResources001 IResources gmod - - Shutdown:v CreateMovie:p FindMaterial:pzzbbb "
            + "GetTextureColour:S4pii SavePNG:viipzii SaveJPG:viiipziip ShouldRecordSound:b AudioSamples:vpuhh "
            + "SavePNGToBuffer:viippii SaveJPGToBuffer:viippiii SetImage:vpz",
        "IResources001 IResources gmod64 Init:ip *45+2x11",
        "ISERVERPLUGINHELPERS001 IServerPluginHelpers "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2,swarm,portal2,csgo,episode1 "
            + "CreateMessage:vpipp ClientCommand:vpz StartQueryCvarValue:ipz",
        "IServerAddons001 IServerAddons gmod - Update:v GetCount:i Queue:vz Clear:v MountDownloadedAddons:v",
        "IServerAddons001 IServerAddons gmod64 *48+1x5",
        "IVideoServices002 IVideoServices gmod,valve,tf2,css,hl2dm,sdk2013 *42+0x5 "
            + "GetAvailableVideoSystemCount:i GetAvailableVideoSystem:ii IsVideoSystemAvailable:bi "
            + "GetVideoSystemStatus:ii GetVideoSystemFeatures:ii GetVideoSystemName:zi "
            + "FindNextSystemWithFeature:iii GetLastResult:i GetSupportedFileExtensionCount:ii "
            + "GetSupportedFileExtension:zii GetSupportedFileExtensionFeatures:iii "
            + "LocateVideoSystemForPlayingFile:izi LocatePlayableVideoFile:izzpzii CreateVideoMaterial:pzzziib "
            + "DestroyVideoMaterial:ip GetUniqueMaterialID:i IsRecordCodecAvailable:iii CreateVideoRecorder:pi "
            + "DestroyVideoRecorder:ip PlayVideoFileFullScreen:izzpiiiibfiib SoundDeviceCommand:iippi "
            + "GetCodecName:wi",
        "IVideoServices002 IVideoServices gmod64 *43+0x9 *50+5x22",
        "IVideoServices002 IVideoServices bms *43+0x8 *50+5x22",
        "InputStackSystemVersion001 IInputStackSystem gmod64,csgo *43+0x9 PushInputContext:p "
            + "PopInputContext:v EnableInputContext:vpb SetCursorVisible:vpb SetCursorIcon:vpp SetMouseCapture:vpb "
            + "SetCursorPosition:vpii IsTopmostEnabledContext:bp",
        "InputStackSystemVersion001 IInputStackSystem swarm,portal2 *43+0x8 *53+9x8",
        "InputSystemVersion001 IInputSystem gmod,sdk2013 *42+0x5 AttachToWindow:vp DetachFromWindow:v "
            + "EnableInput:vb EnableMessagePump:vb PollInputState:v GetPollTick:i IsButtonDown:bi "
            + "GetButtonPressedTick:ii GetButtonReleasedTick:ii GetAnalogValue:ii GetAnalogDelta:ii "
            + "GetEventCount:i GetEventData:p PostUserEvent:vp GetJoystickCount:i EnableJoystickInput:vib "
            + "EnableJoystickDiagonalPOV:vib SampleDevices:v SetRumble:vffi StopRumble:v ResetInputState:v "
            + "SetPrimaryUserId:vi ButtonCodeToString:zi AnalogCodeToString:zi StringToButtonCode:iz "
            + "StringToAnalogCode:iz SleepUntilInput:vi VirtualKeyToButtonCode:ii ButtonCodeToVirtualKey:ii "
            + "ScanCodeToButtonCode:ii GetPollCount:i SetCursorPosition:vii GetHapticsInterfaceAddress:p "
            + "SetNovintPure:vb GetRawMouseAccumulators:bpp SetConsoleTextMode:vb",
        "InputSystemVersion001 IInputSystem gmod64 *43+0x9 *55+5x4 PollInputState:vb *55+10x8 "
            + "MotionControllerActive:b GetMotionControllerOrientation:S16 GetMotionControllerPosX:f "
            + "GetMotionControllerPosY:f GetMotionControllerDeviceStatus:i GetMotionControllerDeviceStatusFlags:m "
            + "SetMotionControllerDeviceStatus:vi SetMotionControllerCalibrationInvalid:v "
            + "StepMotionControllerCalibration:v ResetMotionControllerScreenCalibration:v *55+18x6 StopRumble:vi "
            + "ResetInputState:v *55+27x10 AddUIEventListener:v RemoveUIEventListener:v GetAttachedWindow:p "
            + "GetStandardCursor:pi LoadCursorFromFile:pzz SetCursorIcon:vp GetCursorPosition:vpp "
            + "EnableMouseCapture:vp DisableMouseCapture:v SetMouseCursorVisible:vb ResetCursorIcon:v "
            + "GetRawMouseAccumulators:vpp GetConnectedInputDevices:i IsInputDeviceConnected:bi "
            + "SetInputDeviceConnected:vib IsOnlySingleDeviceConnected:i GetCurrentInputDevice:i "
            + "IsDeviceReadingInput:bi SetCurrentInputDevice:vi ResetCurrentInputDevice:v "
            + "SampleInputToFindCurrentDevice:vb IsSamplingForCurrentDevice:b IsSteamControllerActive:b "
            + "SetSteamControllerMode:vzp IsIMEAllowed:b SetIMEAllowed:vb SetIMETextLocation:viiii DismissIME:v",
        "InputSystemVersion001 IInputSystem valve,tf2,css,hl2dm *55+0x41 SteamControllerInterface:p "
            + "GetNumSteamControllersConnected:u IsSteamControllerActive:b IsSteamControllerConnected:b "
            + "GetSteamControllerIndexForSlot:ii GetRadialMenuStickValues:bipp "
            + "ActivateSteamControllerActionSetForSlot:vmi GetActionSetHandle:mz GetActionSetHandle:mi "
            + "GetSteamControllerActionOrigin:izm GetSteamControllerActionOrigin:izi "
            + "GetSteamControllerFontCharacterForActionOrigin:wi GetSteamControllerDescriptionForActionOrigin:wi "
            + "SetSkipControllerInitialization:vb",
        "InputSystemVersion001 IInputSystem bms *43+0x8 *55+5x36",
        "InputSystemVersion001 IInputSystem orangebox,l4d,l4d2 *55+0x37",
        "InputSystemVersion001 IInputSystem swarm,portal2 *58+0x27 StopRumble:vi *55+25x12 *56+50x9",
        "InputSystemVersion001 IInputSystem csgo *56+0x13 *60+12x37",
        "InputSystemVersion001 IInputSystem episode1 *55+0x6 DetachFromWindow:vp *55+7x16 SetRumble:vff "
            + "StopRumble:v ResetInputState:v",
        "IntroScreen004 IIntroScreen gmod,gmod64 Start:v End:v Update:vzb DoDraw:vpziif",
        "MATCHFRAMEWORK_001 IMatchFramework l4d,l4d2 *42+0x5 RunFrame:v GetMatchExtensions:p "
            + "GetEventsSubscription:p GetMatchTitle:p GetMatchSession:p GetMatchNetworkMsgController:p "
            + "GetMatchSystem:p CreateSession:vp MatchSession:vp AcceptInvite:vi CloseSession:v",
        "MATCHFRAMEWORK_001 IMatchFramework swarm,portal2 *43+0x8 *64+5x11",
        "MATCHFRAMEWORK_001 IMatchFramework csgo *43+0x9 *64+5x7 ApplySettings:vp *64+12x4 IsOnlineGame:b "
            + "UpdateTeamProperties:vp",
        "MDLCache004 IMDLCache gmod *42+0x5 SetCacheNotify:vp FindMDL:tz AddRef:it Release:it GetRef:it "
            + "GetStudioHdr:pt GetHardwareData:pt - GetVCollide:pt GetAnimBlock:pti GetVirtualModel:pt "
            + "GetAutoplayList:itp GetVertexData:pt TouchAllData:vt SetUserData:vtp GetUserData:pt IsErrorModel:bt "
            + "Flush:vti Flush:vi GetModelName:zt GetVirtualModelFast:ppt BeginLock:v EndLock:v "
            + "GetFrameUnlockCounterPtrOLD:p FinishPendingLoads:v GetVCollideEx GetVCollideSize:btp "
            + "GetAsyncLoad:bi SetAsyncLoad:bib BeginMapLoad:v EndMapLoad:v MarkAsLoaded:vt InitPreloadData:vb "
            + "ShutdownPreloadData:v IsDataLoaded:bti GetFrameUnlockCounterPtr:pi LockStudioHdr:pt "
            + "UnlockStudioHdr:vt PreloadModel:bt ResetErrorModelStatus:vt MarkFrame:v",
        "MDLCache004 IMDLCache gmod64 *43+0x9 *67+5x7 GetVCollide:ptf GetVCollide:pt GetAnimBlock:ptib "
            + "HasAnimBlockBeenPreloaded:bti GetVirtualModel:pt GetAutoplayList:itp GetVertexData:pt "
            + "TouchAllData:bt SetUserData:vtp GetUserData:pt IsErrorModel:bt IsOverBudget:bt Flush:vti Flush:vi "
            + "GetModelName:zt GetCacheSection:pi *67+25x5 GetVCollideEx:ptbf *67+31x15 BeginCoarseLock:v "
            + "EndCoarseLock:v ReloadVCollide:vt ReleaseAnimBlockAllocator:b RestoreHardwareData:btpp "
            + "DisableVCollideLoad:v EnableVCollideLoad:v DisableFileNotFoundWarnings:v "
            + "EnableFileNotFoundWarnings:v ProcessPendingHardwareRestore:b UnloadQueuedHardwareData:v "
            + "DumpDictionaryState:v CreateCombinedModel:bt CreateCombinedModel:tz SetCombineModels:btp "
            + "FinishCombinedModel:btpp IsCombinedPlaceholder:bt IsCombinedModel:bt GetNumCombinedSubModels:it "
            + "GetCombinedSubModelFilename:vtizi GetCombinedMaterialKV:pti UpdateCombiner:v "
            + "GetCombinedInternalAsset:pizp SetCombinerFlags:vu ClearCombinerFlags:vu DebugCombinerInfo:v",
        "MDLCache004 IMDLCache valve,tf2,css,hl2dm *67+0x12 *67+13x5 TouchAllData_Old:vt *67+19x11 "
            + "GetVCollideEx:ptb *67+31x15 TouchAllData:bt",
        "MDLCache004 IMDLCache sdk2013,orangebox,l4d,l4d2 *69+0x17 *67+18x12 *69+29x16",
        "MDLCache004 IMDLCache bms *43+0x8 *70+5x40",
        "MDLCache004 IMDLCache swarm,portal2 *71+0x48 BeginCoarseLock:v EndCoarseLock:v ReloadVCollide:vt",
        "MDLCache004 IMDLCache csgo *68+0x18 GetAnimBlock:pti *68+19x4 *67+18x4 *68+27x10 *72+32x19 *68+56x6 "
            + "ProcessPendingHardwareRestore:v *68+63x12 GetCombinedInternalAsset:vizp SetCombinerFlags:vt "
            + "ClearCombinerFlags:vt DebugCombinerInfo:v",
        "MDLCache004 IMDLCache episode1 *67+0x9 *70+10x30",
        "MatSystemSurface006 IMatSystemSurface gmod64.32 *66+0x10 GetEmbeddedPanel:u SetEmbeddedPanel:vu "
            + "PushMakeCurrent:vub PopMakeCurrent:vu DrawSetColor:vS4 DrawSetColor:viiii DrawFilledRect:viiii "
            + "DrawFilledRectArray:vpi DrawOutlinedRect:viiii DrawLine:viiii DrawPolyLine:vppi "
            + "DrawSetApparentDepth:vf DrawClearApparentDepth:v DrawSetTextFont:vu DrawSetTextColor:vS4 "
            + "DrawSetTextColor:viiii DrawSetTextPos:vii DrawGetTextPos:vpp DrawPrintText:vwii DrawUnicodeChar:vti "
            + "DrawFlushText:v CreateHTMLWindow:ppu PaintHTMLWindow:vp DeleteHTMLWindow:vp DrawGetTextureId:iz "
            + "DrawGetTextureFile:bizi DrawSetTextureFile:vizib DrawSetTextureRGBA:vipii DrawSetTexture:vi "
            + "DeleteTextureByID:bi DrawGetTextureSize:vipp DrawTexturedRect:viiii IsTextureIDValid:bi "
            + "CreateNewTextureID:ib GetScreenSize:vpp SetAsTopMost:vub BringToFront:vu SetForegroundWindow:vu "
            + "SetPanelVisible:vub SetMinimized:vub IsMinimized:bu FlashWindow:vub SetTitle:vuw SetAsToolBar:vub "
            + "CreatePopup:vubbbbb SwapBuffers:vu Invalidate:vu SetCursor:vu IsCursorVisible:b ApplyChanges:v "
            + "IsWithin:bii HasFocus:b SupportsFeature:bi RestrictPaintToSinglePanel:vub SetModalPanel:vu "
            + "GetModalPanel:u UnlockCursor:v LockCursor:v SetTranslateExtendedKeys:vb GetTopmostPopup:u "
            + "SetTopLevelFocus:vu CreateFont:u SetFontGlyphSet:buziiiiiii SetFontGlyphSet_Extended:buziiiiib "
            + "AddCustomFontFile:bz GetFontTall:iu GetFontAscent:iut IsFontAdditive:bu GetCharABCwide:vuippp "
            + "GetCharacterWidth:iui GetTextSize:vuwpp GetNotifyPanel:u SetNotifyIcon:vuuuz PlaySound:vz "
            + "GetPopupCount:i GetPopup:ui ShouldPaintChildPanel:bu RecreateContext:bu AddPanel:vu ReleasePanel:vu "
            + "MovePopupToFront:vu MovePopupToBack:vu SolveTraverse:vub PaintTraverse:vu EnableMouseCapture:vub "
            + "GetWorkspaceBounds:vpppp GetAbsoluteWindowBounds:vpppp GetProportionalBase:vpp "
            + "CalculateMouseVisible:v NeedKBInput:b HasCursorPosFunctions:b SurfaceGetCursorPos:vpp "
            + "SurfaceSetCursorPos:vii DrawTexturedLine:vpp DrawOutlinedCircle:viiii DrawTexturedPolyLine:vpi "
            + "DrawTexturedSubRect:viiiiffff DrawTexturedPolygon:vipb GetTitle:wu IsCursorLocked:b "
            + "SetWorkspaceInsets:viiii DrawWordBubble:viiiiiS4S4biii DrawGetUnicodeCharRenderInfo:btp "
            + "DrawRenderCharFromInfo:vp DrawSetAlphaMultiplier:vf DrawGetAlphaMultiplier:f "
            + "SetAllowHTMLJavaScript:vb OnScreenSizeChanged:vii CreateCursorFromFile:uzz "
            + "DrawGetTextureMatInfoFactory:pi PaintTraverseEx:vub GetZPos:f SetPanelForInput:vu "
            + "DrawFilledRectFastFade:viiiiiiuub DrawFilledRectFade:viiiiuub DrawSetTextureRGBAEx:vipiii "
            + "DrawSetTextScale:vff SetBitmapFontGlyphSet:buzffi AddBitmapFontFile:bz SetBitmapFontName:vzz "
            + "GetBitmapFontName:zz ClearTemporaryFontCache:v GetIconImageForFullPath:pz DrawUnicodeString:vwi "
            + "PrecacheFontCharacters:vuw GetFontName:zu ForceScreenSizeOverride:bbii ForceScreenPosOffset:bbii "
            + "OffsetAbsPos:vpp SetAbsPosForContext:viii GetAbsPosForContext:vipp ResetFontCaches:v "
            + "IsScreenSizeOverrideActive:b IsScreenPosOverrideActive:b DestroyTextureID:vi GetTextureNumFrames:ii "
            + "DrawSetTextureFrame:viip GetClipRect:vpppp SetClipRect:viiii DrawTexturedRectEx:vp "
            + "GetKernedCharWidth:vutttppp DrawUpdateRegionTextureRGBA:viiipiii BHTMLWindowNeedsPaint:bp "
            + "DrawSetTextureRGBALinear:vipii GetWebkitHTMLUserAgentString:z AccessChromeHTMLController:p "
            + "SetAppDrivesInput:vb EnableWindowsMessages:vb Begin3DPaint:viiiib End3DPaint:vb DisableClipping:vb "
            + "SetMouseCallbacks:vpp InstallPlaySoundFunc:vp DrawColoredCircle:viifiiii DrawColoredText:vuiiiiiiz. "
            + "DrawColoredTextRect:vuiiiiiiiiz. DrawTextHeight:vuipz. DrawTextLen:iuz. DrawPanelIn3DSpace:vupiiff "
            + "DrawSetTextureMaterial:vip HandleInputEvent:bp Set3DPaintTempRenderTarget:vz "
            + "Reset3DPaintTempRenderTarget:v DrawGetTextureMaterial:pi SetInputContext:vp "
            + "DrawSetSubTextureRGBA:viiipii DrawTexturedSubRectGradient:viiiiffffS4S4b",
        "MatSystemSurface006 IMatSystemSurface gmod64.64 *66+0x10 GetEmbeddedPanel:m SetEmbeddedPanel:vm "
            + "PushMakeCurrent:vmb PopMakeCurrent:vm *75+14x17 CreateHTMLWindow:ppm *75+32x13 SetAsTopMost:vmb "
            + "BringToFront:vm SetForegroundWindow:vm SetPanelVisible:vmb SetMinimized:vmb IsMinimized:bm "
            + "FlashWindow:vmb SetTitle:vmw SetAsToolBar:vmb CreatePopup:vmbbbbb SwapBuffers:vm Invalidate:vm "
            + "*75+57x6 RestrictPaintToSinglePanel:vmb SetModalPanel:vm GetModalPanel:m UnlockCursor:v "
            + "LockCursor:v SetTranslateExtendedKeys:vb GetTopmostPopup:m SetTopLevelFocus:vm *75+71x10 "
            + "GetNotifyPanel:m SetNotifyIcon:vmumz PlaySound:vz GetPopupCount:i GetPopup:mi "
            + "ShouldPaintChildPanel:bm RecreateContext:bm AddPanel:vm ReleasePanel:vm MovePopupToFront:vm "
            + "MovePopupToBack:vm SolveTraverse:vmb PaintTraverse:vm EnableMouseCapture:vmb *75+95x13 GetTitle:wm "
            + "*75+109x11 PaintTraverseEx:vmb GetZPos:f SetPanelForInput:vm *75+123x45 DrawPanelIn3DSpace:vmpiiff "
            + "*75+169x8",
        "MatSystemSurface006 IMatSystemSurface orangebox,l4d,l4d2 *64+0x6 *75+10x11 *75+23x14 "
            + "DrawSetTextureRGBA:vipiiib DrawSetTexture:vi *75+40x23 RestrictPaintToSinglePanel:vu *75+64x9 "
            + "*75+74x33 DrawTexturedPolygon:vip GetTitle:wu IsCursorLocked:b SetWorkspaceInsets:viiii *75+112x11 "
            + "*75+124x11 GetResolutionKey:z AttachToWindow:vpb EnableWindowsMessages:vb Begin3DPaint:viiii "
            + "End3DPaint:v *75+160x4 DrawColoredText:iuiiiiiiz. *75+165x8",
        "MatSystemSurface006 IMatSystemSurface swarm,portal2 *65+0x9 *77+6x25 DrawSetTextureRGBA:vipii "
            + "*77+32x24 *75+63x10 *75+74x61 GetResolutionKey:z *75+135x15 SetAppDrivesInput:vb *77+127x7 "
            + "*75+164x11",
        "MatSystemSurface006 IMatSystemSurface csgo *75+0x21 *78+20x145",
        "MatSystemSurface008 IMatSystemSurface gmod *77+0x36 DeleteTextureByID:bi *75+43x15 "
            + "SetCursorAlwaysVisible:vb *77+51x15 SetFontGlyphSet_Extended:buziiiiib AddCustomFontFile:bzz "
            + "GetFontTall:iu GetFontTallRequested:iu *75+76x35 *75+112x13 DrawSetTextureRGBAEx *78+121x11 "
            + "GetFontFamilyName:zu GetKernedCharWidth:vutttpp ForceScreenSizeOverride:bbii "
            + "ForceScreenPosOffset:bbii OffsetAbsPos:vpp ResetFontCaches:v GetTextureNumFrames:ii "
            + "DrawSetTextureFrame:viip IsScreenSizeOverrideActive:b IsScreenPosOverrideActive:b "
            + "DestroyTextureID:vi DrawUpdateRegionTextureRGBA:viiipiii BHTMLWindowNeedsPaint:bp "
            + "GetWebkitHTMLUserAgentString:z AccessChromeHTMLController:p SetFullscreenViewport:viiii "
            + "GetFullscreenViewport:vpppp PushFullscreenViewport:v PopFullscreenViewport:v SetSoftwareCursor:vb "
            + "PaintSoftwareCursor:v GMOD_ClearFontCache:v GMOD_GetTextSize:vuwpp GMOD_DrawGetColor:S4 "
            + "GMOD_DrawGetTextColor:S4 *17+15x4 EnableWindowsMessages:vb Begin3DPaint:viiiib End3DPaint:v "
            + "DisableClipping:vb SetClippingRect:viiii *77+131x12 DrawGetTextureMaterial:pi DrawGetTextureId:ip",
        "MatSystemSurface008 IMatSystemSurface valve.32,tf2.32,css.32,hl2dm.32 *80+0x68 *80+69x51 *78+120x12 "
            + "*80+132x14 Deprecated_AccessChromeHTMLController:p *80+147x6 AttachToWindow:vpb *80+161x4 "
            + "GetClippingRect:vppppp *80+165x14 GetFullscreenViewportAndRenderTarget:vppppp "
            + "SetFullscreenViewportAndRenderTarget:viiiip DrawGetTextureId:ip BeginSkinCompositionPainting:v "
            + "EndSkinCompositionPainting:v DrawSetTextureRGBAEx2:vipiiib",
        "MatSystemSurface008 IMatSystemSurface valve.64,tf2.64,css.64,hl2dm.64 *64+0x6 *76+10x11 *76+23x14 "
            + "*80+31x8 *76+45x13 *80+52x6 RestrictPaintToSinglePanel:vm *76+64x9 *80+69x8 *76+81x30 *76+112x23 "
            + "*81+129x37 *76+168x6 *81+172x6",
        "MatSystemSurface008 IMatSystemSurface sdk2013 *81+0x177",
        "MatSystemSurface008 IMatSystemSurface bms *78+0x34 *81+31x143",
        "MaterialSystemHardwareConfig012 IMaterialSystemHardwareConfig gmod,gmod64,sdk2013,bms "
            + "HasDestAlphaBuffer:b HasStencilBuffer:b GetFrameBufferColorDepth:i GetSamplerCount:i "
            + "HasSetDeviceGammaRamp:b SupportsCompressedTextures:b SupportsCompressedVertices:i "
            + "SupportsNormalMapCompression:b SupportsVertexAndPixelShaders:b SupportsPixelShaders_1_4:b "
            + "SupportsStaticControlFlow:b SupportsPixelShaders_2_0:b SupportsVertexShaders_2_0:b "
            + "MaximumAnisotropicLevel:i MaxTextureWidth:i MaxTextureHeight:i TextureMemorySize:i "
            + "SupportsOverbright:b SupportsCubeMaps:b SupportsMipmappedCubemaps:b SupportsNonPow2Textures:b "
            + "GetTextureStageCount:i NumVertexShaderConstants:i NumPixelShaderConstants:i MaxNumLights:i "
            + "SupportsHardwareLighting:b MaxBlendMatrices:i MaxBlendMatrixIndices:i MaxTextureAspectRatio:i "
            + "MaxVertexShaderBlendMatrices:i MaxUserClipPlanes:i UseFastClipping:b GetDXSupportLevel:i "
            + "GetShaderDLLName:z ReadPixelsFromFrontBuffer:b PreferDynamicTextures:b SupportsHDR:b "
            + "HasProjectedBumpEnv:b SupportsSpheremapping:b NeedsAAClamp:b NeedsATICentroidHack:b "
            + "SupportsColorOnSecondStream:b SupportsStaticPlusDynamicLighting:b PreferReducedFillrate:b "
            + "GetMaxDXSupportLevel:i SpecifiesFogColorInLinearSpace:b SupportsSRGB:b FakeSRGBWrite:b "
            + "CanDoSRGBReadFromRTs:b SupportsGLMixedSizeTargets:b IsAAEnabled:b GetVertexTextureCount:i "
            + "GetMaxVertexTextureDimension:i MaxTextureDepth:i GetHDRType:i GetHardwareHDRType:i "
            + "SupportsPixelShaders_2_b:b SupportsStreamOffset:b StencilBufferBits:i MaxViewports:i "
            + "OverrideStreamOffsetSupport:vbb GetShadowFilterMode:i NeedsShaderSRGBConversion:i "
            + "UsesSRGBCorrectBlending:b SupportsShaderModel_3_0:b HasFastVertexTextures:b MaxHWMorphBatchCount:i "
            + "ActuallySupportsPixelShaders_2_b:b SupportsHDRMode:bi GetHDREnabled:b SetHDREnabled:vb "
            + "SupportsBorderColor:b SupportsFetch4:b",
        "MaterialSystemHardwareConfig012 IMaterialSystemHardwareConfig valve,tf2,css,hl2dm *85+0x73 "
            + "CanStretchRectFromTextures:b",
        "MaterialSystemHardwareConfig012 IMaterialSystemHardwareConfig orangebox,l4d,l4d2 *85+0x10 *85+11x36 "
            + "*85+50x23",
        "MaterialSystemHardwareConfig012 IMaterialSystemHardwareConfig episode1 HasDestAlphaBuffer:b "
            + "HasStencilBuffer:b GetFrameBufferColorDepth:i GetNumTextureUnits:i HasSetDeviceGammaRamp:b "
            + "SupportsCompressedTextures:b *87+8x12 GetNumTextureStages:i *87+21x33",
        "MaterialSystemHardwareConfig013 IMaterialSystemHardwareConfig gmod64 *85+0x73",
        "MaterialSystemHardwareConfig013 IMaterialSystemHardwareConfig swarm,portal2 "
            + "GetFrameBufferColorDepth:i GetSamplerCount:i HasSetDeviceGammaRamp:b SupportsCompressedVertices:i "
            + "*85+13x4 SupportsMipmappedCubemaps:b NumVertexShaderConstants:i NumPixelShaderConstants:i "
            + "MaxNumLights:i *85+28x9 NeedsAAClamp:b NeedsATICentroidHack:b *87+43x4 GetVertexSamplerCount:i "
            + "*85+52x4 *85+57x7 HasFastVertexTextures:b MaxHWMorphBatchCount:i *85+68x5 GetShadowDepthBias:f "
            + "GetShadowSlopeScaleDepthBias:f PreferZPrepass:b SuppressPixelShaderCentroidHackFixup:b "
            + "PreferTexturesInHWMemory:b PreferHardwareSync:b ActualHasFastVertexTextures:b "
            + "SupportsShadowDepthTextures:b GetShadowDepthTextureFormat:i GetNullTextureFormat:i "
            + "GetMinDXSupportLevel:i IsUnsupported:b",
        "MaterialSystemHardwareConfig013 IMaterialSystemHardwareConfig csgo GetFrameBufferColorDepth:i "
            + "GetSamplerCount:i HasSetDeviceGammaRamp:b SupportsStaticControlFlow:b *90+3x23 *85+47x4 *90+27x9 "
            + "GetShadowFilterMode:ibb *90+37x18 GetHighPrecisionShadowDepthTextureFormat:i GetNullTextureFormat:i "
            + "GetMinDXSupportLevel:i IsUnsupported:b GetLightMapScaleFactor:f SupportsCascadedShadowMapping:b "
            + "GetCSMQuality:i SupportsBilinearPCFSampling:b GetCSMShaderMode:ii GetCSMAccurateBlending:b "
            + "SetCSMAccurateBlending:vb SupportsResolveDepth:b HasFullResolutionDepthTexture:b "
            + "GetHWSpecificShaderDLLName:z HasStencilBuffer:b NumBooleanVertexShaderConstants:i "
            + "NumIntegerVertexShaderConstants:i NumBooleanPixelShaderConstants:i NumIntegerPixelShaderConstants:i",
        "MenuSystem002 IMenuSystem gmod destructor Init:ipppp Shutdown:v SetupNetworkString:vp Think:v "
            + "StartLua:v ServerDetails OnLuaError:vpp SendProblemToMenu:vziz IsServerBlacklisted:bzzzzz "
            + "OnPauseMenuBlockedTooManyTimes:v",
        "MenuSystem002 IMenuSystem gmod64 *92+0x6 ServerDetails:vzzziz *92+7x4",
        "NetworkSystemVersion001 INetworkSystem gmod *42+0x5 RegisterMessage:bp StartServer:bt "
            + "ShutdownServer:v ServerReceiveMessages:v ServerSendMessages:v StartClient:bt ShutdownClient:v "
            + "ClientSendMessages:v ClientReceiveMessages:v ConnectClientToServer:pzi "
            + "DisconnectClientFromServer:vp FirstNetworkEvent:p NextNetworkEvent:p GetLocalHostName:z "
            + "GetLocalAddress:z",
        "NetworkSystemVersion001 INetworkSystem gmod64 *43+0x9 *94+5x15",
        "PlayerInfoManager002 IPlayerInfoManager "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2,swarm,portal2,csgo GetPlayerInfo:pp "
            + "GetGlobalVars:p",
        "QueuedLoaderVersion001 IQueuedLoader gmod64 *43+0x9 InstallLoader:vip InstallProgress:vp "
            + "BeginMapLoading:bzbb EndMapLoading:vb AddJob:bp AddMapResource:vz DynamicLoadMapResource:vzppp "
            + "QueueDynamicLoadFunctor:vp CompleteDynamicLoad:b ClaimAnonymousJob:bzppp ClaimAnonymousJob:bzppp "
            + "IsMapLoading:b IsSameMapLoading:b IsFinished:b IsBatching:b IsDynamic:b GetSpewDetail:i PurgeAll:v",
        "QueuedLoaderVersion001 IQueuedLoader orangebox,l4d,l4d2 *42+0x5 *97+9x6 *97+18x6 GetSpewDetail:i "
            + "PurgeAll:v",
        "QueuedLoaderVersion001 IQueuedLoader swarm,portal2 *43+0x8 *98+5x13 PurgeAll:vpi",
        "QueuedLoaderVersion001 IQueuedLoader csgo *97+0x15 *99+14x8",
        "QueuedLoaderVersion004 IQueuedLoader gmod,sdk2013 *98+0x11 *97+15x12",
        "QueuedLoaderVersion004 IQueuedLoader gmod64 *97+0x27",
        "QueuedLoaderVersion004 IQueuedLoader valve,tf2,css,hl2dm *101+0x14 "
            + "QueueCleanupDynamicLoadFunctor:vp CleanupDynamicLoad:b *97+18x9",
        "QueuedLoaderVersion004 IQueuedLoader bms *99+0x14 *97+15x12",
        "SceneFileCache002 ISceneFileCache "
            + "gmod.32,valve.32,tf2.32,css.32,hl2dm.32,sdk2013.32,orangebox,l4d,l4d2 *42+0x5 GetSceneBufferSize:uz "
            + "GetSceneData:bzpu GetSceneCachedData:bzp GetSceneCachedSound:sii GetSceneString:zs Reload:v",
        "SceneFileCache002 ISceneFileCache gmod.64,valve.64,tf2.64,css.64,hl2dm.64,sdk2013.64 *42+0x5 "
            + "GetSceneBufferSize:mz GetSceneData:bzpm *105+7x4",
        "SceneFileCache002 ISceneFileCache gmod64.32,csgo.32 *43+0x9 *105+5x6",
        "SceneFileCache002 ISceneFileCache gmod64.64,csgo.64 *43+0x9 *106+5x6",
        "SceneFileCache002 ISceneFileCache bms.32,swarm.32,portal2.32 *43+0x8 *105+5x6",
        "SceneFileCache002 ISceneFileCache bms.64,swarm.64,portal2.64 *43+0x8 *106+5x6",
        "ServerGameEnts001 IServerGameEnts gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,episode1 "
            + "destructor SetDebugEdictBase:vp MarkEntitiesAsTouching:vpp FreeContainingEntity:vp "
            + "BaseEntityToEdict:pp EdictToBaseEntity:pp CheckTransmit:vppi",
        "ServerGameEnts001 IServerGameEnts l4d,l4d2,swarm,portal2,csgo destructor *111+2x5 "
            + "PrepareForFullUpdate:vp",
        "SoundSystem001 ISoundSystem gmod,valve,tf2,css,hl2dm,sdk2013,orangebox,l4d,l4d2,episode1 *42+0x5 "
            + "Update:vf Flush:v FindOrAddSound:pz LoadSound:pz PlaySound:vpfp IsSoundPlaying:bp FindMixer:pp "
            + "StopAll:v StopSound:vp",
        "SoundSystem001 ISoundSystem gmod64,csgo *43+0x9 *113+5x9",
        "SoundSystem001 ISoundSystem bms,swarm,portal2 *43+0x8 *113+5x9",
        "SourceVirtualReality001 ISourceVirtualReality gmod,valve,tf2,css,hl2dm,sdk2013 *42+0x5 destructor "
            + "ShouldRunInVR:b IsHmdConnected:b GetViewportBounds:vipppp DoDistortionProcessing:bi "
            + "CompositeHud:bipbbb GetMideyePose:S64 SampleTrackingState:bff GetDisplayBounds:bp "
            + "GetEyeProjectionMatrix:bpifff GetMidEyeFromEye:S64i GetVRModeAdapter:i WillDriftInYaw:b "
            + "CreateRenderTargets:vp ShutdownRenderTargets:v GetRenderTarget:pii "
            + "GetRenderTargetFrameBufferDimensions:vpp Activate:b Deactivate:v ShouldForceVRMode:b "
            + "SetShouldForceVRMode:v",
        "SourceVirtualReality001 ISourceVirtualReality gmod64 *43+0x9 *116+5x21",
        "SourceVirtualReality001 ISourceVirtualReality bms *43+0x8 *116+5x21",
        "SpatialPartition001 ISpatialPartition gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms destructor "
            + "CreateHandle:tpipp CreateHandle:tp DestroyHandle:vt Insert:vit Remove:vt Remove:vit "
            + "RemoveAndInsert:viit ElementMoved:vtpp HideElement:it UnhideElement:vti InstallQueryCallback_V1:vp "
            + "RemoveQueryCallback:vp EnumerateElementsInBox:vippbp EnumerateElementsInSphere:vipfbp "
            + "EnumerateElementsAlongRay:vipbp EnumerateElementsAtPoint:vipbp SuppressLists:vib "
            + "GetSuppressedLists:i RenderAllObjectsInTree:vf RenderObjectsInPlayerLeafs:vppf "
            + "RenderLeafsForRayTraceStart:vf RenderLeafsForRayTraceEnd:v RenderLeafsForHullTraceStart:vf "
            + "RenderLeafsForHullTraceEnd:v RenderLeafsForBoxStart:vf RenderLeafsForBoxEnd:v "
            + "RenderLeafsForSphereStart:vf RenderLeafsForSphereEnd:v RenderObjectsInBox:vppf "
            + "RenderObjectsInSphere:vpff RenderObjectsAlongRay:vpf ReportStats:vz InstallQueryCallback:vp",
        "SpatialPartition001 ISpatialPartition orangebox,l4d *119+1x33",
        "SpatialPartition001 ISpatialPartition l4d2 *119+0x11 InstallQueryCallback:vp *119+12x21",
        "SpatialPartition001 ISpatialPartition swarm,portal2,csgo *121+1x32",
        "SpatialPartition001 ISpatialPartition episode1 *119+1x8 FastRemove:it FastInsert:vti *121+11x22",
        "StaticPropMgrClient004 IStaticPropMgrClient gmod,orangebox,l4d,l4d2 "
            + "CreateVPhysicsRepresentations:vppp TraceRayAgainstStaticProp:vpip IsStaticProp:bS4 IsStaticProp:bp "
            + "GetStaticPropByIndex:pi ComputePropOpacity:vpf AddDecalToStaticProp:vppiibp "
            + "AddShadowToStaticProp:vtp RemoveAllShadowsFromStaticProp:vp "
            + "GetStaticPropMaterialColorAndLighting:vpipp GetAllStaticProps:vp GetAllStaticPropsInAABB:vppp "
            + "GetAllStaticPropsInOBB:vppppp DrawStaticProps:vpibb",
        "StaticPropMgrClient004 IStaticPropMgrClient gmod64,valve,tf2,css,hl2dm,sdk2013,bms *124+0x14 "
            + "AddColorDecalToStaticProp:vppiibpbS4",
        "StaticPropMgrClient004 IStaticPropMgrClient episode1 *124+0x13 DrawStaticProps:vpi",
        "StaticPropMgrClient005 IStaticPropMgrClient swarm,portal2,csgo *124+0x5 *124+6x7 "
            + "DrawStaticProps:vppibb GetLightingOrigins:vpiipi",
        "StaticPropMgrServer002 IStaticPropMgrServer "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2,swarm,portal2,csgo,episode1 *124+0x5 "
            + "GetAllStaticProps:vp GetAllStaticPropsInAABB:vppp GetAllStaticPropsInOBB:vppppp",
        "VAvi001 IAvi gmod.32,valve.32,tf2.32,css.32,hl2dm.32,sdk2013.32 *42+0x5 SetMainWindow:vp "
            + "StartAVI:tp FinishAVI:vt AppendMovieSound:vtpu AppendMovieFrame:vtp CreateAVIMaterial:tzzz "
            + "DestroyAVIMaterial:vt SetTime:vtf *42+13x4 GetFrameCount:it SetFrame:vtf "
            + "PlayWindowsMediaVideo:vzpiif",
        "VAvi001 IAvi gmod.64,valve.64,tf2.64,css.64,hl2dm.64,sdk2013.64 *129+0x8 AppendMovieSound:vtpm "
            + "*129+9x11",
        "VAvi001 IAvi gmod64.32 *43+0x9 *129+5x15",
        "VAvi001 IAvi gmod64.64 *131+0x12 *130+8x12",
        "VAvi001 IAvi bms.32 *43+0x8 *129+5x15",
        "VAvi001 IAvi bms.64 *133+0x11 *130+8x12",
        "VAvi001 IAvi orangebox,l4d,l4d2,episode1.32 *129+0x19",
        "VAvi001 IAvi swarm.32,portal2.32 *133+0x22",
        "VAvi001 IAvi swarm.64,portal2.64 *134+0x22",
        "VAvi001 IAvi csgo.32 *131+0x23",
        "VAvi001 IAvi csgo.64 *132+0x23",
        "VAvi001 IAvi episode1.64 *130+0x19",
        "VBAllocTracker001 IVBAllocTracker gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms CountVB:vpbiim "
            + "UnCountVB:vp TrackMeshAllocations:bz",
        "VBAllocTracker001 IVBAllocTracker orangebox,l4d,l4d2,swarm,portal2,csgo CountVB:vpbiim UnCountVB:vp "
            + "TrackMeshAllocations:vz",
        "VBaseFileSystem011 IBaseFileSystem gmod Read:ipip Write:ipip Open:pzzz Close:vp Seek:vpli Tell:up "
            + "Size:uzz Size:up Flush:vp Precache:bzz FileExists:bzz IsFileWritable:bzz SetFileWritable:bzbz "
            + "GetFileTime:izz ReadFile:bzzpiip WriteFile:bzzp UnzipFile:bzzz",
        "VBaseFileSystem011 IBaseFileSystem gmod64 *143+0x5 Tell:mp Size:mzz Size:mp *143+8x9",
        "VBaseFileSystem011 IBaseFileSystem valve,tf2,css,hl2dm,sdk2013,bms,orangebox,swarm,portal2,csgo "
            + "*143+0x4 Seek:vpii *143+5x12",
        "VBaseFileSystem011 IBaseFileSystem episode1 *145+0x16",
        "VBaseFileSystem012 IBaseFileSystem l4d,l4d2 *145+0x17",
        "VBik001 IBik orangebox,l4d,l4d2 *42+0x5 CreateMaterial:tzzz DestroyMaterial:vt *42+12x5 "
            + "GetFrameCount:it SetFrame:vtf SetDirectSoundDevice:bp",
        "VBik001 IBik swarm,portal2 *43+0x8 CreateMaterial:tzzzi DestroyMaterial:vt Update:bt "
            + "ReadyForSwap:bt *129+13x5 GetFrame:it SetFrame:vtf SetDirectSoundDevice:bp SetMilesSoundDevice:bp "
            + "Pause:vt Unpause:vt GetGlobalMaterialAllocationNumber:i",
        "VBik001 IBik csgo *43+0x9 *149+8x16",
        "VCENTERPRINT002 ICenterPrint "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2,episode1 SetTextColor:viiii Print:vw "
            + "Print:vz ColorPrint:viiiiw ColorPrint:viiiiz Clear:v",
        "VCLIENTENGINETOOLS001 IClientEngineTools "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2,swarm,portal2,csgo destructor "
            + "LevelInitPreEntityAllTools:v LevelInitPostEntityAllTools:v LevelShutdownPreEntityAllTools:v "
            + "LevelShutdownPostEntityAllTools:v PreRenderAllTools:v PostRenderAllTools:v PostToolMessage:vup "
            + "AdjustEngineViewport:vpppp SetupEngineView:bppp SetupAudioState:bp VGui_PreRenderAllTools:vi "
            + "VGui_PostRenderAllTools:vi IsThirdPersonCamera:b InToolMode:b",
        "VCLIENTENGINETOOLS001 IClientEngineTools episode1 *152+0x10 SetupEngineMicrophone:bpp "
            + "VGui_PreRenderAllTools:vi VGui_PostRenderAllTools:vi IsThirdPersonCamera:b",
        "VCLIENTTOOLS001 IClientTools gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2 "
            + "destructor AttachToEntity:up DetachFromEntity:vp IsValidHandle:bu GetNumRecordables:i "
            + "GetRecordable:ui NextEntity:pp SetEnabled:vub SetRecording:vub ShouldRecord:bu "
            + "GetToolHandleForEntityByIndex:ui GetModelIndex:iu GetModelName:zu GetClassname:zu "
            + "AddClientRenderable:vpi RemoveClientRenderable:vp SetRenderGroup:vpi MarkClientRenderableDirty:vp "
            + "UpdateProjectedTexture:vtb DrawSprite:bpffiipfp GetLocalPlayer:p GetLocalPlayerEyePosition:bppp "
            + "CreateShadow:tS4i DestroyShadow:vt CreateFlashlight:tp DestroyFlashlight:vt "
            + "UpdateFlashlightState:vtp AddToDirtyShadowList:vtb MarkRenderToTextureShadowDirty:vt "
            + "EnableRecordingMode:vb IsInRecordingMode:b TriggerTempEntity:vp GetOwningWeaponEntIndex:ii "
            + "GetEntIndex:ip FindGlobalFlexcontroller:iz GetGlobalFlexControllerName:zi GetOwnerEntity:pp "
            + "IsPlayer:bp IsBaseCombatCharacter:bp IsNPC:bp GetAbsOrigin:S12u GetAbsAngles:S12u "
            + "ReloadParticleDefintions:vzpi PostToolMessage:vp EnableParticleSystems:vb IsRenderingThirdPerson:b",
        "VCLIENTTOOLS001 IClientTools swarm,portal2,csgo destructor AttachToEntity:up DetachFromEntity:vp "
            + "GetEntity:pu *154+3x5 SetRecording:vpb *154+8x6 AddClientRenderable:vpbii RemoveClientRenderable:vp "
            + "SetTranslucencyType:vpi MarkClientRenderableDirty:vp UpdateProjectedTexture:vtb DrawSprite:vpffS4 "
            + "*154+19x19 IsCombatCharacter:bp IsNPC:bp IsRagdoll:bp IsViewModel:bp IsViewModelOrAttachment:bp "
            + "IsWeapon:bp IsSprite:bp IsProp:bp IsBrush:bp GetAbsOrigin:S12u GetAbsAngles:S12u "
            + "ReloadParticleDefintions:vzpi FirstParticleSystem:p NextParticleSystem:pp PostToolMessage:vp "
            + "EnableParticleSystems:vb IsRenderingThirdPerson:b",
        "VCLIENTTOOLS001 IClientTools episode1 destructor AttachToEntity:up *154+3x6 *154+10x8 "
            + "DrawSprite:bpffiipp *154+20x4 *154+27x15",
        "VClient015 IBaseClientDLL orangebox,l4d,l4d2 Init:ippp PostInit:v Shutdown:v LevelInitPreEntity:vz "
            + "LevelInitPostEntity:v LevelShutdown:v GetAllClasses:p HudVidInit:i HudProcessInput:vb HudUpdate:vb "
            + "HudReset:v HudText:vz IN_ActivateMouse:v IN_DeactivateMouse:v IN_Accumulate:v IN_ClearStates:v "
            + "IN_IsKeyDown:bzp IN_KeyEvent:iiiz CreateMove:vifb ExtraMouseSample:vfb "
            + "WriteUsercmdDeltaToBuffer:bpiib EncodeUserCmdToBuffer:vpi DecodeUserCmdFromBuffer:vpi "
            + "View_Render:vp RenderView:vpii View_Fade:vp SetCrosshairAngle:vp InitSprite:vpz ShutdownSprite:vp "
            + "GetSpriteSize:i VoiceStatus:vii InstallStringTableCallback:vz FrameStageNotify:vi "
            + "DispatchUserMessage:bip SaveInit:pi SaveWriteFields:vpzpppi SaveReadFields:vpzpppi PreSave:vp "
            + "Save:vp WriteSaveHeaders:vp ReadRestoreHeaders:vp Restore:vpb DispatchOnRestore:v "
            + "GetStandardRecvProxies:p WriteSaveGameScreenshot:vz EmitSentenceCloseCaption:vz "
            + "EmitCloseCaption:vzf CanRecordDemo:bzi WriteSaveGameScreenshotOfSize:vzii GetPlayerView:bp "
            + "SetupGameProperties:vpp GetPresenceID:uz GetPropertyIdString:zu GetPropertyDisplayString:vuuzi "
            + "StartStatsReporting:vpb InvalidateMdlCache:v IN_SetSampleTime:vf",
        "VClient016 IBaseClientDLL swarm,portal2,csgo Connect:ipp Init:ipp *157+1x19 "
            + "WriteUsercmdDeltaToBuffer:bipiib EncodeUserCmdToBuffer:vipi DecodeUserCmdFromBuffer:vipi *157+23x7 "
            + "VoiceStatus:viii *157+31x17 OnDemoRecordStart:vz OnDemoRecordStop:v OnDemoPlaybackStart:vz "
            + "OnDemoPlaybackStop:v RecordDemoPolishUserInput:vi CacheReplayRagdolls:bzi "
            + "WriteSaveGameScreenshotOfSize:vzii GetPlayerView:bp ShouldHideLoadingPlaque:b InvalidateMdlCache:v "
            + "IN_SetSampleTime:vf OnActiveSplitscreenPlayerChanged:vi OnSplitScreenStateChanged:v "
            + "CenterStringOff:v OnScreenSizeChanged:vii InstantiateMaterialProxy:pz "
            + "GetFullscreenClientDLLVPanel:u MarkEntitiesAsTouching:vpp OnKeyBindingChanged:vizz SetBlurFade:vf "
            + "ResetHudCloseCaption:v HandleGameUIEvent:bp SupportsRandomMaps:b",
        "VClient017 IBaseClientDLL gmod,gmod64 Init:ipppp PostInit:v Shutdown:v ReplayInit:bp "
            + "ReplayPostInit:b *157+3x14 IN_OnMouseWheeled:vi *157+17x31 *158+49x4 ShouldDrawDropdownConsole:b "
            + "GetScreenWidth:i GetScreenHeight:i WriteSaveGameScreenshotOfSize:vziibb *157+49x8 "
            + "ReloadFilesInList:vp HandleUiToggle:b ShouldAllowConsole:b GetRenamedRecvTableInfos:p "
            + "GetClientUIMouthInfo:p FileReceived:vzu TranslateEffectForVisionFilter:zzz "
            + "ClientAdjustStartSoundParams:vp DisconnectAttempt:b GMOD_ReceiveServerMessage:vpi "
            + "GMOD_DoSnapshots:v GMOD_VoiceVolume:vuf GMOD_OnDrawSkybox:v IN_MouseWheelAnalog:vi "
            + "GMOD_RequestLuaFiles:v GMOD_SignOnStateChanged:viii GMOD_OnAllSoundsStoppedCL:v",
        "VClient017 IBaseClientDLL valve,tf2,css,hl2dm Init:ippp *159+1x75 "
            + "IsConnectedUserInfoChangeAllowed:bp BHaveChatSuspensionInCurrentMatch:b "
            + "DisplayVoiceUnavailableMessage:v",
        "VClient017 IBaseClientDLL sdk2013,bms *160+0x77",
        "VClientEntityList003 IClientEntityList "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2,episode1 GetClientNetworkable:pi "
            + "GetClientNetworkableFromHandle:pS4 GetClientUnknownFromHandle:pS4 GetClientEntity:pi "
            + "GetClientEntityFromHandle:pS4 NumberOfEntities:ib GetHighestEntityIndex:i SetMaxEntities:vi "
            + "GetMaxEntities:i",
        "VClientEntityList003 IClientEntityList swarm,portal2,csgo *162+0x9 GetClientNetworkableArray:p",
        "VClientPrediction001 IPrediction "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2,swarm,portal2,csgo destructor Init:v "
            + "Shutdown:v Update:vibii PreEntityPacketReceived:vii PostEntityPacketReceived:v "
            + "PostNetworkDataReceived:vi OnReceivedUncompressedPacket:v GetViewOrigin:vp SetViewOrigin:vp "
            + "GetViewAngles:vp SetViewAngles:vp GetLocalViewAngles:vp SetLocalViewAngles:vp",
        "VClientPrediction001 IPrediction episode1 *164+0x8 GetWaterLevel:i *164+8x6",
        "VCvarQuery001 ICvarQuery gmod,valve,tf2,css,hl2dm,sdk2013,orangebox,l4d,l4d2 *42+0x5 "
            + "AreConVarsLinkable:bpp",
        "VCvarQuery001 ICvarQuery gmod64,csgo *43+0x9 AreConVarsLinkable:bpp",
        "VCvarQuery001 ICvarQuery bms,swarm,portal2 *43+0x8 AreConVarsLinkable:bpp",
        "VDataCache003 IDataCache gmod,valve,tf2,css,hl2dm,sdk2013,orangebox,l4d,l4d2,episode1 *42+0x5 "
            + "SetSize:vi SetOptions:vu SetSectionLimits:vzp GetStatus:vpp AddSection:ppzpb RemoveSection:vzb "
            + "FindSection:pz Purge:uu Flush:ubb OutputReport:viz",
        "VDataCache003 IDataCache gmod64,csgo *43+0x9 *169+5x10 GetSectionCount:i GetSectionName:zi",
        "VDataCache003 IDataCache bms *43+0x8 *169+5x10",
        "VDataCache003 IDataCache swarm,portal2 *171+0x18 GetSectionCount:i GetSectionName:zi",
        "VDebugOverlay003 IVDebugOverlay gmod,gmod64,sdk2013,orangebox,l4d,l4d2 "
            + "AddEntityTextOverlay:viifiiiiz. AddBoxOverlay:vppppiiiif AddTriangleOverlay:vpppiiiibf "
            + "AddLineOverlay:vppiiibf AddTextOverlay:vpifz. AddTextOverlay:vpfz. AddScreenTextOverlay:vfffiiiiz "
            + "AddSweptBoxOverlay:vpppppiiiif AddGridOverlay:vp ScreenPosition:iffp ScreenPosition:ipp GetFirst:p "
            + "GetNext:pp ClearDeadOverlays:v ClearAllOverlays:v AddTextOverlayRGB:vpifiiiiz. "
            + "AddTextOverlayRGB:vpifffffz. AddLineOverlayAlpha:vppiiiibf AddBoxOverlay2:vppppppf",
        "VDebugOverlay003 IVDebugOverlay valve *173+0x19 AddScreenTextOverlay2:vffifiiiiz DrawMesh:vp",
        "VDebugOverlay003 IVDebugOverlay tf2,css,hl2dm *174+0x20",
        "VDebugOverlay003 IVDebugOverlay bms *173+0x6 AddScreenTextOverlay:vffifiiiiz *173+6x13",
        "VDebugOverlay003 IVDebugOverlay episode1 *173+0x17",
        "VDebugOverlay004 IVDebugOverlay swarm,portal2,csgo AddEntityTextOverlay:viifiiiiz. "
            + "AddBoxOverlay:vppppiiiif AddSphereOverlay:vpfiiiiiif *173+2x7 AddCoordFrameOverlay:vpfp *173+9x10 "
            + "PurgeTextOverlays:v",
        "VENGINETOOL003 IEngineTool gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms destructor GetToolCount:i "
            + "GetToolName:zi SwitchToTool:vi IsTopmostTool:bp GetToolSystem:pi GetTopmostTool:p ShowCursor:vb "
            + "IsCursorVisible:b GetServerFactory:vp GetClientFactory:vp GetSoundDuration:fi GetSoundDuration:fz "
            + "IsSoundStillPlaying:bi StartSound:iibiizfippiibfi StopSoundByGuid:vi IsLoopingSound:bi "
            + "ReloadSound:vz StopAllSounds:v GetMono16Samples:fzp SetAudioState:vp Command:vz Execute:v "
            + "GetCurrentMap:z ChangeToMap:vz IsMapValid:bz RenderView:vpii IsInGame:b IsConnected:b "
            + "GetMaxClients:i IsGamePaused:b SetGamePaused:vb GetTimescale:f SetTimescale:vf GetRealTime:f "
            + "GetRealFrameTime:f Time:f HostFrameTime:f HostTime:f HostTick:i HostFrameCount:i ServerTime:f "
            + "ServerFrameTime:f ServerTick:i ServerTickInterval:f ClientTime:f ClientFrameTime:f ClientTick:i "
            + "SetClientFrameTime:vf ForceUpdateDuringPause:v GetModel:pu GetStudioModel:pu Con_NPrintf:viz. "
            + "Con_NXPrintf:vpz. GetGameDir:vzi GetScreenSize:vpp SetMainView:vpp GetPlayerView:bpiiii "
            + "CreatePickingRay:vpiipp PrecacheSound:bzb PrecacheModel:bzb InstallQuitHandler:vpp "
            + "TakeTGAScreenShot:vzii ForceSend:v IsRecordingMovie:b StartMovieRecording:vp EndMovieRecording:v "
            + "CancelMovieRecording:v GetActiveVideoRecorder:p StartRecordingVoiceToFile:vzz "
            + "StopRecordingVoiceToFile:v IsVoiceRecording:b TraceRay:vpupp TraceRayServer:vpupp "
            + "IsConsoleVisible:b GetPointContents:ip GetActiveDLights:ip GetLightingConditions:ippip "
            + "GetWorldToScreenMatrixForView:vpp CreatePartitionHandle:tpipp DestroyPartitionHandle:vt "
            + "InstallPartitionQueryCallback:vp RemovePartitionQueryCallback:vp ElementMoved:vtpp",
        "VENGINETOOL003 IEngineTool orangebox,l4d,l4d2 *179+0x68 GetRecordingAVIHandle:t *179+69x15",
        "VENGINETOOL003 IEngineTool swarm,portal2,csgo *179+0x9 LoadToolModule:bzb *179+9x7 "
            + "SetVolumeByGuid:vif *180+16x68 OnModeChanged:vb GetEngineHwnd:p GetSoundElapsedTime:fi "
            + "ValidateSoundCache:vz PrefetchSound:vz",
        "VENGINETOOLFRAMEWORK003 IEngineToolFramework "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2 *179+0x9",
        "VENGINETOOLFRAMEWORK003 IEngineToolFramework swarm,portal2,csgo *181+0x10",
        "VENGINE_GAMEUIFUNCS_VERSION004 IGameUIFuncs episode1 IsKeyDown:bzp Key_NameForKey:zi "
            + "Key_BindingForKey:zi GetVGUI2KeyCodeForBind:iz GetVideoModes:vpp SetFriendsID:vuz "
            + "GetDesktopResolution:vpp GetEngineKeyCodeForBind:iz IsConnectedToVACSecureServer:b",
        "VENGINE_GAMEUIFUNCS_VERSION005 IGameUIFuncs "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2 IsKeyDown:bzp "
            + "GetBindingForButtonCode:zi GetButtonCodeForBind:iz GetVideoModes:vpp SetFriendsID:vuz "
            + "GetDesktopResolution:vpp IsConnectedToVACSecureServer:b",
        "VENGINE_GAMEUIFUNCS_VERSION005 IGameUIFuncs swarm,portal2,csgo IsKeyDown:bzp "
            + "GetBindingForButtonCode:zi GetButtonCodeForBind:izi *185+3x4",
        "VENGINE_MATCHMAKING_VERSION001 IMatchmaking "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2 SessionNotification:vii "
            + "AddSessionProperty:vuzzz SetSessionProperties:vp SelectSession:vu ModifySession:v UpdateMuteList:v "
            + "StartHost:vb StartClient:vb StartGame:b CancelStartGame:b ChangeTeam:vz TellClientsToConnect:v "
            + "CancelCurrentOperation:v KickPlayerFromSession:vm JoinInviteSession:vp JoinInviteSessionByID:vS8 "
            + "EndStatsReporting:v GetSessionProperties:p PlayerIdToXuid:mi IsPlayerMuted:bim GetQosWithLIVE:S20 "
            + "PreventFullServerStartup:b",
        "VEngineClient012 IVEngineClient episode1.32 GetIntersectingSurfaces:ippfbpi GetLightForPoint:S12pb "
            + "TraceLineMaterialAndLighting:ppppp ParseFile:zzzi CopyFile:bzz GetScreenSize:vpp ServerCmd:vzb "
            + "ClientCmd:vz GetPlayerInfo:bip GetPlayerForUserID:ii TextMessageGet:pz Con_IsVisible:b "
            + "GetLocalPlayer:i LoadModel:pzb Time:f GetLastTimeStamp:f GetSentence:pp GetSentenceLength:fp "
            + "IsStreaming:bp GetViewAngles:vp SetViewAngles:vp GetMaxClients:i Key_Event:vii Key_LookupBinding:zz "
            + "StartKeyTrapMode:v CheckDoneKeyTrapping:bpp IsInGame:b IsConnected:b IsDrawingLoadingImage:b "
            + "Con_NPrintf:viz. Con_NXPrintf:vpz. Cmd_Argc:i Cmd_Argv:zi IsBoxVisible:ipp IsBoxInViewCluster:ipp "
            + "CullBox:bpp Sound_ExtraUpdate:v GetGameDirectory:z WorldToScreenMatrix:p WorldToViewMatrix:p "
            + "GameLumpVersion:ii GameLumpSize:ii LoadGameLump:bipi LevelLeafCount:i GetBSPTreeQuery:p "
            + "LinearToGamma:vpp LightStyleValue:fi ComputeDynamicLighting:vppp GetAmbientLightColor:vp "
            + "GetDXSupportLevel:i SupportsHDR:b Mat_Stub:vp GetLevelName:z GetVoiceTweakAPI:p "
            + "EngineStats_BeginFrame:v EngineStats_EndFrame:v FireEvents:v GetLeavesArea:ipi "
            + "DoesBoxTouchAreaFrustum:bppi SetHearingOrigin:vpp SentenceGroupPick:iizi "
            + "SentenceGroupPickSequential:iiziii SentenceIndexFromName:iz SentenceNameFromIndex:zi "
            + "SentenceGroupIndexFromName:iz SentenceGroupNameFromIndex:zi SentenceLength:fi "
            + "ComputeLighting:vppbpp ActivateOccluder:vib IsOccluded:bpp SaveAllocMemory:puu SaveFreeMemory:vp "
            + "GetNetChannelInfo:p DebugDrawPhysCollide:vpppp CheckPoint:vz DrawPortals:v IsPlayingDemo:b "
            + "IsRecordingDemo:b IsPlayingTimeDemo:b IsPaused:b IsTakingScreenshot:b IsHLTV:b "
            + "IsLevelMainMenuBackground:b GetMainMenuBackgroundName:vzi SetOcclusionParameters:vp "
            + "GetUILanguage:vzi IsSkyboxVisibleFromPoint:bp GetMapEntitiesString:z IsInEditMode:b "
            + "GetScreenAspectRatio:f SteamRefreshLogin:bzb SteamProcessCall:bp GetEngineBuildNumber:u "
            + "GetProductVersionString:z GetLastPressedEngineKey:i GrabPreColorCorrectedFrame:viiii "
            + "IsHammerRunning:b ExecuteClientCmd:vz MapHasHDRLighting:b GetAppID:i GetLightForPointFast:S12pb",
        "VEngineClient012 IVEngineClient episode1.64 *188+0x70 SaveAllocMemory:pmm *188+71x30",
        "VEngineClient013 IVEngineClient013 gmod.32 *188+0x4 CopyLocalFile:bzz *188+5x9 Time:d "
            + "GetLastTimeStamp:d *188+16x6 Key_LookupBinding:zz Key_BindingForKey:zi StartKeyTrapMode:v "
            + "CheckDoneKeyTrapping:bp *188+26x5 *188+33x19 GetChapterName:vzi GetLevelName:z GetLevelVersion:i "
            + "*188+53x6 SetAudioState:vp *188+60x19 GetDemoRecordingTick:i GetDemoPlaybackTick:i "
            + "GetDemoPlaybackStartTick:i GetDemoPlaybackTimeScale:f GetDemoPlaybackTotalTicks:i *188+79x5 "
            + "GetVideoModes:vpp SetOcclusionParameters:vp GetUILanguage:vzi IsSkyboxVisibleFromPoint:ip "
            + "GetMapEntitiesString:z IsInEditMode:b GetScreenAspectRatio:f REMOVED_SteamRefreshLogin:bzb "
            + "REMOVED_SteamProcessCall:bp GetEngineBuildNumber:u GetProductVersionString:z *188+95x6 "
            + "ClientCmd_Unrestricted:vz SetRestrictServerCommands:vb SetRestrictClientCommands:vb *17+15x8 "
            + "*17+15x5 SetGamestatsData:vp GetGamestatsData:p ServerCmdKeyValues:vp IsSkippingPlayback:b "
            + "IsLoadingDemo:b IsPlayingDemoALocallyRecordedDemo:b Key_LookupBindingExact:zz "
            + "GMOD_SetTimeManipulator:vf GMOD_SendToServer:vpub GMOD_PlaceDecalMaterial:vpbippppff "
            + "GMOD_GetSpew:vzu GMOD_SetViewEntity:vu GMOD_BrushMaterialOverride:vp "
            + "GMOD_R_RedownloadAllLightmaps:vb GMOD_RawClientCmd_Unrestricted:vz GMOD_CreateDataTable:pp "
            + "GMOD_DestroyDataTable:vp GMOD_LoadModel:tz GMOD_DecalRemoveEntity:vi GMOD_TranslateAlias:zz "
            + "GMOD_R_StudioInitLightingCache:v PrecacheSentenceFile:iz GetPlayerVoiceVolume:fm "
            + "SetPlayerVoiceVolume:vmf NET_IsHostLocal:bz IsDedicatedServer:b",
        "VEngineClient013 IVEngineClient013 gmod.64 *190+0x70 *189+70x9 *190+79x69",
        "VEngineClient013 IVEngineClient013 gmod64.32 *190+0x14 *188+14x8 *190+22x87 SetOverlayBindProxy:vip "
            + "CopyFrameBufferToMaterial:bz ChangeTeam:vz ReadConfiguration:vb SetAchievementMgr:vp "
            + "GetAchievementMgr:p MapLoadFailed:b SetMapLoadFailed:vb IsLowViolence:b GetMostRecentSaveGame:z "
            + "SetMostRecentSaveGame:vz StartXboxExitingProcess:v IsSaveInProgress:b OnStorageDeviceAttached:u "
            + "OnStorageDeviceDetached:v ResetDemoInterpolation:v *190+122x26",
        "VEngineClient013 IVEngineClient013 gmod64.64 *192+0x70 *191+70x39 *192+109x42",
        "VEngineClient013 IVEngineClient013 valve.32,tf2.32,css.32,hl2dm.32 *192+0x132 AddPhonemeFile:vz "
            + "GetPausedExpireTime:f StartDemoRecording:bzz StopDemoRecording:v TakeScreenshot:vzz",
        "VEngineClient013 IVEngineClient013 valve.64,tf2.64,css.64,hl2dm.64 *193+0x132 *194+132x5",
        "VEngineClient013 IVEngineClient013 sdk2013.32 *194+0x133",
        "VEngineClient013 IVEngineClient013 sdk2013.64 *195+0x133",
        "VEngineClient013 IVEngineClient013 bms.32 *192+0x132",
        "VEngineClient013 IVEngineClient013 bms.64 *193+0x132",
        "VEngineClient013 IVEngineClient orangebox,l4d,l4d2 *188+0x22 Key_LookupBinding:zz "
            + "Key_BindingForKey:zp *190+24x28 *190+53x26 *188+79x7 *192+92x35",
        "VEngineClient013 IVEngineClient swarm.32,portal2.32,csgo *188+0x14 *200+15x14 HideLoadingPlaque:v "
            + "*190+29x23 GetLevelNameShort:z *188+53x6 GetFrustumList:ipi *190+59x26 GetTimescale:f "
            + "IsTakingScreenshot:b IsHLTV:b IsReplay:b *200+81x7 GetScreenAspectRatio:fii *192+96x15 "
            + "ReadConfiguration:vib *192+113x9 OnStorageDeviceAttached:ui OnStorageDeviceDetached:vi "
            + "WriteScreenshot:vz ResetDemoInterpolation:v GetActiveSplitScreenPlayerSlot:i "
            + "SetActiveSplitScreenPlayerSlot:ii SetLocalPlayerIsResolvable:bzib IsLocalPlayerResolvable:b "
            + "GetSplitScreenPlayer:ii IsSplitScreenActive:b IsValidSplitScreenSlot:bi FirstValidSplitScreenSlot:i "
            + "NextValidSplitScreenSlot:ii GetSinglePlayerSharedMemorySpace:pzi ComputeLightingCube:vpbp "
            + "RegisterDemoCustomDataCallback:vS4p RecordDemoCustomData:vppu SetPitchScale:vf GetPitchScale:f "
            + "LoadFilmmaker:b UnloadFilmmaker:v SetLeafFlag:vii RecalculateBSPLeafFlags:v "
            + "DSPGetCurrentDASRoomNew:b DSPGetCurrentDASRoomChanged:b DSPGetCurrentDASRoomSkyAbove:b "
            + "DSPGetCurrentDASRoomSkyPercent:f SetMixGroupOfCurrentMixer:vzzfi GetMixLayerIndex:iz "
            + "SetMixLayerLevel:vif IsCreatingReslist:b IsCreatingXboxReslist:b SetTimescale:vf "
            + "SetGamestatsData:vp GetGamestatsData:p Key_LookupBindingEx:zziii UpdateDAndELights:v "
            + "GetBugSubmissionCount:i ClearBugSubmissionCount:v DoesLevelContainWater:b "
            + "GetServerSimulationFrameTime:f SolidMoved:vpppb TriggerMoved:vpb ComputeLeavesConnected:vpipp "
            + "IsInCommentaryMode:b SetBlurFade:vf IsTransitioningToLoad:b SearchPathsChangedAfterInstall:v "
            + "ConfigureSystemLevel:vii SetConnectionPassword:vz GetSteamAPIContext:p SubmitStatRecord:vzuup "
            + "ServerCmdKeyValues:vp PaintSurface:vpppf EnablePaintmapRender:v TracePaintSurface:vppfp "
            + "RemoveAllPaint:v IsActiveApp:b IsClientLocalToActiveServer:b TickProgressBar:v GetInputContext:pi "
            + "SetMouseWindowLock:vb",
        "VEngineClient013 IVEngineClient swarm.64,portal2.64 *201+0x71 *191+70x15 *201+86x52 "
            + "RegisterDemoCustomDataCallback:vS8p RecordDemoCustomData:vppm *201+140x45",
        "VEngineClient014 IVEngineClient valve.32,tf2.32,css.32,hl2dm.32 *194+0x137 GetProtocolVersion:u "
            + "IsWindowedMode:b FlashWindow:v GetClientVersion:i IsActiveApp:b DisconnectInternal:v "
            + "GetInstancesRunningCount:i SetRichPresenceConnect:vz",
        "VEngineClient014 IVEngineClient valve.64,tf2.64,css.64,hl2dm.64 *195+0x137 *203+137x8",
        "VEngineClient014 IVEngineClient sdk2013.32 *194+0x133 *203+137x7",
        "VEngineClient014 IVEngineClient sdk2013.64 *195+0x133 *203+137x7",
        "VEngineClient014 IVEngineClient bms.32 *192+0x132 *203+137x7",
        "VEngineClient014 IVEngineClient bms.64 *193+0x132 *203+137x7",
        "VEngineClient015 IVEngineClient gmod.32 *190+0x148",
        "VEngineClient015 IVEngineClient gmod.64 *191+0x148",
        "VEngineClient015 IVEngineClient gmod64.32 *192+0x151 *203+137x6 IsInCommentaryMode:b",
        "VEngineClient015 IVEngineClient gmod64.64 *193+0x151 *211+151x7",
        "VEngineClientStringTable001 INetworkStringTableContainer "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox destructor CreateStringTable:pziii "
            + "RemoveAllTables:v FindTable:pz GetTable:pi GetNumTables:i CreateStringTableEx:pziiib "
            + "SetAllowClientSideAddString:vpb",
        "VEngineClientStringTable001 INetworkStringTableContainer l4d,l4d2,swarm,portal2,csgo destructor "
            + "CreateStringTable:pziiii *213+2x4 SetAllowClientSideAddString:vpb CreateDictionary:vz",
        "VEngineClientStringTable001 INetworkStringTableContainer episode1 *213+0x7",
        "VEngineCvar003 ICvar episode1 *42+0x5 RegisterConCommandBase:vp GetCommandLineValue:zz FindVar:pz "
            + "FindVar:pz GetCommands:p UnlinkVariables:vi InstallGlobalChangeCallback:vp "
            + "CallGlobalChangeCallback:vpz",
        "VEngineCvar004 ICvar gmod,valve,tf2,css,hl2dm,sdk2013 *42+0x5 AllocateDLLIdentifier:i "
            + "RegisterConCommand:vp UnregisterConCommand:vp UnregisterConCommands:vi GetCommandLineValue:zz "
            + "FindCommandBase:pz FindCommandBase:pz FindVar:pz FindVar:pz FindCommand:pz FindCommand:pz "
            + "GetCommands:p GetCommands:p InstallGlobalChangeCallback:vp RemoveGlobalChangeCallback:vp "
            + "CallGlobalChangeCallbacks:vpzf InstallConsoleDisplayFunc:vp RemoveConsoleDisplayFunc:vp "
            + "ConsoleColorPrintf:vpz. ConsolePrintf:vz. ConsoleDPrintf:vz. RevertFlaggedConVars:vi "
            + "InstallCVarQuery:vp IsMaterialThreadSetAllowed:b QueueMaterialThreadSetValue:vpf "
            + "QueueMaterialThreadSetValue:vpi QueueMaterialThreadSetValue:vpz HasQueuedMaterialThreadConVarSets:b "
            + "ProcessQueuedMaterialThreadConVarSets:i FactoryInternalIterator:p",
        "VEngineCvar004 ICvar bms *43+0x8 *217+5x24 QueueMaterialThreadSetValue:vpp *217+29x6",
        "VEngineCvar004 ICvar orangebox *217+0x28",
        "VEngineCvar007 ICvar gmod64.32 *43+0x9 *217+5x11 *217+18x10 SetMaxSplitScreenSlots:vi "
            + "GetMaxSplitScreenSlots:i AddSplitScreenConVars:v RemoveSplitScreenConVars:vi "
            + "GetConsoleDisplayFuncCount:i GetConsoleText:vizu *217+28x7",
        "VEngineCvar007 ICvar gmod64.64 *220+0x35 GetConsoleText:vizm *217+28x7",
        "VEngineCvar007 ICvar l4d,l4d2 *217+0x16 *220+20x23",
        "VEngineCvar007 ICvar swarm.32,portal2.32 *218+0x19 *220+20x23",
        "VEngineCvar007 ICvar swarm.64,portal2.64 *223+0x34 *221+35x8",
        "VEngineCvar007 ICvar csgo.32 *220+0x10 RegisterConCommand:vpb UnregisterConCommand:vp "
            + "UnregisterConCommands:vi HasCommandLineValue:bz *220+14x28 QueueMaterialThreadSetConCommand:vp "
            + "HasQueuedMaterialThreadConCommandSets:b ProcessQueuedMaterialThreadConCommandSets:i "
            + "FactoryInternalIterator:p",
        "VEngineCvar007 ICvar csgo.64 *225+0x35 *221+35x7 *225+42x4",
        "VEngineEffects001 IVEfx gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2 "
            + "Draw_DecalIndexFromName:iz DecalShoot:viipppppi DecalColorShoot:viipppppip "
            + "PlayerDecalShoot:vppipppppip CL_AllocDlight:pi CL_AllocElight:pi CL_GetActiveDLights:ip "
            + "Draw_DecalNameFromIndex:zi GetElightByKey:pi",
        "VEngineEffects001 IVEfx swarm,portal2,csgo Draw_DecalIndexFromName:iz DecalShoot:viipppppip "
            + "DecalColorShoot:viipppppipp *227+3x6",
        "VEngineEffects001 IVEfx episode1 *227+0x8",
        "VEngineModel012 IVModelRender episode1 DrawModel:iiptipppiiipp ForcedMaterialOverride:vp "
            + "SetViewTarget:vp SetFlexWeights:vipp SetFlexWeights:vip pBoneToWorld:pi pBoneToWorldArray:p "
            + "CreateInstance:tpp DestroyInstance:vt SetStaticLighting:vtp GetStaticLighting:pt ChangeInstance:btp "
            + "AddDecal:vtppiibi RemoveAllDecals:vt RemoveAllDecalsFromAllModels:v DrawModelShadow:vpi "
            + "RecomputeStaticLighting:bt ReleaseAllStaticPropColorData:v RestoreAllStaticPropColorData:v "
            + "DrawModelEx:ip DrawModelShadowEx:vpii DrawModelExStaticProp:ip",
        "VEngineModel016 IVModelRender gmod DrawModel:iiptipppiiipp ForcedMaterialOverride:vpi "
            + "SetViewTarget:vpip *230+7x6 GMODAddDecal:vtpppiff RemoveAllDecals:vt RemoveAllDecalsFromAllModels:v "
            + "DrawModelShadowSetup:ppiipp DrawModelShadow:vppp *230+16x4 DrawModelExStaticProp:ip "
            + "DrawModelSetup:bpppp DrawModelExecute:vppp SetupLighting:vp DrawStaticPropArrayFast:ipib "
            + "SuppressEngineLighting:vb SetupColorMeshes:vi",
        "VEngineModel016 IVModelRender gmod64 *231+0x25 AddColoredDecal:vtppiiS4bi",
        "VEngineModel016 IVModelRender valve,tf2,css,hl2dm *231+0x9 *232+10x16 GetMaterialOverride:vpp",
        "VEngineModel016 IVModelRender sdk2013,bms *233+0x25",
        "VEngineModel016 IVModelRender orangebox *233+0x24",
        "VEngineModel016 IVModelRender l4d,l4d2,swarm,portal2,csgo *233+0x18 DrawModelSetup:bppp *231+20x5 "
            + "SetupLightingEx:vpt GetBrightestShadowingLightSource:bpppb ComputeLightingState:vippp "
            + "GetModelDecalHandles:vpiip ComputeStaticLightingState:vipppppp CleanupStaticLightingState:vip",
        "VEngineRandom001 IUniformRandomStream "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2,swarm,portal2,csgo SetSeed:vi "
            + "RandomFloat:fff RandomInt:iii RandomFloatExp:ffff",
        "VEngineRandom001 IUniformRandomStream episode1 SetSeed:vi RandomFloat:fff RandomInt:iii",
        "VEngineRenderView012 IVRenderView episode1 DrawBrushModel:vppppb DrawIdentityBrushModel:vp "
            + "TouchLight:vp Draw3DDebugOverlays:v SetBlend:vf GetBlend:f SetColorModulation:vp "
            + "GetColorModulation:vp SceneBegin:v SceneEnd:v GetVisibleFogVolume:vpp BuildWorldLists:vpbi "
            + "DrawWorldLists:vuf DrawTopView:vb TopViewBounds:vpp DrawLights:v DrawMaskEntities:v "
            + "DrawTranslucentSurfaces:viu DrawLineFile:v DrawLightmaps:v ViewSetupVis:vbip "
            + "AreAnyLeavesVisible:bpi ViewSetup3D:vpip ViewSetup2D:vpi VguiPaint:v ViewDrawFade:vpp "
            + "SetProjectionMatrix:vfff GetLightAtPoint:S16p GetViewEntity:i GetFieldOfView:f GetAreaBits:p "
            + "SetFogVolumeState:vib InstallBrushSurfaceRenderer:vp DrawBrushModelShadow:vp "
            + "LeafContainsTranslucentSurfaces:biu DoesBoxIntersectWaterVolume:bppi SetAreaState:vpp VGui_Paint:vi "
            + "Push3DView:vpibpp Push2DView:vpibpp PopView:vp SetMainView:vpp ViewSetupVisEx:vbipp "
            + "BuildWorldLists_VisOverride:vpbip",
        "VEngineRenderView013 IVRenderView orangebox,l4d,l4d2 DrawBrushModel:vppppb "
            + "DrawIdentityBrushModel:vpp *239+2x9 CreateWorldList:p BuildWorldLists:vppipbp DrawWorldLists:vpuf "
            + "*239+13x4 DrawTranslucentSurfaces:vpiub DrawLineFile:v DrawLightmaps:vpi ViewSetupVis:vbip "
            + "AreAnyLeavesVisible:bpi VguiPaint:v ViewDrawFade:vpp OLD_SetProjectionMatrix:vfff *239+27x7 "
            + "LeafContainsTranslucentSurfaces:bpiu DoesBoxIntersectWaterVolume:bppi SetAreaState:vpp "
            + "VGui_Paint:vi Push3DView:vpippp Push3DView:vpipp Push2DView:vpipp PopView:vp SetMainView:vpp "
            + "ViewSetupVisEx:vbipp OverrideViewFrustum:vp DrawBrushModelShadowDepth:vppppb "
            + "UpdateBrushModelLightmap:vpp BeginUpdateLightmaps:v EndUpdateLightmaps:v "
            + "OLD_SetOffCenterProjectionMatrix:vffffffff OLD_SetProjectionMatrixOrtho:vffffff "
            + "GetMatricesForView:vppppp",
        "VEngineRenderView013 IVRenderView swarm,portal2,csgo *240+0x14 GetNumIndicesForWorldLists:ipu "
            + "*239+13x4 DrawTranslucentSurfaces:vppiu *240+19x9 IsViewEntity:bi *240+28x23",
        "VEngineRenderView014 IVRenderView gmod *240+0x13 DrawWorldLists *239+13x4 DrawTranslucentSurfaces "
            + "*240+19x25 DrawBrushModelShadowDepth:vppppi *240+45x6 DrawBrushModelEx:vppppi",
        "VEngineRenderView014 IVRenderView gmod64,valve,tf2,css,hl2dm,sdk2013,bms *240+0x44 *242+44x8",
        "VEngineServer021 IVEngineServer gmod.32 ChangeLevel:vzz IsMapValid:iz IsDedicatedServer:b "
            + "IsInEditMode:i PrecacheModel:izb PrecacheSentenceFile:izb PrecacheDecal:izb PrecacheGeneric:izb "
            + "IsModelPrecached:bz IsDecalPrecached:bz IsGenericPrecached:bz GetClusterForOrigin:ip "
            + "GetPVSForCluster:iiip CheckOriginInPVS:bppi CheckBoxInPVS:bpppi GetPlayerUserId:ip "
            + "GetPlayerNetworkIDString:zp GetEntityCount:i IndexOfEdict:ip PEntityOfEntIndex:pi "
            + "GetPlayerNetInfo:pi CreateEdict:pi RemoveEdict:vp PvAllocEntPrivateData:pi FreeEntPrivateData:vp "
            + "SaveAllocMemory:puu SaveFreeMemory:vp EmitAmbientSound FadeClientVolume:vpffff *188+60x7 "
            + "ServerCommand:vz ServerExecute:v ClientCommand:vpz. LightStyle:viz StaticDecal:vpiiib "
            + "Message_DetermineMulticastRecipients:vbpp EntityMessageBegin:pipb UserMessageBegin:ppi MessageEnd:v "
            + "ClientPrintf:vpz Con_NPrintf:viz. Con_NXPrintf:vpz. SetView:vpp Time:f CrosshairAngle:vpff "
            + "GetGameDir:vzi CompareFileTime:izzp LockNetworkStringTables:bb CreateFakeClient:pz "
            + "GetClientConVarValue:ziz ParseFile:zzzi CopyFile:bzz ResetPVS:vpi AddOriginToPVS:vp "
            + "SetAreaPortalState:vii PlaybackTempEntity:vpfppi CheckHeadnodeVisible:iipi CheckAreasConnected:iii "
            + "GetArea:ip GetAreaBits:vipi GetAreaPortalPlane:bpip LoadGameState:bzb LoadAdjacentEnts:vzz "
            + "ClearSaveDir:v GetMapEntitiesString:z TextMessageGet:pz LogPrint:vz BuildEntityClusterList:vpp "
            + "SolidMoved:vpppb TriggerMoved:vpb CreateSpatialPartition:ppp DestroySpatialPartition:vp "
            + "DrawMapToScratchPad:vpu GetEntityTransmitBitsForClient:pi IsPaused:b ForceExactFile:vz "
            + "ForceModelBounds:vzpp ClearSaveDirAfterClientLoad:v SetFakeClientConVarValue:vpzz "
            + "ForceSimpleMaterial:vz IsInCommentaryMode:i SetAreaPortalStates:vppi NotifyEdictFlagsChange:vi "
            + "GetPrevCheckTransmitInfo:pp GetSharedEdictChangeInfo:p AllowImmediateEdictReuse:v IsInternalBuild:b "
            + "GetChangeAccessor:pp GetMostRecentlyLoadedFileName:z GetSaveFileName:z MultiplayerEndGame:v "
            + "ChangeTeam:vz CleanUpEntityClusterList:vp SetAchievementMgr:vp GetAchievementMgr:p GetAppID:i "
            + "IsLowViolence:b StartQueryCvarValue:ipz InsertServerCommand:vz GetPlayerInfo:bip "
            + "IsClientFullyAuthenticated:bp SetDedicatedServerBenchmarkMode:vb SetGamestatsData:vp "
            + "GetGamestatsData:p GetClientSteamID:pp GetGameServerSteamID:p ClientCommandKeyValues:vpp "
            + "GetClientSteamIDByPlayerIndex:pi GetClusterCount:i GetAllClusterBounds:ipi CreateFakeClientEx:pzb "
            + "GetServerVersion:i GMOD_SetTimeManipulator:pf GMOD_SendToClient:vipi GMOD_SendToClient:vppi "
            + "GMOD_RawServerCommand:vz GMOD_CreateDataTable:p GMOD_DestroyDataTable:vp GMOD_GetServerAddress:z "
            + "GMOD_LoadModel:tz GetClientConVarFloat:fizf GMOD_GetPlayerOwnerSteamID:pp "
            + "GMOD_GetPlayerIsSpeaking:bp GMOD_GetPlayerIsBot:bp NET_IsHostLocal:bz",
        "VEngineServer021 IVEngineServer gmod.64 *244+0x25 SaveAllocMemory:pmm *244+26x105",
        "VEngineServer021 IVEngineServer gmod64.32 *244+0x27 EmitAmbientSound:vipzfiiif *244+28x102 "
            + "GMOD_ShouldUpdateVoiceMasks:b NET_IsHostLocal:bz",
        "VEngineServer021 IVEngineServer gmod64.64 *245+0x27 *246+27x105",
        "VEngineServer021 IVEngineServer valve.32,tf2.32,css.32,hl2dm.32 *246+0x118 GetServerTime:f "
            + "GetIServer:p IsPlayerNameLocked:bp CanPlayerChangeName:bp FindMap:izi SetPausedForced:vbf",
        "VEngineServer021 IVEngineServer valve.64,tf2.64,css.64,hl2dm.64 *247+0x118 *248+118x6",
        "VEngineServer021 IVEngineServer sdk2013.32 *248+0x123",
        "VEngineServer021 IVEngineServer sdk2013.64 *249+0x123",
        "VEngineServer021 IVEngineServer bms.32 *248+0x120 ManageAddonsForActiveSession:vbzz "
            + "IsPlayerNameLocked:bp CanPlayerChangeName:bp FindMap:izi GetReplay:p",
        "VEngineServer021 IVEngineServer bms.64 *249+0x120 *252+120x5",
        "VEngineServer021 IVEngineServer orangebox *246+0x111",
        "VEngineServer021 IVEngineServer episode1.32 *246+0x48 Cmd_Args:z Cmd_Argc:i Cmd_Argv:zi *244+48x19 "
            + "ApplyTerrainMod:vip *244+67x7 SolidMoved:vppp TriggerMoved:vp *244+76x9 InsertServerCommand:vz "
            + "*244+85x9 StartQueryCvarValue:ipz",
        "VEngineServer021 IVEngineServer episode1.64 *247+0x48 *255+48x52",
        "VEngineServer022 IVEngineServer valve.32,tf2.32,css.32,hl2dm.32 *248+0x124",
        "VEngineServer022 IVEngineServer valve.64,tf2.64,css.64,hl2dm.64 *249+0x124",
        "VEngineServer022 IVEngineServer sdk2013.32 *248+0x123",
        "VEngineServer022 IVEngineServer sdk2013.64 *249+0x123",
        "VEngineServer022 IVEngineServer bms.32 *252+0x125",
        "VEngineServer022 IVEngineServer bms.64 *253+0x125",
        "VEngineServer022 IVEngineServer l4d *244+0x17 IsUserIDInUse:bi GetLoadingProgressForUserID:ii "
            + "GetEntityCount:i *246+20x23 UserMessageBegin:ppiz *244+44x29 IsLogEnabled:b *244+73x14 "
            + "IsLevelMainMenuBackground:b *244+87x9 WriteSavegameScreenshot:vz "
            + "GetLightForPointListenServerOnly:ipbp TraceLightingListenServerOnly:ipppp *244+96x7 "
            + "IsAnyClientLowViolence:b *244+103x4 IsSplitScreenPlayer:bi GetSplitScreenPlayerAttachToEdict:pi "
            + "GetNumSplitScreenUsersAttachedToEdict:ii GetSplitScreenPlayerForEdict:pii "
            + "IsOverrideLoadGameEntsOn:b ForceFlushEntity:vi GetSinglePlayerSharedMemorySpace:pzi "
            + "AllocLevelStaticData:pu GetClusterCount:i GetAllClusterBounds:ipi IsCreatingReslist:b "
            + "IsCreatingXboxReslist:b IsDedicatedServerForXbox:b Pause:vbb SetGamestatsData:vp GetGamestatsData:p "
            + "HostValidateSession:v RefreshScreenIfNecessary:v IsReserved:b AllocLevelStaticDataName:puz "
            + "ClientCommandKeyValues:vpp GetLaunchOptions:p SetDedicatedServerBenchmarkMode:vb GetClientSteamID:pp",
        "VEngineServer022 IVEngineServer l4d2 *244+0x4 GetLaunchOptions:p *263+4x45 OBSOLETE_Time:f "
            + "*263+50x32 GetTimescale:f *263+82x19 *263+103x10 SetDedicatedServerBenchmarkMode:vb *263+113x14 "
            + "SetTimescale:vf SetGamestatsData:vp GetGamestatsData:p GetClientSteamID:pp HostValidateSession:v "
            + "RefreshScreenIfNecessary:v AllocLevelStaticDataName:puz ClientCommandKeyValues:vpp GetClientXUID:mp",
        "VEngineServer022 IVEngineServer swarm.32 *264+0x50 *264+51x49 *264+103x29 GetGameServerSteamID:p "
            + "HostValidateSession:v RefreshScreenIfNecessary:v HasPaintMap:b PaintSurface:vpppf "
            + "TracePaintSurface:vppfp RemoveAllPaint:v ClientCommandKeyValues:vpp GetClientXUID:mp IsActiveApp:b",
        "VEngineServer022 IVEngineServer swarm.64 *264+0x26 *247+25x18 *265+44x73 AllocLevelStaticData:pm "
            + "*265+118x20",
        "VEngineServer022 IVEngineServer portal2.32 *265+0x100 *265+102x29 HasPaintmap:b "
            + "SpherePaintSurface:bpphff SphereTracePaintSurface:vpppfp RemoveAllPaint:v PaintAllSurfaces:vh "
            + "RemovePaint:vp ClientCommandKeyValues:vpp GetClientXUID:mp IsActiveApp:b SetNoClipEnabled:vb "
            + "GetPaintmapDataRLE:vp LoadPaintmapDataRLE:vp SendPaintmapDataToClient:vp "
            + "GetLatencyForChoreoSounds:f GetClientCrossPlayPlatform:ii",
        "VEngineServer022 IVEngineServer portal2.64 *266+0x100 *266+102x29 *267+129x15",
        "VEngineServer023 IVEngineServer valve.32,tf2.32,css.32,hl2dm.32 *248+0x124",
        "VEngineServer023 IVEngineServer valve.64,tf2.64,css.64,hl2dm.64 *249+0x124",
        "VEngineServer023 IVEngineServer sdk2013.32 *248+0x123",
        "VEngineServer023 IVEngineServer sdk2013.64 *249+0x123",
        "VEngineServer023 IVEngineServer bms.32 *252+0x125",
        "VEngineServer023 IVEngineServer bms.64 *253+0x125",
        "VEngineServer023 IVEngineServer csgo.32 *264+0x16 CheckBoxPartiallyInPVS:bpppi *263+15x28 "
            + "MessageEnd:v SendUserMessage:vpip *265+46x77 IsDedicatedServerForPS3:b *264+127x4 "
            + "GetClientSteamID:ppb *267+126x18 EnsureInstanceBaseline:vi ReserveServerForQueuedGame:bz "
            + "GetEngineHltvInfo:bp AddHltvRelayProxyWhitelist:vuuuuu GetServerVersion:i "
            + "UpdateHltvExternalViewers:vuu WasShutDownRequested:b StartClientHltvReplay:pip "
            + "StopClientHltvReplay:pi GetClientHltvReplayDelay:ii HasHltvReplay:b ClientCanStartHltvReplay:bi "
            + "ClientResetReplayRequestTime:ii AnyClientsInHltvReplayMode:b",
        "VEngineServer023 IVEngineServer csgo.64 *275+0x27 *247+25x18 *275+45x73 *266+117x6 *275+124x38",
        "VEngineServerStringTable001 INetworkStringTableContainer "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox *213+0x8",
        "VEngineServerStringTable001 INetworkStringTableContainer l4d,l4d2,swarm,portal2,csgo *214+0x8",
        "VEngineServerStringTable001 INetworkStringTableContainer episode1 *213+0x7",
        "VEngineShadowMgr002 IShadowMgr gmod,gmod64 CreateShadow:tpppi DestroyShadow:vt "
            + "SetShadowMaterial:vtppp ProjectShadow:vtppppipfffp ProjectFlashlight:vtpip GetInfo:pt "
            + "GetFlashlightFrustum:pt AddShadowToBrushModel:vtppp RemoveAllShadowsFromBrushModel:vp "
            + "SetShadowTexCoord:vtffff AddShadowToModel:vtt RemoveAllShadowsFromModel:vt ClearExtraClipPlanes:vt "
            + "AddExtraClipPlane:vtpf EnableShadow:vtb SetFalloffBias:vth UpdateFlashlightState:vtp "
            + "DrawFlashlightDepthTexture:v AddFlashlightRenderable:vtp CreateShadowEx:tpppi "
            + "SetFlashlightDepthTexture:vtph GetFlashlightState:pt SetFlashlightRenderState:vt "
            + "GMOD_StartFlashLight:v GMOD_SetNextFlashLight:vp",
        "VEngineShadowMgr002 IShadowMgr valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2 *280+0x23",
        "VEngineShadowMgr002 IShadowMgr swarm,portal2,csgo *280+0x18 CreateShadowEx:tpppii "
            + "SetFlashlightDepthTexture:vtph GetFlashlightState:pt SetFlashlightRenderState:vt "
            + "EndFlashlightRenderState:vt DrawVolumetrics:v GetNumShadowsOnModel:it GetShadowsOnModel:itpbb "
            + "FlashlightDrawCallback:vpp SetSinglePassFlashlightRenderState:vt "
            + "PushSinglePassFlashlightStateEnabled:vb PopSinglePassFlashlightStateEnabled:v "
            + "SinglePassFlashlightModeEnabled:b SetupFlashlightRenderInstanceInfo:ippiip "
            + "GetFlashlightRenderInfo:vpip RemoveAllDecalsFromShadow:vt SkipShadowForEntity:vi",
        "VEngineShadowMgr002 IShadowMgr episode1 CreateShadow:tpppi DestroyShadow:vt SetShadowMaterial:vtppp "
            + "ProjectShadow:vtppppfffp ProjectFlashlight:vtp *280+5x14 CreateShadowEx:tpppip "
            + "UpdateFlashlightStateEx:vtpp",
        "VEngineVGui001 IEngineVGui gmod,gmod64.32,sdk2013,bms,orangebox,l4d,l4d2,episode1 destructor "
            + "GetPanel:ui IsGameUIVisible:b",
        "VEngineVGui001 IEngineVGui gmod64.64 destructor GetPanel:mi IsGameUIVisible:b",
        "VEngineVGui001 IEngineVGui valve.32,tf2.32,css.32,hl2dm.32 destructor GetPanel:ui IsGameUIVisible:b "
            + "GetWorkshopMap:bup",
        "VEngineVGui001 IEngineVGui valve.64,tf2.64,css.64,hl2dm.64 destructor GetPanel:mi IsGameUIVisible:b "
            + "GetWorkshopMap:bup",
        "VEngineVGui001 IEngineVGui swarm,portal2,csgo destructor GetPanel:ui IsGameUIVisible:b "
            + "ActivateGameUI:v",
        "VEngineVGui002 IEngineVGui valve.32,tf2.32,css.32,hl2dm.32 *286+0x4",
        "VEngineVGui002 IEngineVGui valve.64,tf2.64,css.64,hl2dm.64 *287+0x4",
        "VFileSystem017 IFileSystem orangebox *42+0x5 IsSteam:b MountSteamContent:ii AddSearchPath:vzzi "
            + "RemoveSearchPath:bzz RemoveAllSearchPaths:v RemoveSearchPaths:vz MarkPathIDByRequestOnly:vzb "
            + "RelativePathToFullPath:zzzziip GetSearchPath:izbzi AddPackFile:bzz RemoveFile:vzz RenameFile:bzzz "
            + "CreateDirHierarchy:vzz IsDirectory:bzz FileTimeToString:vzii SetBufferSize:vpu IsOk:bp EndOfFile:bp "
            + "ReadLine:zzip FPrintf:ipz. LoadModule:pzzb UnloadModule:vp FindFirst:zzp FindNext:zi "
            + "FindIsDirectory:bi FindClose:vi FindFirstEx:zzzp GetLocalPath:zzzi FullPathToRelativePath:bzzi "
            + "GetCurrentDirectory:bzi FindOrAddFileName:pz String:bpzi AsyncReadMultiple:ipip AsyncAppend:izpibp "
            + "AsyncAppendFile:izzp AsyncFinishAll:vi AsyncFinishAllWrites:v AsyncFlush:i AsyncSuspend:b "
            + "AsyncResume:b AsyncBeginRead:izp AsyncEndRead:ip AsyncFinish:ipb AsyncGetResult:ippp AsyncAbort:ip "
            + "AsyncStatus:ip AsyncSetPriority:ipi AsyncAddRef:vp AsyncRelease:vp WaitForResources:iz "
            + "GetWaitForResourcesProgress:bipp CancelWaitForResources:vi HintResourceNeed:izi "
            + "IsFileImmediatelyAvailable:bz GetLocalCopy:vz PrintOpenedFiles:v PrintSearchPaths:v "
            + "SetWarningFunc:vp SetWarningLevel:vi AddLoggingFunc:vp RemoveLoggingFunc:vp "
            + "GetFilesystemStatistics:p OpenEx:pzzuzp ReadEx:ipiip ReadFileEx:izzpbbiip FindFileName:pz "
            + "SetupPreloadData:v DiscardPreloadData:v LoadCompiledKeyValues:viz LoadKeyValues:bpizz "
            + "LoadKeyValues:pizz ExtractRootKeyName:bizuzz AsyncWrite:izpibbp AsyncWriteFile:izpibbp "
            + "AsyncReadMultipleCreditAlloc:ipizip GetFileTypeForFullPath:bzwu ReadToBuffer:bppip "
            + "GetOptimalIOConstraints:bpppp AllocOptimalReadBuffer:ppuu FreeOptimalReadBuffer:vp BeginMapAccess:v "
            + "EndMapAccess:v FullPathToRelativePathEx:bzzzi GetPathIndex:ip GetPathTime:izz GetDVDMode:i "
            + "EnableWhitelistFileTracking:vb RegisterFileWhitelist:vppp MarkAllCRCsUnverified:v "
            + "CacheFileCRCs:vzip CheckCachedFileCRC:izzp GetUnverifiedCRCFiles:ipi GetWhitelistSpewFlags:i "
            + "SetWhitelistSpewFlags:vi InstallDirtyDiskReportFunc:vp | *145+0x17",
        "VFileSystem017 IFileSystem swarm.32 *43+0x8 *291+5x68 LoadKeyValues:bpizz LoadKeyValues:pizz "
            + "AsyncWrite:izpibbp AsyncWriteFile:izpibbp AsyncReadMultipleCreditAlloc:ipizip "
            + "AsyncDirectoryScan:izbpppp *291+80x20 IsLaunchedFromXboxHDD:b IsInstalledToXboxHDDCache:b "
            + "IsDVDHosted:b IsInstallAllowed:b GetSearchPathID:izi FixupSearchPathsAfterInstall:b "
            + "GetDirtyDiskReportFunc:p AddVPKFile:vzi RemoveVPKFile:vz GetVPKFileNames:vp "
            + "RemoveAllMapSearchPaths:v SyncDvdDevCache:v GetStringFromKVPool:buuzi DiscoverDLC:bi "
            + "IsAnyDLCPresent:ip GetAnyDLCInfo:bipwi IsAnyCorruptDLC:i GetAnyCorruptDLCInfo:biwi "
            + "AddDLCSearchPaths:b IsSpecificDLCPresent:bu SetIODelayAlarm:vf *291+100x18",
        "VFileSystem017 IFileSystem swarm.64 *292+0x37 GetCurrentDirectoryA:bzi *292+38x44 "
            + "GetFileTypeForFullPath:bzwm *292+83x58",
        "VFileSystem017 IFileSystem portal2.32 *292+0x35 FindFileAbsoluteList:vpzz *292+35x106",
        "VFileSystem017 IFileSystem portal2.64 *294+0x38 *293+37x104",
        "VFileSystem017 IFileSystem csgo.32 *43+0x9 *291+5x7 IsFileInReadOnlySearchPath:bzz *294+15x79 "
            + "EnableWhitelistFileTracking:vbbb RegisterFileWhitelist:vppp MarkAllCRCsUnverified:v "
            + "CacheFileCRCs:vzip CheckCachedFileHash:izzip *292+98x25 AddXLSPUpdateSearchPath:bpi GetIoStats:p "
            + "GetPureState:i AllowLoadFromDisk:vb CacheAllVPKFileHashes:vbb CheckVPKFileHash:biiip "
            + "GetVPKFileStatisticsKV:vp SetDisallowOutsideWrites:vb GetDisallowOutsideWrites:b *291+100x18",
        "VFileSystem017 IFileSystem csgo.64 *296+0x40 *293+37x56 *296+96x57",
        "VFileSystem017 IFileSystem episode1.32 *42+0x5 ConnectApp:bp InitApp:i ShutdownApp:v "
            + "DisconnectApp:v *291+5x7 RelativePathToFullPath:zzzzi GetSearchPath:izbzi AddPackFile:bzz "
            + "RemoveFile:vzz RenameFile:vzzz *291+17x54 PurgePreloadedData:v PreloadData:v *291+73x5 *291+79x11 "
            + "*291+100x17",
        "VFileSystem017 IFileSystem episode1.64 *298+0x80 ExtractRootKeyName:bizmzz AsyncWrite:izpibbp "
            + "AsyncReadMultipleCreditAlloc:ipizip *293+82x10 *291+100x17",
        "VFileSystem018 IFileSystem l4d *291+0x15 IsLocalizedPath:bzz *294+18x59 *291+73x27 *292+102x10 "
            + "*291+100x18",
        "VFileSystem018 IFileSystem l4d2 *291+0x15 IsLocalizedPath:bz *294+18x64 *292+82x41 "
            + "AddXLSPUpdateSearchPath:vpi *291+100x18",
        "VFileSystem022 IFileSystem gmod.32 *291+0x14 AddPackFile *291+15x30 AsyncAddFetcher:vp "
            + "AsyncRemoveFetcher:vp *291+45x46 EnableWhitelistFileTracking:vbbb RegisterFileWhitelist:vpp "
            + "MarkAllCRCsUnverified:v CacheFileCRCs:vzip CheckCachedFileHash:izzip GetUnverifiedFileHashes:ipi "
            + "GetWhitelistSpewFlags:i SetWhitelistSpewFlags:vi InstallDirtyDiskReportFunc:vp CreateFileCache:p "
            + "AddFilesToFileCache:vppiz IsFileCacheFileLoaded:bpz IsFileCacheLoaded:bp DestroyFileCache:vp "
            + "RegisterMemoryFile:bpp UnregisterMemoryFile:vp CacheAllVPKFileHashes:vbb CheckVPKFileHash:biiip "
            + "NotifyFileUnloaded:vzz RemoveSearchPathsByGroup:vi SetGet:vp Addons:p Gamemodes:p Games:p "
            + "LegacyAddons:p Language:p DoFilesystemRefresh:v LastFilesystemRefresh:i AddVPKFileFromPath:vzzu "
            + "GMOD_SetupDefaultPaths:vzz GMOD_FixPathCase:vzu *291+100x5 *143+4x13",
        "VFileSystem022 IFileSystem gmod.64 *302+0x78 ExtractRootKeyName:bizmzz AsyncWrite:izpibbp "
            + "AsyncWriteFile:izpibbp *299+82x11 *302+92x31 GMOD_FixPathCase:vzm *302+124x18",
        "VFileSystem022 IFileSystem gmod64.32 *296+0x16 *291+12x33 *302+45x85 *144+5x12",
        "VFileSystem022 IFileSystem gmod64.64 *304+0x32 FindNext:zl FindIsDirectory:bl FindClose:vl "
            + "*303+31x99 *144+5x12",
        "VFileSystem022 IFileSystem valve.32,tf2.32,css.32,hl2dm.32 *291+0x45 *302+45x67 "
            + "GetCaseCorrectFullPath_Ptr:bzzi SetWriteProtectionEnable:vb GetWriteProtectionEnable:b *291+100x18",
        "VFileSystem022 IFileSystem valve.64,tf2.64,css.64,hl2dm.64 *306+0x78 *303+78x34 *306+112x21",
        "VFileSystem022 IFileSystem sdk2013.32 *306+0x113 *291+100x18",
        "VFileSystem022 IFileSystem sdk2013.64 *307+0x113 *291+100x18",
        "VFileSystem022 IFileSystem bms.32 *292+0x48 *308+45x86",
        "VFileSystem022 IFileSystem bms.64 *310+0x81 *309+78x53",
        "VGUI_Input005 IInput gmod,valve.32,tf2.32,css.32,hl2dm.32,sdk2013,bms destructor SetMouseFocus:vu "
            + "SetMouseCapture:vu GetKeyCodeText:vizi GetFocus:u GetCalculatedFocus:u GetMouseOver:u "
            + "SetCursorPos:vii GetCursorPos:vpp WasMousePressed:bi WasMouseDoublePressed:bi IsMouseDown:bi "
            + "SetCursorOveride:vu GetCursorOveride:u WasMouseReleased:bi WasKeyPressed:bi IsKeyDown:bi "
            + "WasKeyTyped:bi WasKeyReleased:bi GetAppModalSurface:u SetAppModalSurface:vu "
            + "ReleaseAppModalSurface:v GetCursorPosition:vpp SetIMEWindow:vp GetIMEWindow:p OnChangeIME:vb "
            + "GetCurrentIMEHandle:i GetEnglishIMEHandle:i GetIMELanguageName:vwi GetIMELanguageShortCode:vwi "
            + "GetIMELanguageList:ipi GetIMEConversionModes:ipi GetIMESentenceModes:ipi OnChangeIMEByHandle:vi "
            + "OnChangeIMEConversionModeByHandle:vi OnChangeIMESentenceModeByHandle:vi OnInputLanguageChanged:v "
            + "OnIMEStartComposition:v OnIMEComposition:vi OnIMEEndComposition:v OnIMEShowCandidates:v "
            + "OnIMEChangeCandidates:v OnIMECloseCandidates:v OnIMERecomputeModes:v GetCandidateListCount:i "
            + "GetCandidate:viwi GetCandidateListSelectedItem:i GetCandidateListPageSize:i "
            + "GetCandidateListPageStart:i SetCandidateWindowPos:vii GetShouldInvertCompositionString:b "
            + "CandidateListStartsAtOne:b SetCandidateListPageStart:vi SetMouseCaptureEx:vui "
            + "RegisterKeyCodeUnhandledListener:vu UnregisterKeyCodeUnhandledListener:vu OnKeyCodeUnhandled:vi "
            + "SetModalSubTree:vuub ReleaseModalSubTree:v GetModalSubTree:u SetModalSubTreeReceiveMessages:vb "
            + "ShouldModalSubTreeReceiveMessages:b GetMouseCapture:u",
        "VGUI_Input005 IInput gmod64.32 *312+0x63 GetMouseFocus:u SetModalSubTreeShowMouse:vb "
            + "ShouldModalSubTreeShowMouse:b",
        "VGUI_Input005 IInput gmod64.64 destructor SetMouseFocus:vm SetMouseCapture:vm GetKeyCodeText:vizi "
            + "GetFocus:m GetCalculatedFocus:m GetMouseOver:m *312+7x12 GetAppModalSurface:m SetAppModalSurface:vm "
            + "*312+21x32 SetMouseCaptureEx:vmi RegisterKeyCodeUnhandledListener:vm "
            + "UnregisterKeyCodeUnhandledListener:vm OnKeyCodeUnhandled:vi SetModalSubTree:vmmb "
            + "ReleaseModalSubTree:v GetModalSubTree:m SetModalSubTreeReceiveMessages:vb "
            + "ShouldModalSubTreeReceiveMessages:b GetMouseCapture:m GetMouseFocus:m SetModalSubTreeShowMouse:vb "
            + "ShouldModalSubTreeShowMouse:b",
        "VGUI_Input005 IInput valve.64,tf2.64,css.64,hl2dm.64 *314+0x63",
        "VGUI_Input005 IInput orangebox,l4d,l4d2,episode1 *312+0x5 *312+6x57",
        "VGUI_Input005 IInput swarm,portal2,csgo *313+0x64",
        "VGUI_InputInternal001 IInputInternal gmod *312+0x61 *17+15x6 UpdateMouseFocus:vii PanelDeleted:vu "
            + "InternalCursorMoved:bii InternalMousePressed:bi InternalMouseDoublePressed:bi "
            + "InternalMouseReleased:bi InternalMouseWheeled:bi InternalKeyCodePressed:bi InternalKeyCodeTyped:vi "
            + "InternalKeyTyped:vt InternalKeyCodeReleased:bi CreateInputContext:i DestroyInputContext:vi "
            + "AssociatePanelWithInputContext:viu ActivateInputContext:vi PostCursorMessage:v "
            + "UpdateCursorPosInternal:vii HandleExplicitSetCursor:v SetKeyCodeState:vib SetMouseCodeState:vii "
            + "UpdateButtonState:vp",
        "VGUI_InputInternal001 IInputInternal gmod64.32 *313+0x66 RunFrame:v *318+67x11 "
            + "InternalJoystickMoved:bii *318+78x6 UpdateJoystickXPosInternal:vi UpdateJoystickYPosInternal:vi "
            + "GetJoystickXPos:i GetJoystickYPos:i HandleExplicitSetCursor:v ResetInputContext:vi "
            + "SetKeyCodeState:vib SetMouseCodeState:vii UpdateButtonState:vp",
        "VGUI_InputInternal001 IInputInternal gmod64.64 *314+0x66 RunFrame:v UpdateMouseFocus:vii "
            + "PanelDeleted:vm *319+69x12 AssociatePanelWithInputContext:vim *319+82x12",
        "VGUI_InputInternal001 IInputInternal valve.32,tf2.32,css.32,hl2dm.32,sdk2013,bms *312+0x63 "
            + "*319+66x12 *318+78x10",
        "VGUI_InputInternal001 IInputInternal valve.64,tf2.64,css.64,hl2dm.64 *314+0x63 *320+66x12 *320+79x6 "
            + "*318+84x4",
        "VGUI_InputInternal001 IInputInternal orangebox,l4d,l4d2 *316+0x62 *321+63x22",
        "VGUI_InputInternal001 IInputInternal swarm,portal2,csgo *313+0x64 *321+63x22 ResetInputContext:vi",
        "VGUI_InputInternal001 IInputInternal episode1 *323+0x65 InternalCursorMoved:vii "
            + "InternalMousePressed:vi InternalMouseDoublePressed:vi InternalMouseReleased:vi "
            + "InternalMouseWheeled:vi InternalKeyCodePressed:vi InternalKeyCodeTyped:vi InternalKeyTyped:vt "
            + "InternalKeyCodeReleased:vi *318+78x4",
        "VGUI_Localize003 ILocalize episode1 destructor AddFile:bpz RemoveAll:v Find:wz "
            + "ConvertANSIToUnicode:izwi ConvertUnicodeToANSI:iwzi FindIndex:uz ConstructString:vwiup "
            + "ConstructString:vwizp ConstructString:vwiwi. GetNameByIndex:zu GetValueByIndex:wu "
            + "GetFirstStringIndex:u GetNextStringIndex:uu AddString:vzwz SetValueByIndex:vuw SaveToFile:bpz "
            + "GetLocalizationFileCount:i GetLocalizationFileName:zi GetFileNameByIndex:zu "
            + "ReloadLocalizationFiles:vp AddFileEx:bpzzb",
        "VGUI_Localize004 ILocalize orangebox,l4d,l4d2 AddFile:bzzb *326+2x14 SaveToFile:bz "
            + "GetLocalizationFileCount:i GetLocalizationFileName:zi GetFileNameByIndex:zu "
            + "ReloadLocalizationFiles:v",
        "VGUI_Localize005 ILocalize gmod,valve,tf2,css,hl2dm,sdk2013,bms AddFile:bzzb RemoveAll:v Find:wz "
            + "FindIndex:uz *327+9x11 FindAsUTF8:zz ConstructString:vwiup ConstructString:vwizp",
        "VGUI_Panel009 IPanel gmod,valve.32,tf2.32,css.32,hl2dm.32,sdk2013,bms destructor Init:vup "
            + "SetPos:vuii GetPos:vupp SetSize:vuii GetSize:vupp SetMinimumSize:vuii GetMinimumSize:vupp "
            + "SetZPos:vui GetZPos:iu GetAbsPos:vupp GetClipRect:vupppp SetInset:vuiiii GetInset:vupppp "
            + "SetVisible:vub IsVisible:bu SetParent:vuu GetChildCount:iu GetChild:uui GetChildren:pu GetParent:uu "
            + "MoveToFront:vu MoveToBack:vu HasParent:buu IsPopup:bu SetPopup:vub IsFullyVisible:bu GetScheme:uu "
            + "IsProportional:bu IsAutoDeleteSet:bu DeletePanel:vu SetKeyBoardInputEnabled:vub "
            + "SetMouseInputEnabled:vub IsKeyBoardInputEnabled:bu IsMouseInputEnabled:bu Solve:vu GetName:zu "
            + "GetClassName:zu SendMessage:vupu Think:vu PerformApplySchemeSettings:vu PaintTraverse:vubb "
            + "Repaint:vu IsWithinTraverse:uuiib OnChildAdded:vuu OnSizeChanged:vuii InternalFocusChanged:vub "
            + "RequestInfo:bup RequestFocus:vui RequestFocusPrev:buu RequestFocusNext:buu GetCurrentKeyFocus:uu "
            + "GetTabPosition:iu Plat:pu SetPlat:vup GetPanel:puz IsEnabled:bu SetEnabled:vub IsTopmostPopup:bu "
            + "SetTopmostPopup:vub SetSiblingPin:vuuhh",
        "VGUI_Panel009 IPanel gmod64.32,swarm,portal2,csgo *329+0x60 SetMessageContextId:vui "
            + "GetMessageContextId:iu GetUnpackStructure:pu OnUnserialized:vup SetSiblingPin:vuuhh",
        "VGUI_Panel009 IPanel gmod64.64 destructor Init:vmp SetPos:vmii GetPos:vmpp SetSize:vmii "
            + "GetSize:vmpp SetMinimumSize:vmii GetMinimumSize:vmpp SetZPos:vmi GetZPos:im GetAbsPos:vmpp "
            + "GetClipRect:vmpppp SetInset:vmiiii GetInset:vmpppp SetVisible:vmb IsVisible:bm SetParent:vmm "
            + "GetChildCount:im GetChild:mmi GetChildren:pm GetParent:mm MoveToFront:vm MoveToBack:vm "
            + "HasParent:bmm IsPopup:bm SetPopup:vmb IsFullyVisible:bm GetScheme:um IsProportional:bm "
            + "IsAutoDeleteSet:bm DeletePanel:vm SetKeyBoardInputEnabled:vmb SetMouseInputEnabled:vmb "
            + "IsKeyBoardInputEnabled:bm IsMouseInputEnabled:bm Solve:vm GetName:zm GetClassName:zm "
            + "SendMessage:vmpm Think:vm PerformApplySchemeSettings:vm PaintTraverse:vmbb Repaint:vm "
            + "IsWithinTraverse:mmiib OnChildAdded:vmm OnSizeChanged:vmii InternalFocusChanged:vmb RequestInfo:bmp "
            + "RequestFocus:vmi RequestFocusPrev:bmm RequestFocusNext:bmm GetCurrentKeyFocus:mm GetTabPosition:im "
            + "Plat:pm SetPlat:vmp GetPanel:pmz IsEnabled:bm SetEnabled:vmb IsTopmostPopup:bm SetTopmostPopup:vmb "
            + "SetMessageContextId:vmi GetMessageContextId:im GetUnpackStructure:pm OnUnserialized:vmp "
            + "SetSiblingPin:vmmhh",
        "VGUI_Panel009 IPanel valve.64,tf2.64,css.64,hl2dm.64 *331+0x60 SetSiblingPin:vmmhh",
        "VGUI_Panel009 IPanel orangebox,l4d,l4d2 *329+0x19 *329+20x40",
        "VGUI_Panel009 IPanel episode1 *333+0x57",
        "VGUI_Scheme010 ISchemeManager gmod,sdk2013,bms destructor LoadSchemeFromFile:uzz ReloadSchemes:v "
            + "ReloadFonts:v GetDefaultScheme:u GetScheme:uz GetImage:pzb GetImageID:uzb GetIScheme:pu Shutdown:vb "
            + "GetProportionalScaledValue:ii GetProportionalNormalizedValue:ii LoadSchemeFromFileEx:uuzz "
            + "GetProportionalScaledValueEx:iui GetProportionalNormalizedValueEx:iui DeleteImage:bz",
        "VGUI_Scheme010 ISchemeManager gmod64.32,swarm,portal2,csgo destructor LoadSchemeFromFile:uzz "
            + "ReloadSchemes:v ReloadFonts:vi *335+4x12 GetSurface:p SetLanguage:vz GetLanguage:z",
        "VGUI_Scheme010 ISchemeManager gmod64.64 *336+0x12 LoadSchemeFromFileEx:umzz *336+13x6",
        "VGUI_Scheme010 ISchemeManager valve.32,tf2.32,css.32,hl2dm.32 *335+0x16 UpdateBorders:v",
        "VGUI_Scheme010 ISchemeManager valve.64,tf2.64,css.64,hl2dm.64 *335+0x12 *337+12x4 UpdateBorders:v",
        "VGUI_Scheme010 ISchemeManager orangebox,l4d,l4d2,episode1 *335+0x15",
        "VGUI_Surface030 ISurface gmod *80+0x157",
        "VGUI_Surface030 ISurface gmod64.32 *75+0x156",
        "VGUI_Surface030 ISurface gmod64.64 *76+0x156",
        "VGUI_Surface030 ISurface valve.32,tf2.32,css.32,hl2dm.32,sdk2013 *81+0x152",
        "VGUI_Surface030 ISurface valve.64,tf2.64,css.64,hl2dm.64 *82+0x152",
        "VGUI_Surface030 ISurface bms *84+0x155",
        "VGUI_Surface030 ISurface orangebox,l4d,l4d2 *77+0x126",
        "VGUI_Surface030 ISurface swarm,portal2 *78+0x146",
        "VGUI_Surface030 ISurface csgo *79+0x147",
        "VGUI_Surface030 ISurface episode1 *77+0x65 SetFontGlyphSet:buziiiii *77+66x55 "
            + "GetIconImageForFullPath:pz DrawUnicodeString:vwi",
        "VGUI_Surface031 ISurface swarm,portal2 *78+0x146",
        "VGUI_Surface031 ISurface csgo *79+0x147",
        "VGUI_System010 ISystem "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2,swarm,portal2,csgo destructor "
            + "Shutdown:v RunFrame:v ShellExecute:vzz GetFrameTime:d GetCurrentTime:d GetTimeMillis:i "
            + "GetClipboardTextCount:i SetClipboardText:vwi SetClipboardText:vzi GetClipboardText:iiwi "
            + "GetClipboardText:iizi SetRegistryString:bzz GetRegistryString:bzzi SetRegistryInteger:bzi "
            + "GetRegistryInteger:bzp GetUserConfigFileData:pzi SetUserConfigFile:vzz SaveUserConfigFile:v "
            + "SetWatchForComputerUse:bb GetTimeSinceLastUse:d GetAvailableDrives:izi CommandLineParamExists:bz "
            + "GetFullCommandLine:z KeyCode_VirtualKeyToVGUI:ii GetCurrentTimeAndDate:bppppppp GetFreeDiskSpace:dz "
            + "CreateShortcut:bzzzzz GetShortcutTarget:bzzzi ModifyShortcutTarget:bzzzz "
            + "GetCommandLineParamValue:bzzi DeleteRegistryKey:bz GetDesktopFolderPath:z ShellExecuteEx:vzzz "
            + "SetClipboardImage:vpiiii",
        "VGUI_System010 ISystem episode1 *353+0x33",
        "VGUI_ivgui007 IVGui episode1 *42+0x5 Init:bpi Start:v Stop:v IsRunning:b RunFrame:v "
            + "ShutdownMessage:vu AllocPanel:u FreePanel:vu DPrintf:vz. DPrintf2:vz. SpewAllActivePanelNames:v "
            + "PanelToHandle:uu HandleToPanel:uu MarkPanelForDeletion:vu AddTickSignal:vui RemoveTickSignal:vu "
            + "PostMessage:vupuf CreateContext:i DestroyContext:vi AssociatePanelWithContext:viu "
            + "ActivateContext:vi SetSleep:vb GetShouldVGuiControlSleep:b",
        "VGUI_ivgui008 IVGui gmod *42+0x5 *355+6x19",
        "VGUI_ivgui008 IVGui gmod64.32,csgo *43+0x9 *355+6x22 ResetContext:vi",
        "VGUI_ivgui008 IVGui gmod64.64 *357+0x14 AllocPanel:m FreePanel:vm DPrintf:vz. DPrintf2:vz. "
            + "SpewAllActivePanelNames:v PanelToHandle:um HandleToPanel:mu MarkPanelForDeletion:vm "
            + "AddTickSignal:vmi RemoveTickSignal:vm PostMessage:vmpmf CreateContext:i DestroyContext:vi "
            + "AssociatePanelWithContext:vim *357+28x4",
        "VGUI_ivgui008 IVGui valve.32,tf2.32,css.32,hl2dm.32 *356+0x21 CreateContext:u DestroyContext:vu "
            + "AssociatePanelWithContext:vuu ActivateContext:vu SetSleep:vb GetShouldVGuiControlSleep:b "
            + "SetVRMode:vb GetVRMode:b AddTickSignalToHead:vui GetVGUIEngine:p InvalidateMdlCache:v "
            + "GetMdlCacheSerial:u",
        "VGUI_ivgui008 IVGui valve.64,tf2.64,css.64,hl2dm.64 *356+0x10 *358+14x11 CreateContext:u "
            + "DestroyContext:vu AssociatePanelWithContext:vum *359+24x5 AddTickSignalToHead:vmi GetVGUIEngine:p "
            + "InvalidateMdlCache:v GetMdlCacheSerial:u",
        "VGUI_ivgui008 IVGui sdk2013 *356+0x24 ActivateContext:vi *359+25x5",
        "VGUI_ivgui008 IVGui bms *43+0x8 *361+5x25",
        "VGUI_ivgui008 IVGui orangebox,l4d,l4d2 *361+0x27",
        "VGUI_ivgui008 IVGui swarm,portal2 *362+0x30 ResetContext:vi",
        "VHeadTrack001 IHeadTrack gmod *116+0x6 GetDisplayName:z GetWindowBounds:vpppppp CreateInstance:p "
            + "ResetTracking:v SetCurrentCameraAsZero:v GetCameraFromWorldPose:vppp "
            + "GetCameraPoseZeroFromCurrent:vp GetCurrentEyeTransforms:vpp GetWorldFiducials:vpu "
            + "ProcessCurrentTrackingState:vf OverrideView:vpppi OverrideStereoView:vppp "
            + "OverridePlayerMotion:vfppppp OverrideWeaponHudAimVectors:vpp OverrideZNearFar:vpp "
            + "OverrideTorsoTransform:vpp CancelTorsoTransformOverride:v GetTorsoRelativeAim:vpp "
            + "GetWorldFromMidEye:p GetZoomedModeMagnification:f GetCurrentEyeViewport:vpppp "
            + "SetCurrentStereoEye:vi DoDistortionProcessing:bp AlignTorsoAndViewToWeapon:v "
            + "ShouldRenderHUDInWorld:b GetHUDDistance:f ShouldRenderStereoHUD:b RefreshCameraTexture:v "
            + "IsCameraTextureAvailable:b RenderHUDQuad:vbb GetHudProjectionFromWorld:p "
            + "CollectSessionStartStats:bp CollectPeriodicStats:bp RecalcEyeCalibration:vp "
            + "GetCurrentEyeCalibration:vp SetCurrentEyeCalibration:vp SetEyeCalibrationDisplayMisc:vib",
        "VHeadTrack001 IHeadTrack gmod64 *117+0x10 *365+6x37",
        "VMDLLIB001 IMdlLib gmod,valve,tf2,css,hl2dm,sdk2013,orangebox,l4d,l4d2 *42+0x5 "
            + "StripModelBuffers:bpppp CreateNewStripInfo:bp",
        "VMDLLIB001 IMdlLib gmod64 *43+0x9 StripModelBuffers:bpppp CreateNewStripInfo:bp",
        "VMDLLIB001 IMdlLib bms *43+0x8 StripModelBuffers:bpppp CreateNewStripInfo:bp",
        "VMDLLIB001 IMdlLib swarm,portal2 *369+0x10 ParseMdlMesh:bpppp",
        "VMDLLIB001 IMdlLib csgo *368+0x11 ParseMdlMesh:bpppp",
        "VMaterialSystem079 IMaterialSystem orangebox,l4d,l4d2 *42+0x5 Init:pzppp SetShaderAPI:vz "
            + "SetAdapter:vii ModInit:v ModShutdown:v SetThreadMode:vii GetThreadMode:i ExecuteQueued:v "
            + "GetHardwareConfig:pzp UpdateConfig:bb OverrideConfig:bpb GetCurrentConfigForVideoCard:p "
            + "GetRecommendedConfigurationInfo:bip GetDisplayAdapterCount:i GetCurrentAdapter:i "
            + "GetDisplayAdapterInfo:vip GetModeCount:ii GetModeInfo:viip AddModeChangeCallBack:vp "
            + "GetDisplayMode:vp SetMode:bpp SupportsMSAAMode:bi GetVideoCardIdentifier:p SpewDriverInfo:v "
            + "GetDXLevelDefaults:vpp GetBackBufferDimensions:vpp GetBackBufferFormat:i SupportsHDRMode:bi "
            + "AddView:bp RemoveView:vp SetView:vp BeginFrame:vf EndFrame:v Flush:vb SwapBuffers:v "
            + "EvictManagedResources:v ReleaseResources:v ReacquireResources:v AddReleaseFunc:vp "
            + "RemoveReleaseFunc:vp AddRestoreFunc:vp RemoveRestoreFunc:vp ResetTempHWMemory:vb HandleDeviceLost:v "
            + "ShaderCount:i GetShaders:iiip ShaderFlagCount:i ShaderFlagName:zi GetShaderFallback:vzzi "
            + "GetMaterialProxyFactory:p SetMaterialProxyFactory:vp EnableEditorMaterials:v SetInStubMode:vb "
            + "DebugPrintUsedMaterials:vzb DebugPrintUsedTextures:v ToggleSuppressMaterial:vz "
            + "ToggleDebugMaterial:vz UsingFastClipping:b StencilBufferBits:i UncacheAllMaterials:v "
            + "UncacheUnusedMaterials:vb CacheUsedMaterials:v ReloadTextures:v ReloadMaterials:vz "
            + "CreateMaterial:pzp FindMaterial:pzzbz FirstMaterial:t NextMaterial:tt InvalidMaterial:t "
            + "GetMaterial:pt GetNumMaterials:i FindTexture:pzzb IsTextureLoaded:bz "
            + "CreateProceduralTexture:pzziiii BeginRenderTargetAllocation:v EndRenderTargetAllocation:v "
            + "CreateRenderTargetTexture:piiiii CreateNamedRenderTargetTextureEx:pziiiiiuu "
            + "CreateNamedRenderTargetTexture:pziiiiibb CreateNamedRenderTargetTextureEx2:pziiiiiuu "
            + "BeginLightmapAllocation:v EndLightmapAllocation:v AllocateLightmap:iiipp AllocateWhiteLightmap:ip "
            + "UpdateLightmap:vipppppp GetNumSortIDs:i GetSortInfo:vp GetLightmapPageSize:vipp "
            + "ResetMaterialLightmapPageInfo:v ClearBuffers:vbbb GetRenderContext:p SupportsShadowDepthTextures:b "
            + "BeginUpdateLightmaps:v EndUpdateLightmaps:v Lock:p Unlock:vp GetShadowDepthTextureFormat:i "
            + "SupportsFetch4:b CreateRenderContext:pi SetRenderContext:pp SupportsCSAAMode:bii "
            + "RemoveModeChangeCallBack:vp FindProceduralMaterial:pzzp GetNullTextureFormat:i AddTextureAlias:vzz "
            + "RemoveTextureAlias:vz AllocateDynamicLightmap:ippi SetExcludedTextures:vz UpdateExcludedTextures:v "
            + "IsInFrame:b CompactMemory:v ReloadFilesInList:vp",
        "VMaterialSystem080 IMaterialSystem gmod *372+0x12 IsRenderThreadSafe:b *372+12x59 "
            + "IsMaterialLoaded:bz *372+71x5 SetAsyncTextureLoadCache:vp FindTexture:pzzbi *372+77x26 *372+105x12 "
            + "AllowThreading:bbi FindMaterialEx:pzzibz GMOD_FlushQueue:v GMOD_TextureExists:bz "
            + "GMOD_IsMaterialMissing:bz GMOD_GetErrorMaterial:p GMOD_MarkMissing:vz GMOD_ClearMissing:vb "
            + "CreateTextureFromBits:piiiiip CreateNamedTextureFromBitsEx:pzziiiiipi",
        "VMaterialSystem080 IMaterialSystem gmod64 *43+0x9 *373+5x123",
        "VMaterialSystem080 IMaterialSystem valve,tf2,css,hl2dm *373+0x106 *372+103x14 AllowThreading:bbi "
            + "FindMaterialEx:pzzibz SetRenderTargetFrameBufferSizeOverrides:vii "
            + "GetRenderTargetFrameBufferDimensions:vpp GetDisplayDeviceName:z CreateTextureFromBits:piiiiip "
            + "OverrideRenderTargetAllocation:vb NewTextureCompositor:piizimpu AsyncFindTexture:vzzppbi "
            + "CreateNamedTextureFromBitsEx:pzziiiiipi AddTextureCompositorTemplate:bzpi "
            + "VerifyTextureCompositorTemplates:b GetRenderBackend:i SuspendTextureStreaming:v "
            + "ResumeTextureStreaming:v",
        "VMaterialSystem080 IMaterialSystem sdk2013 *375+0x130",
        "VMaterialSystem080 IMaterialSystem bms *43+0x8 *375+5x121",
        "VMaterialSystem080 IMaterialSystem swarm,portal2 *377+0x15 *372+12x17 *372+30x17 "
            + "AddEndFrameCleanupFunc:vp RemoveEndFrameCleanupFunc:vp *372+47x10 EnableGBuffers:v *372+57x39 "
            + "*372+97x4 *372+103x5 *372+109x8 GetTextureInformation:bzp FinishRenderTargetAllocation:v "
            + "ReEnableRenderTargetAllocation_IRealizeIfICallThisAllTexturesWillBeUnloadedAndLoadTimeWillSufferHorribly:v "
            + "AllowThreading:bbi GetRecommendedVideoConfig:bp GetClientMaterialSystemInterface:p "
            + "CanDownloadTextures:b GetNumLightmapPages:i RegisterPaintMapDataManager:pp",
        "VMaterialSystem080 IMaterialSystem csgo *374+0x16 ExecuteQueued:v OnDebugEvent:vz *378+16x18 "
            + "GetAspectRatioInfo:p *372+32x7 GetCurrentFrameCount:u *378+41x10 OnLevelShutdown:v "
            + "AddOnLevelShutdownFunc:bpp RemoveOnLevelShutdownFunc:bpp OnLevelLoadingComplete:v *378+51x41 "
            + "CleanupLightmaps:v *372+87x7 IsStereoSupported:b IsStereoActiveThisFrame:b NVStereoUpdate:v "
            + "ClearBuffers:vbbb SpinPresent:vu *378+100x13 SetExcludedTextures:vzb UpdateExcludedTextures:v "
            + "IsInFrame:b CompactMemory:v GetGPUMemoryStats:vp *378+117x10 BeginUpdatePaintmaps:v "
            + "EndUpdatePaintmaps:v UpdatePaintmap:vipip CreateNamedMultiRenderTargetTexture:pziiiiiuu "
            + "RefreshFrontBufferNonInteractive:v GetFrameTimestamps:upp DoStartupShaderPreloading:v "
            + "AddEndFramePriorToNextContextFunc:vp RemoveEndFramePriorToNextContextFunc:vp",
        "VMaterialSystem082 IMaterialSystem valve,tf2,css,hl2dm *375+0x135",
        "VMaterialSystemStub001 IMaterialSystemStub gmod *373+0x128 SetRealMaterialSystem:vp",
        "VMaterialSystemStub001 IMaterialSystemStub gmod64 *374+0x132 SetRealMaterialSystem:vp",
        "VMaterialSystemStub001 IMaterialSystemStub valve,tf2,css,hl2dm *375+0x135 SetRealMaterialSystem:vp",
        "VMaterialSystemStub001 IMaterialSystemStub sdk2013 *375+0x130 SetRealMaterialSystem:vp",
        "VMaterialSystemStub001 IMaterialSystemStub bms *377+0x129 SetRealMaterialSystem:vp",
        "VMaterialSystemStub001 IMaterialSystemStub orangebox,l4d,l4d2 *372+0x117 SetRealMaterialSystem:vp",
        "VMaterialSystemStub001 IMaterialSystemStub swarm,portal2 *378+0x127 SetRealMaterialSystem:vp",
        "VMaterialSystemStub001 IMaterialSystemStub csgo *379+0x150 SetRealMaterialSystem:vp",
        "VMaterialSystemStub001 IMaterialSystemStub episode1 *42+0x5 SetShaderAPI:vz SetAdapter:vii "
            + "Init:pzppp GetHardwareConfig:pzp GetDisplayAdapterCount:i GetDisplayAdapterInfo:vip GetModeCount:ii "
            + "GetModeInfo:viip GetDisplayMode:vp SetMode:bpp GetVideoCardIdentifier:p AddView:bp RemoveView:vp "
            + "SetView:vp Get3DDriverInfo:vp UpdateConfig:bb GetCurrentConfigForVideoCard:p OverrideConfig:bpb "
            + "*372+71x4 FindMaterial:pzzbz FindTexture:pzzb BindLocalCubemap:vp SetRenderTarget:vp "
            + "GetRenderTarget:p GetRenderTargetDimensions:vpp GetBackBufferDimensions:vpp GetNumMaterials:i "
            + "UncacheUnusedMaterials:vb UncacheAllMaterials:v CacheUsedMaterials:v ReloadTextures:v "
            + "BeginLightmapAllocation:v AllocateLightmap:iiipp AllocateWhiteLightmap:ip EndLightmapAllocation:v "
            + "UpdateLightmap:vipppppp FlushLightmaps:v GetNumSortIDs:i GetSortInfo:vp BeginFrame:v EndFrame:v "
            + "Bind:vpp BindLightmapPage:vi DepthRange:vff ClearBuffers:vbbb ReadPixels:viiiipi "
            + "SetAmbientLight:vfff SetLight:vip SetAmbientLightCube:vp CopyRenderTargetToTexture:vp "
            + "SetFrameBufferCopyTexture:vpi GetFrameBufferCopyTexture:pi GetBackBufferFormat:i Flush:vb *372+58x4 "
            + "MatrixMode:vi PushMatrix:v PopMatrix:v LoadMatrix:vp LoadMatrix:vp MultMatrix:vp MultMatrix:vp "
            + "MultMatrixLocal:vp MultMatrixLocal:vp GetMatrix:vip GetMatrix:vip LoadIdentity:v Ortho:vdddddd "
            + "PerspectiveX:vdddd PickMatrix:viiii Rotate:vffff Translate:vfff Scale:vfff Viewport:viiii "
            + "GetViewport:vpppp CullMode:vi SetHeightClipMode:vi SetHeightClipZ:vf FogMode:vi FogStart:vf "
            + "FogEnd:vf SetFogZ:vf GetFogMode:i FogColor3f:vfff FogColor3fv:vp FogColor3ub:vhhh FogColor3ubv:vp "
            + "GetFogColor:vp SetNumBoneWeights:vi GetMaterialProxyFactory:p GetLightmapPageSize:vipp "
            + "SwapBuffers:v SpewDriverInfo:v CreateStaticMesh:pizb CreateStaticMesh:ppzb DestroyStaticMesh:vp "
            + "GetDynamicMesh:pbppp SelectionMode:ib SelectionBuffer:vpi ClearSelectionNames:v "
            + "LoadSelectionName:vi PushSelectionName:vi PopSelectionName:v *372+43x4 ReloadMaterials:vz "
            + "ResetMaterialLightmapPageInfo:v ClearColor3ub:vhhh ClearColor4ub:vhhhh SetInStubMode:vb "
            + "CreateMaterial:pzp CreateRenderTargetTexture:piiiii CreateProceduralTexture:pzziiii "
            + "OverrideDepthEnable:vbb DrawScreenSpaceQuad:vp ReleaseTempTextureMemory:v "
            + "CreateNamedRenderTargetTexture:pziiiiibb SyncToken:vz ComputePixelWidthOfSphere:fpf "
            + "CreateOcclusionQueryObject:t DestroyOcclusionQueryObject:vt BeginOcclusionQueryDrawing:vt "
            + "EndOcclusionQueryDrawing:vt OcclusionQuery_GetNumPixelsRendered:it SetFlashlightMode:vb "
            + "SetFlashlightState:vpp SetModeChangeCallBack:vp GetRecommendedConfigurationInfo:bip "
            + "GetHeightClipMode:i ComputePixelDiameterOfSphere:fpf EnableUserClipTransformOverride:vb "
            + "UserClipTransform:vp ShaderCount:i GetShaders:iiip EnableEditorMaterials:v "
            + "SetMaterialProxyFactory:vp GetCurrentAdapter:i CreateVertexTexture:pii DestroyVertexTexture:vp "
            + "BindVertexTexture:vpi CreateMorph:pp DestroyMorph:vp BindMorph:vp SetMorphTargetFactors:vipi "
            + "ConvertToColor24:S3S2 LockColorCorrection:v SetColorCorrection:vS2S3 UnlockColorCorrection:v "
            + "GetColorCorrection:S3S2 ReadPixelsAndStretch:vpppii EvictManagedResources:v GetWindowSize:vpp "
            + "SetToneMappingScaleLinear:vp CreateNamedRenderTargetTextureEx:pziiiiiuu HandleDeviceLost:v "
            + "AppUsesRenderTargets:v DrawScreenSpaceRectangle:vpiiiiffffii LoadBoneMatrix:vip "
            + "BeginRenderTargetAllocation:v EndRenderTargetAllocation:v "
            + "CreateNamedRenderTargetTextureEx2:pziiiiiuu PushRenderTargetAndViewport:vpiiii "
            + "PushRenderTargetAndViewport:vp PushRenderTargetAndViewport:v PopRenderTargetAndViewport:v "
            + "ShaderFlagCount:i ShaderFlagName:zi BindLightmapTexture:vp GetShaderFallback:vzzi "
            + "CopyRenderTargetToTextureEx:vpipp IsTextureLoaded:bz PerspectiveOffCenterX:vdddddddd "
            + "SetFloatRenderingParameter:vif SetIntRenderingParameter:vii SetVectorRenderingParameter:vip "
            + "GetFloatRenderingParameter:fi GetIntRenderingParameter:ii GetVectorRenderingParameter:S12i "
            + "ReleaseResources:v ReacquireResources:v SetStencilEnable:vb SetStencilFailOperation:vi "
            + "SetStencilZFailOperation:vi SetStencilPassOperation:vi SetStencilCompareFunction:vi "
            + "SetStencilReferenceValue:vi SetStencilTestMask:vu SetStencilWriteMask:vu "
            + "ClearStencilBufferRectangle:viiiii GetToneMappingScaleLinear:S12 ResetToneMappingScale:vf "
            + "TurnOnToneMapping:v ModInit:v ModShutdown:v GetDXLevelDefaults:vpp LoadColorCorrection:vz "
            + "CopyColorCorrection:vp ResetColorCorrection:v SetRenderTargetEx:vip PushCustomClipPlane:vp "
            + "PopCustomClipPlane:v UsingFastClipping:b GetMaxToRender:vpbpp GetMaxVerticesToRender:ip "
            + "GetMaxIndicesToRender:i DisableAllLocalLights:v CompareMaterialCombos:ippii GetFlexMesh:p "
            + "StencilBufferBits:i SetFlashlightStateEx:vppp GetLocalCubemap:p ClearBuffersObeyStencil:vbb "
            + "SupportsMSAAMode:bi BeginPIXEvent:vuz EndPIXEvent:v SetPIXMarker:vuz SetRealMaterialSystem:vp",
        "VModelInfoClient003 IVModelInfoClient episode1 destructor GetModel:pi GetModelIndex:iz "
            + "GetModelName:zp GetVCollide:pi GetVCollide:pp GetModelBounds:vppp GetModelRenderBounds:vppp "
            + "GetModelFrameCount:ip GetModelType:ip GetModelExtraData:pp ModelHasMaterialProxy:bp "
            + "IsTranslucent:bp IsTranslucentTwoPass:bp RecomputeTranslucency:vp GetModelMaterialCount:ip "
            + "GetModelMaterials:vpip IsModelVertexLit:bp GetModelKeyValueText:zp GetModelRadius:fp FindModel:pp "
            + "FindModel:pppz GetVirtualModel:pp GetAnimBlock:ppi GetModelMaterialColorAndLighting:vpppppp "
            + "GetIlluminationPoint:vpppp GetModelContents:ii GetStudiomodel:pp GetModelSpriteWidth:ip "
            + "GetModelSpriteHeight:ip SetLevelScreenFadeRange:vff GetLevelScreenFadeRange:vpp "
            + "SetViewScreenFadeRange:vff ComputeLevelScreenFade:hpff ComputeViewScreenFade:hpff "
            + "GetAutoplayList:ipp GetCollideForVirtualTerrain:pp IsUsingFBTexture:bp FindOrLoadModel:pz",
        "VModelInfoClient004 IVModelInfoClient orangebox *390+0x14 RecomputeTranslucency:vpiip *390+15x4 "
            + "GetModelKeyValue:bpp *390+19x6 GetIlluminationPoint:vppppp *390+26x10 "
            + "GetCollideForVirtualTerrain:pi IsUsingFBTexture:bpiip FindOrLoadModel:pz GetCacheHandle:tp "
            + "GetBrushModelPlaneCount:ip GetBrushModelPlane:vpipp GetSurfacepropsForVirtualTerrain:ii",
        "VModelInfoClient004 IVModelInfoClient l4d,swarm,portal2 *390+0x14 Unused0:v "
            + "ComputeTranslucencyType:ipii *391+15x29 UsesEnvCubemap:bp UsesStaticLighting:bp",
        "VModelInfoClient004 IVModelInfoClient l4d2 *390+0x6 GetPhysics2VCollide:pi *392+6x41 "
            + "ReloadVCollide:vp",
        "VModelInfoClient004 IVModelInfoClient csgo *390+0x4 GetVCollide:pif GetVCollide:ppf *392+4x43",
        "VModelInfoClient006 IVModelInfoClient gmod *390+0x14 RecomputeTranslucency:vpiipf *391+15x11 "
            + "GetIlluminationPoint *391+27x13 InitDynamicModels:v ShutdownDynamicModels:v AddDynamicModel:vzi "
            + "ReferenceModel:vi UnreferenceModel:vi CleanupDynamicModels:vb *391+40x4 OnLevelChange:v "
            + "GetModelClientSideIndex:iz RegisterDynamicModel:izb IsDynamicModelLoading:bi AddRefDynamicModel:vi "
            + "ReleaseDynamicModel:vi RegisterModelLoadCallback:bipb UnregisterModelLoadCallback:vip",
        "VModelInfoClient006 IVModelInfoClient gmod64,valve,tf2,css,hl2dm,sdk2013,bms *395+0x26 *391+26x14 "
            + "*395+40x18 OnDynamicModelsStringTableChange:vizp",
        "VModelInfoServer001 IVModelInfo episode1 *390+0x39",
        "VModelInfoServer002 IVModelInfo orangebox *391+0x44",
        "VModelInfoServer002 IVModelInfo l4d,swarm,portal2 *392+0x47",
        "VModelInfoServer002 IVModelInfo l4d2 *393+0x49",
        "VModelInfoServer002 IVModelInfo csgo *394+0x49",
        "VModelInfoServer003 IVModelInfo gmod *395+0x58",
        "VModelInfoServer003 IVModelInfo gmod64,valve,tf2,css,hl2dm,sdk2013,bms *396+0x58",
        "VModelInfoServer004 IVModelInfo gmod *395+0x58",
        "VModelInfoServer004 IVModelInfo gmod64,valve,tf2,css,hl2dm,sdk2013,bms *396+0x58",
        "VPhysics031 IPhysics gmod,valve,tf2,css,hl2dm,sdk2013,orangebox,l4d,l4d2,episode1 *42+0x5 "
            + "CreateEnvironment:p DestroyEnvironment:vp GetActiveEnvironmentByIndex:pi CreateObjectPairHash:p "
            + "DestroyObjectPairHash:vp FindOrCreateCollisionSet:pui FindCollisionSet:pu DestroyAllCollisionSets:v",
        "VPhysics031 IPhysics gmod64,csgo *43+0x9 *406+5x8",
        "VPhysics031 IPhysics bms,swarm,portal2 *43+0x8 *406+5x8",
        "VPhysicsCollision007 IPhysicsCollision gmod,tf2,css,hl2dm,sdk2013,bms,orangebox destructor "
            + "ConvexFromVerts:ppi ConvexFromPlanes:ppif ConvexVolume:fp ConvexSurfaceArea:fp "
            + "SetConvexGameData:vpu ConvexFree:vp BBoxToConvex:ppp ConvexFromConvexPolyhedron:pp "
            + "ConvexesFromConvexPolygon:vppip PolysoupCreate:p PolysoupDestroy:vp PolysoupAddTriangle:vppppi "
            + "ConvertPolysoupToCollide:ppb ConvertConvexToCollide:ppi ConvertConvexToCollideParams:ppip "
            + "DestroyCollide:vp CollideSize:ip CollideWrite:izpb UnserializeCollide:pzii CollideVolume:fp "
            + "CollideSurfaceArea:fp CollideGetExtent:S12pppp CollideGetAABB:vppppp CollideGetMassCenter:vpp "
            + "CollideSetMassCenter:vpp CollideGetOrthographicAreas:S12p CollideSetOrthographicAreas:vpp "
            + "CollideIndex:ip BBoxToCollide:ppp GetConvexesUsedInCollideable:ippi TraceBox:vpuppppp "
            + "TraceBox:vppppp TraceBox:vpppppppp TraceCollide:vpppppppp IsBoxIntersectingCone:bppp "
            + "VCollideLoad:vpizib VCollideUnload:vp VPhysicsKeyParserCreate:pz VPhysicsKeyParserDestroy:vp "
            + "CreateDebugMesh:ipp DestroyDebugMesh:vip CreateQueryModel:pp DestroyQueryModel:vp "
            + "ThreadContextCreate:p ThreadContextDestroy:vp CreateVirtualMesh:pp SupportsVirtualMesh:b "
            + "GetBBoxCacheSize:bpp PolyhedronFromConvex:ppb OutputDebugInfo:vp ReadStat:ui",
        "VPhysicsCollision007 IPhysicsCollision gmod64.32 *409+0x38 VPhysicsKeyParserCreate:pp *409+38x14 "
            + "CollideGetRadius:fp VCollideAllocUserData:ppu VCollideFreeUserData:vp VCollideCheck:vpz "
            + "TraceBoxAA:bppp DuplicateAndScale:vppf",
        "VPhysicsCollision007 IPhysicsCollision gmod64.64 *410+0x54 VCollideAllocUserData:ppm *410+55x4",
        "VPhysicsCollision007 IPhysicsCollision valve *409+0x52 CollideGetRadius:fp DuplicateAndScale:vppf",
        "VPhysicsCollision007 IPhysicsCollision l4d,l4d2,swarm.32,portal2.32,csgo.32 *410+0x57",
        "VPhysicsCollision007 IPhysicsCollision swarm.64,portal2.64,csgo.64 *411+0x57",
        "VPhysicsCollision007 IPhysicsCollision episode1 *409+0x4 ConvertConvexToCollide:ppi "
            + "ConvexSurfaceArea:fp SetConvexGameData:vpu ConvexFree:vp *409+10x4 CollideSize:ip CollideWrite:izp "
            + "DestroyCollide:vp *409+20x4 BBoxToCollide:ppp *409+31x4 VCollideLoad:vpizi *409+37x9 ReadStat:ui "
            + "CollideGetMassCenter:vpp CollideSetMassCenter:vpp CollideIndex:ip ConvertConvexToCollideParams:ppip "
            + "BBoxToConvex:ppp CollideGetOrthographicAreas:S12p OutputDebugInfo:vp IsBoxIntersectingCone:bppp "
            + "CreateVirtualMesh:pp DumpVirtualCollideStats:v ConvexFromConvexPolyhedron:pp SupportsVirtualMesh:b "
            + "UnserializeCollide:pzii CollideSetOrthographicAreas:vpp GetBBoxCacheSize:bpp",
        "VPhysicsDebugOverlay001 IVPhysicsDebugOverlay "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2,swarm,portal2,csgo,episode1 *173+0x8 "
            + "AddTextOverlayRGB:vpifffffz.",
        "VPhysicsSurfaceProps001 IPhysicsSurfaceProps "
            + "gmod,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2,swarm,portal2,csgo,episode1 destructor "
            + "ParseSurfaceData:izz SurfacePropCount:i GetSurfaceIndex:iz GetPhysicsProperties:vipppp "
            + "GetSurfaceData:pi GetString:zt GetPropName:zi SetWorldMaterialIndexTable:vpi "
            + "GetPhysicsParameters:vip",
        "VPhysicsSurfaceProps001 IPhysicsSurfaceProps gmod64 *417+0x10 GetMaterialIndexDataOps:p",
        "VProcessUtils001 IProcessUtils gmod,valve,tf2,css,hl2dm,sdk2013,orangebox,l4d,l4d2 *42+0x5 "
            + "StartProcess:iipb StartProcess:izb CloseProcess:vi AbortProcess:vi IsProcessComplete:bi "
            + "WaitUntilProcessCompletes:vi SendProcessInput:iizi GetProcessOutputSize:ii GetProcessOutput:iizi "
            + "GetProcessExitCode:ii",
        "VProcessUtils001 IProcessUtils bms *43+0x8 *419+5x10",
        "VProcessUtils002 IProcessUtils gmod64,csgo *43+0x9 StartProcess:pipiz StartProcess:pziz "
            + "SimpleRunProcess:izzp",
        "VProcessUtils002 IProcessUtils swarm,portal2 *43+0x8 StartProcess:pipiz StartProcess:pziz "
            + "SimpleRunProcess:izzp",
        "VSERVERENGINETOOLS001 IServerEngineTools "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2 *152+0x5 "
            + "FrameUpdatePreEntityThinkAllTools:v FrameUpdatePostEntityThinkAllTools:v PreClientUpdateAllTools:v "
            + "GetEntityData:zz PreSetupVisibilityAllTools:v InToolMode:b",
        "VSERVERENGINETOOLS001 IServerEngineTools swarm,portal2,csgo *423+0x9 QueryInterface:pz "
            + "PreSetupVisibilityAllTools:v InToolMode:b",
        "VSERVERENGINETOOLS001 IServerEngineTools episode1 *423+0x9",
        "VSERVERTOOLS001 IServerTools gmod destructor GetIServerEntity:pp SnapPlayerToPosition:bppp "
            + "GetPlayerPosition:bppp SetPlayerFOV:bip GetPlayerFOV:ip IsInNoClipMode:bp FirstEntity:p "
            + "NextEntity:pp FindEntityByHammerID:pi GetKeyValue:bpzzi SetKeyValue:bpzp SetKeyValue:bpzf "
            + "SetKeyValue:bpzz CreateEntityByName:pz DispatchSpawn:vp ReloadParticleDefintions:vzpi "
            + "AddOriginToPVS:vp MoveEngineViewTo:vpp DestroyEntityByHammerId:bi GetBaseEntityByEntIndex:pi "
            + "RemoveEntity:vp RemoveEntityImmediate:vp GetEntityFactoryDictionary:p SetMoveType:vpii "
            + "SetMoveType:vpi ResetSequence:vpi ResetSequenceInfo:vp ClearMultiDamage:v ApplyMultiDamage:v "
            + "AddMultiDamage:vpp RadiusDamage:vppfip",
        "VSERVERTOOLS001 IServerTools gmod64,valve,tf2,css,hl2dm,sdk2013,bms *426+0x32 GetTempEntsSystem:p "
            + "GetTempEntList:p GetEntityList:p IsEntityPtr:bp FindEntityByClassname:ppz FindEntityByName:ppzpppp "
            + "FindEntityInSphere:pppf FindEntityByTarget:ppz FindEntityByModel:ppz "
            + "FindEntityByNameNearest:pzpfppp FindEntityByNameWithin:ppzpfppp FindEntityByClassnameNearest:pzpf "
            + "FindEntityByClassnameWithin:ppzpp FindEntityByClassnameWithin:ppzpf FindEntityGeneric:ppzppp "
            + "FindEntityGenericWithin:ppzpfppp FindEntityGenericNearest:pzpfppp FindEntityNearestFacing:pppf "
            + "FindEntityClassNearestFacing:pppfz FindEntityProcedural:pzppp",
        "VSERVERTOOLS001 IServerTools orangebox,l4d *426+0x18",
        "VSERVERTOOLS001 IServerTools l4d2,swarm,portal2 *426+0x16 DestroyEntityByHammerId:bi "
            + "RespawnEntitiesWithEdits:bpi ReloadParticleDefintions:vzpi AddOriginToPVS:vp MoveEngineViewTo:vpp "
            + "RemoveEntity:vi",
        "VSERVERTOOLS001 IServerTools csgo *429+0x22 CreateItemEntityByName:pz",
        "VSERVERTOOLS001 IServerTools episode1 *426+0x6",
        "VScriptManager009 IScriptManager swarm,portal2 *43+0x8 CreateVM:pi DestroyVM:vp",
        "VScriptManager009 IScriptManager csgo *43+0x9 CreateVM:pi DestroyVM:vp",
        "VSoundEmitter002 ISoundEmitterSystemBase gmod *42+0x5 ModInit:b ModShutdown:v GetSoundIndex:iz "
            + "IsValidIndex:bi GetSoundCount:i GetSoundName:zi GetParametersForSound:bzpib GetWaveName:zp "
            + "AddWaveName:S2z LookupSoundLevel:iz GetWavFileForSound:zzi GetWavFileForSound:zzz "
            + "CheckForMissingWavFiles:ib GetSourceFileForSound:zi First:i Next:ii InvalidIndex:i "
            + "InternalGetParametersForSound:pi AddSound:bzzp RemoveSound:vz MoveSound:vzz RenameSound:vzz "
            + "UpdateSoundParameters:vzp GetNumSoundScripts:i GetSoundScriptName:zi IsSoundScriptDirty:bi "
            + "FindSoundScript:iz SaveChangesToSoundScript:vi ExpandSoundNameMacros:vpz GetActorGender:iz "
            + "GenderExpandString:vizzi GenderExpandString:vzzzi IsUsingGenderToken:bz "
            + "GetManifestFileTimeChecksum:u AddSoundOverrides:vzb ClearSoundOverrides:v "
            + "GetParametersForSoundEx:bzppib LookupSoundLevelByHandle:izp ReloadSoundEntriesInList:vp",
        "VSoundEmitter002 ISoundEmitterSystemBase gmod64 *43+0x9 Unused1:v Unused2:v *434+7x32 "
            + "GetParametersForSoundEx:bzppib LookupSoundLevelByHandle:izp GetOperatorKVByHandle:pp "
            + "GetSoundNameForHash:zu GetSoundIndexForHash:iu HashSoundName:uz IsValidHash:bu DescribeSound:vz "
            + "Flush:v AddSoundsFromFile:vzbbb",
        "VSoundEmitter002 ISoundEmitterSystemBase valve,tf2,css,hl2dm,sdk2013 *434+0x44 Flush:v",
        "VSoundEmitter002 ISoundEmitterSystemBase bms *43+0x8 *436+5x40",
        "VSoundEmitter002 ISoundEmitterSystemBase orangebox,l4d,l4d2,episode1 *434+0x39 AddSoundOverrides:vz "
            + "ClearSoundOverrides:v GetParametersForSoundEx:bzppib LookupSoundLevelByHandle:izp",
        "VSoundEmitter003 ISoundEmitterSystemBase swarm *43+0x8 *435+9x34 *438+39x4 GetSoundNameForHash:zu "
            + "*435+48x4 AddSoundsFromFile:vzbb",
        "VSoundEmitter003 ISoundEmitterSystemBase portal2 *439+0x42 *435+43x10",
        "VSoundEmitter003 ISoundEmitterSystemBase csgo *435+0x53",
        "VStudioDataCache005 IStudioDataCache gmod,valve,tf2,css,hl2dm,sdk2013,orangebox,l4d,l4d2,episode1 "
            + "*42+0x5 VerifyHeaders:bp CacheVertexData:pp",
        "VStudioDataCache005 IStudioDataCache gmod64,csgo *43+0x9 VerifyHeaders:bp CacheVertexData:pp",
        "VStudioDataCache005 IStudioDataCache bms,swarm,portal2 *43+0x8 VerifyHeaders:bp CacheVertexData:pp",
        "VStudioRender025 IStudioRender gmod *42+0x5 BeginFrame:v EndFrame:v Mat_Stub:vp UpdateConfig:vp "
            + "GetCurrentConfig:vp LoadModel:bppp UnloadModel:vp RefreshStudioHdr:vpp SetEyeViewTarget:vpip "
            + "GetNumAmbientLightSamples:i GetAmbientLightDirections:p SetAmbientLightColors:vp "
            + "SetAmbientLightColors:vp SetLocalLights:vip SetViewState:vpppp LockFlexWeights:vipp "
            + "UnlockFlexWeights:v LockBoneMatrices:pi UnlockBoneMatrices:v GetNumLODs:ip GetLODSwitchValue:fpi "
            + "SetLODSwitchValue:vpif SetColorModulation:vp SetAlphaModulation:vf DrawModel:vppppppi "
            + "DrawModelStaticProp:vppi DrawStaticPropDecals:vpp DrawStaticPropShadows:vppi "
            + "ForcedMaterialOverride:vpi CreateDecalList:pp DestroyDecalList:vp AddDecal ComputeLighting:vpipppp "
            + "ComputeLightingConstDirectional:vpippppf AddShadow:vppppp ClearAllShadows:v ComputeModelLod:ipfp "
            + "GetPerfStats:vppp GetTriangles:vppp GetMaterialList:ipip GetMaterialListFromBodyAndSkin:itiiip "
            + "DrawModelArray:vpipii",
        "VStudioRender025 IStudioRender gmod64 *43+0x9 *445+5x31 AddDecal:vppppppfibi *445+37x10",
        "VStudioRender025 IStudioRender valve,tf2,css,hl2dm *445+0x36 *446+40x11 GetMaterialOverride:vpp",
        "VStudioRender025 IStudioRender sdk2013,orangebox,l4d,l4d2 *447+0x47",
        "VStudioRender025 IStudioRender bms *43+0x8 *446+9x42",
        "VStudioRender026 IStudioRender gmod64 *446+0x51",
        "VStudioRender026 IStudioRender swarm,portal2 *449+0x23 *446+28x22 DrawModelArrayStaticProp:vpipp "
            + "DrawModelArray:vpipii DrawModelArray:vpipii DrawModelShadowArray:vipii",
        "VStudioRender026 IStudioRender csgo *446+0x24 *451+23x26",
        "VTEX_003 IVTex gmod,valve,tf2,css,hl2dm,sdk2013 *42+0x5 VTex:ipzip VTex:iip",
        "VTEX_003 IVTex gmod64 *43+0x9 VTex:ipzip VTex:iip",
        "VTEX_003 IVTex bms *43+0x8 VTex:ipzip VTex:iip",
        "VTEX_003 IVTex orangebox,l4d,l4d2,swarm,portal2,csgo VTex:ipzip VTex:iip",
        "VTOOLFRAMEWORKVERSION002 IToolFrameworkInternal gmod,valve,tf2,css,hl2dm,sdk2013,orangebox,l4d,l4d2 "
            + "*42+0x5 ClientInit:bp ClientShutdown:v ClientLevelInitPreEntityAllTools:v "
            + "ClientLevelInitPostEntityAllTools:v ClientLevelShutdownPreEntityAllTools:v "
            + "ClientLevelShutdownPostEntityAllTools:v ClientPreRenderAllTools:v ClientPostRenderAllTools:v "
            + "IsThirdPersonCamera:b IsToolRecording:b ServerInit:bp ServerShutdown:v "
            + "ServerLevelInitPreEntityAllTools:v ServerLevelInitPostEntityAllTools:v "
            + "ServerLevelShutdownPreEntityAllTools:v ServerLevelShutdownPostEntityAllTools:v "
            + "ServerFrameUpdatePreEntityThinkAllTools:v ServerFrameUpdatePostEntityThinkAllTools:v "
            + "ServerPreClientUpdateAllTools:v ServerPreSetupVisibilityAllTools:v CanQuit:b PostInit:b Think:vb "
            + "PostMessage:vp GetSoundSpatialization:biip HostRunFrameBegin:v HostRunFrameEnd:v RenderFrameBegin:v "
            + "RenderFrameEnd:v VGui_PreRenderAllTools:vi VGui_PostRenderAllTools:vi VGui_PreSimulateAllTools:v "
            + "VGui_PostSimulateAllTools:v InToolMode:b ShouldGameRenderView:b LookupProxy:pz GetToolCount:i "
            + "GetToolName:zi SwitchToTool:pz *179+3x4",
        "VTOOLFRAMEWORKVERSION002 IToolFrameworkInternal gmod64 *43+0x9 *457+5x43",
        "VTOOLFRAMEWORKVERSION002 IToolFrameworkInternal bms *43+0x8 *457+5x43",
        "VTOOLFRAMEWORKVERSION002 IToolFrameworkInternal swarm,portal2 *459+0x43 ShouldGamePlaySounds:b "
            + "LookupProxy:pz LoadFilmmaker:b UnloadFilmmaker:v *457+41x7 LoadToolModule:bzb",
        "VTOOLFRAMEWORKVERSION002 IToolFrameworkInternal csgo.32 *458+0x44 *460+43x12",
        "VTOOLFRAMEWORKVERSION002 IToolFrameworkInternal csgo.64 *458+0x32 PostMessageA:vp *460+32x23",
        "VTOOLFRAMEWORKVERSION002 IToolFrameworkInternal episode1 *457+0x24 *457+25x23",
        "VoiceServer002 IVoiceServer "
            + "gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2,swarm,portal2,csgo destructor "
            + "GetClientListening:bii SetClientListening:biib SetClientProximity:biib",
        "XboxSystemInterface001 IXboxSystem gmod,gmod64,valve,tf2,css,hl2dm,sdk2013,bms,orangebox,l4d,l4d2 "
            + "CreateAsyncHandle:p ReleaseAsyncHandle:vp GetOverlappedResult:ippb CancelOverlappedOperation:vp "
            + "GetModSaveContainerNames:vzpp GetContainerRemainingSpace:u DeviceCapacityAdequate:buz "
            + "DiscoverUserData:uuz ShowDeviceSelector:bbpp ShowSigninUI:vuu UserSetContext:iuuubp "
            + "UserSetProperty:iuuupbp CreateSession:iuuuupppbp DeleteSession:upbp SessionSearch:uuuuuuuppppbp "
            + "SessionStart:upubp SessionEnd:upbp SessionJoinLocal:ipuppbp SessionJoinRemote:ipuppbp "
            + "SessionLeaveLocal:ipupbp SessionLeaveRemote:ipupbp SessionMigrate:ipupbp "
            + "SessionArbitrationRegister:ipumppbp WriteStats:ipmupbp EnumerateAchievements:iumuupubp "
            + "AwardAchievement:vuu FinishContainerWrites:v GetContainerOpenResult:u OpenContainers:u "
            + "CloseContainers:v",
        "XboxSystemInterface001 IXboxSystem swarm,portal2,csgo *465+0x4 GameHasSavegames:b "
            + "GetModSaveContainerNames:vzpp GetContainerRemainingSpace:uu DeviceCapacityAdequate:biuz "
            + "DiscoverUserData:uuz ShowDeviceSelector:bibpp ShowSigninUI:vuu UserSetContext:iupbp "
            + "UserSetProperty:iupbp UserGetContext:iuup UserGetPropertyInt:iuup *465+12x12 FlushStats:ipbp "
            + "EnumerateStatsByRank:iuuuppbp EnumerateStatsByXuid:imuuppbp EnumerateAchievements:iumuupubp "
            + "AwardAchievement:iuup AwardAvatarAsset:iuup FinishContainerWrites:vi GetContainerOpenResult:ui "
            + "OpenContainers:ui CloseContainers:vi FinishAllContainerWrites:v CloseAllContainers:v "
            + "Io_HasOverlappedIoCompleted:ip NetRandom:ipu NetGetTitleXnAddr:up NetXnAddrToMachineId:ipp "
            + "NetInAddrToXnAddr:iS4pp NetXnAddrToInAddr:ippp UserGetSigninState:ii",
    };
}
