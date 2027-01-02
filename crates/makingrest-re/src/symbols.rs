//! Names the managed methods behind the native frames of an IL2CPP game, from the map that
//! `makingrest-wb dump game` left. A frame is named only from a map of the very library that
//! crashed, and when several methods have the code, all are given and none is chosen.

use crate::clip;
use crate::crash::Site;
use crate::recovered::LIBRARY;
use makingrest_dump::il2cpp::recovered::{CodeIndex, RecoveredMap};
use makingrest_static::PeFile;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Most methods named in one line or one short answer when several have the code.
const SHOWN: usize = 4;

/// Whether a crashed module is the library that holds a game's managed code.
pub fn is_library(site: &Site) -> bool {
    site.name.eq_ignore_ascii_case(LIBRARY)
}

/// Why frames stay native.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Native {
    /// Stable and machine readable, such as `different_build`.
    pub status: &'static str,
    pub reason: String,
}

impl Native {
    pub fn new(status: &'static str, reason: impl Into<String>) -> Self {
        Self {
            status,
            reason: reason.into(),
        }
    }
}

/// Checks that a local library is the build that crashed.
pub(crate) fn same_build(library: &Path, crashed: &Site) -> Result<(), Native> {
    if crashed.timestamp == 0 || crashed.size == 0 {
        return Err(Native::new(
            "unverified_build",
            format!(
                "the timestamp and size of the crashed {LIBRARY} are not known, so no local copy can be checked against it"
            ),
        ));
    }
    let pe = PeFile::open(library).map_err(|e| {
        Native::new(
            "missing_library",
            format!("{} is not a readable PE file: {e}", library.display()),
        )
    })?;
    if (pe.timestamp, pe.size_of_image) != (crashed.timestamp, crashed.size) {
        return Err(Native::new(
            "different_build",
            format!(
                "{} has timestamp {:08x} and size {:#x}, but the crashed module had {:08x} and {:#x}",
                library.display(),
                pe.timestamp,
                pe.size_of_image,
                crashed.timestamp,
                crashed.size
            ),
        ));
    }
    Ok(())
}

/// The methods of one game library by address.
#[derive(Debug, Clone)]
pub struct ManagedSymbols {
    map: Arc<RecoveredMap>,
    index: CodeIndex,
    source: PathBuf,
}

impl ManagedSymbols {
    pub(crate) fn new(map: Arc<RecoveredMap>, source: PathBuf) -> Self {
        Self {
            index: map.code_index(),
            map,
            source,
        }
    }

    /// The methods whose code contains `rva`. For a caller's frame, give an address inside
    /// its call instruction, as the stack walker does: the return address can already be in
    /// the next method.
    pub fn at(&self, rva: u64) -> Option<ManagedFrame> {
        let methods: Vec<ManagedMethod> = self
            .index
            .containing(rva)
            .filter_map(|at| {
                let method = self.map.methods.get(at)?;
                let start = method.native_rva?;
                Some(ManagedMethod {
                    name: format!("{}.{}", method.class, method.name),
                    signature: method.signature.clone(),
                    assembly: method.assembly.clone(),
                    original_token: method.original_token,
                    rva: start,
                    length: method.native_length,
                    offset: rva.checked_sub(start)?,
                })
            })
            .collect();
        (!methods.is_empty()).then_some(ManagedFrame { methods })
    }
}

/// What is said of the library's frames as a whole.
pub(crate) fn status_json(symbols: &Result<ManagedSymbols, Native>) -> Value {
    match symbols {
        Ok(symbols) => json!({"used": true, "map": symbols.source}),
        Err(why) => json!({"used": false, "status": why.status, "reason": why.reason}),
    }
}

/// A managed method with the code of a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedMethod {
    /// `Namespace.Type.Method`.
    pub name: String,
    pub signature: String,
    pub assembly: String,
    /// The token in the game's metadata.
    pub original_token: Option<u32>,
    /// Where the method starts.
    pub rva: u64,
    pub length: Option<u64>,
    /// How far into it the frame is.
    pub offset: u64,
}

impl ManagedMethod {
    /// `Game.Player.Update+0x1c`.
    pub fn label(&self) -> String {
        format!("{}+{:#x}", clip(&self.name, 120), self.offset)
    }

    fn to_json(&self) -> Value {
        json!({
            "method": self.label(),
            "signature": self.signature,
            "assembly": self.assembly,
            "token": self.original_token.map(|t| format!("{t:#010x}")),
            "rva": format!("{:#x}", self.rva),
            "length": self.length,
        })
    }
}

