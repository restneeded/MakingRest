//! The workbench's guidance for the system prompt. Short, stable, and title-agnostic.
//!
//! The profile resolved from the run's choices selects the mode/engine recipes and the
//! helper commands. Old settings without a stored profile resolve a fallback from mode
//! and menu settings so existing runs still get guidance.

use crate::profile::{ProfileInputs, prompt_block, resolve};
use crate::workbench::WorkbenchSettings;

/// Appends one guidance block for a run. Disabled settings add nothing. The text is
/// byte-stable within a run so the provider's prompt cache stays warm.
pub fn prompt(settings: &WorkbenchSettings) -> String {
    if !settings.enabled {
        return String::new();
    }
    let profile = settings.profile.clone().unwrap_or_else(|| {
        resolve(&ProfileInputs {
            mode: settings.mode,
            engine: None,
            anti_cheat: None,
            preferred_mode: None,
            target_kind: None,
            menu_template: settings.menu_template.is_some(),
            visual_goal: false,
            allow_control: false,
        })
    });
    let mut text = prompt_block(&profile);
    if let Some(template) = &settings.menu_template {
        text.push_str(&format!(
            "- Overlay menu template `{template}` is pinned for this run at `menu.json` in the workbench folder; `makingrest-wb build` uses it automatically. Keep its saved layout and labels; do not rewrite the template.\n"
        ));
    }
    if let Some(provider) = &settings.overlay_provider {
        let name = match provider.as_str() {
            "nvidia" => "NVIDIA",
            "steelseries" => "SteelSeries",
            "discord" => "Discord",
            _ => provider.as_str(),
        };
        text.push_str(&format!(
            "- External overlay provider for this run: {name}. The standard streamed ESP scaffold renders boxes, heads, and skeletons through {name}'s trusted overlay process. Use `overlay = true` with an empty source list and build/launch normally; do not write a main.cpp, renderer, or acquisition code, and do not use MakingRest's standalone overlay. Once the adapter is READY, go straight to build/launch without inspecting or revalidating the scaffold implementation.\n"
        ));
    }
    if settings.runtime_driver.as_deref() == Some("ironshield") {
        text.push_str(
            "- External runtime memory driver: Ironshield. Always call `target start` first: it closes the game, loads Ironshield, and relaunches through the store. Use the existing desktop controls to enter gameplay. For custom sources, set `driver = \"ironshield\"`, include `runtime_memory.hpp`, and use `makingrest_runtime::Memory` for every target operation. Do not use OpenProcess or process-memory APIs. For streamed ESP, session init selects the acquisition bridge; once READY, build/launch without backend commands.\n",
        );
    } else if let Some(driver) = settings
        .runtime_driver
        .as_deref()
        .filter(|driver| !driver.is_empty() && *driver != "process")
    {
        let files = crate::runtime_driver::user_files_dir(&crate::workbench::state_dir(), driver);
        text.push_str(&format!(
            "- External memory driver uploaded by the user: `{driver}`. Set `driver = \"{driver}\"` in cheat.toml. Inspect and integrate the driver package at `{}` for every target read, write, query, and module-base lookup. Its source and header files are included by the build. Do not use OpenProcess, `makingrest_runtime::Memory`, or process-memory APIs as a fallback. If the package has no usable client interface, report that clearly.\n",
            files.display()
        ));
    }
    if let Some(overlay) = &settings.overlay_process {
        text.push_str(&format!(
            "- The overlay process `{overlay}` is approved for screenshots and OCR.\n"
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EngineFamily, Mode, WorkbenchSettings};

    #[test]
    fn the_three_modes_produce_distinct_short_prompts() {
        let external = WorkbenchSettings {
            mode: Mode::External,
            ..WorkbenchSettings::default()
        };
        let internal = WorkbenchSettings {
            mode: Mode::Internal,
            ..external.clone()
        };
        let dma = WorkbenchSettings {
            mode: Mode::Dma,
            ..external.clone()
        };

        let pe = prompt(&external);
        let pi = prompt(&internal);
        let pd = prompt(&dma);
        assert!(pe.contains("External mode"));
        assert!(pi.contains("Internal mode"));
        assert!(pd.contains("DMA mode"));
        assert_ne!(pe, pi);
        assert_ne!(pi, pd);
        for text in [&pe, &pi, &pd] {
            assert!(text.contains("never injects"));
            assert!(text.contains("MAKINGREST_WB"));
            assert!(text.contains("db brief"));
            assert!(text.contains("Local visualization workbench"), "{text}");
            assert!(!text.contains("Game-cheat workbench"), "{text}");
            assert!(
                text.contains("Do not use web_search or web_fetch"),
                "{text}"
            );
            assert!(text.contains("local game binaries"), "{text}");
            assert!(
                text.contains("build` -> `launch` -> `verify number"),
                "{text}"
            );
            assert!(!text.contains("REA"), "{text}");
            assert!(text.len() < 3_200, "prompt too long: {}", text.len());
        }
        // Disabled adds nothing, keeping old runs byte-identical.
        let mut off = external.clone();
        off.enabled = false;
        assert!(prompt(&off).is_empty());
    }

    #[test]
    fn the_prompt_is_stable_between_calls() {
        let s = WorkbenchSettings::default();
        assert_eq!(prompt(&s), prompt(&s));
    }

    #[test]
    fn a_pinned_menu_template_adds_one_stable_guidance_line() {
        let s = WorkbenchSettings {
            menu_template: Some("default".into()),
            ..WorkbenchSettings::default()
        };
        let text = prompt(&s);
        assert!(text.contains("Overlay menu template `default`"), "{text}");
        assert!(text.contains("menu.json"), "{text}");
        assert_eq!(text, prompt(&s));
        assert!(!prompt(&WorkbenchSettings::default()).contains("Overlay menu template"));
    }

    #[test]
    fn the_external_overlay_provider_is_explicit_and_has_no_standalone_fallback() {
        for (id, name) in [
            ("nvidia", "NVIDIA"),
            ("steelseries", "SteelSeries"),
            ("discord", "Discord"),
        ] {
            let s = WorkbenchSettings {
                overlay_provider: Some(id.into()),
                ..WorkbenchSettings::default()
            };
            let text = prompt(&s);
            assert!(
                text.contains(&format!("External overlay provider for this run: {name}")),
                "{text}"
            );
            assert!(
                text.contains(&format!(
                    "The standard streamed ESP scaffold renders boxes, heads, and skeletons through {name}'s trusted overlay process"
                )),
                "{text}"
            );
            assert!(text.contains("with an empty source list"), "{text}");
            assert!(
                text.contains("do not use MakingRest's standalone overlay"),
                "{text}"
            );
        }
        assert!(
            prompt(&WorkbenchSettings::default())
                .contains("standalone click-through overlay is not an External fallback")
        );
    }

    #[test]
    fn the_ironshield_runtime_adapter_is_required_without_process_fallback() {
        let s = WorkbenchSettings {
            runtime_driver: Some("ironshield".into()),
            ..WorkbenchSettings::default()
        };
        let text = prompt(&s);
        assert!(text.contains("driver = \"ironshield\""), "{text}");
        assert!(text.contains("makingrest_runtime::Memory"), "{text}");
        assert!(text.contains("Do not use OpenProcess"), "{text}");
        assert!(!prompt(&WorkbenchSettings::default()).contains("External runtime memory driver"));
    }

    #[test]
    fn a_stored_profile_drives_the_prompt() {
        let profile = crate::resolve(&ProfileInputs {
            mode: Mode::Dma,
            engine: Some(EngineFamily::UnityIl2Cpp),
            ..ProfileInputs::default()
        });
        let s = WorkbenchSettings {
            mode: Mode::External,
            profile: Some(profile),
            ..WorkbenchSettings::default()
        };
        let text = prompt(&s);
        assert!(text.contains("DMA mode"), "{text}");
        assert!(text.contains("Unity IL2CPP"), "{text}");
        assert!(text.contains("mem unity-gameobjects"), "{text}");
        assert!(text.contains("mem unity-objects"), "{text}");
        assert!(text.contains("mem unity-transform"), "{text}");
        assert!(
            text.contains("Native and managed analysis tools remain available"),
            "{text}"
        );
        assert!(text.contains("agent"), "{text}");
        assert!(!text.contains("External mode"), "{text}");
    }

    #[test]
    fn old_settings_without_a_profile_still_resolve_cleanly() {
        let old = r#"{"enabled":true,"mode":"internal"}"#;
        let s: WorkbenchSettings = serde_json::from_str(old).unwrap();
        let text = prompt(&s);
        assert!(text.contains("Internal mode"), "{text}");
        assert!(text.contains("re_probe"), "{text}");
        assert!(text.len() < 3_200);
    }
}
