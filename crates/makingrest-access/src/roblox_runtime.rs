//! Generation-safe Character/RootPart and camera reads through an explicit Roblox layout.
//! No retail addresses or rig names are built in. The parent chain must reach the DataModel,
//! and the generation must be unchanged while pointers and matrices are read.

use crate::roots::{MemoryAccess, module_rva};
use makingrest_wbcore::{TypedFailure, WbResult};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RobloxLayout {
    module: String,
    data_model_rva: u64,
    local_player_rva: u64,
    current_camera_rva: u64,
    generation_rva: u64,
    character_offset: u64,
    humanoid_offset: u64,
    root_part_offset: u64,
    parent_offset: u64,
    class_offset: u64,
    cframe_offset: u64,
}

impl RobloxLayout {
    pub fn parse(text: &str) -> WbResult<Self> {
        let found: Self = serde_json::from_str(text).map_err(|e| {
            TypedFailure::new(
                "RobloxLayoutInvalid",
                format!("the Roblox layout does not parse: {e}"),
                "pass the explicit Roblox layout JSON",
            )
        })?;
        if found.module.trim().is_empty() {
            return Err(TypedFailure::new(
                "RobloxLayoutInvalid",
                "the Roblox module is empty",
                "pass the module name in the layout",
            ));
        }
        Ok(found)
    }

    fn address(&self, root: &dyn MemoryAccess, rva: u64) -> WbResult<u64> {
        module_rva(&root.modules()?, &self.module, rva)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RobloxCharacter {
    pub address: u64,
    pub root_part: u64,
    pub rig: String,
    pub matrix: [f32; 16],
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RobloxCamera {
    pub address: u64,
    pub matrix: [f32; 16],
    pub generation: u64,
}

pub fn roblox_minidump_unsupported() -> TypedFailure {
    TypedFailure::new(
        "RobloxMinidumpUnsupported",
        "Roblox runtime objects are not read from a minidump",
        "read the running target with --root process or --root dma",
    )
}

fn pointer(root: &dyn MemoryAccess, at: u64) -> WbResult<u64> {
    Ok(u64::from_le_bytes(
        root.read_exact(at, 8)?.try_into().unwrap(),
    ))
}

fn generation(root: &dyn MemoryAccess, at: u64) -> WbResult<u64> {
    pointer(root, at)
}

fn matrix(root: &dyn MemoryAccess, at: u64) -> WbResult<[f32; 16]> {
    let bytes = root.read_exact(at, 64)?;
    let mut out = [0.0; 16];
    for (n, value) in out.iter_mut().enumerate() {
        *value = f32::from_le_bytes(bytes[n * 4..n * 4 + 4].try_into().unwrap());
        if !value.is_finite() {
            return Err(TypedFailure::new(
                "RobloxMatrixInvalid",
                "a CFrame contains a number that is not finite",
                "read the current transform again",
            ));
        }
    }
    Ok(out)
}

fn attached(
    root: &dyn MemoryAccess,
    layout: &RobloxLayout,
    mut at: u64,
    model: u64,
    data_model: u64,
) -> WbResult<()> {
    let mut model_found = false;
    for _ in 0..64 {
        if at == model {
            model_found = true;
        }
        if at == data_model {
            if model_found {
                return Ok(());
            }
            break;
        }
        if at == 0 {
            break;
        }
        at = pointer(
            root,
            at.checked_add(layout.parent_offset).ok_or_else(|| {
                TypedFailure::new(
                    "RobloxDetached",
                    "the parent address overflows",
                    "find the current Character again",
                )
            })?,
        )?;
    }
    Err(TypedFailure::new(
        "RobloxDetached",
        "the Character or RootPart is not attached to the DataModel",
        "find the current Character and Humanoid.RootPart again",
    ))
}

pub fn read_roblox_character(
    root: &dyn MemoryAccess,
    layout: &RobloxLayout,
) -> WbResult<RobloxCharacter> {
    if root.info().kind == "minidump" {
        return Err(roblox_minidump_unsupported());
    }
    let generation_at = layout.address(root, layout.generation_rva)?;
    let before = generation(root, generation_at)?;
    let player = pointer(root, layout.address(root, layout.local_player_rva)?)?;
    let character = pointer(
        root,
        player.checked_add(layout.character_offset).ok_or_else(|| {
            TypedFailure::new(
                "RobloxDetached",
                "the Character address overflows",
                "find the current Player.Character again",
            )
        })?,
    )?;
    let humanoid = pointer(
        root,
        character
            .checked_add(layout.humanoid_offset)
            .ok_or_else(|| {
                TypedFailure::new(
                    "RobloxDetached",
                    "the Humanoid address overflows",
                    "find the current Humanoid again",
                )
            })?,
    )?;
    let root_part = pointer(
        root,
        humanoid
            .checked_add(layout.root_part_offset)
            .ok_or_else(|| {
                TypedFailure::new(
                    "RobloxDetached",
                    "the RootPart address overflows",
                    "find the current Humanoid.RootPart again",
                )
            })?,
    )?;
    let class = u32::from_le_bytes(
        root.read_exact(
            character.checked_add(layout.class_offset).ok_or_else(|| {
                TypedFailure::new(
                    "RobloxDetached",
                    "the class address overflows",
                    "find the current Character again",
                )
            })?,
            4,
        )?
        .try_into()
        .unwrap(),
    );
    let rig = match class {
        6 => "R6",
        15 => "R15",
        other => {
            return Err(TypedFailure::new(
                "RobloxRigUnsupported",
                format!("the Character has class/rig {other}, not R6 or R15"),
                "use an R6 or R15 Character",
            ));
        }
    };
    let data_model = layout.address(root, layout.data_model_rva)?;
    attached(root, layout, character, character, data_model)?;
    attached(root, layout, root_part, character, data_model)?;
    let transform = matrix(
        root,
        root_part.checked_add(layout.cframe_offset).ok_or_else(|| {
            TypedFailure::new(
                "RobloxMatrixInvalid",
                "the CFrame address overflows",
                "find the current RootPart again",
            )
        })?,
    )?;
    let after = generation(root, generation_at)?;
    if before != after {
        return Err(TypedFailure::new(
            "RobloxStaleGeneration",
            "the DataModel generation changed while the Character was read",
            "read the new Character after respawn or detachment",
        ));
    }
    Ok(RobloxCharacter {
        address: character,
        root_part,
        rig: rig.into(),
        matrix: transform,
        generation: before,
    })
}

pub fn read_roblox_camera(
    root: &dyn MemoryAccess,
    layout: &RobloxLayout,
) -> WbResult<RobloxCamera> {
    if root.info().kind == "minidump" {
        return Err(roblox_minidump_unsupported());
    }
    let generation_at = layout.address(root, layout.generation_rva)?;
    let before = generation(root, generation_at)?;
    let camera = pointer(root, layout.address(root, layout.current_camera_rva)?)?;
    let transform = matrix(
        root,
        camera.checked_add(layout.cframe_offset).ok_or_else(|| {
            TypedFailure::new(
                "RobloxMatrixInvalid",
                "the camera CFrame address overflows",
                "find Workspace.CurrentCamera again",
            )
        })?,
    )?;
    let after = generation(root, generation_at)?;
    if before != after {
        return Err(TypedFailure::new(
            "RobloxStaleGeneration",
            "the DataModel generation changed while CurrentCamera was read",
            "read the current rendered camera again",
        ));
    }
    Ok(RobloxCamera {
        address: camera,
        matrix: transform,
        generation: before,
    })
}