/// The managed side of a native frame: every method it can be in, and at least one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedFrame {
    methods: Vec<ManagedMethod>,
}

impl ManagedFrame {
    pub fn methods(&self) -> &[ManagedMethod] {
        &self.methods
    }

    /// The method, when only one has the code.
    pub fn certain(&self) -> Option<&ManagedMethod> {
        match &self.methods[..] {
            [one] => Some(one),
            _ => None,
        }
    }

    /// `Game.Player.Update+0x1c`, or `ambiguous(2): A.Dispose+0x1 | B.OnDisable+0x1`.
    pub fn label(&self) -> String {
        if let Some(one) = self.certain() {
            return one.label();
        }
        let shown: Vec<String> = self
            .methods
            .iter()
            .take(SHOWN)
            .map(ManagedMethod::label)
            .collect();
        let more = match self.methods.len().saturating_sub(SHOWN) {
            0 => String::new(),
            more => format!(" | {more} more"),
        };
        format!(
            "ambiguous({}): {}{more}",
            self.methods.len(),
            shown.join(" | ")
        )
    }

    /// The methods for an answer, which names only the first when there are many.
    pub fn to_json(&self) -> Value {
        self.json_of(SHOWN)
    }

    /// Every method, for the full record.
    pub(crate) fn full_json(&self) -> Value {
        self.json_of(usize::MAX)
    }

