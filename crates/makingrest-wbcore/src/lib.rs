//! Shared types for the game-cheat workbench.
//!
//! Nothing here names a game or a title. Engine family and anti-cheat class are separate
//! axes; facts about a binary live in the binary DB keyed by its SHA-256. The harness
//! never injects, hooks, or runs inside the game: these types describe what the harness
//! read, where it read it, and how sure it is.

pub mod address;
pub mod error;
pub mod ids;
pub mod menu;
pub mod mode;
pub mod profile;
pub mod prompt;
pub mod provider;
pub mod runtime_driver;
pub mod session;
pub mod source;
pub mod taxonomy;
pub mod workbench;

pub use address::{AddressRef, PointerPath, parse_hex};
pub use error::{TypedFailure, WbResult, now_ms};
pub use ids::{BinaryId, FieldId, ModuleId, Rva, SignatureId, StructId, Va, ValueType};
pub use menu::{
    BrokenMenuTemplate, DEFAULT_TEMPLATE_ID, Diagnostic, MENU_SCHEMA, MenuAlign, MenuCanvas,
    MenuCondition, MenuPage, MenuStyle, MenuTemplate, MenuTemplateList, MenuWidget, MenuWidgetKind,
    Severity,
};
pub use mode::Mode;
pub use profile::{
    ALL_RE_TOOLS, Capability, PROFILE_SCHEMA, ProfileGroup, ProfileInputs, ProfileItem,
    ProfileView, TargetKindHint, ToolProfile, prompt_block, resolve, suggested_mode, update_note,
    view,
};
pub use prompt::prompt;
pub use provider::{
    AttemptOutcome, AttemptStage, BridgeConfig, ProviderAttempt, ProviderId, ProviderStatus,
};
pub use runtime_driver::{
    BrokenRuntimeDriver, RUNTIME_DRIVER_SCHEMA, RuntimeDriver, UserRuntimeDriver,
    UserRuntimeDriverList,
};
pub use session::{BinaryInfo, ProcessInfo, SESSION_SCHEMA, TargetProvider, WorkbenchSession};
pub use source::{Provenance, Source};
pub use taxonomy::{AdminStatus, AntiCheatClass, Confidence, EngineFamily, Fact, FactStatus};
pub use workbench::{WorkbenchSettings, binary_db_path, session_path, state_dir, workbench_dir};
