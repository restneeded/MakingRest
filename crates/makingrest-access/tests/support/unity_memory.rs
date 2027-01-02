//! A synthetic Unity IL2CPP target, shared with the workbench's command tests.
// Each test binary uses only a part of this.
#![allow(dead_code)]

/// Low, and with it all of UnityPlayer.dll, so that a flat DMA mount of it stays small.
pub const BASE: u64 = 0x228_6000;
pub const NATIVE: u64 = BASE + 0x200;
pub const HIERARCHY: u64 = BASE + 0x300;
pub const TRANSFORMS: u64 = BASE + 0x400;
pub const PARENTS: u64 = BASE + 0x800;
pub const POINTERS: u64 = BASE + 0x900;
pub const OBJECT: u64 = BASE + 0xa00;
pub const NAME: u64 = BASE + 0xb00;

/// Where UnityPlayer.dll has the pointer to its game object manager.
pub const GOM_RVA: u64 = 0x2277bb8;
pub const GOM_POINTER: u64 = BASE + 0x2000;
pub const GAME: u64 = BASE + 0x2800;
pub const BATTLE: u64 = BASE + 0x2a00;
pub const UPDATER: u64 = BASE + 0x2c00;
pub const DICTIONARY: u64 = BASE + 0x2e00;
pub const ENTRIES: u64 = BASE + 0x2f00;
pub const VIEW: u64 = BASE + 0x1000;
pub const UNREADABLE: u64 = 0x10;
/// The game object manager of the scene, and its one GameObject.
pub const GOM: u64 = BASE + 0x2100;
pub const ENTRY_OBJECT: u64 = BASE + 0x2200;
/// The IL2CPP class of the managed component of `ENTRY_OBJECT`.
pub const ENTRY_CLASS: u64 = BASE + 0x2500;

/// The path of the scene of [`UnityMemory::family_scene`].
pub const FAMILY_SCENE_PATH: &str = "Assets/Scenes/Chapter 1/B\u{e4}ttle.unity";

/// Has the base and the size of GameAssembly.dll, or zeros if it is not loaded.
const GAME_ASSEMBLY: u64 = BASE + 0x3f00;

/// What GameAssembly.dll has on the types of the metadata.
pub struct Metadata {
    pub module: u64,
    /// Where the module has its pointers to `header` and, after that, to `table`.
    pub pointers: u64,
    pub header: u64,
    /// The type definitions, which have all their pages to themselves.
    pub definitions: u64,
    /// The class of each definition. It starts just before the end of a page.
    pub table: u64,
    pub slots: u64,
}

impl Metadata {
    pub fn handle(&self, slot: u64) -> u64 {
        assert!(slot < self.slots);
        self.definitions + slot * 0x58
    }

    pub fn slot(&self, slot: u64) -> u64 {
        self.table + slot * 8
    }
}