    fn json_of(&self, most: usize) -> Value {
        if let Some(one) = self.certain() {
            let mut out = one.to_json();
            out["ambiguous"] = json!(false);
            return out;
        }
        let shown = self.methods.iter().take(most);
        json!({
            "ambiguous": true,
            "candidates_total": self.methods.len(),
            "candidates": shown.map(ManagedMethod::to_json).collect::<Vec<_>>(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crash::tests::{GAME_BASE, Synth, synth};
    use crate::crash::{CrashAnalysis, analyze, analyze_with};
    use crate::recovered::tests::Game;
    use crate::{Analysis, ReConfig, ReToolkit};

    const STAMP: u32 = 0x6512_3456;
    const SIZE: u32 = 0x2000;

    fn game() -> Game {
        let game = Game::new();
        game.set_build(STAMP, SIZE);
        game
    }

    /// A dump of `GameAssembly.dll` that faults at `fault`, with return addresses on the
    /// stack.
    fn spec(fault: u64, returns: &'static [u64]) -> Synth {
        Synth {
            game_name: "C:\\Gone\\GameAssembly.dll",
            fault_rva: fault,
            return_rva: returns[0],
            more_returns: &returns[1..],
            game_size: SIZE,
            game_timestamp: STAMP,
            ..Synth::default()
        }
    }

    fn read(game: &Game, spec: &Synth) -> CrashAnalysis {
        let path = game.path("crash.dmp");
        std::fs::write(&path, synth(spec)).unwrap();
        let engine = game.engine();
        analyze_with(&path, 12, 12, &|site| {
            engine.managed_symbols(&game.library(), site)
        })
        .unwrap()
    }

    fn lines(analysis: &CrashAnalysis) -> Vec<String> {
        let frames = analysis.summary["frames"].as_array().unwrap();
        let text = frames.iter().map(|f| f.as_str().unwrap().to_string());
        text.collect()
    }

    #[test]
    fn frames_inside_a_method_are_named_and_keep_their_addresses() {
        let a = read(&game(), &spec(0x1010, &[0x1324]));
        let expected = [
            "0 gameassembly.dll+0x1010 Game.Entity.Hit+0x10",
            // The return address minus one, which is in the call. Found by scanning.
            "1 gameassembly.dll+0x1323 Game.Player.Hit+0x23 ~",
        ];
        assert_eq!(lines(&a), expected);
        assert_eq!(a.full["threads"][0]["frames"], json!(expected));
        assert!(a.summary["legend"].is_string());
        assert_eq!(a.summary["managed_symbols"]["used"], true);
        let fault = &a.summary["faulting"];
        assert_eq!(fault["rva"], "0x1010");
        assert_eq!(fault["address"], format!("{:#x}", GAME_BASE + 0x1010));
        assert_eq!(fault["managed"]["method"], "Game.Entity.Hit+0x10");
        assert_eq!(fault["managed"]["rva"], "0x1000");
        assert_eq!(fault["managed"]["token"], "0x06000a01");
        assert_eq!(fault["managed"]["ambiguous"], false);
        let site = a.faulting.as_ref().unwrap().managed.as_ref().unwrap();
        assert_eq!(site.certain().unwrap().offset, 0x10);
        // Repeats are still recognised by the native address.
        assert_eq!(
            a.signature.unwrap().key(),
            "gameassembly.dll+0x1010:c0000005"
        );
    }

    #[test]
    fn a_method_ends_where_its_code_does() {
        let game = game();
        for (fault, name) in [
            (0xfff, None),
            (0x1000, Some("Game.Entity.Hit+0x0")),
            (0x103f, Some("Game.Entity.Hit+0x3f")),
            (0x1040, None),
            // The dump and Cpp2IL disagree about this one.
            (0x1260, None),
        ] {
            let a = read(&game, &spec(fault, &[0x1040]));
            let name = name.map(|n| format!(" {n}")).unwrap_or_default();
            let wanted = format!("0 gameassembly.dll+{fault:#x}{name}");
            assert_eq!(lines(&a)[0], wanted);
            // A call that ends a method returns to the address after it.
            assert_eq!(
                lines(&a)[1],
                "1 gameassembly.dll+0x103f Game.Entity.Hit+0x3f ~"
            );
        }
        // Returning to the first address of a method means the caller is the code before it.
        let a = read(&game, &spec(0x1010, &[0x1300]));
        assert_eq!(lines(&a)[1], "1 gameassembly.dll+0x12ff ~");
    }

    #[test]
    fn shared_code_names_every_method_and_chooses_none() {
        let a = read(&game(), &spec(0x1101, &[0x1010, 0x1103]));
        let both = "ambiguous(2): Game.Entity.Dispose+0x1 | Game.Player.OnDisable+0x1";
        assert_eq!(lines(&a)[0], format!("0 gameassembly.dll+0x1101 {both}"));
        assert_eq!(
            lines(&a)[2],
            "2 gameassembly.dll+0x1102 ambiguous(2): Game.Entity.Dispose+0x2 | Game.Player.OnDisable+0x2 ~"
        );
        let managed = &a.summary["faulting"]["managed"];
        assert_eq!(managed["ambiguous"], true);
        assert_eq!(managed["candidates_total"], 2);
        assert!(managed.get("method").is_none());
        let site = a.faulting.unwrap().managed.unwrap();
        assert!(site.certain().is_none());
        assert_eq!(site.methods().len(), 2);
    }

    #[test]
    fn many_candidates_are_cut_in_the_summary_only() {
        let game = game();
        game.change(|map| {
            let wanted = |m: &&makingrest_dump::il2cpp::recovered::MappedMethod| {
                m.class == "Game.Entity" && m.name == "Dispose"
            };
            let one = map.methods.iter().find(wanted).unwrap().clone();
            for i in 0..8 {
                let mut copy = one.clone();
                copy.name = format!("Copy{i}");
                map.methods.push(copy);
            }
        });
        let a = read(&game, &spec(0x1101, &[0x1010]));
        assert!(lines(&a)[0].contains("ambiguous(10): "), "{:?}", lines(&a));
        assert!(lines(&a)[0].ends_with(" | 6 more"), "{:?}", lines(&a));
        let managed = &a.summary["faulting"]["managed"];
        assert_eq!(managed["candidates_total"], 10);
        assert_eq!(managed["candidates"].as_array().unwrap().len(), SHOWN);
        let full = &a.full["managed_frames"]["0x1101"]["candidates"];
        assert_eq!(full.as_array().unwrap().len(), 10);
    }

    #[test]
    fn another_or_unknown_build_stays_native_and_says_why() {
        let game = game();
        let good = || spec(0x1010, &[0x1324]);
        let check = |spec: &Synth, status: &str, why: &str| {
            let a = read(&game, spec);
            assert_eq!(lines(&a)[0], "0 gameassembly.dll+0x1010");
            assert_eq!(lines(&a)[1], "1 gameassembly.dll+0x1323 ~");
            assert!(a.summary["faulting"].get("managed").is_none());
            let said = &a.summary["managed_symbols"];
            assert_eq!(said["used"], false);
            assert_eq!(said["status"], status);
            assert!(said["reason"].as_str().unwrap().contains(why), "{said}");
            assert_eq!(&a.full["managed_symbols"], said);
        };
        let mut other = good();
        other.game_timestamp += 1;
        check(&other, "different_build", "65123457");
        let mut other = good();
        other.game_size += 0x1000;
        check(&other, "different_build", "0x3000");
        let mut other = good();
        other.game_timestamp = 0;
        check(&other, "unverified_build", "not known");
        // The right library, but no map of it.
        std::fs::remove_file(game.map_file()).unwrap();
        check(&good(), "missing_map", "dump game");
        std::fs::remove_file(game.library()).unwrap();
        check(&good(), "missing_library", "not a readable PE");
    }

    #[test]
    fn other_programs_are_not_looked_up() {
        let game = game();
        let path = game.path("crash.dmp");
        let other = Synth {
            game_name: "C:\\Games\\Demo\\game.dll",
            ..spec(0x1010, &[0x1324])
        };
        std::fs::write(&path, synth(&other)).unwrap();
        let a = analyze_with(&path, 12, 12, &|_| panic!("not a Unity library")).unwrap();
        assert_eq!(lines(&a)[0], "0 game.dll+0x1010");
        assert!(a.summary.get("managed_symbols").is_none());
        assert!(a.full.get("managed_symbols").is_none());
        let plain = analyze(&path, 12, 12).unwrap();
        assert_eq!(plain.summary, a.summary);
        assert_eq!(plain.full, a.full);
    }

    fn toolkit(game: &Game) -> ReToolkit {
        let mut cfg = ReConfig::new(game.path("scratch"));
        cfg.cache_dir = game.path("cache");
        cfg.dumps_dir = game.path("dumps");
        ReToolkit::with_analysis(cfg, Arc::new(game.engine()))
    }

    fn call(kit: &ReToolkit, game: &Game, name: &str, args: Value) -> Value {
        let out = kit.call(name, &args, &game.path(""), &|| false);
        assert!(out.ok, "{}", out.content);
        serde_json::from_str(&out.content).unwrap()
    }

    #[test]
    fn the_crash_tools_name_managed_frames() {
        let game = game();
        // The library is not where the dump says, so it is found below the working folder.
        let dump = game.path("crash.dmp");
        std::fs::write(&dump, synth(&spec(0x1010, &[0x1102]))).unwrap();
        let kit = toolkit(&game);
        let out = call(&kit, &game, "re_crash_analyze", json!({"path": dump}));
        assert_eq!(
            out["frames"][0],
            "0 gameassembly.dll+0x1010 Game.Entity.Hit+0x10"
        );
        let out = call(&kit, &game, "re_crash_correlate", json!({"dump": dump}));
        assert_eq!(out["managed_symbols"]["used"], true, "{out}");
        let sites = out["sites"].as_array().unwrap();
        assert_eq!(sites[0]["at"], "gameassembly.dll+0x1010");
        assert_eq!(sites[0]["va"], "0x140001010");
        assert_eq!(sites[0]["managed"]["method"], "Game.Entity.Hit+0x10");
        assert_eq!(sites[1]["managed"]["ambiguous"], true);
        assert_eq!(
            sites[1]["managed"]["candidates"][1]["method"],
            "Game.Player.OnDisable+0x1"
        );
    }

    #[test]
    fn correlation_checks_the_binary_it_was_given() {
        let game = game();
        let dump = game.path("crash.dmp");
        std::fs::write(&dump, synth(&spec(0x1010, &[0x1324]))).unwrap();
        let old = game.path("old.dll");
        std::fs::write(&old, crate::probe::tests::tiny_pe(false)).unwrap();
        let kit = toolkit(&game);
        // The analysis that is kept found the right library, which must not count here.
        call(&kit, &game, "re_crash_analyze", json!({"path": dump}));
        let args = json!({"dump": dump, "binary": old});
        let out = call(&kit, &game, "re_crash_correlate", args);
        assert_eq!(out["managed_symbols"]["status"], "different_build", "{out}");
        assert!(out["sites"][0].get("managed").is_none(), "{out}");
        // Without a dump nothing says which build it was.
        let args = json!({"module": "GameAssembly.dll", "rva": "0x1010", "binary": game.library()});
        let out = call(&kit, &game, "re_crash_correlate", args);
        assert_eq!(
            out["managed_symbols"]["status"], "unverified_build",
            "{out}"
        );
        assert!(out["sites"][0].get("managed").is_none(), "{out}");
    }
}
