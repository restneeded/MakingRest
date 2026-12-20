//! The workbench's guidance for the system prompt. Short, stable, and title-agnostic.

use crate::mode::Mode;
use crate::workbench::WorkbenchSettings;

/// Appends one guidance block for a run. Disabled settings add nothing. The text is
/// byte-stable within a run so the provider's prompt cache stays warm.
pub fn prompt(settings: &WorkbenchSettings) -> String {
    if !settings.enabled {
        return String::new();
    }
    let mut text = String::from(
        "Game-cheat workbench. The harness reads targets, analyses binaries, dumps engine classes, compiles, launches the result, and shows the screen; the harness never injects, hooks, or runs inside the game.\n\
         - Use the helper through `$env:MAKINGREST_WB` (never look for tools on PATH). Start with `target probe --json`, then `session init` and `db brief`.\n\
         - Cheat Engine is the scanner and trace bridge: drive the hidden `makingrest-ce.exe` through `$env:MAKINGREST_WB ce script` / `mem ...`. If an open CE blocks the game, set `[cheat_engine] lifecycle = \"short-lived\"`.\n\
         - Save every address, signature, struct, and field with its source through the helper; a fact without a source is not knowledge.\n\
         - Read by module+RVA where possible so ASLR and relaunches resolve the same place. Use `mem ptr` for pointer chains and `mem struct` for a layout instead of guessing offsets.\n\
         - Verify numeric results with `makingrest-wb verify number` (it polls the screen), and revert through the configured action if the check fails.\n",
    );
    text.push_str("- ");
    text.push_str(settings.mode.guidance());
    text.push('\n');
    if settings.mode == Mode::External {
        text.push_str("- External build: `makingrest-wb build` -> EXE, then `launch`; an overlay is a separate click-through (`WS_EX_TRANSPARENT`) or `WS_EX_NOACTIVATE` window.\n");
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
    use crate::{Mode, WorkbenchSettings};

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
            assert!(text.len() < 2_600, "prompt too long: {}", text.len());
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
}