/// Where a native Renderer has what its flags are made of, in one version of Unity.
#[derive(Clone, Copy)]
pub struct RendererLayout {
    pub enabled: u32,
    pub node: u64,
    /// The bits at 0x11c each of which makes it visible.
    pub always_visible: u8,
    /// Where `ResetWorldAABB` uses the update manager.
    pub reset_bounds: u64,
    /// The vector of materials, and what `GetTransform` looks up.
    pub materials: u32,
    pub transform: u32,
    /// What the mesh getter reads, and the vector of bones.
    pub mesh: u32,
    pub bones: u64,
    /// What that of a MeshRenderer reads, and where a MeshFilter copies the instance ID to.
    pub filtered_mesh: u32,
    pub filtered_mesh_id: u32,
    /// The code of `AwakeFromLoad` of a MeshFilter, and where it has the jump that ends it.
    pub filter_awake: &'static [u8],
    pub filter_assign: (u64, &'static [u8]),
    /// Whether a skinned one is updated when offscreen.
    pub offscreen: u32,
    /// Where the map of instance IDs is used, and the code around the distance to it.
    pub objects: u64,
    pub objects_code: (&'static [u8], &'static [u8]),
}

/// The type of every native Renderer here, and what its bounds are.
pub const RENDERER_TYPE: u32 = 3;
pub const RENDERER_BOUNDS: [f32; 6] = [1.5, -2.25, 1000.125, 0.5, 0.0, 3.75];

/// The instance IDs of the bones of [`UnityMemory::renderers`].
pub const RENDERER_BONES: [i32; 3] = [-1204, 77, i32::MIN + 5];

/// The instance IDs of the materials of each of [`UnityMemory::renderers`], and of those that there
/// are.
pub const RENDERER_MATERIALS: [i32; 4] = [-52, 0, 940, -52];
const MATERIALS: [i32; 2] = [940, -52];

/// Those of 6000.0 and 6000.3.
pub const RENDERER_LAYOUTS: [RendererLayout; 2] = [
    RendererLayout {
        enabled: 0x1a8,
        node: 0x188,
        always_visible: 3,
        reset_bounds: 0x69,
        materials: 0x138,
        transform: 0x178,
        mesh: 0x1d8,
        bones: 0x1e8,
        filtered_mesh: 0x1b0,
        filtered_mesh_id: 0x210,
        filter_awake: b"",
        filter_assign: (0, b"\xe9"),
        offscreen: 0x27c,
        objects: 0xf1,
        objects_code: (
            b"\x48\x8b\x2d",
            b"\x4c\x89\x74\x24\x20\x89\x5c\x24\x40\x48\x85\xed\x74",
        ),
    },
    RendererLayout {
        enabled: 0x1bc,
        node: 0x198,
        always_visible: 6,
        reset_bounds: 0x70,
        materials: 0x140,
        transform: 0x188,
        mesh: 0x1e8,
        bones: 0x1f8,
        filtered_mesh: 0x1c0,
        filtered_mesh_id: 0x220,
        filter_awake: b"\x40\x57\x48\x83\xec\x20\xc1\xea\x03\x48\x8b\xf9\xf6\xc2\x01\x74\x51",
        filter_assign: (0x62, b"\x48\x8b\xcf\x48\x83\xc4\x20\x5f\xe9"),
        offscreen: 0x28c,
        objects: 0x2c0,
        objects_code: (b"\x4c\x8b\x35", b"\x89\x5c\x24\x40\x4d\x85\xf6\x74"),
    },
];

/// The code in which an Animator of 6000.0 and 6000.3 replaces its two instance IDs: that before the
/// distance of a call, and the parts of that after it.
const ANIMATOR_CODE: [(&[u8], &[&[u8]]); 2] = [
    (
        b"\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x20\x48\x8b\xda\xc6\x42\x65\x00\x48\x8b\xf9\xe8",
        &[
            b"\x48\x8b\x43\x38\x48\x8b\x4b\x38\xc6\x43\x65\x00",
            b"\x8b\x97\x88\x01\x00\x00",
            b"\x4c\x8b\x00\x49\x8b\x00\x44\x8b\x43\x60\xff\xd0\x80\x7b\x64\x00\x74\x06",
            b"\x89\x87\x88\x01\x00\x00",
            b"\x48\x8b\x43\x38\x48\x8b\x4b\x38\xc6\x43\x65\x00",
            b"\x8b\x97\x8c\x01\x00\x00",
            b"\x4c\x8b\x00\x49\x8b\x00\x44\x8b\x43\x60\xff\xd0\x80\x7b\x64\x00\x74\x0a",
            b"\x89\x87\x8c\x01\x00\x00",
        ],
    ),
    (
        b"\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x20\x48\x8b\xda\xc6\x42\x6d\x00\x48\x8b\xf9\xe8",
        &[
            b"\x48\x8b\x43\x38\x48\x8d\x54\x24\x38\x44\x8b\x4b\x68\x48\x8b\xc8\xc6\x43\x6d\x00",
            b"\x44\x8b\x87\x88\x01\x00\x00",
            b"\x4c\x8b\x10\x41\xff\x12\x80\x7b\x6c\x00\x74\x0a\x8b\x44\x24\x38",
            b"\x89\x87\x88\x01\x00\x00",
            b"\x48\x8b\x43\x38\x48\x8d\x54\x24\x38\x44\x8b\x4b\x68\x48\x8b\xc8\xc6\x43\x6d\x00",
            b"\x44\x8b\x87\x8c\x01\x00\x00",
            b"\x4c\x8b\x10\x41\xff\x12\x80\x7b\x6c\x00\x74\x0e\x8b\x44\x24\x38",
            b"\x89\x87\x8c\x01\x00\x00",
        ],
    ),
];

/// Where a native Animator has the instance IDs of its controller and its avatar.
pub const ANIMATOR_CONTROLLER: u64 = 0x18c;
pub const ANIMATOR_AVATAR: u64 = 0x188;
/// The persistent type IDs and the instance IDs of a RenderTexture, a CustomRenderTexture, a Texture2D
/// and a Material.
pub const CAMERA_TEXTURES: [(u32, i32); 4] = [(84, -4210), (86, 7316), (28, 7318), (21, 7320)];
/// The instance IDs of an AnimatorController, an AnimatorOverrideController and an Avatar.
pub const CONTROLLER_ID: i32 = 1500;
pub const OVERRIDE_ID: i32 = -1502;
pub const AVATAR_ID: i32 = i32::MIN + 9;

/// What [`UnityMemory::animators`] has made.
pub struct Animators {
    /// For each version one of the class Animator, which has a controller and an avatar, and one of
    /// a class of the game that inherits from it, which has an override controller and no avatar.
    pub natives: Vec<u64>,
    pub controller: u64,
    pub override_controller: u64,
    /// The Avatar of each version, which have the same instance ID. That of 6000.0 is human, and
    /// that of 6000.3 is only valid.
    pub avatars: [u64; 2],
    /// The Transform for each node of the skeleton of an Avatar. Both Animators with one share them.
    pub bones: Vec<u64>,
    /// The AnimationClips of [`CLIPS`].
    pub clips: Vec<(i32, u64)>,
    /// What each Animator plays, which is [`played`].
    pub playing: Vec<Playing>,
}

/// How `Avatar::CheckConsistency` starts in 6000.0 and in 6000.3.
pub const AVATAR_CODE: [&[&[u8]]; 2] = [
    &[
        b"\x40\x53\x48\x83\xec\x20\x48\x8b\x59\x58\x4c\x8b\xc1\x48\x85\xdb",
        b"\x0f\x84\xc1\x00\x00\x00\x48\x83\x7b\x28\x00\x0f\x84\xb6\x00\x00\x00",
        b"\x48\x8b\x53\x28\x48\x03\xd3\x48\x8b\x42\x58",
        b"\x83\x7c\x02\x58\x00\x0f\x86\xa0\x00\x00\x00",
    ],
    &[
        b"\x4c\x8b\xdc\x49\x89\x4b\x08\x55\x41\x54\x49\x8d\xab\x68\xff\xff\xff",
        b"\x48\x81\xec\x88\x01\x00\x00\x4c\x8b\x61\x58\x4d\x85\xe4",
        b"\x0f\x84\xe3\x07\x00\x00\x49\x83\x7c\x24\x28\x00\x0f\x84\xd7\x07\x00\x00",
        b"\x49\x8b\x54\x24\x28\x49\x03\xd4\x48\x8b\x42\x58",
        b"\x83\x7c\x02\x58\x00\x0f\x86\xc0\x07\x00\x00",
    ],
];

/// The code that leads to the human bones of an Animator, in hexadecimal. Each `|` is the distance of a
/// call or jump. It is the same in 6000.0 and 6000.3.
pub mod bone_code {
    /// `Animator::AwakeFromLoad`.
    pub const AWAKE: &str =
        "48895c2408574883ec208bda488bf9e8|83fb107421f68784010000107518488bcfe8|488bcfe8";
    /// `Animator::CreateObject`.
    pub const CREATE: &str = "40534883ec30f6818401000010488bd90f853f010000488b49204885c90f8432010000e8|84c00f8\
        425010000488bcbe8|488bcbe8|4883bba8010000000f8407010000";
    /// `Animator::InitializeAvatar`.
    pub const INITIALIZE: &str = "48895c2408574883ec20488bd933ff4881c188010000e8|4885c0742f488d8b88010000e8|488d8b\
        88010000488b7858e8|488d93f0040000488d8810010000e8|4c8d83a8010000488bd7488bcb488b\
        5c24304883c4205fe9|";
    /// `Animator::SetupAvatarDataSet`.
    pub const SETUP: &str = "48895c241048896c241856574154415641574883ec604533e44989104c8b7140498bf0488bfa4c8b\
        f9";
    /// Where that makes the bindings.
    pub const BIND: &str = "498bcf4c897610e8|4c8d4640488b16488bc84538a7d50500007407e8|eb05e8|48894628c646390\
        1";
    /// A part of `CreateAvatarBindingConstant`.
    pub const DIRECT: &str = "8bc2488d0c87488b47384c634401384183f8ff7408488b43084a8934c0ffc23b573072dc4c8b5424\
        40458bcc4d85d2744e4c8b5c2430498bd40f1f8000000000488d04524d6344c3104183f8ff742548\
        8b43084a3934c0751b488b4b08488d0452498b44c3084a8904c1";
    /// A part of `CreateAvatarBindingConstantOpt`.
    pub const SEARCHED: &str = "488943f448c743fcffffffff837910ff740b8b41108943fc8b41108903488b4108";
    /// `AvatarBindingCallback`.
    pub const CALLBACK: &str = "4c8bd24c8bc94183f80275574d63014533db488b49084d85c07e17418bc366904c3914c175044c89\
        1cc148ffc0493bc07cee458bc34d3941187628498bd36690498b4120488bca4803c94c3914c87507\
        4803d24c891cd041ffc0418bd0493b511872ddc3";
    /// Where `BIND`, `DIRECT` and `SEARCHED` are in their functions in 6000.0 and in 6000.3.
    pub const PLACES: [[u64; 3]; 2] = [[0x47f, 0x160, 0x1cb], [0x488, 0x170, 0xf6]];
}

/// The getters of the root motion and of the modes of an Animator, in hexadecimal. They are the same in
/// 6000.0 and 6000.3.
pub mod motion_code {
    pub const APPLY: &str = "0fb68172040000c3";
    pub const UPDATE_MODE: &str = "8b8180010000c3";
    pub const CULLING_MODE: &str = "8b817c010000c3";
    pub const INITIALIZED: &str = "0fb68178010000c3";
    /// With its two calls of what makes an object of a `PPtr`.
    pub const HAS: &str = "40534883ec20488bd94881c188010000e8|4885c0743e488d8b88010000e8|48837858\
        00742b488b505848837a28007412488b4a284803ca488b4158837c015800770e837a50ff7408b0014883c4205bc3\
        32c04883c4205bc3";
    pub const TEXTS: [&str; 5] = [APPLY, UPDATE_MODE, CULLING_MODE, INITIALIZED, HAS];
    /// How far before `Animator::CheckConsistency` they are in 6000.0 and in 6000.3.
    pub const PLACES: [[u64; 5]; 2] = [
        [0x9f42d0, 0x9f4150, 0x9f1b40, 0x9f4470, 0x9f4570],
        [0xa30920, 0xa30770, 0xa2e060, 0xa30ad0, 0xa30bd0],
    ];
    /// More than all of these.
    pub const ROOM: usize = 0xa31000;
}

/// The code that leads to the playback state of an Animator, in hexadecimal with a `|` for each distance.
pub mod layer_code {
    pub const CACHE: &str = "48895c24104889742418574883ec20488bd94881c188040000e8|488bb358010000488b8368010000488\
        d1480488d14d6483bf2745c48896c24306690488bcee8|488bf84885c07421488b4820e8|84c075144c8\
        b07488d9388040000488bcf41ff90a0000000488b83680100004883c628488d0c80488b8358010000488\
        d0cc8483bf175b0488b6c2430488bbb88040000488b839804000048c1e0044803c7483bf8746d9048833\
        f007414488b078b4f0883e1fe3948207506488b7028eb0233f6488b8600010000488d8e00010000ff108\
        4c0750433c0eb09488b86180100008b003b83a80400007f068b83a80400008983a80400004883c710488\
        b839804000048c1e00448038388040000483bf87594488b5c2438488b7424404883c4205fc3";
    pub const INITIALIZED: &str = "48837928000f95c0c3";
    pub const VALIDATE: &str = "48895c2418574881ecd0000000488b8100010000488bd94881c1000100008bfaff1084c00f844b010000\
        85ff7832488b8300010000488d8b00010000ff1084c0741e488b83180100003b387d13b001488b9c24f0\
        0000004881c4d00000005fc3";
    pub const WEIGHT: &str = "48895c2408574883ec204863da488bf985d27513f30f1005|488b5c24304883c4205fc38bd3e8|84c075\
        0e0f57c0488b5c24304883c4205fc3488b9728010000488b4218488d0c98488b5c2430f30f1044111848\
        83c4205fc3";
    pub const TRANSITION: &str = "48895c240848896c24104889742418574883ec204863ea498bd88bd5488bf1e8|84c00f84ed0000004c8\
        b8e180100004533d24d85c97505418bfaeb32498b4108498d51084c8d04e84c03c2498b00428b1400488\
        3c203498d14d1490351184c39127505498bfaeb06488b3a4803fa4c8b86180100004c8b8e28010000498\
        3c0084983c108498b00488d14e84903d0488b028b0c10498b01488d14c84903d148833a0075054d8bdae\
        b064c8b1a4c03da41807b7900745f498bd3488bcfe8|4885c074228b4814890b8b481c894b048b401889\
        430841837b2cff0f94c0884318458b5330eb0f48c7030000000044895308c64318014489531c410fb643\
        7c88430c418b4370894310418b436c894314b001eb0232c0488b5c2430488b6c2438488b7424404883c4\
        205fc3";
    pub const STATE: [&str; 2] = [
        "48895c240848896c2410488974241848897c242041564883ec204c63f2498bf9418bd6418bd8488be9e8\
        |84c00f84470200004c8b8d1801000033f64d85c97505448bdeeb32498b4108498d51084e8d04f04c03c\
        2498b00428b14004883c203498d14d14903511848393275054c8bdeeb064c8b1a4c03da4c8b851801000\
        04c8b8d280100004983c0084983c108498b004a8d14f04903d0488b028b0c10498b01488d14c84903d14\
        8833a0075054c8bceeb064c8b0a4c03ca8bcb85db743083e901741e83e901741383f901740841bafffff\
        fffeb1d458b5124eb17458b5120eb11418079790074e5458b511ceb04458b5118453b130f837e0100004\
        98b4308498d5308418bca0f57c9488d0cc84803ca498d5308488b018b4c0830890f488b02418bca488d0\
        cc84803ca498d5308488b018b4c0134894f04488b02418bca488d0cc84803ca488b018b4c0838894f088\
        bcb85db746783e901744f83e901743783f901741ff30f114f0c8bcb85db745883e901744083e90174288\
        3f90174100f57c0eb4af3410f10413cf30f11470cf3410f104154eb37f3410f104140f30f11470cf3410\
        f104150eb24f3410f104138f30f11470cf3410f104148eb11f3410f104134f30f11470cf3410f104144f\
        30f114710498d5308488b02418bca488d0cc84803ca498d5308488b018b4c083c894f1c488b02418bca4\
        c8d04c8418bca4c03c2498d5308498b0041807c005a00400f95c6897720488b02488d0cc84803ca488b0\
        18b4c0850894f1485db743d83eb01742983eb01741583fb017534f3410f1049640fb6c3f30f114f18eb2\
        ff3410f104960b001f30f114f18eb20f3410f10495cb001f30f114f18eb11f3410f104958f30f114f18b\
        001eb0232c0488b5c2430488b6c2438488b742440488b7c24484883c420415ec3",
        "48895c240848896c24104889742418574883ec204863ea498bf98bd5418bd8488bf1e8|84c00f8425020\
        0004c8b8e180100004533db4d85c97505458bd3eb32498b4108498d51084c8d04e84c03c2498b00428b1\
        4004883c203498d14d1490351184c391a75054d8bd3eb064c8b124c03d24c8b86180100004c8b8e28010\
        0004983c0084983c108498b00488d14e84903d0488b028b0c10498b01488d14c84903d148833a0075054\
        98bd3eb034803128bcb85db742f83e901741e83e901741383f901740841b8ffffffffeb1c448b4224eb1\
        6448b4220eb10807a790074e6448b421ceb04448b4218453b020f835f010000418bc00f57c948ffc0498\
        d0cc249034a08488b018b4c0130890f418bc048ffc0498d0cc249034a08488b018b4c0834894f04418bc\
        048ffc0498d0cc249034a08488b018b4c0138894f088bcb85db746183e901744b83e901743583f901741\
        ff30f114f0c8bcb85db745183e901743b83e901742583f901740f0f57c0eb42f30f10423cf30f11470cf\
        30f104254eb31f30f104240f30f11470cf30f104250eb20f30f104238f30f11470cf30f104248eb0ff30\
        f104234f30f11470cf30f104244f30f114710418bc048ffc0498d0cc249034a08488b018b4c083c894f1\
        c418bc048ffc0498d0cc249034a08488b01807c085a00418bc0410f95c348ffc044895f20498d0cc2490\
        34a08488b018b4c0850894f1485db743a83eb01742783eb01741483fb017530f30f104a640fb6c3f30f1\
        14f18eb2cf30f104a60b001f30f114f18eb1ef30f104a5cb001f30f114f18eb10f30f104a58f30f114f1\
        8b001eb0232c0488b5c2430488b6c2438488b7424404883c4205fc3",
    ];
    /// Where these are from `Animator::CheckConsistency` on in 6000.0 and 6000.3: `CACHE`,
    /// `INITIALIZED`, `VALIDATE`, `WEIGHT`, `STATE` and `TRANSITION`.
    pub const PLACES: [[u64; 6]; 2] = [
        [0xbf80, 0x417d0, 0x417e0, 0x42020, 0x43120, 0x433c0],
        [0xbf70, 0x43e90, 0x43ea0, 0x446d0, 0x45840, 0x45ab0],
    ];
}

/// The code that uses the parameters of an Animator, like [`layer_code`].
pub mod parameter_code {
    /// `GetParameters` around its call, `GetFloat`, `GetInteger` and `GetBool` in 6000.0 and 6000.3.
    pub const TEXTS: [[&str; 4]; 2] = [
        [
            "48894c2408555641554156488d6c24c14881ece80000004533f6488bf14c89324c8bea66c742084d004c8972\
             1048c7421801000000488b81000100004881c100010000ff1084c00f849b08000048899c24e00000004c89bc\
             24c80000004c8bbe180100004889bc24d80000004c897d87498b5f20498d4f284803cb4c39317505418bfeeb\
             06488b394803f9498b4518418b541f2048d1e848897d9f483bd07608498bcde8|4963441f204889450f4885c\
             00f8e05080000",
            "48895c24084889742410574883ec20488b8100010000488bf94881c100010000498bf08bdaff1084c07507b8\
             08000000eb43488b8f180100004883c12048833900742d4c8b014c03c17425418b104533d285d2741b498b48\
             084883c1084903c83919742841ffc24883c10c443bd272f0b8040000000f57c0f30f1106488b5c2430488b74\
             24384883c4205fc34183faff74de488b8f180100004883c1204963c2488b114803d1488d0c40488b4208488d\
             0c88837c110c017407b802000000ebb5488b9728010000b801000000488b8f180100004883c1204c8b4a2048\
             83c2584c8b014c03c14963ca4c03ca488d1449498b4808488d1491428b4c0210498d1489498b09f30f10040a\
             e96bffffff",
            "48895c24084889742410574883ec20488b8100010000488bf94881c100010000498bf08bdaff104533c984c0\
             7517418d410844890e488b5c2430488b7424384883c4205fc3488b8f180100004883c1204c3909742d488b11\
             4803d17425448b02418bc14585c0741a488b4a084883c2084803d1391a7423ffc04883c20c413bc072f1b804\
             00000044890e488b5c2430488b7424384883c4205fc383f8ff74e3488b97180100004883c2204863c84c8b02\
             4c03c2488d1449498b4808488d149142837c020c037418b80200000044890e488b5c2430488b7424384883c4\
             205fc34c8b8f28010000488b9718010000488b5c24304883c220498b49204983c1684c8b024c03c24c03c948\
             63c8498b4008488d1449488d0c90428b440110498d0c81498b018b1401b8010000008916488b7424384883c4\
             205fc3",
            "48895c24084889742410574883ec20488b8100010000488bf94881c100010000498bf08bdaff1084c07518b8\
             08000000c60600488b5c2430488b7424384883c4205fc3488b8f180100004883c12048833900742c488b1148\
             03d17424448b0233c04585c0741a488b4a084883c2084803d1391a7423ffc04883c20c413bc072f1b8040000\
             00c60600488b5c2430488b7424384883c4205fc383f8ff74e3488b97180100004883c2204863c84c8b024c03\
             c2488d1449498b48084c8d0c9143837c010c04742043837c010c097418b802000000c60600488b5c2430488b\
             7424384883c4205fc34c8b8f28010000488b97180100004883c220498b49204983c1784c03c94863c84c8b02\
             b8010000004c03c2488d1449498b4808488d1491498b09428b5402104903d10fb6140a8816488b5c2430488b\
             7424384883c4205fc3",
        ],
        [
            "48894c2408555741554156488d6c24c14881ecf80000004533f6488bf94c89324c8bea66c742084d004c8972\
             1048c7421801000000488b81000100004881c100010000ff1084c00f840c09000048899c24f00000004889b4\
             24e8000000488bb7180100004c89bc24d80000004889742430488b5e20488d4e284803cb4c39317505458bfe\
             eb064c8b394c03f9498b45188b541e2048d1e84c897d87483bd07608498bcde8|4863441e20488945074885c\
             00f8e76080000",
            "48895c24084889742410574883ec20488b8100010000488bf94881c100010000498bf08bdaff1084c07507b8\
             08000000eb43488b8f180100004883c12048833900742d4c8b014c03c17425418b104533d285d2741b498b48\
             084883c1084903c83919742841ffc24883c10c443bd272f0b8040000000f57c0f30f1106488b5c2430488b74\
             24384883c4205fc34183faff74de488b8f180100004883c1204963c2488b114803d1488d0c40488b4208488d\
             0c88837c110c017407b802000000ebb5488b8f18010000b801000000488b97280100004883c1204883c2204c\
             8b014c8b0a4c03c14c03ca4963ca488d1449498b4808488d1491498b4938468b4402104a8d1481f3420f1044\
             0a38e969ffffff",
            "48895c24084889742410574883ec20488b8100010000488bf94881c100010000498bf08bdaff104533c984c0\
             7518b80800000044890e488b5c2430488b7424384883c4205fc3488b8f180100004883c1204c3909742d488b\
             114803d17425448b02418bc14585c0741a488b4a084883c2084803d1391a7423ffc04883c20c413bc072f1b8\
             0400000044890e488b5c2430488b7424384883c4205fc383f8ff74e3488b97180100004883c2204863c84c8b\
             024c03c2488d1449498b4808488d149142837c020c037418b80200000044890e488b5c2430488b7424384883\
             c4205fc3488b97180100004c8b8f280100004883c220488b5c24304983c1204863c84c8b024c03c24d030948\
             8d1449498b4008488d0c90498b4148428b540110488d0c90b801000000428b5409488916488b7424384883c4\
             205fc3",
            "48895c24084889742410574883ec20488b8100010000488bf94881c100010000498bf08bdaff1084c07518b8\
             08000000c60600488b5c2430488b7424384883c4205fc3488b8f180100004883c12048833900742d4c8b014c\
             03c17425418b104533d285d2741b498b48084883c1084903c83919742441ffc24883c10c443bd272f0b80400\
             0000c60600488b5c2430488b7424384883c4205fc34183faff74e2488b8f180100004883c1204963c2488b11\
             4803d1488d0c40488b42084c8d048841837c100c04742041837c100c097418b802000000c60600488b5c2430\
             488b7424384883c4205fc3488b8f18010000b801000000488b97280100004883c1204883c2204c8b014c8b0a\
             4c03c14c03ca4963ca488d1449498b4808488d1491428b4c021049034958420fb64c0958880e488b5c243048\
             8b7424384883c4205fc3",
        ],
    ];
    /// Where these are from `Animator::CheckConsistency` on.
    pub const PLACES: [[u64; 4]; 2] = [
        [0x42080, 0x41400, 0x41650, 0x41510],
        [0x44730, 0x43ac0, 0x43d10, 0x43bd0],
    ];
}

/// The code that uses the clips of an Animator, like [`layer_code`].
pub mod playable_code {
    /// `SetInputConnection` of `AnimationMixerPlayable` and of `AnimationLayerMixerPlayable`, which are
    /// the same in 6000.0 and 6000.3.
    pub const TEXTS: [&str; 2] = [
        "40574883ec20488bf9e8|84c075064883c4205fc3488b4730488d8f1801000048895c2430488b5830488b411848d1e8\
         483bd87608488bd3e8|488d8f38010000488b411848d1e8483bd87608488bd3e8|488b5c2430b0014883c4205fc3",
        "40534883ec20488bd9e8|84c075064883c4205bc3488bcbe8|b0014883c4205bc3",
    ];
    /// Where they are from `Animator::CheckConsistency` on.
    pub const PLACES: [[u64; 2]; 2] = [[0x38da0, 0x47930], [0x3b760, 0x4a1f0]];
    /// What `AnimatorControllerPlayable` has where the playable of a clip has `GET_CLIP`.
    pub const GET_CONTROLLER: &[u8] = b"\x48\x8b\x81\x08\x01\x00\x00\xc3";
    /// What neither of the two has there: xor eax, eax; ret
    pub const GET_NOTHING: &[u8] = b"\x33\xc0\xc3";
}

pub mod clip_code {
    /// `GetAnimatorClipInfo` and `GetAnimatorClipInfoCount` in 6000.0 and 6000.3.
    pub const TEXTS: [[&str; 2]; 2] = [
        [
            "48895c241048896c2418488974242057415641574883ec604863f2498bf90f297c24408bd6440f2944243045\
             0fb6f0488bd9e8|84c00f846f0200004c8b931801000033ed4983c208498b02488d14f04903d2488b02448b0\
             c02488b93280100004883c208488b024e8d04c84c03c249392875048bc5eb06498b004903c04584f6740a403\
             868780f851e020000488b8330010000488b9318010000f3440f1005|4883c208488b40084a8b0cc8488b0244\
             0fb6511b4c8d04f04c03c2488b93180100004883c208488b024c8d0cf0498b004c03ca488b93b0010000458b\
             0400498b014d03c0428b4c08044a8b04c2488b14c8488b4230483968307706410f28c8eb09488b4820f30f10\
             4908488b9318010000488b8b180100004883c208f30f103d|4883c1080f28c7f30f5cc1488b024c8d0cf14c0\
             3094c8d04f04c03c2488b93b0010000498b00458b0400498b014d03c0428b4c08044a8b04c2488b04c84584f\
             6740e4584d27509f30f5cf84c8bfdeb090f28f841bf10000000488b4030488b48204d8b3c0f4d85ff0f84150\
             100004584f675094584d20f85070100004d8b7730488b471848d1e8498b5630483bd07608488bcfe8|49837e\
             30010f84dc000000440f294c2420488bdd4c89a42480000000488bf50f29742450450f57c90f1f440000498b\
             4620488b0c06488b01ff50284885c0747b8b480cc1e9152b0d|3b0d|7367448b60080f28f7498b4730483b58\
             307207f3410f59f0eb18488b4820f30f10443108410f2ec1f30f597431087a027437488b5f10488b471848ff\
             c348d1e8483bd87608488bcfe8|488b0f4883c1f848895f10488d0cd94885c97408f30f117104448921498b4\
             630ffc54863dd48ffc84883c610483bd80f8259ffffff440f284c24200f287424504c8ba42480000000b001e\
             b0232c00f287c24404c8d5c2460498b5b28498b6b30498b7338450f2843d0498be3415f415e5fc3",
            "48895c24084889742410574883ec204863fa410fb6f08bd7488bd9e8|84c00f84e10100004c8b93180100004\
             88b93180100004983c2084883c208498b024c8d1cf8488b024d03da4c8d04f84c03c2488b93180100004883c\
             208488b024c8d0cf8498b004c03ca488b93b0010000468b0400498b014d03c0428b4c08044a8b04c24c8b0cc\
             84183b958010000000f84730100004533c04084f6741f498b03428b1418488b8330010000488b4808488b04d\
             1418bd04438401b7405ba10000000498b4130488b4820488b140a4885d20f8432010000488b4230418bf00f5\
             7c98b5830ffcb83fb040f8cc60000004c8b5030488d50208d43fc4d8bc8c1e802b902000000ffc08bf88d348\
             5000000004c8d1c85000000000f1f840000000000488d41fe493bc27311488b02f3410f104401080f2ec17a0\
             2740341ffc0488d41ff493bc27311488b02f3410f104401180f2ec17a02740341ffc0493bca7311488b02f34\
             10f104401280f2ec17a02740341ffc0488d4101493bc27311488b02f3410f104401380f2ec17a02740341ffc\
             04983c1404883c1044883ef0175823bf37c22418bc0488b5c2430488b7424384883c4205fc385db7e3d4c8b5\
             030488d50204d8bd849c1e3042bde4863ce448bcb493bca7311488b02f3410f104403080f2ec17a02740341f\
             fc04983c31048ffc14983e90175da418bc0488b5c2430488b7424384883c4205fc3488b5c243033c0488b742\
             4384883c4205fc3",
        ],
        [
            "48895c241048896c2418488974242057415641574883ec604863f2498bf90f297c24408bd6440f2944243045\
             0fb6f0488bd9e8|84c00f846f0200004c8b931801000033ed4983c208498b02488d14f04903d2488b02448b0\
             c02488b93280100004883c208488b024e8d04c84c03c249392875048bc5eb06498b004903c04584f6740a403\
             868780f851e020000488b8330010000488b9318010000f3440f1005|4883c208488b40084a8b0cc8488b0244\
             0fb6511b488b8b180100004c8d0cf04c03ca4883c108488b93b00100004c8d04f14c0301498b00458b040049\
             8b014d03c0428b4c08044a8b04c2488b14c8488b4230483968307706410f28c8eb09488b4820f30f10490848\
             8b8b18010000488b93180100004883c108f30f103d|4883c2080f28c7f30f5cc14c8d04f14c0301488b024c8\
             d0cf0498b004c03ca488b93b0010000468b0400498b014d03c0428b4c08044a8b04c2488b04c84584f6740e4\
             584d27509f30f5cf84c8bfdeb090f28f841bf10000000488b4030488b48204d8b3c0f4d85ff0f84180100004\
             584f675094584d20f850a0100004d8b7730488b471848d1e8498b5630483bd07608488bcfe8|49837e30010f\
             84df000000440f294c2420488bdd4c89a42480000000488bf50f29742450450f57c90f1f840000000000498b\
             4620488b0c06488b01ff50284885c0747b8b480cc1e9152b0d|3b0d|7367448b60080f28f7498b4730483b58\
             307207f3410f59f0eb18488b4820f30f10443108410f2ec1f30f597431087a027437488b5f10488b471848ff\
             c348d1e8483bd87608488bcfe8|488b0f4883c1f848895f10488d0cd94885c97408448921f30f117104498b4\
             630ffc54863dd48ffc84883c610483bd80f8259ffffff440f284c24200f287424504c8ba42480000000b001e\
             b0232c00f287c24404c8d5c2460498b5b28498b6b30498b7338450f2843d0498be3415f415e5fc3",
            "48895c24084889742410574883ec204863fa410fb6f08bd7488bd9e8|84c00f84e10100004c8b93180100004\
             88b93180100004983c2084883c208498b024c8d1cf8488b024d03da4c8d04f84c03c2488b93180100004883c\
             208488b024c8d0cf8498b004c03ca488b93b0010000468b0400498b014d03c0428b4c08044a8b04c24c8b0cc\
             84183b958010000000f84730100004533c04084f6741f498b03428b1418488b8330010000488b4808488b04d\
             1418bd04438401b7405ba10000000498b4130488b4820488b140a4885d20f8432010000488b4230418bf00f5\
             7c98b5830ffcb83fb040f8cc60000004c8b5030488d50208d43fc4d8bc8c1e802b902000000ffc08bf88d348\
             5000000004c8d1c85000000000f1f840000000000488d41fe493bc27311488b02f3420f104408080f2ec17a0\
             2740341ffc0488d41ff493bc27311488b02f3420f104408180f2ec17a02740341ffc0493bca7311488b02f34\
             20f104408280f2ec17a02740341ffc0488d4101493bc27311488b02f3420f104408380f2ec17a02740341ffc\
             04983c1404883c1044883ef0175823bf37c22418bc0488b5c2430488b7424384883c4205fc385db7e3d4c8b5\
             030488d50204d8bd849c1e3042bde4863ce448bcb493bca7311488b02f3420f104418080f2ec17a02740341f\
             fc04983c31048ffc14983e90175da418bc0488b5c2430488b7424384883c4205fc3488b5c243033c0488b742\
             4384883c4205fc3",
        ],
    ];
    /// Where these are from `Animator::CheckConsistency` on.
    pub const PLACES: [[u64; 2]; 2] = [[0x42e40, 0x42c20], [0x45560, 0x45340]];
    /// What the virtual table of the playable of a clip has.
    pub const GET_CLIP: &[u8] = b"\x48\x8b\x81\xc0\x01\x00\x00\xc3";
}

/// The instance IDs of the AnimationClips that there are.
pub const CLIPS: [i32; 4] = [7400, -7401, i32::MIN + 74, 7403];

/// A playable with inputs.
#[derive(Clone)]
pub struct Mixer {
    pub playable: u64,
    /// What has the pointer to the inputs at 0x20 and their count at 0x30.
    pub connections: u64,
    pub inputs: u64,
    /// The playable that each input had at first.
    pub playables: Vec<u64>,
}

/// The mixer of a layer, and those of the clips of its current and of its next state.
#[derive(Clone)]
pub struct LayerClips {
    pub mixer: Mixer,
    pub states: [Mixer; 2],
}

/// The clips of the current and of the next state of a layer with their weights, and the weight of the
/// first. `moves` is whether it is in a transition, and `set` its motion set. A clip that is left of the
/// last state has no weight.
fn layer_clips(moves: bool, set: usize) -> ([Vec<(i32, f32)>; 2], f32) {
    let [a, b, c, d] = CLIPS;
    match (moves, set) {
        (true, _) => ([vec![(a, 0.25), (b, 0.75)], vec![(c, 1.0)]], 0.625),
        (_, 0) => ([vec![(a, 1.0)], vec![(b, 0.0)]], 1.0),
        _ => ([vec![(d, 1.0)], vec![(b, 0.0)]], 1.0),
    }
}

/// A parameter of a controller and its value.
#[derive(Clone, Copy)]
pub enum Parameter {
    Float(f32),
    Int(i32),
    Bool(bool),
    Trigger(bool),
}

/// What [`UnityMemory::parameters`] has made.
pub struct Parameters {
    pub constant: u64,
    /// The entries of 0xc bytes: the hash of the name, the type and the index of the value.
    pub entries: u64,
    /// What leads to the values of each type.
    pub arrays: u64,
    /// Where the value of each parameter is.
    pub values: Vec<u64>,
}

/// The parameters that each of [`UnityMemory::animators`] has.
pub fn played_parameters() -> Vec<Parameter> {
    use Parameter::*;
    vec![
        Float(0.5),
        Int(-7),
        Trigger(false),
        Bool(true),
        Float(-1.25),
        Trigger(true),
        Int(i32::MAX),
        Bool(false),
    ]
}

/// The hash of the name of a parameter. Those with an odd index are negative.
pub fn parameter_hash(index: usize) -> i32 {
    let hash = 7000 + index as i32;
    if index % 2 == 1 { -hash } else { hash }
}

/// A state machine that an Animator plays, and where it is in it.
#[derive(Clone)]
pub struct Machine {
    pub states: u32,
    /// The index and the normalized time of the current and of the next state.
    pub current: (u32, f32),
    pub next: (u32, f32),
    /// The normalized time and the duration of the transition between them, and whether the duration
    /// is fixed.
    pub transition: Option<(f32, f32, bool)>,
}

/// What [`UnityMemory::play`] has made.
pub struct Playing {
    pub handles: u64,
    pub node: u64,
    pub playable: u64,
    /// The virtual table of `playable` that is used.
    pub table: u64,
    pub constant: u64,
    pub memory: u64,
    /// The constant of each layer.
    pub layers: Vec<u64>,
    pub weights: u64,
    /// The memory, the constant and the constants of the states of each state machine.
    pub machines: Vec<(u64, u64, Vec<u64>)>,
    pub parameters: Parameters,
    /// What has the flag of each state machine whether the inputs for its states are swapped, at 0x1b.
    pub workspaces: Vec<u64>,
    /// The mixers of each layer.
    pub clips: Vec<LayerClips>,
    /// What is connected to `playable`, as in [`CONNECTED`].
    pub connected: Mixer,
    pub sources: Sources,
}

/// A playable of each kind without inputs of its own.
#[derive(Clone, Copy)]
pub struct Sources {
    pub clip: u64,
    pub controller: u64,
    pub mixer: u64,
    pub layer_mixer: u64,
    /// One of no known kind, like those of a Timeline.
    pub custom: u64,
}

/// The kind and the weight of each input of a controller that plays, if something is connected.
pub const CONNECTED: [Option<(&str, f32)>; 6] = [
    Some(("mixer", 1.0)),
    None,
    Some(("custom", 0.5)),
    Some(("animation_clip", 0.25)),
    Some(("animator_controller", 0.0)),
    Some(("mixer", -2.0)),
];

/// The layers that each of [`UnityMemory::animators`] plays, which are the index of a state machine
/// and a weight, and the state machines. The first and the last layer share one, and only the other is
/// in a transition.
pub fn played() -> (Vec<(u32, f32)>, Vec<Machine>) {
    let still = Machine {
        states: 2,
        current: (1, 12.75),
        // What is left there does not count.
        next: (u32::MAX, f32::NAN),
        transition: None,
    };
    let moving = Machine {
        states: 3,
        current: (2, 0.5),
        next: (0, 0.125),
        transition: Some((0.375, 0.25, true)),
    };
    (vec![(0, 0.0), (1, 0.5), (0, 0.25)], vec![still, moving])
}

/// The hashes of the name and of the full path of a state. Those with an odd index loop.
pub fn state_hashes(machine: u32, state: u32) -> [i32; 2] {
    let hash = (machine as i32 + 1) * 1000 + state as i32;
    [hash, i32::MIN + hash]
}

/// How many nodes the skeleton of each Avatar has, and how many bones its human skeleton.
pub const SKELETON_NODES: usize = 64;
pub const HUMAN_BONES: usize = 55;
/// The internal slots of UpperChest and Jaw, for which no Avatar has a bone.
pub const UNMAPPED_SLOTS: [usize; 2] = [9, 24];

/// The human bone and the node of the skeleton that an Avatar has for an internal slot. No two of the
/// three have the same order.
pub fn human_bone(slot: usize) -> Option<(usize, usize)> {
    let bone = HUMAN_BONES - 1 - slot;
    (!UNMAPPED_SLOTS.contains(&slot)).then_some((bone, (bone * 3 + 5) % SKELETON_NODES))
}

/// What [`UnityMemory::bind`] has made.
pub struct Bindings {
    pub address: u64,
    /// The Transform of each node, or the entries that are searched.
    pub items: u64,
    /// Where each part of [`bone_code`] is, in the order there.
    pub code: [u64; 8],
}

/// Where the classes around a dictionary have their `instance_size` and `element_size`.
const DICTIONARY_SIZES: (u64, u64) = (0xf8, 0x100);

/// The class of a dictionary, its generic instance, and the class of its entries.
pub struct DictionaryClass {
    pub class: u64,
    pub generic: u64,
    pub entry: u64,
    /// The size of an entry.
    pub stride: u32,
}

/// What a Camera of each version has in its virtual methods, as parts at their distances.
pub mod camera_code {
    pub type Parts = &'static [(u64, &'static str)];
    /// `CheckConsistency`
    #[rustfmt::skip]
    pub const CHECK: [Parts; 2] = [
        // 6000.0.85f2
        &[
            (0x0, "48895c2410574883ec7083b95c040000ff488bd90f29742460bf030000000f297c2450440f294424407d0cc7815c040000ffffffffeb2b39b95c0400007e0889b95c040000eb1b8b815c04000089815c04000083f802750ac7815c0400000100000080b91305000000f30f100d"),
            (0x71, "75130f2f8954040000760ac781540400000ad7233cf30f108154040000f30f58c10f2f81580400007614f30f108154040000f30f58c1f30f11815804000080b91305000000740ac7810405000001000000f3440f10"),
            (0x119, "83bb04050000028b0189435c756680bb1205000000745541b101488d542430488bcbe8"),
            (0x15c, "f30f1183e004000083bb040500000266c783000500000101c68312050000017508488bcbe8"),
            (0x18d, "83bb04050000007407c6830805000001f30f100d"),
            (0x24d, "0f2f83700100007710f30f1005"),
            (0x25e, "f30f5d8370010000f30f118370010000"),
        ],
        // 6000.3.31f1
        &[
            (0x0, "48895c24084889742410574883ec7083b95c040000ff488bd90f29742460bf030000000f297c2450be01000000440f294424407d0cc7815c040000ffffffffeb2739b95c0400007e0889b95c040000eb178b815c04000089815c04000083f802750689b15c04000080b91305000000f30f100d"),
            (0x77, "75130f2f8954040000760ac781540400000ad7233cf30f108154040000f30f58c10f2f81580400007614f30f108154040000f30f58c1f30f11815804000080b91305000000740689b10405000083b904050000020f57f6"),
            (0xfd, "80b912050000007453440fb6ce488d542430e8"),
            (0x130, "f30f1183e004000083bb040500000266c7830005000001014088b3120500007508488bcbe8"),
            (0x161, "83bb040500000074074088b308050000f30f100d"),
            (0x1db, "0f2f83700100007710f30f1005"),
            (0x1ec, "f30f5d8370010000f30f118370010000"),
        ],
    ];
    /// `Reset`, which `SmartReset` leads to.
    pub const RESET: Parts = &[
        (0x75, "0f1182ec030000"),
        (0x8f, "c782d404000001000000"),
        (0x150, "c782fc030000ffffffff"),
        (0x168, "c782200400000000a04048c7824001000000007042"),
    ];
    /// The end of `AddToManager`, which leads to the next.
    #[rustfmt::skip]
    pub const ADD_TO_MANAGER: Parts = &[
        (0x9c, "4883c4305be9"),
    ];
    /// `InitializePreviousViewProjectionMatrix`, which calls the next two.
    #[rustfmt::skip]
    pub const INITIALIZE: Parts = &[
        (0x34, "e8"),
        (0x7c, "80bb0205000000740c488d5370488bcbe8"),
        (0x9a, "0f105370"),
    ];
    /// `GetProjectionMatrix`
    #[rustfmt::skip]
    pub const GET_PROJECTION: Parts = &[
        (0x0, "488bc4534883ec7080b90005000000488bd90f845f01000083b90405000001488978100f2970e80f2978d8440f2940c80f85a200000080b91305000000f30f10b958040000f3440f108154040000f30f10b1e00400007526e8"),
        (0x5d, "410f28d8f30f117c24200f28d6488d8bb00000000f28c8e8"),
        (0x79, "e9cd000000f30f108950040000f30f59b150040000f30f109950040000f30f1081500400000f570d"),
        (0xa5, "0f28d6f30f5989e00400004881c1b00000000f571d"),
        (0xbe, "f30f117c2430f3440f11442428f30f11442420e8"),
        (0xd6, "eb7383b90405000002756af30f1041604c8d4158f30f1049644c8d8c24800000008b43684881c1b000000089442438f30f11842480000000f30f1083e0040000f30f11442430f30f108354040000f30f118c2484000000f30f108b58040000f30f114c2428f30f104b40f30f11442420e8"),
        (0x14b, "440f28442440488d83b00000000f287c24500f28742460488bbc2488000000c68300050000004883c4705bc3488d81b00000004883c4705bc3"),
    ];
    /// `GetImplicitWorldToCameraMatrix`
    #[rustfmt::skip]
    pub const IMPLICIT_VIEW: Parts = &[
        (0x72, "488b4120488b5030488b482048c1e20448035020483bca742c448b05"),
        (0xa0, "8b01412bc1413bc00f82"),
        (0xae, "4883c110483bca75e9488bf5488b7e2848392f7429"),
        (0xe6, "48892f896f080f104628488d542420488d4c24700f29442420e8"),
    ];
    /// `GetCameraRect`, what it calls for the size of the target, and the lookup that this calls
    pub const CAMERA_RECT: [Parts; 2] = [
        &[
            (0x17, "488bf9"),
            (0x64, "4088742420488bd7488d4c2430e8"),
            (0x76, "0f108f1c040000"),
        ],
        &[
            (0xf, "488bf9"),
            (0x4a, "4088742420488bd7488d4c2430e8"),
            (0x5c, "0f108f1c040000"),
        ],
    ];
    #[rustfmt::skip]
    pub const TARGET_RECT: Parts = &[
        (0x0, "48895c2410565741564883ec50488bf90f29742440488d8a3c030000410fb6f14c8bf2e8"),
        (0x28, "488bd84885c0746780bc2490000000007432488bc8e8"),
        (0x42, "488bcb660f6ef00f5bf6e8"),
    ];
    pub const DISPLAY_RECT: [Parts; 2] = [
        &[(0x1f8, "4d6386d003000033c9443b05")],
        &[(0x262, "4d6386d003000033c9443b05")],
    ];
    #[rustfmt::skip]
    pub const LOOKUP: Parts = &[
        (0x0, "40564883ec20833900488bf1750833c04883c4205ec38b0148897c2440488b3d"),
        (0x24, "894424304885ff74548b4708488d5424304883c00848895c2438488bcf488d1c4048031fe8"),
        (0x4d, "483bc3730e8338fe72094883c018483bc372f28b4f08488b5c24384883c108488d1449480317483bd07409488b40104885c075078b0ee8"),
    ];
    /// Where each version calls the first two of these.
    pub const TARGET_CALLS: [[u64; 2]; 2] = [[0x13b, 0x71], [0x10f, 0x57]];
    /// What else `Reset` has, which only the matrices need.
    pub const RESET_LENS: Parts = &[
        (0x25, "c7411000004842"),
        (0x6e, "894a38"),
        (0x7c, "c742280000104248c7422c0000c04144894234"),
    ];

    /// `AwakeFromLoad` of a GameObject, and `UpdateActiveGONode`, which this calls.
    pub const AWAKE: Parts = &[
        (0x0, "40534883ec20488bd983fa037516c64147ffe8"),
        (0x17, "488bcb4883c4205be9"),
        (0x24, "e8"),
        (0x29, "488bcbe8"),
    ];
    #[rustfmt::skip]
    pub const UPDATE_NODE: Parts = &[
        (0x0, "40564883ec6033f64c8bd948397158741f488b5158488b416048894208488b5160488b41584889024889715848897160e8"),
        (0x35, "84c00f84"),
        (0x3d, "48899c2480000000498d5b5866413973440f84"),
        (0x54, "410fb743444c8d4c2478488b0d"),
        (0x65, "4c8d442470488d542440894424704889bc24880000004889742478e8"),
    ];
    /// `VirtualRedirectTransfer` of a GameObject, `TransferComponents`, which this calls, and how that
    /// reads the pointer to a component.
    pub const TRANSFER: Parts = &[(0x0, "48895c2408574883ec20488bda488bf9e8")];
    #[rustfmt::skip]
    pub const TRANSFER_COMPONENTS: [Parts; 2] = [
        &[
            (0x0, "4c8bdc55564156498d6ba14881ece00000008b02488bf248c1e80e4c8bf1f6d0a8010f84"),
            (0xa0, "488d4b08488bd6e8"),
            (0xac, "4c3963087414488b43088b400c48c1e815"),
        ],
        &[
            (0x0, "4c8bdc55564881ece80000008b02488bf248c1e80e488be9f6d0a8010f84"),
            (0xa0, "488d4b08488bd6e8"),
            (0xac, "4c3963087414488b43088b400c48c1e815"),
        ],
    ];
    #[rustfmt::skip]
    pub const TRANSFER_POINTER: [Parts; 2] = [
        &[
            (0x0, "48894c240855535657488d6c24c14881eca800000033ff488bdaf60201488bf1"),
            (0x370, "8b45b7488d4d6f89456fe8"),
            (0x37f, "4885c074148b480cc1e9152b0d"),
        ],
        &[
            (0x0, "40535741544883ec40488b423833ff4883c00448897c2428f60201488bda4c8be1"),
            (0x2f1, "8b442420488d4c246889442468e8"),
            (0x303, "4885c074148b480cc1e9152b0d"),
        ],
    ];
    /// Where each version looks up the instance ID of a component.
    pub const LOOKUP_CALLS: [u64; 2] = [0x37a, 0x2fe];
}

/// The instance IDs of the Cameras of [`UnityMemory::cameras`].
pub const CAMERA_IDS: [i32; 4] = [-9000, 8002, 8004, -8006];
/// The index of the type Camera, that is only known while a game runs.
pub const CAMERA_INDEX: u32 = 0x150;
/// The hash that Unity has for the tag ID 5.
pub const MAIN_TAG_HASH: u32 = 0x01f2_66ee;

/// The code of a Collider in one version.
pub struct ColliderCode {
    /// `SupportedMessagesDidChange`
    pub messages: &'static str,
    /// How far `CreateShape` is before that, and what it has at [`CONTACT_OFFSET_CODE`].
    pub create_shape: u64,
    pub contact_offset: &'static str,
    /// How far `SetIsTrigger` is after it, and how that starts.
    pub set_trigger: u64,
    pub trigger: &'static str,
    pub get_bounds: &'static str,
}

pub const CONTACT_OFFSET_CODE: u64 = 0x2c9;

/// Those of 6000.0 and 6000.3, with the distances that they have.
#[rustfmt::skip]
pub const COLLIDER_CODE: [ColliderCode; 2] = [
    // 6000.0.85f2
    ColliderCode {
        messages: "48895c2408574883ec5048837930008bfa488bd974514883793800744a33c04c8d4c24304889442438488d542420668944244041b803000010488b41384889442420488b4140488b49304889442428ff15338d940148837c243800750a8bd7488bcbe819000000488b5c24604883c4505fc3",
        create_shape: 0x540,
        contact_offset: "488b46384c8d4d60f30f104648488d542430488b4e3041b8100000104889442430488b46404889442438f30f114560ff15",
        set_trigger: 0x3e0,
        trigger: "48897c241855488bec4883ec60488bf93a514c0f848c010000803df11a97010088514c",
        get_bounds: "48895c2408574883ec304883793000488bfa488bd974364883793800742f488b057328950180b8da000000007405e8cdc30100488d4b30488bd7e891b8ffff488bc7488b5c24404883c4305fc3488b4120488b503048c1e20448035020488b4020483bc27421448b05f7828a01448b0dec828a018b08412bc9413bc872474883c010483bc275ed33c9488d542420e85daffbff488b5c2440f20f1000f20f11078b4008894708f20f100542be9d01f20f11470c8b053fbe9d01894714488bc74883c4305fc3488b4808ebbe",
    },
    // 6000.3.31f1
    ColliderCode {
        messages: "48895c2408574883ec5048837930008bfa488bd974514883793800744a33c04c8d4c24304889442438488d542420668944244041b803000010488b41384889442420488b4140488b49304889442428ff157b84b70148837c243800750a8bd7488bcbe819000000488b5c24604883c4505fc3",
        create_shape: 0x4f0,
        contact_offset: "488b46384c8d4d60f30f104648488d542430488b4e3041b80f0000104889442430488b46404889442438f30f114560ff15",
        set_trigger: 0x3c0,
        trigger: "48897c241855488bec4883ec60488bf93a514c0f848b010000803d01acc0010088514c",
        get_bounds: "48895c2408574883ec304883793000488bfa488bd974364883793800742f488b05b3b3b90180b8d6000000007405e8adce0100488d4b30488bd7e881c1ffff488bc7488b5c24404883c4305fc3488b4120488b503048c1e20448035020488b4020483bc27421448b05a7cdae01448b0d9ccdae018b08412bc9413bc872474883c010483bc275ed33c9488d542420e88df2fbff488b5c2440f20f1000f20f11078b4008894708f20f100532f7c701f20f11470c8b052ff7c701894714488bc74883c4305fc3488b4808ebbe",
    },
];

/// Parts of the code of a primitive Collider in one version, each with where it is in its function.
pub struct ColliderShapeCode {
    /// `EvaluateBounds`
    pub evaluate: &'static [(u64, &'static str)],
    /// `SetScale`, but a CharacterController has none that matters.
    pub scale: &'static [(u64, &'static str)],
    /// `GetGlobalExtents`, which one of these calls at [`COLLIDER_EXTENTS_CALLS`].
    pub extents: &'static [(u64, &'static str)],
}

/// Those of a box, a sphere, a capsule and a CharacterController in 6000.0.85f2 and 6000.3.31f1.
#[rustfmt::skip]
pub const COLLIDER_SHAPE_CODE: [[ColliderShapeCode; 4]; 2] = [
    [
        ColliderShapeCode {
            evaluate: &[(0x1ec, "f30f594f68f30f58d80f28d60f28c5f30f5947680fc6d655f30f595764f30f58d80fc6f6aaf30f5977640f28c70fc6c755f30f5947600fc6ffaaf30f58dcf30f597f60f30f58d00fc6edaaf30f596f68")],
            scale: &[(0x81, "488bcbf30f11442428f30f114c24246689442458")],
            extents: &[(0xc, "4c8bd2f3410f1020488bd1f3410f5921f3410f106804f3410f596904f30f59616cf30f5969700f293424f3410f107008f3410f5971084533c9f30f59e0f30f5971740f28dcf30f59e8f30f59f00f28cd")],
        },
        ColliderShapeCode {
            evaluate: &[(0x1ec, "f30f594f6cf30f58d80f28d60f28c5f30f59476c0fc6d655f30f595768f30f58d80fc6f6aaf30f5977680f28c70fc6c755f30f5947640fc6ffaaf30f58dcf30f597f64f30f58d00fc6edaaf30f596f6c")],
            scale: &[(0xda, "488b4b30f30f1000f30f594360488b43380f54c1")],
            extents: &[],
        },
        ColliderShapeCode {
            evaluate: &[(0x1b4, "f30f594f74f30f58d80f28d60f28c5f30f5947740fc6d655f30f595770f30f58d80fc6f6aaf30f5977700f28c70fc6c755f30f59476c0fc6ffaaf30f58dcf30f597f6cf30f58d00fc6edaaf30f596f74")],
            scale: &[(0x3f, "486343684c8d4de0f30f1007"), (0xa6, "f30f595b6441f7e80f54daf30f115d38b8565555558bcac1e91f03d18d0c52442bc14963c841b81f000010f30f104c8dc08b4b680f54caffc1f30f114d20f7e98bc2c1e81f03d08d04522bc8488d55c04863c1488d4d28f30f104485c0488d45200f54c20f2fc8f30f114528480f46c1488d4d380f2fe3f30f10100f28dcf30f595360488d4530480f46c1488b4b300f28c2f30f5fe2f30f1008f30f58c2b803000000668945d8488b4338f30f5cc80f1045c0f30f10c40fc6c0e1f30f5fd9")],
            extents: &[],
        },
        ColliderShapeCode {
            evaluate: &[(0x1e, "488379380074764c8d8180000000488bc8488d542420"), (0x39, "488d542440488bcb")],
            scale: &[],
            extents: &[(0x65, "f30f1063780f28d3f30f106808f30f10000f54e9f30f5960040f54c1488bc7f30f5fe80f54e10f28cbf30f5fd4f30f596b7c488b5c24400f28c5f30f5fddf30f58c5f30f111ff30f5cd0f30f5fcaf30f114f044883c4305fc3")],
        },
    ],
    [
        ColliderShapeCode {
            evaluate: &[(0x207, "660f70c0000f54d80fc6cd55f30f594e680f56e30f28de0f28c7f30f594660f30f595e640fc6f6aaf30f597664f30f58d80f28c5f30f5946680fc6edaaf30f596e68f30f58d80f28c70fc6c755f30f5946600fc6ffaaf30f597e60")],
            scale: &[(0x81, "488bcbf30f11442428f30f114c24246689442458")],
            extents: &[(0xc, "4c8bd2f3410f1020488bd1f3410f5921f3410f106804f3410f596904f30f59616cf30f5969700f293424f3410f107008f3410f5971084533c9f30f59e0f30f5971740f28dcf30f59e8f30f59f00f28cd")],
        },
        ColliderShapeCode {
            evaluate: &[(0x207, "660f70c0000f54d80fc6cd55f30f594e6c0f56e30f28de0f28c7f30f594664f30f595e680fc6f6aaf30f597668f30f58d80f28c5f30f59466c0fc6edaaf30f596e6cf30f58d80f28c70fc6c755f30f5946640fc6ffaaf30f597e64")],
            scale: &[(0xcc, "480f46c1488b4b30f30f5f18488b4338f30f595b600f54d80f10442420f30f5fcbf30f10c1")],
            extents: &[],
        },
        ColliderShapeCode {
            evaluate: &[(0x1cd, "660f70c0000f54d80fc6cd55f30f594f740f56e30f28de0f28c7f30f59476cf30f595f700fc6f6aaf30f597770f30f58d80f28c5f30f5947740fc6edaaf30f596f74f30f58d80f28c70fc6c755f30f59476c0fc6ffaaf30f597f6c")],
            scale: &[(0x3e, "486343684c8d4c2440f30f1007"), (0xa0, "b856555555f30f596b6441f7e80f54e9b8565555558bcac1e91f03d18d0c52442bc14963c841b81e000010f30f10648c208b4b680f54e1ffc1f7e98bc2c1e81f03d08d04522bc8488d5424204863c1488b4b30f30f10448420b8030000000f54c16689442438488b4338f30f5fe00f28cbf30f5fcdf30f5963600f28c4f30f5fdcf30f58c4f30f5cc80f10442420f30f10c30fc6c0e1f30f5fd1")],
            extents: &[],
        },
        ColliderShapeCode {
            evaluate: &[(0x1b, "48837938000f84a40000004983783800751b418b400889442428498d402848894424200f10442420410f114038410f1040384c8d8180000000488d542420488d4c24300f11442430"), (0x68, "488d542450488bcb")],
            scale: &[],
            extents: &[(0x65, "0f28d3f30f106004f30f106808f30f10000f54e9f30f5963780f54c1488bc7f30f5fe80f54e10f28cbf30f5fd4f30f596b7c488b5c24400f28c5f30f5fddf30f58c5f30f111ff30f5cd0f30f5fcaf30f114f044883c4305fc3")],
        },
    ],
];
/// Where `SetScale` of a box calls its `GetGlobalExtents`, and where `EvaluateBounds` of a
/// CharacterController does in each version.
pub const COLLIDER_EXTENTS_CALLS: (u64, [u64; 2]) = (0x95, [0x41, 0x70]);
/// `GetBounds` of a CharacterController.
#[rustfmt::skip]
pub const CHARACTER_BOUNDS_CODE: &[(u64, &str)] = &[(0x0, "40534883ec20488b4120488bda4c8bd14c8b403049c1e0044c034020488b4020493bc0741f"), (0x44, "4533c0498b02488bd3498bcaff90f0000000488bc34883c4205bc3")];

/// The persistent type of every kind of Collider, its class, and how it is reported.
pub const COLLIDER_KINDS: [(u32, &str, &str); 7] = [
    (65, "BoxCollider", "box"),
    (135, "SphereCollider", "sphere"),
    (136, "CapsuleCollider", "capsule"),
    (64, "MeshCollider", "mesh"),
    (154, "TerrainCollider", "terrain"),
    (146, "WheelCollider", "wheel"),
    (143, "CharacterController", "character_controller"),
];

/// Where the GameObject of [`UnityMemory::colliders`] is in the world.
pub const COLLIDER_POSITION: [f32; 3] = [12.0, 24.0, -36.0];

/// Where the parts of a [`UnityMemory::texture`] are.
#[derive(Debug, Clone, Copy)]
pub struct Texture {
    pub native: u64,
    pub managed: u64,
    /// The `SharedTextureData`, and its bytes.
    pub shared: u64,
    pub data: u64,
    /// The player's table of formats.
    pub formats: u64,
}

/// The byte at `at` of the data of a [`UnityMemory::texture`].
pub fn texture_byte(at: usize) -> u8 {
    (at * 7 + at / 256) as u8
}

/// The code of a Mesh in both players, which the reader has as well.
#[path = "../../src/unity/mesh/code.rs"]
pub mod mesh_code;

/// What a [`UnityMemory::mesh`] has.
#[derive(Debug, Clone, Copy)]
pub struct MeshShape<'a> {
    /// 0 for 6000.0 and 1 for 6000.3.
    pub version: usize,
    pub vertex_count: u32,
    /// The index of each used channel, and its stream, offset, format and dimension.
    pub channels: &'a [(usize, [u8; 4])],
    /// Whether the indices have 32 bits.
    pub wide: bool,
    pub index_count: u32,
    /// The first index, count of indices, topology, base vertex, first vertex and count of vertices.
    pub submeshes: &'a [[i32; 6]],
}

/// Where the parts of a [`UnityMemory::mesh`] are.
#[derive(Debug, Clone, Copy)]
pub struct Mesh {
    pub native: u64,
    pub managed: u64,
    /// The `SharedMeshData`, and what it has.
    pub shared: u64,
    pub vertices: u64,
    pub indices: u64,
    pub submeshes: u64,
    /// The player's table of sizes of the vertex formats.
    pub formats: u64,
    /// The functions of [`mesh_code::Player`].
    pub functions: [u64; mesh_code::FUNCTIONS],
}

/// The byte at `at` of the indices of a [`UnityMemory::mesh`].
pub fn index_byte(at: usize) -> u8 {
    texture_byte(at) ^ 0xa5
}

/// The virtual getters of a Texture2D and of its `SharedTextureData`, as both 6000.0.85f2 and
/// 6000.3.31f1 have them.
#[rustfmt::skip]
pub const TEXTURE_CODE: [(u64, &str); 9] = [
    (0xb0, "8b4168c3"),
    (0x100, "8b811c010000c3"),
    (0x108, "8b8120010000c3"),
    (0x110, "40564883ec2048837948004863f2743a48895c243048897c2438488b7948488bcf4c8b07498b1841ff5038488bd0488bcf480fafd6488bc3488b7c2438488b5c24304883c4205e48ffe033c04883c4205ec3"),
    (0x118, "48837948007409488b4148488b4020c333c0c3"),
    (0x120, "4883794800751583b924010000ffb85800000074158b8124010000c3488b4148488bc8488b1048ff6220c3"),
    (0x138, "8b8118010000c3"),
    (0x158, "80b93d010000000f95c0c3"),
    (0x188, "8b8178010000c3"),
];
pub const SHARED_CODE: [(u64, &str); 10] = [
    (0, "488b41104803c2c3"),
    (0x10, "8b4130c3"),
    (0x18, "8b4134c3"),
    (0x20, "8b4138c3"),
    (0x28, "8b413cc3"),
    (
        0x30,
        "33c0817938970000000f4641384898488d14804803d2488d05|f604d001750983793c00750332c0c3b001c3",
    ),
    (0x38, "488b4140c3"),
    (0x40, "8b4148c3"),
    (0x48, "83794c010f9fc0c3"),
    (0x50, "8b414cc3"),
];

/// The code of a Rigidbody in one version, and where its fields are.
pub struct RigidbodyCode {
    /// `SupportedMessagesDidChange`
    pub messages: &'static str,
    pub reset: &'static str,
    /// The mass. Most others are at the same distance from it in both versions.
    pub mass: u64,
}

/// Those of 6000.0 and 6000.3, with the distances that they have.
#[rustfmt::skip]
pub const RIGIDBODY_CODE: [RigidbodyCode; 2] = [
    // 6000.0.85f2
    RigidbodyCode {
        messages: "40554883ec4048837950008bea74674883795800746048895c2450488d5424204883c15048897c2460e8f247ffff488b7c243033db4885ff74284889742458488b742420488b0cde80794f0075078bd5e8eb9efcff48ffc3483bdf72e7488b742458488d4c2420e8549fa3ff488b7c2460488b5c24504883c4405dc3",
        reset: "48c781a00000000000803f33d2488991b0000000c781a8000000cdcc4c3d66c781bc0000000100c681be00000001c681bb00000001f20f10052bad8801f20f1181940000008b0525ad88010f2805ce266d010f11417889819c000000c681ba00000001f20f1005756c9a01f20f1181880000008b056f6c9a01898190000000488951708891b8000000c3",
        mass: 0xa0,
    },
    // 6000.3.31f1
    RigidbodyCode {
        messages: "40554883ec4048837950008bea74674883795800746048895c2450488d5424204883c15048897c2460e8e265ffff488b7c243033db4885ff74284889742458488b742420488b0cde80794f0075078bd5e8fbaffcff48ffc3483bdf72e7488b742458488d4c2420e8f41aa2ff488b7c2460488b5c24504883c4405dc3",
        reset: "48895c2418554883ec3033ed48c781a80000000000803f488bd94889a9b8000000c781b0000000cdcc4c3d66c781c40000000100c681c600000001c681c300000001f20f10051e0ead01f20f11819c0000008b05180ead01660f6f05608290010f1181800000008981a4000000c681c200000001f20f1005a4b3c401f20f1181900000008b059eb3c401898198000000488969784088a9c000000048396970745d440fb7410c",
        mass: 0xa8,
    },
];
/// The getters of the linear and the angular velocity of a `PxRigidDynamic`, each with its place in
/// the virtual table and the field that it returns.
pub const VELOCITY_CODE: [(u64, u64, &str); 2] = [
    (
        0x130,
        0x15c,
        "8b815c01000089028b81600100008942048b8164010000894208488bc2c3",
    ),
    (
        0x140,
        0x168,
        "8b816801000089028b816c0100008942048b8170010000894208488bc2c3",
    ),
];

/// The bytes from `BASE` on.
pub struct UnityMemory(pub Vec<u8>);

impl UnityMemory {
    pub fn new() -> Self {
        Self(vec![0; 0x4000])
    }

    /// The path from UnityEntry to a view dictionary with a null view, then `VIEW` as id 42.
    pub fn scene(&mut self) {
        let [gom, node, object, components, component, handle, entry] =
            [0, 1, 2, 3, 4, 5, 6].map(|index| BASE + 0x2100 + index * 0x80);
        let [class, model, entities, processor, manager] =
            [0, 1, 2, 3, 4].map(|index| BASE + 0x3000 + index * 0x100);
        for (address, value) in [
            (GOM_POINTER, gom),
            (gom + 0x18, node),
            (node + 0x10, object),
            (object + 0x20, components),
            (object + 0x50, object + 0x60),
            (components + 8, component),
            (component + 0x18, handle),
            (handle, entry),
            (entry, ENTRY_CLASS),
            (ENTRY_CLASS + 0x10, ENTRY_CLASS + 0x21),
            (ENTRY_CLASS + 0x18, ENTRY_CLASS + 0x43),
            (entry + 0x28, GAME),
            (GAME, class),
            (class + 0x10, class + 0x20),
            (GAME + 0xd0, model),
            (model + 0x50, BATTLE),
            (BATTLE + 0xc0, entities),
            (GAME + 0x88, processor),
            (processor + 0x50, manager),
            (manager + 0x58, UPDATER),
            (UPDATER + 0x150, entities),
            (UPDATER + 0xe8, DICTIONARY),
            (DICTIONARY + 0x18, ENTRIES),
            // The managed array header is 0x20 bytes, and an entry is 0x18.
            (ENTRIES + 0x20 + 0x18 + 0x10, VIEW),
            (VIEW + 0x20, BASE + 0x1100),
            (BASE + 0x1100 + 0x20, BASE + 0x1200),
            (BASE + 0x1200 + 0x10, NATIVE),
        ] {
            self.pointer(address, value);
        }
        self.put(object + 0x30, &1u32.to_le_bytes());
        self.put(object + 0x40, &5u32.to_le_bytes());
        self.put(object + 0x44, &20001u16.to_le_bytes());
        self.put(object + 0x46, &[1]);
        self.put(object + 0x60, b"UnityEntry\0");
        self.put(ENTRY_CLASS + 0x21, b"EntryBehaviour\0");
        self.put(ENTRY_CLASS + 0x43, b"Sample.Runtime\0");
        self.put(class + 0x20, b"ago\0");
        self.put(DICTIONARY + 0x20, &2i32.to_le_bytes());
        for (index, id) in [(0, 7i32), (1, 42)] {
            let entry = ENTRIES + 0x20 + index * 0x18;
            self.put(entry, &id.to_le_bytes());
            self.put(entry + 4, &(-1i32).to_le_bytes());
            self.put(entry + 8, &id.to_le_bytes());
        }
    }

    /// Puts a component whose managed object has no class before the one of `ENTRY_OBJECT`.
    pub fn classless_component(&mut self) {
        let [component, handle, managed] = [0x80, 0xc0, 0x100].map(|at| ENTRY_CLASS + at);
        let components = ENTRY_OBJECT + 0x80;
        let entry_component = components + 0x80;
        for (address, value) in [
            (components + 8, component),
            (components + 0x18, entry_component),
            (component + 0x18, handle),
            // Readable, as the message of a failed read is not the same for every provider.
            (component + 0x28, HIERARCHY),
            (handle, managed),
        ] {
            self.pointer(address, value);
        }
        self.put(ENTRY_OBJECT + 0x30, &2u32.to_le_bytes());
    }

    /// Gives `ENTRY_OBJECT`, after [`Self::classless_component`], instance IDs and three more
    /// components. Its second is now an enabled Behaviour, then there is a disabled one, a Renderer,
    /// and one whose state is the invalid 7.
    pub fn behaviours(&mut self) {
        let [behaviour, mono, renderer] = self.engine_classes();
        self.pointer(ENTRY_CLASS + 0x58, mono);
        let components = self.allocate(5 * 0x10);
        let old = self.word(ENTRY_OBJECT + 0x20);
        let [first, second] = [8, 0x18].map(|offset| self.word(old + offset));
        let mut natives = vec![first, second];
        let script = self.class("", "\u{e000}\u{200b}", mono);
        for (class, state) in [(script, 0), (renderer, 1), (behaviour, 7)] {
            natives.push(self.component(ENTRY_OBJECT, class, state));
        }
        self.put(second + 0x28, &[1]);
        for (index, native) in natives.iter().enumerate() {
            self.pointer(components + index as u64 * 0x10 + 8, *native);
        }
        for (index, id) in [0i32, 4242, -12, i32::MAX, i32::MIN]
            .into_iter()
            .enumerate()
        {
            self.put(natives[index] + 8, &id.to_le_bytes());
        }
        self.put(ENTRY_OBJECT + 8, &(-70000i32).to_le_bytes());
        self.pointer(ENTRY_OBJECT + 0x20, components);
        self.put(ENTRY_OBJECT + 0x30, &5u32.to_le_bytes());
    }

    /// The classes `Behaviour`, `MonoBehaviour` and `Renderer` of UnityEngine, with their parents.
    pub fn engine_classes(&mut self) -> [u64; 3] {
        let system = self.class("System", "Object", 0);
        let object = self.class("UnityEngine", "Object", system);
        self.fields(object, &[("m_CachedPtr", 0x10, 0x18 << 16, 0)]);
        let component = self.class("UnityEngine", "Component", object);
        let behaviour = self.class("UnityEngine", "Behaviour", component);
        let mono = self.class("UnityEngine", "MonoBehaviour", behaviour);
        let renderer = self.class("UnityEngine", "Renderer", component);
        [behaviour, mono, renderer]
    }

    /// A native component of a GameObject, with a managed object of this class and this byte where
    /// a Behaviour has its enabled state.
    pub fn component(&mut self, object: u64, class: u64, state: u8) -> u64 {
        let native = self.allocate(0xb0);
        let handle = self.allocate(8);
        let managed = self.instance(class);
        self.pointer(managed + 0x10, native);
        self.pointer(handle, managed);
        self.pointer(native + 0x18, handle);
        self.pointer(native + 0x20, object);
        self.put(native + 0x28, &[state, 1]);
        native
    }

    /// A native Renderer of a GameObject like [`Self::component`], which is in the renderer scene.
    pub fn renderer(
        &mut self,
        object: u64,
        class: u64,
        layout: RendererLayout,
        [enabled, visible]: [bool; 2],
    ) -> u64 {
        let native = self.component(object, class, 1);
        // It is larger than another component, and the last byte of its state is not at its end.
        let large = self.allocate(0x300);
        for offset in [0x18, 0x20, 0x28] {
            self.pointer(large + offset, self.word(native + offset));
        }
        self.pointer(self.word(self.word(native + 0x18)) + 0x10, large);
        let table = self.allocate(0x140);
        let getter = self.allocate(0x10);
        self.pointer(large, table);
        self.pointer(table + 0xc8, getter);
        self.native_type(table, 23);
        self.put(getter, &[0x0f, 0xb6, 0x81]);
        self.put(getter + 3, &layout.enabled.to_le_bytes());
        self.put(getter + 7, &[0xc3]);
        self.put(large + u64::from(layout.enabled), &[u8::from(enabled)]);
        // Every other bit there is set if this one is not, but for the type.
        let bits = if visible { 0x1000u32 } else { !0x103f } | RENDERER_TYPE;
        self.put(large + 0x118, &bits.to_le_bytes());
        self.put(large + 0x11c, &[!layout.always_visible]);
        self.put(large + layout.node, &5i32.to_le_bytes());

        self.set_bounds(large, RENDERER_BOUNDS);
        let manager = self.allocate(0x600);
        let global = self.allocate(8);
        self.pointer(global, manager);
        let entry = manager + u64::from(RENDERER_TYPE) * 0x48;
        self.put(entry, &[1]);
        self.put(entry + 0x10, &9u32.to_le_bytes());
        self.pointer(entry + 0x18, 0x600);
        self.pointer(entry + 0x28, getter);
        let reset = self.allocate(0x100);
        self.pointer(table + 0x128, reset);
        let node = (layout.node as u32).to_le_bytes();
        let before = [b"\x83\xbf", &node[..], b"\xff\x74\x14\x48\x8b\x0d"].concat();
        self.relative(
            reset + layout.reset_bounds,
            &before,
            global,
            b"\x48\x8b\xd7",
        );
        self.materials(large, layout, &[], &[]);
        large
    }

    /// Native Materials with these instance IDs, which have one virtual table.
    pub fn native_materials(&mut self, ids: &[i32]) -> Vec<(i32, u64)> {
        self.native_objects(21, ids)
    }

    /// Native objects of this persistent type with these instance IDs, which have one virtual table.
    pub fn native_objects(&mut self, kind: u32, ids: &[i32]) -> Vec<(i32, u64)> {
        let table = self.allocate(0x80);
        self.native_type(table, kind);
        let object = |id: &i32| {
            let native = self.allocate(0x40);
            self.pointer(native, table);
            self.put(native + 8, &id.to_le_bytes());
            (*id, native)
        };
        ids.iter().map(object).collect()
    }

    /// Gives a virtual table the getter of this persistent type. Returns the address of the type.
    pub fn native_type(&mut self, table: u64, kind: u32) -> u64 {
        let (getter, class) = (self.allocate(0x10), self.allocate(0x50));
        self.put(class + 0x28, &kind.to_le_bytes());
        self.pointer(table + 0x40, getter);
        self.relative(getter, b"\x48\x8d\x05", class, b"\xc3");
        class
    }

    /// The instance ID of the mesh of a SkinnedMeshRenderer, and the Mesh that it uses.
    pub fn set_mesh(&mut self, native: u64, layout: RendererLayout, id: i32, mesh: u64) {
        let at = native + u64::from(layout.mesh);
        self.put(at - 8, &id.to_le_bytes());
        self.pointer(at, mesh);
    }

    /// Makes one of [`Self::renderers`] that has no skin a MeshRenderer, and adds a MeshFilter with
    /// this instance ID of its mesh as the last component of its GameObject. Returns that.
    pub fn mesh_filter(&mut self, native: u64, layout: RendererLayout, id: i32) -> u64 {
        let object = self.word(native + 0x20);
        let managed = self.managed_of(native);
        let renderer = self.word(self.word(managed) + 0x58);
        let class = self.class("UnityEngine", "MeshRenderer", renderer);
        self.pointer(managed, class);
        let getter = self.allocate(0x10);
        self.pointer(self.word(native) + 0x130, getter);
        let offset = layout.filtered_mesh.to_le_bytes();
        self.put(getter, &[b"\x48\x8b\x81", &offset[..], b"\xc3"].concat());

        let component = self.word(renderer + 0x58);
        let class = self.class("UnityEngine", "MeshFilter", component);
        let filter = self.component(object, class, 0);
        self.pointer(filter + 0x28, u64::from(id as u32));
        let table = self.allocate(0x80);
        self.pointer(filter, table);
        self.native_type(table, 33);
        let (awake, assign) = (self.allocate(0x80), self.allocate(0x80));
        self.pointer(table + 0x10, awake);
        self.put(awake, layout.filter_awake);
        let (at, before) = layout.filter_assign;
        self.relative(awake + at, before, assign, b"");
        self.put(assign, b"\x48\x83\x79\x20\x00\x4c\x8b\xc9\x74\x5d");
        let to = layout.filtered_mesh_id.to_le_bytes();
        let copy = [
            b"\x8b\x81",
            &to[..],
            b"\x41\x3b\x41\x28\x74\x0f\x41\x8b\x41\x28\x89\x81",
            &to,
            b"\xe9",
        ];
        self.put(assign + 0x4c, &copy.concat());

        let count = self.word(object + 0x30) as u32;
        let slot = self.word(object + 0x20) + u64::from(count) * 0x10;
        self.pointer(slot + 8, filter);
        self.put(object + 0x30, &(count + 1).to_le_bytes());
        // A name is read with what is after it.
        self.allocate(0x200);
        filter
    }

    /// Gives a native Renderer the code that leads to its materials, and these instance IDs of them.
    /// `objects` are those that Unity knows. Returns its map of them.
    pub fn materials(
        &mut self,
        native: u64,
        layout: RendererLayout,
        objects: &[(i32, u64)],
        ids: &[i32],
    ) -> u64 {
        // What a BaseRenderer has is relative to that.
        let (base, count, get) = (self.allocate(0x40), self.allocate(8), self.allocate(0x18));
        self.pointer(native + 0x28, base);
        self.pointer(base + 0x20, count);
        self.pointer(base + 0x28, get);
        let data = layout.materials - 0x28;
        let size = (data + 0x10).to_le_bytes();
        self.put(count, &[b"\x8b\x81", &size[..], b"\xc3"].concat());
        let code = b"\x49\x63\xc8\x8b\x0c\x88\x48\x8b\xc2\x89\x0a\xc3";
        let data = data.to_le_bytes();
        self.put(get, &[b"\x48\x8b\x81", &data[..], code].concat());

        let map = self.object_map(objects);
        let global = self.allocate(8);
        self.pointer(global, map);
        let (set, transform) = (self.allocate(0x20), self.allocate(0x80));
        let lookup = self.allocate(0x40);
        self.pointer(self.word(native) + 0x118, set);
        self.relative(
            set,
            b"\x48\x89\x5c\x24\x08\x57\x48\x81\xec\x90\x00\x00\x00\x48\x8b\xda\x48\x8b\xf9\xe8",
            transform,
            b"\x48\x83\x78\x28\x00\x0f\x85",
        );
        let offset = layout.transform.to_le_bytes();
        let call = [b"\x48\x81\xc1", &offset[..], b"\xe8"].concat();
        self.relative(transform + 0x58, &call, lookup, b"\x48\x8b\x0d");
        let after = b"\x89\x5c\x24\x30\x48\x85\xff\x74";
        self.relative(lookup + 0x21, b"\x48\x8b\x3d", global, after);

        self.set_ids(native + u64::from(layout.materials), ids);
        map
    }

    /// Makes the vector at `at` one of these instance IDs.
    pub fn set_ids(&mut self, at: u64, ids: &[i32]) {
        let data = match ids {
            [] => 0,
            _ => self.allocate(ids.len() * 4),
        };
        for (index, id) in ids.iter().enumerate() {
            self.put(data + index as u64 * 4, &id.to_le_bytes());
        }
        self.pointer(at, data);
        self.pointer(at + 0x10, ids.len() as u64);
    }

    /// The center and the extents that a native Renderer has.
    pub fn set_bounds(&mut self, native: u64, bounds: [f32; 6]) {
        self.put(native + 0xb0, &bounds.map(f32::to_le_bytes).concat());
    }

    /// An instruction with its distance to `target`, and the code after it.
    fn relative(&mut self, at: u64, before: &[u8], target: u64, after: &[u8]) {
        let end = at + before.len() as u64 + 4;
        let distance = (target.wrapping_sub(end) as i32).to_le_bytes();
        self.put(at, &[before, &distance, after].concat());
    }

    /// The entry of the update manager for a native Renderer.
    pub fn renderer_entry(&self, native: u64, layout: RendererLayout) -> u64 {
        let distance = self.word(self.word(native) + 0x128) + layout.reset_bounds + 12;
        let global = (distance + 4).wrapping_add_signed((self.word(distance) as i32).into());
        self.word(global) + u64::from(RENDERER_TYPE) * 0x48
    }

    /// Transforms of one new hierarchy with these instance IDs.
    pub fn bones(&mut self, ids: &[i32]) -> Vec<(i32, u64)> {
        let object = self.allocate(0x80);
        let mut bones = Vec::new();
        let mut nodes = Vec::new();
        for (index, id) in ids.iter().enumerate() {
            let native = self.allocate(0x40);
            self.put(native + 8, &id.to_le_bytes());
            bones.push((*id, native));
            nodes.push((native, object, index as i32 - 1));
        }
        self.transforms(&nodes);
        bones
    }

    /// Makes a native Renderer a SkinnedMeshRenderer with these instance IDs of its root bone and
    /// its bones, and no mesh. `objects` are those that Unity knows. Returns its map of them.
    pub fn skin(
        &mut self,
        native: u64,
        layout: RendererLayout,
        objects: &[(i32, u64)],
        root_bone: i32,
        bones: &[i32],
    ) -> u64 {
        let table = self.word(native);
        let getter = self.allocate(0x10);
        self.pointer(table + 0x130, getter);
        let offset = layout.mesh.to_le_bytes();
        self.put(getter, &[b"\x48\x8b\x81", &offset[..], b"\xc3"].concat());

        let map = self.object_map(objects);
        let global = self.allocate(8);
        self.pointer(global, map);
        let (awake, filter) = (self.allocate(0x40), self.allocate(0x300));
        self.pointer(table + 0x10, awake);
        self.relative(awake + 0xf, b"\xf6\xc2\x04\x74\x05\xe8", filter, b"");
        let (before, after) = layout.objects_code;
        self.relative(filter + layout.objects, before, global, after);

        // It calls that of a Renderer and then looks at whether it is updated when offscreen.
        let become_visible = self.allocate(0x20);
        self.pointer(table + 0xd8, become_visible);
        let offset = layout.offscreen.to_le_bytes();
        self.relative(
            become_visible,
            b"\x40\x53\x48\x83\xec\x20\x48\x8b\xd9\xe8",
            getter,
            &[b"\x80\xbb", &offset[..], b"\x00"].concat(),
        );

        self.set_bones(native, layout, root_bone, bones);
        map
    }

    /// The map of the objects that Unity knows by their instance IDs.
    fn object_map(&mut self, objects: &[(i32, u64)]) -> u64 {
        let map = self.allocate(0x10);
        // It is nearly full, so that many of them are not in their first bucket.
        let capacity = (objects.len() + 1).next_power_of_two();
        let buckets = self.allocate(capacity * 0x18);
        self.pointer(map, buckets);
        self.put(map + 8, &(capacity as u32 * 8 - 8).to_le_bytes());
        for index in 0..capacity as u64 {
            self.put(buckets + index * 0x18, &u32::MAX.to_le_bytes());
        }
        for (id, object) in objects {
            let hash = (*id as u32).wrapping_mul(0x9e37_79b1);
            let mut at = hash as usize / 8 % capacity;
            let mut step = 1;
            while self.word(buckets + at as u64 * 0x18) as u32 != u32::MAX {
                at = (at + step) % capacity;
                step += 1;
            }
            let bucket = buckets + at as u64 * 0x18;
            self.put(bucket, &(hash & !3).to_le_bytes());
            self.put(bucket + 8, &id.to_le_bytes());
            self.pointer(bucket + 0x10, *object);
        }
        map
    }

    /// Changes only what [`Self::skin`] has of the root bone and the bones.
    pub fn set_bones(
        &mut self,
        native: u64,
        layout: RendererLayout,
        root_bone: i32,
        bones: &[i32],
    ) {
        self.set_ids(native + layout.bones, bones);
        self.put(native + layout.bones + 0x20, &root_bone.to_le_bytes());
    }

    /// Makes what [`Self::scene`] has one GameObject with a Renderer of each pair of flags, in both
    /// layouts. All share their materials. The first of each layout has a skin: one has the class SkinnedMeshRenderer, and the
    /// other one of the game that inherits from it. Only the latter is updated when offscreen. The
    /// others have a class that is not skinned.
    pub fn renderers(&mut self) -> Vec<u64> {
        let [.., renderer] = self.engine_classes();
        let skinned = self.class("UnityEngine", "SkinnedMeshRenderer", renderer);
        let custom_skin = self.class("Game", "CustomSkin", skinned);
        let custom = self.class("Game", "Custom", renderer);
        // There is room for one more.
        let components = self.allocate(10 * 0x10);
        let first = self.word(self.word(ENTRY_OBJECT + 0x20) + 8);
        self.transforms(&[(first, ENTRY_OBJECT, -1)]);
        let bones = self.bones(&RENDERER_BONES);
        let materials = self.native_materials(&MATERIALS);
        let mut natives = vec![first];
        for layout in RENDERER_LAYOUTS {
            for flags in [[false, false], [false, true], [true, false], [true, true]] {
                let class = match natives.len() {
                    1 => skinned,
                    5 => custom_skin,
                    _ => custom,
                };
                let native = self.renderer(ENTRY_OBJECT, class, layout, flags);
                self.materials(native, layout, &materials, &RENDERER_MATERIALS);
                if class != custom {
                    let [a, b, c] = RENDERER_BONES;
                    self.skin(native, layout, &bones, b, &[c, 0, a, c, b]);
                    let update = u8::from(class == custom_skin);
                    self.put(native + u64::from(layout.offscreen), &[update]);
                }
                natives.push(native);
            }
        }
        for (index, native) in natives.iter().enumerate() {
            self.pointer(components + index as u64 * 0x10 + 8, *native);
        }
        self.pointer(ENTRY_OBJECT + 0x20, components);
        self.put(ENTRY_OBJECT + 0x30, &9u32.to_le_bytes());
        // A name is read with what is after it.
        self.allocate(0x200);
        natives.split_off(1)
    }

    /// A native Animator of a GameObject like [`Self::component`], with the code of 6000.0 or 6000.3
    /// and the instance IDs of its controller and its avatar. `objects` are those that Unity knows.
    pub fn animator(
        &mut self,
        object: u64,
        class: u64,
        version: usize,
        objects: &[(i32, u64)],
        [controller, avatar]: [i32; 2],
    ) -> u64 {
        let small = self.component(object, class, 1);
        let native = self.allocate(0x600);
        for offset in [0x18, 0x20, 0x28] {
            self.pointer(native + offset, self.word(small + offset));
        }
        self.pointer(self.managed_of(small) + 0x10, native);
        self.put(native + ANIMATOR_CONTROLLER, &controller.to_le_bytes());
        self.put(native + ANIMATOR_AVATAR, &avatar.to_le_bytes());

        let table = self.allocate(0x110);
        self.pointer(native, table);
        self.native_type(table, 95);
        // The getters are far before `check`. All Animators share the room for them.
        if self.0.len() < motion_code::ROOM {
            // Memory that is zero from the start, with a capacity for the rest, as it is much faster
            // than to grow what there is.
            let used = self.0.len();
            let mut memory = vec![0; used + motion_code::ROOM + 0x200000];
            memory[..used].copy_from_slice(&self.0);
            memory.truncate(used + motion_code::ROOM);
            self.0 = memory;
        }
        // The functions that use the layers and the parameters are in the same place from `check` on as in Unity.
        let (redirect, check) = (self.allocate(0xa0), self.allocate(0x4b000));
        let lookup = self.allocate(0x40);
        self.pointer(table + 0x88, redirect);
        self.pointer(table + 0x20, check);
        let (before, after) = ANIMATOR_CODE[version];
        self.relative(redirect, before, lookup, &after.concat());
        self.relative(
            check,
            b"\x40\x53\x48\x83\xec\x20\x48\x83\xb9\xf8\x05\x00\x00\x00\x48\x8b\xd9\x74\x29\x48\x81\xc1\x8c\x01\x00\x00\xe8",
            lookup,
            b"\x48\x8b\x93\xf8\x05\x00\x00\x48\x39\x82\x08\x01\x00\x00\x74\x0d",
        );
        let map = self.object_map(objects);
        let global = self.allocate(8);
        self.pointer(global, map);
        self.relative(
            lookup,
            b"\x40\x56\x48\x83\xec\x20\x83\x39\x00\x48\x8b\xf1\x75\x08\x33\xc0\x48\x83\xc4\x20\x5e\xc3\x8b\x01\x48\x89\x7c\x24\x40\x48\x8b\x3d",
            global,
            b"\x89\x44\x24\x30\x48\x85\xff\x74\x54",
        );
        self.layer_code(check, version);
        for (place, text) in motion_code::PLACES[version].iter().zip(motion_code::TEXTS) {
            let calls = vec![lookup; text.split('|').count() - 1];
            self.hex_code(check - place, text, &calls);
        }
        // It is initialized.
        self.put(native + 0x178, &[1]);
        native
    }

    /// A native Avatar with the code of 6000.0 or 6000.3, whose human skeleton has this many nodes.
    pub fn avatar(&mut self, version: usize, nodes: u32) -> u64 {
        let table = self.allocate(0x80);
        self.native_type(table, 90);
        let check = self.allocate(0x50);
        self.put(check, &AVATAR_CODE[version].concat());
        self.pointer(table + 0x20, check);
        let native = self.allocate(0x130);
        self.pointer(native, table);
        self.put(native + 8, &AVATAR_ID.to_le_bytes());
        // The skeleton is before what leads to it, so that one of the distances is negative.
        let skeleton = self.allocate(0x10);
        self.put(skeleton, &nodes.to_le_bytes());
        let (constant, human) = (self.allocate(0x80), self.allocate(0x140));
        self.pointer(native + 0x58, constant);
        let [hands, nodes, all] = [30, HUMAN_BONES, 1].map(|count| self.allocate(count * 4));
        for slot in 0..HUMAN_BONES {
            let bone = human_bone(slot);
            let at = match slot {
                0..25 => human + 0x50 + slot as u64 * 4,
                _ => hands + (slot as u64 - 25) * 4,
            };
            self.put(at, &bone.map_or(-1, |(bone, _)| bone as i32).to_le_bytes());
            if let Some((bone, node)) = bone {
                self.put(nodes + bone as u64 * 4, &(node as i32).to_le_bytes());
            }
        }
        self.put(constant + 0x30, &(HUMAN_BONES as u32).to_le_bytes());
        // The node of its root motion.
        self.put(constant + 0x50, &3i32.to_le_bytes());
        self.put(all, &(SKELETON_NODES as u32).to_le_bytes());
        for (at, target) in [
            (constant, all),
            (constant + 0x28, human),
            (constant + 0x38, nodes),
            (human + 0x30, skeleton),
            (human + 0x40, hands),
            (human + 0x48, hands + 15 * 4),
        ] {
            self.pointer(at, target.wrapping_sub(at));
        }
        native
    }

    /// Binds these Transforms, one for each node of the skeleton of `avatar`, to the Animator at
    /// `native` with the code of 6000.0 or 6000.3. `whole` is whether its bindings have a pointer for
    /// each node, where only the human bones have one, and not entries that are searched.
    pub fn bind(
        &mut self,
        native: u64,
        avatar: u64,
        version: usize,
        whole: bool,
        transforms: &[u64],
    ) -> Bindings {
        use bone_code::*;
        let [bind, direct, searched] = PLACES[version];
        let sizes = [0x80, 0x100, 0x100, 0x600, 0x300, 0x300, 0x80, 0x10];
        let [
            awake,
            create,
            initialize,
            setup,
            make,
            optimized,
            callback,
            other,
        ] = sizes.map(|size| self.allocate(size));
        let places = [
            awake,
            create,
            initialize,
            setup,
            setup + bind,
            make + direct,
            optimized + searched,
            callback,
        ];
        for (at, (text, calls)) in places.into_iter().zip([
            (AWAKE, &[other, create][..]),
            (CREATE, &[other, other, initialize]),
            (INITIALIZE, &[other, other, other, other, setup]),
            (SETUP, &[]),
            (BIND, &[other, make, optimized]),
            (DIRECT, &[]),
            (SEARCHED, &[]),
            (CALLBACK, &[]),
        ]) {
            self.hex_code(at, text, calls);
        }
        self.pointer(self.word(native) + 0x10, awake);

        let address = self.allocate(0x30);
        self.pointer(native + 0x1a8, self.word(avatar + 0x58));
        self.pointer(native + 0x1d0, address);
        self.put(native + 0x1e1, &[1]);
        self.put(native + 0x5d5, &[whole.into()]);
        let count = transforms.len() as u64;
        let items = self.allocate((transforms.len() + 1) * 0x10);
        if whole {
            self.pointer(address, count);
            self.pointer(address + 8, items);
            for (_, node) in (0..HUMAN_BONES).filter_map(human_bone) {
                self.pointer(items + node as u64 * 8, transforms[node]);
            }
        } else {
            self.pointer(address + 0x18, count + 1);
            self.pointer(address + 0x20, items);
            // The first is a Transform that is no node of the skeleton. The nodes are backwards.
            self.pointer(items, transforms[0]);
            self.put(items + 8, &[0xff; 8]);
            for (node, transform) in transforms.iter().enumerate() {
                let at = items + (count - node as u64) * 0x10;
                self.pointer(at, *transform);
                self.put(at + 8, &(node as i32).to_le_bytes());
            }
        }
        for transform in transforms {
            // Something else watches it too, and comes first.
            for (data, function) in [(address, callback), (other, other)] {
                let event = self.allocate(0x20);
                self.pointer(event, data);
                self.pointer(event + 8, self.word(transform + 0x10));
                self.pointer(event + 0x10, function);
                self.pointer(event + 0x18, 1);
                self.pointer(transform + 0x10, event);
            }
        }
        Bindings {
            address,
            items,
            code: places,
        }
    }

    /// The code of [`layer_code`] around the `Animator::CheckConsistency` at `check`.
    fn layer_code(&mut self, check: u64, version: usize) {
        use layer_code::*;
        let [cache, initialized, validate, weight, state, transition] =
            PLACES[version].map(|place| check + place);
        for (at, text, calls) in [
            (cache, CACHE, &[check; 3][..]),
            (initialized, INITIALIZED, &[]),
            (validate, VALIDATE, &[]),
            (weight, WEIGHT, &[check, validate]),
            (state, STATE[version], &[validate]),
            (transition, TRANSITION, &[validate, check]),
        ] {
            self.hex_code(at, text, calls);
        }
        let places = parameter_code::PLACES[version].into_iter();
        for (place, text) in places.zip(parameter_code::TEXTS[version]) {
            let calls = vec![check; text.split('|').count() - 1];
            self.hex_code(check + place, text, &calls);
        }
        let one = self.allocate(8);
        self.put(one, &1f32.to_le_bytes());
        let [info, count] = clip_code::PLACES[version].map(|place| check + place);
        let [info_text, count_text] = clip_code::TEXTS[version];
        let calls = [validate, check, one, check, check, check, check];
        self.hex_code(info, info_text, &calls);
        self.hex_code(count, count_text, &[validate]);
        let places = playable_code::PLACES[version].into_iter();
        for (place, text) in places.zip(playable_code::TEXTS) {
            let calls = vec![check; text.split('|').count() - 1];
            self.hex_code(check + place, text, &calls);
        }
    }

    /// Makes what is at `at` the distance to `target`.
    fn offset_pointer(&mut self, at: u64, target: u64) {
        self.pointer(at, target.wrapping_sub(at));
    }

    /// Makes what is at `at` the distance to a new array of the distances to these.
    fn offset_pointers(&mut self, at: u64, targets: &[u64]) {
        let array = self.allocate((targets.len() * 8).max(8));
        for (index, target) in targets.iter().enumerate() {
            self.offset_pointer(array + index as u64 * 8, *target);
        }
        self.offset_pointer(at, array);
    }

    /// Gives the constant and the memory of a controller these parameters.
    pub fn parameters(&mut self, constant: u64, memory: u64, all: &[Parameter]) -> Parameters {
        // The values are before the entries, so that some of the distances are negative. Those of each
        // type are backwards.
        let arrays = self.allocate(0x80);
        let parts = all.iter().map(|parameter| match *parameter {
            Parameter::Float(value) => (1u32, 0, value.to_le_bytes().to_vec()),
            Parameter::Int(value) => (3, 1, value.to_le_bytes().to_vec()),
            Parameter::Bool(value) => (4, 2, vec![value.into()]),
            Parameter::Trigger(value) => (9, 2, vec![value.into()]),
        });
        let parts: Vec<_> = parts.collect();
        let mut left = [0, 1, 2].map(|kind| parts.iter().filter(|part| part.1 == kind).count());
        let starts = [0, 1, 2].map(|kind| {
            let at = arrays + 0x30 + kind as u64 * 0x10;
            self.put(at, &(left[kind] as u32).to_le_bytes());
            let start = self.allocate((left[kind] * 4).max(4));
            if left[kind] > 0 {
                self.offset_pointer(at + 8, start);
            }
            start
        });
        let entries = self.allocate((parts.len() * 0xc).max(4));
        let mut values = Vec::new();
        for (index, (id, kind, bytes)) in parts.iter().enumerate() {
            left[*kind] -= 1;
            let value = starts[*kind] + (left[*kind] * bytes.len()) as u64;
            self.put(value, bytes);
            values.push(value);
            let at = entries + index as u64 * 0xc;
            self.put(at, &parameter_hash(index).to_le_bytes());
            self.put(at + 4, &id.to_le_bytes());
            self.put(at + 8, &(left[*kind] as u32).to_le_bytes());
        }
        let list = self.allocate(0x10);
        self.put(list, &(parts.len() as u32).to_le_bytes());
        self.offset_pointer(list + 8, entries);
        self.offset_pointer(constant + 0x20, list);
        self.offset_pointer(memory + 0x20, arrays);
        Parameters {
            constant: list,
            entries,
            arrays,
            values,
        }
    }

    /// The object with this instance ID that Unity knows, where the Animator at `native` looks it up,
    /// or 0.
    fn known_object(&self, native: u64, id: i32) -> u64 {
        let target = |at: u64| (at + 4).wrapping_add_signed((self.word(at) as i32).into());
        let lookup = target(self.word(self.word(native) + 0x20) + 27);
        let map = self.word(target(lookup + 32));
        let (buckets, last) = (self.word(map), u64::from(self.word(map + 8) as u32) / 8);
        (0..=last)
            .map(|index| buckets + index * 0x18)
            .filter(|at| self.word(*at) as u32 != u32::MAX)
            .find(|at| self.word(at + 8) as i32 == id)
            .map_or(0, |at| self.word(at + 0x10))
    }

    /// A playable with these inputs and their weights.
    pub fn mixer(&mut self, all: &[(u64, f32)]) -> Mixer {
        let playable = self.allocate(0x40);
        self.connect(playable, all)
    }

    /// Gives a playable these inputs and their weights.
    pub fn connect(&mut self, playable: u64, all: &[(u64, f32)]) -> Mixer {
        let [connections, inputs] =
            [0x40, (all.len() * 0x10).max(8)].map(|size| self.allocate(size));
        self.pointer(playable + 0x30, connections);
        self.pointer(connections + 0x20, inputs);
        self.pointer(connections + 0x30, all.len() as u64);
        for (at, (input, weight)) in (inputs..).step_by(0x10).zip(all) {
            self.pointer(at, *input);
            self.put(at + 8, &weight.to_le_bytes());
        }
        Mixer {
            playable,
            connections,
            inputs,
            playables: all.iter().map(|(input, _)| *input).collect(),
        }
    }

    /// Playables of each kind for the Animator at `native` with the code of 6000.0 or 6000.3.
    pub fn sources(&mut self, native: u64, version: usize) -> Sources {
        use playable_code::*;
        let check = self.word(self.word(native) + 0x20);
        let other = self.allocate(0x10);
        self.put(other, GET_NOTHING);
        let [mixer, layer_mixer] = PLACES[version].map(|place| check + place);
        let [clip, controller, mixer, layer_mixer, custom] = [
            (clip_code::GET_CLIP, other),
            (GET_CONTROLLER, other),
            (GET_NOTHING, mixer),
            (GET_NOTHING, layer_mixer),
            (GET_NOTHING, other),
        ]
        .map(|(code, set_input)| {
            let [playable, table, getter] = [0x1c8, 0x80, 0x10].map(|size| self.allocate(size));
            self.put(getter, code);
            self.pointer(playable, table);
            self.pointer(table + 0x28, getter);
            self.pointer(table + 0x68, set_input);
            playable
        });
        let second = self.allocate(0x10);
        self.pointer(second, check + layer_code::PLACES[version][1]);
        self.pointer(controller + 0x100, second);
        Sources {
            clip,
            controller,
            mixer,
            layer_mixer,
            custom,
        }
    }

    /// The mixer of a state of the Animator at `native`, which plays the clips with these instance IDs.
    pub fn clip_mixer(&mut self, native: u64, clips: &[(i32, f32)]) -> Mixer {
        let [table, getter] = [0x30, 0x10].map(|size| self.allocate(size));
        self.pointer(table + 0x28, getter);
        self.put(getter, clip_code::GET_CLIP);
        let mut inputs = Vec::new();
        for (id, weight) in clips {
            let leaf = self.allocate(0x1c8);
            self.pointer(leaf, table);
            self.pointer(leaf + 0x1c0, self.known_object(native, *id));
            inputs.push((leaf, *weight));
        }
        // The last input is that of no clip.
        inputs.push((0, 0.0));
        self.mixer(&inputs)
    }

    /// Lets the Animator at `native` with the code of 6000.0 or 6000.3 play a controller with these
    /// layers and state machines, like those of [`played`], with [`played_parameters`] and with the
    /// clips of [`layer_clips`].
    pub fn play(
        &mut self,
        native: u64,
        version: usize,
        layers: &[(u32, f32)],
        machines: &[Machine],
    ) -> Playing {
        // The memory is before the constant, so that some of the distances are negative.
        let memory = self.allocate(0x30);
        let weights = self.allocate((layers.len() * 4).max(4));
        let mut constants = Vec::new();
        for (index, (machine, weight)) in layers.iter().enumerate() {
            let layer = self.allocate(0x10);
            self.put(layer, &machine.to_le_bytes());
            self.put(weights + index as u64 * 4, &weight.to_le_bytes());
            constants.push(layer);
        }
        let mut made = Vec::new();
        for (index, machine) in machines.iter().enumerate() {
            let at = self.allocate(0x80);
            // What belongs to an interrupted transition is not used.
            self.put(at + 0x20, &[0xff; 8]);
            self.put(at + 0x3c, &[0xff; 0x30]);
            let (time, duration, fixed) = machine.transition.unwrap_or((f32::NAN, f32::NAN, false));
            for (offset, bytes) in [
                (0x18, machine.current.0.to_le_bytes()),
                (0x1c, machine.next.0.to_le_bytes()),
                (0x34, machine.current.1.to_le_bytes()),
                (0x38, machine.next.1.to_le_bytes()),
                (0x6c, time.to_le_bytes()),
                (0x70, duration.to_le_bytes()),
            ] {
                self.put(at + offset, &bytes);
            }
            self.put(at + 0x79, &[machine.transition.is_some().into()]);
            self.put(at + 0x7c, &[fixed.into()]);

            let constant = self.allocate(0x40);
            self.put(constant, &machine.states.to_le_bytes());
            let mut states = Vec::new();
            for state in 0..machine.states {
                let at = self.allocate(0x60);
                let [name, full_path] = state_hashes(index as u32, state);
                // Between them is the hash of the path, and after them that of the tag.
                for (offset, hash) in [(0x30, name), (0x34, 5), (0x38, full_path), (0x3c, 6)] {
                    self.put(at + offset, &hash.to_le_bytes());
                }
                self.put(at + 0x5a, &[(state % 2) as u8]);
                states.push(at);
            }
            self.offset_pointers(constant + 8, &states);
            made.push((at, constant, states));
        }
        // Layers with the same state machine have a motion set each.
        let mut sets = vec![Vec::new(); machines.len()];
        let mut clips = Vec::new();
        for (layer, (machine, _)) in constants.iter().zip(layers) {
            let machine = *machine as usize;
            let set = sets[machine].len();
            self.put(layer + 4, &(set as u32).to_le_bytes());
            let (states, weight) = layer_clips(machines[machine].transition.is_some(), set);
            let states = states.map(|clips| self.clip_mixer(native, &clips));
            let [current, next] = [0, 1].map(|state: usize| states[state].playable);
            let mixer = self.mixer(&[(current, weight), (next, 1.0 - weight)]);
            sets[machine].push(mixer.playable);
            clips.push(LayerClips { mixer, states });
        }
        let [workspace, workspace_list, motion_sets] =
            [0x10, machines.len() * 8, machines.len() * 0x10]
                .map(|size| self.allocate(size.max(8)));
        self.pointer(workspace + 8, workspace_list);
        let mut workspaces = Vec::new();
        for (index, mixers) in sets.iter().enumerate() {
            let [of_machine, list] =
                [0x20, mixers.len() * 8].map(|size| self.allocate(size.max(8)));
            self.pointer(workspace_list + index as u64 * 8, of_machine);
            self.pointer(motion_sets + index as u64 * 0x10, list);
            for (at, mixer) in (list..).step_by(8).zip(mixers) {
                self.pointer(at, *mixer);
            }
            workspaces.push(of_machine);
        }

        let constant = self.allocate(0x40);
        self.put(constant, &(layers.len() as u32).to_le_bytes());
        self.offset_pointers(constant + 8, &constants);
        let of_each = |part: fn(&(u64, u64, Vec<u64>)) -> u64| made.iter().map(part).collect();
        let [memories, machines]: [Vec<_>; 2] = [of_each(|made| made.0), of_each(|made| made.1)];
        self.offset_pointers(constant + 0x18, &machines);
        self.offset_pointers(memory + 8, &memories);
        self.offset_pointer(memory + 0x18, weights);
        let parameters = self.parameters(constant, memory, &played_parameters());

        let [handles, node, table, playable] =
            [0x10, 0x30, 0x10, 0x1c0].map(|size| self.allocate(size));
        let check = self.word(self.word(native) + 0x20);
        for (at, value) in [
            (native + 0x168, 1),
            (native + 0x488, handles),
            (native + 0x498, 1),
            (handles, node),
            // The lowest bit does not count.
            (handles + 8, 7),
            (node + 0x20, 6),
            (node + 0x28, playable),
            (playable + 0x100, table),
            (table, check + layer_code::PLACES[version][1]),
            (playable + 0x118, constant),
            (playable + 0x128, memory),
            (playable + 0x130, workspace),
            (playable + 0x1b0, motion_sets),
        ] {
            self.pointer(at, value);
        }
        let sources = self.sources(native, version);
        let playables = [
            sources.layer_mixer,
            0,
            sources.custom,
            sources.clip,
            sources.controller,
            sources.mixer,
        ];
        let weights_of = CONNECTED.map(|input| input.map_or(0.0, |(_, weight)| weight));
        let inputs: Vec<_> = playables.into_iter().zip(weights_of).collect();
        let connected = self.connect(playable, &inputs);
        Playing {
            handles,
            node,
            playable,
            table,
            constant,
            memory,
            layers: constants,
            weights,
            machines: made,
            parameters,
            workspaces,
            clips,
            connected,
            sources,
        }
    }

    /// Code in hexadecimal with a `|` for the distance to each of `calls`.
    fn hex_code(&mut self, mut at: u64, text: &str, calls: &[u64]) {
        assert_eq!(text.split('|').count(), calls.len() + 1);
        for (index, part) in text.split('|').enumerate() {
            if index > 0 {
                let distance = calls[index - 1].wrapping_sub(at + 4) as i32;
                self.put(at, &distance.to_le_bytes());
                at += 4;
            }
            for digits in (0..part.len()).step_by(2) {
                let byte = u8::from_str_radix(&part[digits..digits + 2], 16).unwrap();
                self.put(at, &[byte]);
                at += 1;
            }
        }
    }

    /// Makes what [`Self::scene`] has one GameObject with the Animators of [`Animators`].
    pub fn animators(&mut self) -> Animators {
        let [behaviour, ..] = self.engine_classes();
        let animator = self.class("UnityEngine", "Animator", behaviour);
        let custom = self.class("Game", "CustomAnimator", animator);
        let first = self.word(self.word(ENTRY_OBJECT + 0x20) + 8);
        self.transforms(&[(first, ENTRY_OBJECT, -1)]);
        let [controller, override_controller] = [(91, CONTROLLER_ID), (221, OVERRIDE_ID)]
            .map(|(kind, id)| self.native_objects(kind, &[id])[0]);
        let clips = self.native_objects(74, &CLIPS);
        let avatars = [self.avatar(0, 25), self.avatar(1, 0)];
        let mut natives = Vec::new();
        for (version, avatar) in avatars.into_iter().enumerate() {
            let mut objects = vec![controller, override_controller, (AVATAR_ID, avatar)];
            objects.extend(&clips);
            for (class, ids) in [
                (animator, [CONTROLLER_ID, AVATAR_ID]),
                (custom, [OVERRIDE_ID, 0]),
            ] {
                natives.push(self.animator(ENTRY_OBJECT, class, version, &objects, ids));
            }
        }
        let ids: Vec<_> = (3000..).take(SKELETON_NODES).collect();
        let bones: Vec<_> = self
            .native_objects(4, &ids)
            .iter()
            .map(|(_, at)| *at)
            .collect();
        let object = self.allocate(0x80);
        let nodes = bones
            .iter()
            .enumerate()
            .map(|(at, bone)| (*bone, object, at as i32 - 1));
        self.transforms(&nodes.collect::<Vec<_>>());
        for (version, avatar) in avatars.into_iter().enumerate() {
            self.bind(natives[version * 2], avatar, version, true, &bones);
        }
        let (layers, machines) = played();
        let playing = (0..natives.len())
            .map(|index| self.play(natives[index], index / 2, &layers, &machines))
            .collect();
        let components = self.allocate(5 * 0x10);
        for (index, native) in [first].iter().chain(&natives).enumerate() {
            self.pointer(components + index as u64 * 0x10 + 8, *native);
        }
        self.pointer(ENTRY_OBJECT + 0x20, components);
        self.put(ENTRY_OBJECT + 0x30, &5u32.to_le_bytes());
        // A name is read with what is after it.
        self.allocate(0x200);
        Animators {
            natives,
            controller: controller.1,
            override_controller: override_controller.1,
            avatars,
            bones,
            clips,
            playing,
        }
    }

    /// A native Camera of a GameObject like [`Self::component`], with the code of 6000.0 or 6000.3 and
    /// what `Camera::Reset` sets. What is between the known parts of the code is not zero. `objects` is
    /// the global that has the map of what Unity knows.
    pub fn camera(&mut self, object: u64, class: u64, version: usize, objects: u64) -> u64 {
        let small = self.component(object, class, 1);
        let native = self.allocate(0x800);
        for offset in [0x18, 0x20, 0x28] {
            self.pointer(native + offset, self.word(small + offset));
        }
        self.pointer(self.managed_of(small) + 0x10, native);
        let table = self.allocate(0x110);
        self.pointer(native, table);
        let class = self.native_type(table, 20);
        self.put(class + 0x30, &CAMERA_INDEX.to_le_bytes());
        self.put(class + 0x34, &1u32.to_le_bytes());
        let sizes = [0x280, 0x10, 0x1b0, 0xb0, 0xa0, 0x190, 0x110];
        let [check, smart, reset, add, initialize, projection, view] = sizes.map(|size| {
            let code = self.allocate(size);
            self.put(code, &vec![0xcc; size]);
            code
        });
        self.pointer(table + 0x20, check);
        self.pointer(table + 0x28, smart);
        self.pointer(table + 0xf0, add);
        self.relative(smart, b"\x48\x83\xc1\x30\xe9", reset, b"");
        for (code, parts) in [
            (check, camera_code::CHECK[version]),
            (reset, camera_code::RESET),
            (reset, camera_code::RESET_LENS),
            (add, camera_code::ADD_TO_MANAGER),
            (initialize, camera_code::INITIALIZE),
            (projection, camera_code::GET_PROJECTION),
            (view, camera_code::IMPLICIT_VIEW),
        ] {
            for (at, text) in parts {
                self.hex_code(code + at, text, &[]);
            }
        }
        for (at, target) in [
            (add + 0xa1, initialize),
            (initialize + 0x34, projection),
            (initialize + 0x8c, view),
        ] {
            self.relative(
                at,
                if at == add + 0xa1 { b"\xe9" } else { b"\xe8" },
                target,
                b"",
            );
        }
        let [rect, target, lookup] = [0x90, 0x280, 0x90].map(|size| {
            let code = self.allocate(size);
            self.put(code, &vec![0xcc; size]);
            code
        });
        for (code, parts) in [
            (rect, camera_code::CAMERA_RECT[version]),
            (target, camera_code::TARGET_RECT),
            (target, camera_code::DISPLAY_RECT[version]),
            (lookup, camera_code::LOOKUP),
        ] {
            for (at, text) in parts {
                self.hex_code(code + at, text, &[]);
            }
        }
        let [calls_rect, calls_target] = camera_code::TARGET_CALLS[version];
        self.relative(check + calls_rect, b"\xe8", rect, b"");
        self.relative(rect + calls_target, b"\xe8", target, b"");
        self.relative(target + 0x23, b"\xe8", lookup, b"");
        self.relative(lookup + 0x1d, b"\x48\x8b\x3d", objects, b"");
        for (offset, value) in [
            (0x40, 50.0f32),
            (0x58, 36.0),
            (0x5c, 24.0),
            (0x170, 60.0),
            (0x424, 1.0),
            (0x428, 1.0),
            (0x450, 5.0),
            (0x454, 0.3),
            (0x458, 1000.0),
            (0x4e0, 1.0),
        ] {
            self.put(native + offset, &value.to_le_bytes());
        }
        self.put(native + 0x42c, &(-1i32).to_le_bytes());
        self.put(native + 0x504, &1i32.to_le_bytes());
        self.put(native + 0x512, &[1]);
        self.put(native + 0x68, &2i32.to_le_bytes());
        // No matrix was asked for yet, and what is there is not what Unity would return.
        self.put(native + 0x500, &[1, 1, 1]);
        for (matrix, value) in [(0x70, 70.0f32), (0xb0, 80.0), (0x748, 90.0)] {
            for at in 0..16 {
                self.put(native + matrix + at * 4, &(value + at as f32).to_le_bytes());
            }
        }
        native
    }

    /// Makes what [`Self::scene`] has one GameObject with two Cameras of each version, the second of
    /// a class of the game. None has a target texture, but Unity knows all of [`CAMERA_TEXTURES`].
    pub fn cameras(&mut self) -> Vec<u64> {
        let [behaviour, ..] = self.engine_classes();
        let camera = self.class("UnityEngine", "Camera", behaviour);
        let custom = self.class("Game", "CustomCamera", camera);
        let mut textures = Vec::new();
        for (kind, id) in CAMERA_TEXTURES {
            textures.extend(self.native_objects(kind, &[id]));
        }
        let objects = self.allocate(8);
        let first = self.word(self.word(ENTRY_OBJECT + 0x20) + 8);
        self.transforms(&[(first, ENTRY_OBJECT, -1)]);
        let natives: Vec<_> = [(camera, 0), (custom, 0), (camera, 1), (custom, 1)]
            .map(|(class, version)| self.camera(ENTRY_OBJECT, class, version, objects))
            .into();
        // Those of one version have one virtual table, as all in a game.
        for pair in natives.chunks(2) {
            self.pointer(pair[1], self.word(pair[0]));
        }
        for (id, native) in CAMERA_IDS.into_iter().zip(&natives) {
            self.put(native + 8, &id.to_le_bytes());
            textures.push((id, *native));
        }
        let map = self.object_map(&textures);
        self.pointer(objects, map);
        let table = self.game_object_table(0, objects);
        self.pointer(ENTRY_OBJECT, table);
        // The node of the tag list is where the scene has the name.
        let name = self.allocate(0x40);
        self.put(name, b"UnityEntry\0");
        self.pointer(ENTRY_OBJECT + 0x50, name);
        self.tagged(&[]);
        let components = self.allocate(5 * 0x10);
        for (index, native) in [first].iter().chain(&natives).enumerate() {
            let kind = CAMERA_INDEX - u32::from(index == 0);
            self.put(components + index as u64 * 0x10, &kind.to_le_bytes());
            self.pointer(components + index as u64 * 0x10 + 8, *native);
        }
        self.pointer(ENTRY_OBJECT + 0x20, components);
        self.put(ENTRY_OBJECT + 0x30, &5u32.to_le_bytes());
        // A name is read with what is after it.
        self.allocate(0x200);
        natives
    }

    /// A native Collider of a GameObject like [`Self::component`], of this persistent type and with the
    /// code of 6000.0 or 6000.3. It has no shape.
    pub fn collider(&mut self, object: u64, class: u64, version: usize, kind: u32) -> u64 {
        let native = self.component(object, class, 0);
        let table = self.allocate(0x140);
        self.pointer(native, table);
        self.native_type(table, kind);
        let code = &COLLIDER_CODE[version];
        let [shared, enabled, bounds] = [0xa00, 0x10, 0xd0].map(|size| {
            let code = self.allocate(size);
            self.put(code, &vec![0xcc; size]);
            code
        });
        let messages = shared + code.create_shape;
        for (at, text) in [
            (messages, code.messages),
            (shared + CONTACT_OFFSET_CODE, code.contact_offset),
            (messages + code.set_trigger, code.trigger),
            (enabled, "0fb6414dc3"),
            (bounds, code.get_bounds),
        ] {
            self.hex_code(at, text, &[]);
        }
        self.pointer(table + 0xa8, messages);
        self.pointer(table + 0xc8, enabled);
        self.pointer(table + 0xe8, bounds);
        self.put(native + 0x48, &0.01f32.to_le_bytes());
        let primitive = match kind {
            65 => 0,
            135 => 1,
            136 => 2,
            143 => 3,
            _ => return native,
        };
        self.primitive_collider(native, table, version, primitive);
        native
    }

    /// The code and the dimensions of the primitive with this index in [`COLLIDER_SHAPE_CODE`].
    fn primitive_collider(&mut self, native: u64, table: u64, version: usize, primitive: usize) {
        let code = &COLLIDER_SHAPE_CODE[version][primitive];
        let parts = [code.evaluate, code.scale, code.extents];
        let [evaluate, scale, extents] = parts.map(|parts| {
            let function = self.allocate(0x280);
            self.put(function, &[0xcc; 0x280]);
            for (at, text) in parts {
                self.hex_code(function + at, text, &[]);
            }
            function
        });
        self.pointer(table + 0xf0, evaluate);
        self.pointer(table + 0x130, scale);
        let (box_call, character_calls) = COLLIDER_EXTENTS_CALLS;
        match primitive {
            0 => self.relative(scale + box_call, b"\xe8", extents, b""),
            3 => {
                let call = evaluate + character_calls[version];
                self.relative(call, b"\xe8", extents, b"");
                let bounds = self.allocate(0x80);
                self.put(bounds, &[0xcc; 0x80]);
                for (at, text) in CHARACTER_BOUNDS_CODE {
                    self.hex_code(bounds + at, text, &[]);
                }
                self.pointer(table + 0xe8, bounds);
            }
            _ => {}
        }
        // The center is (0.5, -1, 2) for all.
        let (at, values): (u64, &[f32]) = match primitive {
            0 => (0x60, &[0.5, -1.0, 2.0, 1.0, 3.0, 5.0]),
            1 => (0x60, &[0.75, 0.5, -1.0, 2.0]),
            2 => (0x60, &[0.5, 4.0, 0.0, 0.5, -1.0, 2.0]),
            _ => (0x78, &[3.0, 0.5, 0.5, -1.0, 2.0]),
        };
        for (index, value) in values.iter().enumerate() {
            self.put(native + at + index as u64 * 4, &value.to_le_bytes());
        }
        if primitive == 2 {
            self.put(native + 0x68, &1i32.to_le_bytes());
        }
    }

    /// Makes what [`Self::scene`] has one GameObject with a Collider of each of [`COLLIDER_KINDS`] in
    /// each version. The bits of the index are whether it is enabled and a trigger. The spheres are of
    /// a class of the game.
    pub fn colliders(&mut self) -> Vec<u64> {
        let [.., renderer] = self.engine_classes();
        let collider = self.class("UnityEngine", "Collider", self.word(renderer + 0x58));
        let first = self.word(self.word(ENTRY_OBJECT + 0x20) + 8);
        let (parent, parent_object) = (self.allocate(0x40), self.allocate(0x80));
        self.transforms(&[(parent, parent_object, -1), (first, ENTRY_OBJECT, 0)]);
        let places = self.word(self.word(first + 0x28) + 0x18);
        for (at, values) in [
            (places, [10.0f32, 20.0, -30.0]),
            (places + 0x20, [2.0; 3]),
            (places + 0x30, [1.0, 2.0, -3.0]),
        ] {
            self.put(at, &values.map(f32::to_le_bytes).concat());
        }
        let classes = COLLIDER_KINDS.map(|(kind, name, _)| {
            let class = self.class("UnityEngine", name, collider);
            match kind {
                135 => self.class("Game", "CustomCollider", class),
                _ => class,
            }
        });
        let mut natives = vec![first];
        for version in 0..2 {
            for (class, (kind, ..)) in classes.iter().zip(COLLIDER_KINDS) {
                let index = natives.len() - 1;
                let native = self.collider(ENTRY_OBJECT, *class, version, kind);
                self.put(native + 0x4c, &[(index >> 1 & 1) as u8, (index & 1) as u8]);
                natives.push(native);
            }
        }
        let components = self.allocate(natives.len() * 0x10);
        for (index, native) in natives.iter().enumerate() {
            self.pointer(components + index as u64 * 0x10 + 8, *native);
        }
        self.pointer(ENTRY_OBJECT + 0x20, components);
        self.put(ENTRY_OBJECT + 0x30, &(natives.len() as u32).to_le_bytes());
        // A name is read with what is after it.
        self.allocate(0x200);
        natives.split_off(1)
    }

    /// A native Rigidbody of a GameObject like [`Self::component`], with the code of 6000.0 or 6000.3
    /// and what `Rigidbody::Reset` sets. It has no body in PhysX.
    pub fn rigidbody(&mut self, object: u64, class: u64, version: usize) -> u64 {
        let small = self.component(object, class, 0);
        let native = self.allocate(0x140);
        for offset in [0x18, 0x20, 0x28] {
            self.pointer(native + offset, self.word(small + offset));
        }
        self.pointer(self.managed_of(small) + 0x10, native);
        let table = self.allocate(0xe0);
        self.pointer(native, table);
        self.native_type(table, 54);
        let code = &RIGIDBODY_CODE[version];
        for (slot, text) in [(0x28, code.reset), (0xa8, code.messages)] {
            let function = self.allocate(0x120);
            self.put(function, &[0xcc; 0x120]);
            self.hex_code(function, text, &[]);
            self.pointer(table + slot, function);
        }
        self.put(native + code.mass, &1.0f32.to_le_bytes());
        self.put(native + code.mass + 8, &0.05f32.to_le_bytes());
        self.put(native + code.mass + 0x1c, &[1]);
        native
    }

    /// Gives a native Rigidbody a `PxRigidDynamic` with these velocities, and returns its address.
    pub fn rigid_dynamic(&mut self, native: u64, velocities: [[f32; 3]; 2]) -> u64 {
        let (body, table) = (self.allocate(0x180), self.allocate(0x150));
        self.pointer(body, table);
        for ((slot, field, text), velocity) in VELOCITY_CODE.into_iter().zip(velocities) {
            let getter = self.allocate(0x20);
            self.hex_code(getter, text, &[]);
            self.pointer(table + slot, getter);
            self.put(body + field, &velocity.map(f32::to_le_bytes).concat());
        }
        self.pointer(native + 0x50, body);
        self.pointer(native + 0x58, 0x1000);
        // A name is read with what is after it.
        self.allocate(0x200);
        body
    }

    /// Makes what [`Self::scene`] has one GameObject with two Rigidbodies of each version, the second
    /// of a class of the game.
    pub fn rigidbodies(&mut self) -> Vec<u64> {
        let [.., renderer] = self.engine_classes();
        let rigidbody = self.class("UnityEngine", "Rigidbody", self.word(renderer + 0x58));
        let custom = self.class("Game", "CustomRigidbody", rigidbody);
        let first = self.word(self.word(ENTRY_OBJECT + 0x20) + 8);
        self.transforms(&[(first, ENTRY_OBJECT, -1)]);
        let mut natives = vec![first];
        for version in 0..2 {
            for class in [rigidbody, custom] {
                natives.push(self.rigidbody(ENTRY_OBJECT, class, version));
            }
        }
        let components = self.allocate(natives.len() * 0x10);
        for (index, native) in natives.iter().enumerate() {
            self.pointer(components + index as u64 * 0x10 + 8, *native);
        }
        self.pointer(ENTRY_OBJECT + 0x20, components);
        self.put(ENTRY_OBJECT + 0x30, &(natives.len() as u32).to_le_bytes());
        // A name is read with what is after it.
        self.allocate(0x200);
        natives.split_off(1)
    }

    /// A native Texture2D that is readable, with its data and a managed object. 6000.0 and 6000.3 have
    /// the same code for it. Its format is a `GraphicsFormat` with pixels of this size, and byte `n`
    /// of the data is that of [`texture_byte`].
    pub fn texture(
        &mut self,
        [width, height, mips]: [i32; 3],
        (format, pixel): (i32, u8),
    ) -> Texture {
        let [.., renderer] = self.engine_classes();
        let object = self.word(self.word(renderer + 0x58) + 0x58);
        let base = self.class("UnityEngine", "Texture", object);
        let class = self.class("UnityEngine", "Texture2D", base);
        let native = self.allocate(0x180);
        let (handle, managed) = (self.allocate(8), self.instance(class));
        self.pointer(managed + 0x10, native);
        self.pointer(handle, managed);
        self.pointer(native + 0x18, handle);
        let (table, shared) = (self.allocate(0x190), self.allocate(0x50));
        let shared_table = self.allocate(0x58);
        self.pointer(native, table);
        self.pointer(shared, shared_table);
        self.native_type(table, 28);
        let formats = self.allocate(0x98 * 0x50);
        for (table, code) in [(table, &TEXTURE_CODE[..]), (shared_table, &SHARED_CODE[..])] {
            for (slot, text) in code {
                let function = self.allocate(0x60);
                self.put(function, &[0xcc; 0x60]);
                let calls = [formats + 0x38];
                self.hex_code(function, text, &calls[..text.matches('|').count()]);
                self.pointer(table + slot, function);
            }
        }
        self.put(formats + format as u64 * 0x50, &[pixel, 1, 1]);
        let side = |side: i32, mip: i32| (side >> mip).max(1) as usize;
        let pixels = (0..mips).map(|mip| side(width, mip) * side(height, mip));
        let size = pixels.sum::<usize>() * usize::from(pixel);
        let data = self.allocate(size);
        let bytes: Vec<u8> = (0..size).map(texture_byte).collect();
        self.put(data, &bytes);
        self.put(native + 8, &(-77i32).to_le_bytes());
        self.pointer(native + 0x48, shared);
        for (offset, value) in [
            (0x68, mips),
            (0x118, 2),
            (0x11c, width),
            (0x120, height),
            (0x124, format),
            (0x130, size as i32),
            (0x138, 1),
            (0x13c, 0x100),
        ] {
            self.put(native + offset, &value.to_le_bytes());
        }
        self.pointer(shared + 0x10, data);
        for (offset, value) in [
            (0xc, 1),
            (0x20, size as i32),
            (0x28, size as i32 * 2),
            (0x30, width),
            (0x34, height),
            (0x38, format),
            (0x40, size as i32),
            (0x48, 1),
            (0x4c, mips),
        ] {
            self.put(shared + offset, &value.to_le_bytes());
        }
        // A name is read with what is after it.
        self.allocate(0x200);
        Texture {
            native,
            managed,
            shared,
            data,
            formats,
        }
    }

    /// A native Mesh that is readable, with its data and a managed object. Byte `n` of the vertices,
    /// with the gaps between the streams, is that of [`texture_byte`], and byte `n` of the indices
    /// that of [`index_byte`].
    pub fn mesh(&mut self, shape: &MeshShape) -> Mesh {
        let [.., renderer] = self.engine_classes();
        let object = self.word(self.word(renderer + 0x58) + 0x58);
        let class = self.class("UnityEngine", "Mesh", object);
        let native = self.allocate(0x1b0);
        let (handle, managed) = (self.allocate(8), self.instance(class));
        self.pointer(managed + 0x10, native);
        self.pointer(handle, managed);
        self.pointer(native + 0x18, handle);
        let table = self.allocate(0x98);
        self.pointer(native, table);
        self.native_type(table, 43);

        let formats = self.allocate(0x10);
        self.put(formats, &[4, 2, 1, 1, 2, 2, 1, 1, 2, 2, 4, 4]);
        let player = &mesh_code::PLAYERS[shape.version];
        let functions = player.functions.map(|function| {
            let parts = function.code.iter().map(|(at, bytes)| at + bytes.len());
            let leads = function.leads.iter().map(|(at, _)| at + 4);
            let size = parts.chain(leads).max().unwrap();
            let code = self.allocate(size);
            self.put(code, &vec![0xcc; size]);
            for (at, bytes) in function.code {
                self.put(code + *at as u64, bytes);
            }
            code
        });
        for (code, function) in functions.iter().zip(player.functions) {
            for (at, target) in function.leads {
                let to = match target {
                    mesh_code::Target::Function(index) => functions[*index],
                    mesh_code::Target::Formats => formats,
                };
                let at = code + *at as u64;
                self.put(at, &(to.wrapping_sub(at + 4) as i32).to_le_bytes());
            }
        }
        for (slot, index) in mesh_code::SLOTS {
            self.pointer(table + slot, functions[index]);
        }

        let shared = self.allocate(0x1c8);
        let (mut strides, mut masks) = ([0u32; 4], [0u32; 4]);
        for (index, channel) in shape.channels {
            self.put(shared + 8 + *index as u64 * 4, channel);
            let [stream, _, format, dimension] = *channel;
            let size = self.word(formats + u64::from(format)) as u8;
            strides[usize::from(stream)] += u32::from(size * (dimension & 0xf));
            masks[usize::from(stream)] |= 1 << index;
        }
        let mut size = 0u32;
        for (index, (stride, mask)) in strides.into_iter().zip(masks).enumerate() {
            if stride == 0 {
                continue;
            }
            let offset = size.div_ceil(16) * 16;
            size = offset + stride * shape.vertex_count;
            for (part, value) in [mask, offset, stride].into_iter().enumerate() {
                let at = shared + 0x40 + (index * 12 + part * 4) as u64;
                self.put(at, &value.to_le_bytes());
            }
        }
        let bytes: Vec<u8> = (0..size as usize).map(texture_byte).collect();
        let vertices = self.allocate(bytes.len() + 16);
        self.put(vertices, &bytes);
        let shift = if shape.wide { 2 } else { 1 };
        let index_size = (shape.index_count << shift) as usize;
        let bytes: Vec<u8> = (0..index_size).map(index_byte).collect();
        let indices = self.allocate(bytes.len() + 16);
        self.put(indices, &bytes);
        let submeshes = self.allocate(shape.submeshes.len() * 0x38 + 8);
        for (index, [start, rest @ ..]) in shape.submeshes.iter().enumerate() {
            let at = submeshes + index as u64 * 0x38;
            self.put(at + 0x20, &(start << shift).to_le_bytes());
            for (part, value) in rest.iter().enumerate() {
                self.put(at + 0x24 + part as u64 * 4, &value.to_le_bytes());
            }
        }
        for (offset, value) in [
            (4, 1),
            (0x70, strides.iter().sum()),
            (0x74, masks.iter().fold(0, |all, mask| all | mask)),
            (0x78, shape.vertex_count),
            (0x80, size),
            (0xb8, index_size as u32),
            (0xc8, shape.wide.into()),
            (0xe0, shape.submeshes.len() as u32),
        ] {
            self.put(shared + offset, &value.to_le_bytes());
        }
        self.pointer(shared + 0xa0, vertices);
        self.pointer(shared + 0xa8, indices);
        self.pointer(shared + 0xd0, submeshes);

        self.put(native + 8, &(-431i32).to_le_bytes());
        self.pointer(native + 0x28, shared);
        self.put(native + 0x81, &[1, 1, 1]);
        // The path that data is streamed from is empty.
        self.put(native + 0x1a7, &[0x1f]);
        // A name is read with what is after it.
        self.allocate(0x200);
        Mesh {
            native,
            managed,
            shared,
            vertices,
            indices,
            submeshes,
            formats,
            functions,
        }
    }

    /// The virtual table of the GameObjects of 6000.0 or 6000.3. Its code leads to the manager of
    /// [`Self::scene`], and to `objects` as that of [`Self::camera`] does.
    pub fn game_object_table(&mut self, version: usize, objects: u64) -> u64 {
        let table = self.allocate(0x110);
        self.native_type(table, 1);
        let sizes = [0x40, 0x100, 0x40, 0x100, 0x3a0, 0x90];
        let [awake, update, transfer, components, pointer, lookup] = sizes.map(|size| {
            let code = self.allocate(size);
            self.put(code, &vec![0xcc; size]);
            code
        });
        self.pointer(table + 0x10, awake);
        self.pointer(table + 0x90, transfer);
        for (code, parts) in [
            (awake, camera_code::AWAKE),
            (update, camera_code::UPDATE_NODE),
            (transfer, camera_code::TRANSFER),
            (components, camera_code::TRANSFER_COMPONENTS[version]),
            (pointer, camera_code::TRANSFER_POINTER[version]),
            (lookup, camera_code::LOOKUP),
        ] {
            for (at, text) in parts {
                self.hex_code(code + at, text, &[]);
            }
        }
        for (at, target) in [
            (awake + 0x2c, update),
            (transfer + 0x10, components),
            (components + 0xa7, pointer),
            (pointer + camera_code::LOOKUP_CALLS[version], lookup),
        ] {
            self.relative(at, b"\xe8", target, b"");
        }
        self.relative(update + 0x5e, b"\x48\x8b\x0d", GOM_POINTER, b"");
        self.relative(lookup + 0x1d, b"\x48\x8b\x3d", objects, b"");
        table
    }

    /// Another GameObject with a Transform and a Camera like the one at `like`, which is of this
    /// version. Returns both. Unity knows the Camera as `id`, but no list has the GameObject.
    pub fn camera_object(
        &mut self,
        like: u64,
        version: usize,
        objects: u64,
        id: i32,
        tag: u16,
    ) -> [u64; 2] {
        let object = self.allocate(0x80);
        let table = self.game_object_table(version, objects);
        self.pointer(object, table);
        self.put(object + 8, &(id + 1).to_le_bytes());
        let class = self.word(self.managed_of(like));
        let transform = self.component(object, class, 1);
        let small = self.component(object, class, 1);
        self.transforms(&[(transform, object, -1)]);
        let native = self.allocate(0x800);
        let at = (like - BASE) as usize;
        let bytes = self.0[at..at + 0x800].to_vec();
        self.put(native, &bytes);
        self.put(native + 8, &id.to_le_bytes());
        self.pointer(native + 0x18, self.word(small + 0x18));
        self.pointer(native + 0x20, object);
        self.pointer(self.managed_of(small) + 0x10, native);
        let components = self.allocate(0x20);
        for (at, kind, native) in [
            (components, CAMERA_INDEX - 1, transform),
            (components + 0x10, CAMERA_INDEX, native),
        ] {
            self.put(at, &kind.to_le_bytes());
            self.pointer(at + 8, native);
        }
        self.pointer(object + 0x20, components);
        self.put(object + 0x30, &2u32.to_le_bytes());
        self.put(object + 0x44, &tag.to_le_bytes());
        self.put(object + 0x46, &[1, 1]);
        let name = self.allocate(0x40);
        self.put(name, format!("Camera {id}").as_bytes());
        self.pointer(object + 0x50, name);
        let mut known = self.known_objects(objects);
        known.push((id, native));
        let map = self.object_map(&known);
        self.pointer(objects, map);
        self.allocate(0x200);
        [object, native]
    }

    /// The global that has the map of all objects, once there are [`Self::cameras`].
    pub fn objects_global(&self) -> u64 {
        let follow = |at: u64| (at + 5).wrapping_add_signed((self.word(at + 1) as i32).into());
        let components = follow(self.word(self.word(ENTRY_OBJECT) + 0x90) + 0x10);
        let lookup = follow(follow(components + 0xa7) + camera_code::LOOKUP_CALLS[0]);
        follow(lookup + 0x1f)
    }

    /// All that the map of the global `objects` has.
    pub fn known_objects(&self, objects: u64) -> Vec<(i32, u64)> {
        let map = self.word(objects);
        let (buckets, mask) = (self.word(map), self.word(map + 8) as u32);
        (0..=u64::from(mask / 8))
            .map(|index| buckets + index * 0x18)
            .filter(|bucket| (self.word(*bucket) as u32) < u32::MAX - 1)
            .map(|bucket| (self.word(bucket + 8) as i32, self.word(bucket + 0x10)))
            .collect()
    }

    /// Makes these GameObjects the list that Unity has for the tag `MainCamera`, in this order, and
    /// returns its address. Without any there is no list, and the address is 0.
    pub fn tagged(&mut self, objects: &[u64]) -> u64 {
        let buckets = self.allocate(0x18);
        self.pointer(GOM, buckets);
        self.put(GOM + 8, &0u32.to_le_bytes());
        self.put(buckets, &u32::MAX.to_le_bytes());
        if objects.is_empty() {
            return 0;
        }
        let list = self.allocate(0x10);
        self.put(buckets, &(MAIN_TAG_HASH & !3).to_le_bytes());
        self.put(buckets + 8, &5i32.to_le_bytes());
        self.pointer(buckets + 0x10, list);
        let mut before = list;
        for object in objects {
            let node = object + 0x58;
            self.pointer(before + 8, node);
            self.pointer(node, before);
            self.pointer(node + 0x10, *object);
            before = node;
        }
        self.pointer(before + 8, list);
        self.pointer(list, before);
        list
    }

    /// The managed object of a native component.
    pub fn managed_of(&self, native: u64) -> u64 {
        self.word(self.word(native + 0x18))
    }

    /// Makes native components the Transforms of GameObjects in one new hierarchy. Each is the
    /// component, its GameObject, and the index of its parent here or -1.
    pub fn transforms(&mut self, nodes: &[(u64, u64, i32)]) {
        let hierarchy = self.allocate(0x60);
        // What has changed of each Transform, and the systems that want to know.
        for offset in [0x48, 0x50] {
            let bits = self.allocate(nodes.len() * 8);
            self.pointer(hierarchy + offset, bits);
        }
        let listening = self.word(hierarchy + 0x50);
        for index in 0..nodes.len() as u64 {
            self.pointer(listening + index * 8, 0x200);
        }
        let parents = self.allocate(nodes.len() * 4);
        let pointers = self.allocate(nodes.len() * 8);
        self.counts(hierarchy, nodes.len() as i32);
        self.pointer(hierarchy + 0x20, parents);
        self.pointer(hierarchy + 0x30, pointers);
        // Each is where its parent is.
        let places = self.allocate(nodes.len() * 0x30);
        self.pointer(hierarchy + 0x18, places);
        for index in 0..nodes.len() as u64 {
            for offset in [0x1c, 0x20, 0x24, 0x28] {
                self.put(places + index * 0x30 + offset, &1.0f32.to_le_bytes());
            }
        }
        for (index, &(native, object, parent)) in nodes.iter().enumerate() {
            self.pointer(native + 0x20, object);
            self.pointer(native + 0x28, hierarchy);
            self.put(native + 0x30, &(index as i32).to_le_bytes());
            self.put(parents + index as u64 * 4, &parent.to_le_bytes());
            self.pointer(pointers + index as u64 * 8, native);
        }
    }

    /// Gives a hierarchy `count` Transforms and room for more.
    pub fn counts(&mut self, hierarchy: u64, count: i32) {
        self.put(hierarchy + 0x10, &(count + 3).to_le_bytes());
        self.pointer(hierarchy + 0x28, hierarchy + 0x38);
        self.put(hierarchy + 0x38, &count.to_le_bytes());
    }

    /// Makes what is at `address` a native string: inside if it is short, else somewhere else.
    pub fn native_string(&mut self, address: u64, text: &str) {
        self.put(address, &[0; 0x20]);
        if let Some(unused) = 0x1fusize.checked_sub(text.len()) {
            self.put(address, text.as_bytes());
            self.put(address + 0x1f, &[unused as u8]);
        } else {
            let at = self.text(text);
            self.pointer(address, at);
            self.pointer(address + 0x10, text.len() as u64);
            self.put(address + 0x1f, &[0x40]);
        }
    }

    /// A native scene with this handle, name, path, build index and loading state.
    pub fn unity_scene(
        &mut self,
        handle: i32,
        name: &str,
        path: &str,
        build_index: i32,
        state: i32,
    ) -> u64 {
        let scene = self.allocate(0xa0);
        self.put(scene + 8, &handle.to_le_bytes());
        self.native_string(scene + 0x10, path);
        self.native_string(scene + 0x38, name);
        self.put(scene + 0x98, &build_index.to_le_bytes());
        self.put(scene + 0x9c, &state.to_le_bytes());
        scene
    }

    /// The native Transform of a GameObject that has it as its first component.
    pub fn transform_of(&self, object: u64) -> u64 {
        self.word(self.word(object + 0x20) + 8)
    }

    /// The addresses of the GameObjects in the scene's list.
    pub fn listed(&self) -> Vec<u64> {
        let mut nodes = vec![self.word(GOM + 0x18)];
        while let next @ 1.. = self.word(nodes[nodes.len() - 1] + 8) {
            nodes.push(next);
        }
        nodes.iter().map(|node| self.word(node + 0x10)).collect()
    }

    /// Puts all of [`Self::family`] in a loaded scene, whose path is too long to be inside. Only
    /// `Root` points to it, which is the first of the hierarchy after `family_root_first`.
    pub fn family_scene(&mut self, offset: u64) -> u64 {
        let root = self.family_root_first();
        let scene = self.unity_scene(-1234, "B\u{e4}ttle", FAMILY_SCENE_PATH, 3, 2);
        self.pointer(root + offset, scene);
        scene
    }

    /// Swaps the first two Transforms of [`Self::family`], so that `Root` is the first as in Unity.
    fn family_root_first(&mut self) -> u64 {
        let objects = self.listed();
        let [entry, root] = [0, 1].map(|index| self.transform_of(objects[index]));
        let hierarchy = self.word(root + 0x28);
        let (parents, pointers) = (self.word(hierarchy + 0x20), self.word(hierarchy + 0x30));
        for (index, native, parent) in [(0u64, root, -1i32), (1, entry, 0)] {
            self.put(native + 0x30, &(index as i32).to_le_bytes());
            self.pointer(pointers + index * 8, native);
            self.put(parents + index * 4, &parent.to_le_bytes());
        }
        // `Off` is the other child of `Root`.
        self.put(parents + 8, &0i32.to_le_bytes());
        root
    }

    /// Puts four GameObjects after `ENTRY_OBJECT` in the scene's list, and all in one hierarchy:
    /// `Root`, which is its parent, `Off`, an inactive child of that, `Child`, an active one of
    /// `Off`, and `Stray`, whose parent index is invalid.
    pub fn family(&mut self) {
        let mut nodes = vec![(ENTRY_OBJECT + 0x100, ENTRY_OBJECT, 1)];
        self.put(ENTRY_OBJECT + 0x47, &[0xff]);
        let mut link = GOM + 0x80 + 8;
        for (name, parent, state) in [
            ("Root", -1, [1, 1]),
            ("Off", 1, [0, 0]),
            ("Child", 2, [1, 0xff]),
            ("Stray", 99, [1, 1]),
        ] {
            let node = self.allocate(0x160);
            let [object, native, components] = [0x20, 0xa0, 0x100].map(|offset| node + offset);
            let name = self.text(name);
            for (address, value) in [
                (link, node),
                (node + 0x10, object),
                (object + 0x20, components),
                (object + 0x50, name),
                (components + 8, native),
            ] {
                self.pointer(address, value);
            }
            self.put(object + 0x30, &1u32.to_le_bytes());
            self.put(object + 0x46, &state);
            nodes.push((native, object, parent));
            link = node + 8;
        }
        self.transforms(&nodes);
    }

    /// Gives the scene `count` views instead, each with its own Transform. View `n` has the id
    /// `1000 + n`, the name `unit_n`, and the translation `[n, 2, 3]`.
    pub fn crowd(&mut self, count: u64) {
        const SIZE: u64 = 0x200;
        let entries = BASE + self.0.len() as u64;
        let first = entries + (0x20 + count * 0x18).next_multiple_of(SIZE);
        self.0
            .resize((first + count * SIZE - BASE) as usize, Default::default());
        self.pointer(DICTIONARY + 0x18, entries);
        self.put(DICTIONARY + 0x20, &(count as i32).to_le_bytes());
        for index in 0..count {
            let view = first + index * SIZE;
            let [movement, transform, native, hierarchy, object, trs] =
                [0x30, 0x60, 0x80, 0xc0, 0x100, 0x180].map(|offset| view + offset);
            let (parents, pointers, name) = (trs + 0x30, trs + 0x38, trs + 0x40);
            let entry = entries + 0x20 + index * 0x18;
            let id = 1000 + index as i32;
            self.put(entry, &id.to_le_bytes());
            self.put(entry + 4, &(-1i32).to_le_bytes());
            self.put(entry + 8, &id.to_le_bytes());
            for (address, value) in [
                (entry + 0x10, view),
                (view + 0x20, movement),
                (movement + 0x20, transform),
                (transform + 0x10, native),
                (native + 0x20, object),
                (native + 0x28, hierarchy),
                (object + 0x50, name),
                (hierarchy + 0x18, trs),
                (hierarchy + 0x20, parents),
                (hierarchy + 0x30, pointers),
                (pointers, native),
            ] {
                self.pointer(address, value);
            }
            self.counts(hierarchy, 1);
            self.put(parents, &(-1i32).to_le_bytes());
            self.put(name, format!("unit_{index}\0").as_bytes());
            for (slot, value) in [index as f32, 2.0, 3.0].into_iter().enumerate() {
                self.put(trs + slot as u64 * 4, &value.to_le_bytes());
            }
        }
    }

    /// The address of `size` new zero bytes, aligned to 16, at the end of the memory.
    pub fn allocate(&mut self, size: usize) -> u64 {
        let at = self.0.len().next_multiple_of(16);
        self.0.resize(at + size.next_multiple_of(8), 0);
        BASE + at as u64
    }

    fn text(&mut self, text: &str) -> u64 {
        let at = self.allocate(text.len() + 1);
        self.put(at, text.as_bytes());
        at
    }

    /// An IL2CPP class without fields.
    pub fn class(&mut self, namespace: &str, name: &str, parent: u64) -> u64 {
        let class = self.allocate(0x140);
        let (name, namespace) = (self.text(name), self.text(namespace));
        self.pointer(class + 0x10, name);
        self.pointer(class + 0x18, namespace);
        self.pointer(class + 0x58, parent);
        class
    }

    /// Gives a class `size` zero bytes for its static fields, and returns their address.
    pub fn statics(&mut self, class: u64, size: usize) -> u64 {
        let storage = self.allocate(size);
        self.pointer(class + 0xb8, storage);
        storage
    }

    /// Gives a class an `instance_size`, `element_size` and `native_size`, where the first two are
    /// at these offsets.
    pub fn sizes(
        &mut self,
        class: u64,
        layout: (u64, u64),
        instance: u32,
        element: u32,
        native: i32,
    ) {
        self.put(class + layout.0, &instance.to_le_bytes());
        self.put(class + layout.1, &element.to_le_bytes());
        self.put(class + layout.1 + 4, &native.to_le_bytes());
    }

    /// The class of a `List<T>` of the core library, and its generic instance. `object` is the class
    /// of System.Object, and `element` the address of the type of the elements.
    pub fn list_class(&mut self, object: u64, element: u64) -> (u64, u64) {
        const INT: u32 = 0x08 << 16;
        const ARRAY: u32 = 0x1d << 16;
        let class = self.class("System.Collections.Generic", "List`1", object);
        self.image(class, "mscorlib.dll");
        let generic = self.allocate(0x20);
        self.pointer(generic + 0x18, class);
        self.pointer(class + 0x60, generic);
        self.fields(
            class,
            &[
                ("_defaultCapacity", 0, INT | 0x50, 0),
                ("_items", 0x10, ARRAY, element),
                ("_size", 0x18, INT, 0),
                ("_version", 0x1c, INT, 0),
                ("_syncRoot", 0x20, 0x1c << 16, 0),
                ("s_emptyArray", 0, ARRAY | 0x10, element),
            ],
        );
        (class, generic)
    }

    /// Makes a new image with this name that of a class.
    pub fn image(&mut self, class: u64, name: &str) {
        let (image, name) = (self.allocate(0x10), self.text(name));
        self.pointer(image, name);
        self.pointer(class, image);
    }

    /// A list of a class from `list_class`, and its array, which has these bytes for its elements.
    pub fn list(
        &mut self,
        class: u64,
        element: u64,
        size: i32,
        capacity: u64,
        bytes: &[u8],
    ) -> (u64, u64) {
        let array_class = self.class("", "Item[]", 0);
        self.own_type(array_class, 0x1d << 16, element);
        let array = self.allocate(0x20 + bytes.len());
        self.instance_at(array, array_class);
        self.pointer(array + 0x18, capacity);
        self.put(array + 0x20, bytes);
        let list = self.instance(class);
        self.pointer(list + 0x10, array);
        self.put(list + 0x18, &size.to_le_bytes());
        (list, array)
    }

    /// The class of a `Dictionary<TKey, TValue>` of the core library. `system` has the classes of
    /// System.Object and System.ValueType, `types` the addresses of the types of the keys and the
    /// values, and an entry of `stride` bytes has its value at `value_at`.
    pub fn dictionary_class(
        &mut self,
        system: [u64; 2],
        types: [u64; 2],
        value_at: i32,
        stride: u32,
    ) -> DictionaryClass {
        const INT: u32 = 0x08 << 16;
        const ARRAY: u32 = 0x1d << 16;
        const GENERIC: u32 = 0x15 << 16;
        const VALUE_TYPE: u32 = 0x80 << 24;
        let entry = self.class("", "Entry", system[1]);
        self.image(entry, "mscorlib.dll");
        let entry_generic = self.allocate(0x20);
        self.pointer(entry_generic + 0x18, entry);
        self.pointer(entry + 0x60, entry_generic);
        self.fields(
            entry,
            &[
                ("hashCode", 0x10, INT, 0),
                ("next", 0x14, INT, 0),
                ("key", 0x18, 0, 0),
                ("value", 0x10 + value_at, 0, 0),
            ],
        );
        for (index, ty) in [2, 3].into_iter().zip(types) {
            self.field_type(entry, index, ty);
        }
        let entry_type = self.own_type(entry, GENERIC | VALUE_TYPE, entry_generic);

        let class = self.class("System.Collections.Generic", "Dictionary`2", system[0]);
        self.image(class, "mscorlib.dll");
        let generic = self.allocate(0x20);
        self.pointer(generic + 0x18, class);
        self.pointer(class + 0x60, generic);
        self.fields(
            class,
            &[
                ("_buckets", 0x10, ARRAY, 0),
                ("_entries", 0x18, ARRAY, entry_type),
                ("_count", 0x20, INT, 0),
                ("_freeList", 0x24, INT, 0),
                ("_freeCount", 0x28, INT, 0),
                ("_version", 0x2c, INT, 0),
                ("_comparer", 0x30, 0x1c << 16, 0),
            ],
        );
        for class in system {
            self.sizes(class, DICTIONARY_SIZES, 0x10, 0, 0);
        }
        self.sizes(entry, DICTIONARY_SIZES, 0x10 + stride, 0, 0);
        DictionaryClass {
            class,
            generic,
            entry,
            stride,
        }
    }

    /// A dictionary with this count, free count and start of the free list, and its array, which
    /// has these bytes for its entries.
    pub fn dictionary(
        &mut self,
        class: &DictionaryClass,
        counts: [i32; 3],
        capacity: u64,
        bytes: &[u8],
    ) -> (u64, u64) {
        let array_class = self.class("", "Entry[]", 0);
        self.own_type(array_class, 0x1d << 16, class.entry + 0x20);
        self.sizes(array_class, DICTIONARY_SIZES, 0x20, class.stride, -1);
        let array = self.allocate(0x20 + bytes.len());
        self.instance_at(array, array_class);
        self.pointer(array + 0x18, capacity);
        self.put(array + 0x20, bytes);
        let dictionary = self.instance(class.class);
        self.pointer(dictionary + 0x18, array);
        for (offset, count) in [0x20, 0x28, 0x24].into_iter().zip(counts) {
            self.put(dictionary + offset, &count.to_le_bytes());
        }
        (dictionary, array)
    }

    /// The base and the size of GameAssembly.dll.
    pub fn game_assembly(&self) -> Option<(u64, u64)> {
        let (base, size) = (self.word(GAME_ASSEMBLY), self.word(GAME_ASSEMBLY + 8));
        (base != 0).then_some((base, size))
    }

    /// `size` new zero bytes at the start of a page.
    pub fn allocate_page(&mut self, size: usize) -> u64 {
        self.0.resize(self.0.len().next_multiple_of(0x1000), 0);
        self.allocate(size)
    }

    /// Loads GameAssembly.dll, with metadata of this many type definitions and no loaded class.
    pub fn metadata(&mut self, slots: u64) -> Metadata {
        let module = self.allocate_page(0x2000);
        let header = self.allocate_page(0x1000);
        let size = slots as usize * 0x58;
        let definitions = self.allocate_page(size.next_multiple_of(0x1000));
        let table = self.allocate_page(0xff0 + slots as usize * 8) + 0xff0;
        let pointers = module + 0x1800;
        self.pointer(GAME_ASSEMBLY, module);
        self.pointer(GAME_ASSEMBLY + 8, 0x2000);

        // One section that can only be read, and a writable one at 0x1000.
        self.put(module, b"MZ");
        self.put(module + 0x3c, &0x80u32.to_le_bytes());
        self.put(module + 0x80, b"PE\0\0");
        self.put(module + 0x86, &2u16.to_le_bytes());
        self.put(module + 0x94, &0xf0u16.to_le_bytes());
        for (index, flags) in [(0, 0x4000_0040u32), (1, 0xc000_0040)] {
            let section = module + 0x188 + index * 40;
            self.put(section + 8, &0x1000u32.to_le_bytes());
            self.put(section + 12, &(index as u32 * 0x1000).to_le_bytes());
            self.put(section + 36, &flags.to_le_bytes());
        }
        self.pointer(pointers, header);
        self.pointer(pointers + 8, table);

        self.put(header, &0xfab1_1bafu32.to_le_bytes());
        self.put(header + 4, &29u32.to_le_bytes());
        self.put(
            header + 0xa0,
            &((definitions - header) as u32).to_le_bytes(),
        );
        self.put(header + 0xa4, &(size as u32).to_le_bytes());
        Metadata {
            module,
            pointers,
            header,
            definitions,
            table,
            slots,
        }
    }

    /// Makes `class` the loaded one of a definition, with these bits for its type. Returns the
    /// handle of the definition.
    pub fn load(&mut self, metadata: &Metadata, slot: u64, class: u64, bits: u32) -> u64 {
        let handle = metadata.handle(slot);
        self.own_type(class, bits, handle);
        self.image(class, "Assembly-CSharp.dll");
        self.pointer(metadata.slot(slot), class);
        handle
    }

    /// An object of this class.
    pub fn instance(&mut self, class: u64) -> u64 {
        let object = self.allocate(0x80);
        self.instance_at(object, class)
    }

    /// Makes what is at `object` an object of this class.
    pub fn instance_at(&mut self, object: u64, class: u64) -> u64 {
        self.pointer(object, class);
        object
    }

    /// An `Il2CppType` with these attribute, type code and flag bits.
    pub fn managed_type(&mut self, bits: u32, data: u64) -> u64 {
        let ty = self.allocate(0x10);
        self.pointer(ty, data);
        self.put(ty + 8, &bits.to_le_bytes());
        ty
    }

    /// Embeds the by-value and by-reference types of a class in it, as IL2CPP does, and its pointer
    /// to itself. Returns the address of the by-value type.
    pub fn own_type(&mut self, class: u64, bits: u32, data: u64) -> u64 {
        for (offset, flags) in [(0x20, 0), (0x30, 0x20 << 24)] {
            self.pointer(class + offset, data);
            self.put(class + offset + 8, &(bits | flags).to_le_bytes());
        }
        self.pointer(class + 0x78, class);
        class + 0x20
    }

    /// Makes `ty` the type of a field of this class.
    pub fn field_type(&mut self, class: u64, index: u64, ty: u64) {
        let field = self.field_array(class) + index * 0x28;
        self.pointer(field + 8, ty);
    }

    /// Gives a class these fields: name, offset, and the bits and data of the type.
    pub fn fields(&mut self, class: u64, fields: &[(&str, i32, u32, u64)]) {
        let array = self.allocate(fields.len() * 0x28);
        self.pointer(class + 0x80, array);
        self.put(class + 0x11a, &(fields.len() as u16).to_le_bytes());
        for (index, &(name, offset, bits, data)) in fields.iter().enumerate() {
            let field = array + index as u64 * 0x28;
            let (name, ty) = (self.text(name), self.managed_type(bits, data));
            self.pointer(field, name);
            self.pointer(field + 8, ty);
            self.pointer(field + 0x10, class);
            self.put(field + 0x18, &offset.to_le_bytes());
        }
    }

    pub fn field_array(&self, class: u64) -> u64 {
        self.word(class + 0x80)
    }

    pub fn word(&self, address: u64) -> u64 {
        let at = (address - BASE) as usize;
        u64::from_le_bytes(self.0[at..at + 8].try_into().unwrap())
    }

    pub fn put(&mut self, address: u64, bytes: &[u8]) {
        let at = (address - BASE) as usize;
        self.0[at..at + bytes.len()].copy_from_slice(bytes);
    }

    pub fn pointer(&mut self, address: u64, value: u64) {
        self.put(address, &value.to_le_bytes());
    }

    pub fn hierarchy(&mut self) {
        self.pointer(NATIVE + 0x28, HIERARCHY);
        self.put(NATIVE + 0x30, &0i32.to_le_bytes());
        self.counts(HIERARCHY, 2);
        self.pointer(HIERARCHY + 0x18, TRANSFORMS);
        self.pointer(HIERARCHY + 0x20, PARENTS);
        self.pointer(HIERARCHY + 0x30, POINTERS);
        self.put(PARENTS, &(-1i32).to_le_bytes());
        self.put(PARENTS + 4, &0i32.to_le_bytes());
        self.pointer(POINTERS, NATIVE);
        self.pointer(POINTERS + 8, NATIVE);
        self.pointer(NATIVE + 0x20, OBJECT);
        self.pointer(OBJECT + 0x50, NAME);
        self.put(NAME, b"M_head_1_jnt\0");
        let mut trs = [0u8; 48];
        for (offset, value) in [
            (0, 1.0f32),
            (4, 2.0),
            (8, 3.0),
            (24, 1.0),
            (28, 1.0),
            (32, 1.0),
            (36, 1.0),
        ] {
            trs[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        self.put(TRANSFORMS, &trs);
    }
}
