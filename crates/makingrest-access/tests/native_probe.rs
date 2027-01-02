use makingrest_access::native_probe::{
    BaseSource, InstructionSource, MAX_NATIVE_CONTEXTS, MAX_NATIVE_CONTEXTS_PER_IP,
    MAX_NATIVE_EVENTS, NativeHit, NativeReducer, NativeRegisters, NativeWatch, SyntheticProbe,
    SyntheticStep, ends_with_call,
};
use makingrest_access::roots::{ModuleInfo, RootInfo};
use makingrest_access::{
    NativeAccess, NativeWatchPlan, StopReason, native_probe_unsupported, open_native_probe,
    watch_native,
};
use makingrest_wbcore::TypedFailure;
use std::time::Duration;

const CELL: u64 = 0x50_0000;
const BASE: u64 = 0x40_0000;
/// `lock add dword ptr [r8], 1`
const ADD_R8: [u8; 5] = [0xf0, 0x41, 0x83, 0x00, 0x01];

fn plan(access: NativeAccess) -> NativeWatchPlan {
    NativeWatchPlan::new(CELL, 4, access, Duration::from_millis(60), 10_000).unwrap()
}

fn modules() -> Vec<ModuleInfo> {
    vec![ModuleInfo {
        name: "game.exe".into(),
        base: BASE,
        size: 0x1_0000,
        path: String::new(),
    }]
}

/// A stop at `rip` right after `code`, with `this` in RCX and the cell in R8.
fn hit(rip: u64, code: &[u8], this: u64, scale: f32, caller: u64) -> NativeHit {
    let mut registers = NativeRegisters {
        rip,
        rflags: 0x202,
        ..Default::default()
    };
    registers.general[1] = this;
    registers.general[8] = CELL;
    registers.xmm[1] = u128::from(scale.to_bits());
    let mut code_before = vec![0xcc; 15 - code.len()];
    code_before.extend(code);
    NativeHit {
        thread_id: 7,
        registers,
        code_before,
        code_after: vec![0xc3],
        stack: vec![caller, 1, 2],
        returns: vec![(0, caller)],
    }
}

fn step(hit: NativeHit) -> SyntheticStep {
    SyntheticStep::Hit(Box::new(hit))
}

fn failure() -> TypedFailure {
    TypedFailure::new("NativeProbeFailed", "lost the target", "watch again")
}

fn reduce(access: NativeAccess, hits: impl IntoIterator<Item = NativeHit>) -> NativeWatch {
    let modules = modules();
    let mut reducer = NativeReducer::new(plan(access), &modules).unwrap();
    for (index, hit) in hits.into_iter().enumerate() {
        reducer.push(Duration::from_micros(index as u64), hit);
    }
    reducer.finish(StopReason::Timeout, Duration::from_millis(1), 0)
}

#[track_caller]
fn assert_adds_up(watch: &NativeWatch) {
    let totals = watch.totals;
    assert_eq!(
        totals.hits,
        totals.kept + totals.filtered + totals.dropped_by_probe
    );
    assert_eq!(
        totals.kept,
        watch.events.len() as u64 + totals.events_dropped
    );
    let in_contexts: u64 = watch.contexts.iter().map(|context| context.hits).sum();
    assert_eq!(totals.kept, in_contexts + totals.without_context);
}

#[test]
fn hits_of_one_instruction_coalesce_but_each_object_stays_apart() {
    let (a, b) = (0x60_0000, 0x70_0000);
    let rip = BASE + 0x1005;
    let hits = (0..6).map(|i| {
        if i % 2 == 0 {
            hit(rip, &ADD_R8, a, 1.5, BASE + 0x2000)
        } else {
            hit(rip, &ADD_R8, b, -2.25, BASE + 0x3000)
        }
    });
    let watch = reduce(NativeAccess::Write, hits);
    assert_adds_up(&watch);
    assert_eq!(watch.contexts.len(), 2);
    for (context, this, scale, caller) in [
        (&watch.contexts[0], a, 1.5f32, 0x2000),
        (&watch.contexts[1], b, -2.25, 0x3000),
    ] {
        assert_eq!(context.hits, 3);
        assert_eq!(context.this, Some(this));
        assert_eq!(context.registers.xmm[1], u128::from(scale.to_bits()));
        assert_eq!(context.callers[0].return_to.rva, Some(caller));
        assert_eq!(context.stopped_at.rva, Some(0x1005));
        let instruction = context.instruction.as_ref().unwrap();
        assert_eq!(instruction.at.rva, Some(0x1000));
        assert_eq!(instruction.bytes, "f041830001");
        assert_eq!(instruction.source, InstructionSource::OperandMatches);
        assert_eq!(context.access, Some(NativeAccess::ReadWrite));
        assert_eq!(context.accessed_address, CELL);
        assert!(context.accessed_exact);
        assert_eq!(context.object_bases[0].register, "r8");
        assert_eq!(context.object_bases[0].source, BaseSource::MemoryOperand);
        assert!(context.varying.is_empty());
    }
    let order: Vec<_> = watch.events.iter().map(|event| event.context).collect();
    assert_eq!(order[..4], [Some(0), Some(1), Some(0), Some(1)]);
}

#[test]
fn registers_that_change_within_a_context_are_named() {
    let first = hit(BASE + 0x1005, &ADD_R8, 0x60_0000, 1.0, BASE + 0x2000);
    let mut second = hit(BASE + 0x1005, &ADD_R8, 0x60_0000, 2.0, BASE + 0x2000);
    second.registers.general[0] = 9;
    second.registers.rflags = 0x246;
    let watch = reduce(NativeAccess::Write, [first, second]);
    assert_eq!(watch.contexts.len(), 1);
    assert_eq!(watch.contexts[0].varying, ["rax", "rflags", "xmm1"]);
}

#[test]
fn an_instruction_that_loads_over_its_own_base_is_only_likely() {
    // mov rcx, qword ptr [rcx]
    let loaded = hit(
        BASE + 0x1003,
        &[0x48, 0x8b, 0x09],
        0x1234_5678,
        0.0,
        BASE + 0x2000,
    );
    let watch = reduce(NativeAccess::ReadWrite, [loaded]);
    let context = &watch.contexts[0];
    let instruction = context.instruction.as_ref().unwrap();
    assert_eq!(instruction.source, InstructionSource::OperandOverwritten);
    assert!(!context.accessed_exact);
    assert_eq!(context.accessed_address, CELL);
}

#[test]
fn a_read_watch_leaves_out_what_only_wrote() {
    // mov dword ptr [r8], eax; mov eax, dword ptr [r8]
    let write = hit(BASE + 0x1003, &[0x41, 0x89, 0x00], 0, 0.0, BASE + 0x2000);
    let read = hit(BASE + 0x1103, &[0x41, 0x8b, 0x00], 0, 0.0, BASE + 0x2000);
    let watch = reduce(NativeAccess::Read, [write.clone(), read, write]);
    assert_adds_up(&watch);
    assert_eq!(watch.totals.filtered, 2);
    assert_eq!(watch.totals.kept, 1);
    assert_eq!(watch.contexts[0].access, Some(NativeAccess::Read));
    assert_eq!(watch.contexts[0].this, None);
}

#[test]
fn a_full_ring_counts_every_event_it_drops() {
    let extra = 44;
    let hits = (0..MAX_NATIVE_EVENTS + extra)
        .map(|_| hit(BASE + 0x1005, &ADD_R8, 0x60_0000, 1.0, BASE + 0x2000));
    let mut steps: Vec<_> = hits.map(step).collect();
    steps.insert(10, SyntheticStep::Lose(5));
    steps.push(SyntheticStep::Exit(0));
    let mut probe = SyntheticProbe::new(steps).losing_on_detach(3);
    let plan = NativeWatchPlan::new(
        CELL,
        4,
        NativeAccess::Write,
        Duration::from_secs(10),
        10_000,
    )
    .unwrap();
    let watch = watch_native(&mut probe, plan, &modules(), &|| false).unwrap();
    assert_adds_up(&watch);
    assert_eq!(watch.events.len(), MAX_NATIVE_EVENTS);
    assert_eq!(watch.totals.events_dropped, extra as u64);
    assert_eq!(watch.totals.dropped_by_probe, 8);
    assert_eq!(watch.events[0].sequence, extra as u64);
    assert_eq!(watch.contexts[0].hits, (MAX_NATIVE_EVENTS + extra) as u64);
}

#[test]
fn contexts_are_limited_for_each_instruction_and_in_all() {
    let object = |ip: u64, n: u64| {
        hit(
            BASE + 0x1005 + ip * 0x100,
            &ADD_R8,
            0x60_0000 + n * 0x100,
            1.0,
            BASE + 0x2000,
        )
    };
    let busy = reduce(
        NativeAccess::Write,
        (0..20).map(|n| object(0, n)).chain([object(1, 0)]),
    );
    assert_adds_up(&busy);
    assert_eq!(busy.contexts.len(), MAX_NATIVE_CONTEXTS_PER_IP + 1);
    assert_eq!(busy.totals.without_context, 4);
    assert_eq!(busy.events[19].context, None);

    let all = reduce(
        NativeAccess::Write,
        (0..6).flat_map(|ip| (0..16).map(move |n| object(ip, n))),
    );
    assert_adds_up(&all);
    assert_eq!(all.contexts.len(), MAX_NATIVE_CONTEXTS);
    assert_eq!(all.totals.without_context, 32);
}

#[test]
fn every_end_of_a_watch_detaches_once() {
    let one = || step(hit(BASE + 0x1005, &ADD_R8, 0x60_0000, 1.0, BASE + 0x2000));
    let short = plan(NativeAccess::Write);
    let single =
        NativeWatchPlan::new(CELL, 4, NativeAccess::Write, Duration::from_secs(5), 1).unwrap();
    for (steps, plan, cancel, stop) in [
        (vec![one()], short, false, StopReason::Timeout),
        (vec![one()], short, true, StopReason::Cancelled),
        (vec![one(), one()], single, false, StopReason::HitLimit),
        (
            vec![one(), SyntheticStep::Exit(3)],
            short,
            false,
            StopReason::TargetExited { code: 3 },
        ),
        (
            vec![one(), SyntheticStep::Fail(failure())],
            short,
            false,
            StopReason::Error,
        ),
    ] {
        let mut probe = SyntheticProbe::new(steps);
        let polls = std::cell::Cell::new(0);
        let watch = watch_native(&mut probe, plan, &modules(), &|| {
            polls.set(polls.get() + 1);
            cancel && polls.get() > 1
        })
        .unwrap();
        assert_eq!(watch.stop, stop);
        assert_eq!(watch.totals.hits, 1, "{stop:?} keeps what was seen");
        assert!(watch.detached);
        assert_eq!(watch.error.is_some(), stop == StopReason::Error);
        assert!(!probe.is_attached());
        assert_eq!(probe.detaches(), 1, "{stop:?}");
    }
}

#[test]
fn a_panic_while_watching_detaches_too() {
    let mut probe = SyntheticProbe::new([]);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        watch_native(&mut probe, plan(NativeAccess::Write), &[], &|| {
            panic!("on purpose")
        })
    }));
    assert!(result.is_err());
    assert_eq!(probe.detaches(), 1);
}

#[test]
fn failures_to_attach_and_to_detach_are_reported() {
    let mut refused = SyntheticProbe::refusing(failure());
    let error = watch_native(&mut refused, plan(NativeAccess::Write), &[], &|| false).unwrap_err();
    assert_eq!(error, failure());
    assert!(!refused.is_attached());

    let mut stuck = SyntheticProbe::new([]).failing_detach(failure());
    let watch = watch_native(&mut stuck, plan(NativeAccess::Write), &[], &|| true).unwrap();
    assert!(!watch.detached);
    assert_eq!(watch.detach_error, Some(failure()));
}

#[test]
fn a_plan_has_to_be_something_the_processor_can_watch() {
    let second = Duration::from_secs(1);
    let new = |address, size, access, ttl, hits| {
        NativeWatchPlan::new(address, size, access, ttl, hits).map_err(|e| e.code)
    };
    for size in [1, 2, 4, 8] {
        assert!(new(CELL + u64::from(size), size, NativeAccess::Write, second, 1).is_ok());
    }
    let refused = Err("InvalidArgument".to_string());
    for (address, size, access, ttl, hits) in [
        (CELL, 3, NativeAccess::Write, second, 1),
        (CELL, 0, NativeAccess::Write, second, 1),
        (CELL + 2, 4, NativeAccess::Write, second, 1),
        (CELL, 4, NativeAccess::Execute, second, 1),
        (0, 4, NativeAccess::Write, second, 1),
        (0xffff_8000_0000_0000, 4, NativeAccess::Write, second, 1),
        (CELL, 4, NativeAccess::Write, Duration::ZERO, 1),
        (CELL, 4, NativeAccess::Write, Duration::from_secs(11), 1),
        (CELL, 4, NativeAccess::Write, second, 0),
        (CELL, 4, NativeAccess::Write, second, 10_001),
    ] {
        assert_eq!(new(address, size, access, ttl, hits), refused);
    }
}

#[test]
fn a_dma_target_has_no_native_probe() {
    let info = RootInfo {
        kind: "dma".into(),
        pid: Some(42),
        writable: false,
        detail: None,
    };
    let error = open_native_probe(&info).err().unwrap();
    assert_eq!(error, native_probe_unsupported("dma"));
    assert_eq!(error.code, TypedFailure::unsupported("", "").code);
}

#[test]
fn calls_are_told_from_other_code() {
    for call in [
        &[0xe8, 1, 2, 3, 4][..],
        &[0xff, 0xd0],
        &[0x41, 0xff, 0xd2],
        &[0xff, 0x50, 0x18],
        &[0xff, 0x54, 0x24, 0x20],
        &[0xff, 0x15, 1, 2, 3, 4],
        &[0xff, 0x90, 1, 2, 3, 4],
        &[0xff, 0x94, 0x24, 1, 2, 3, 4],
    ] {
        assert!(ends_with_call(call), "{call:02x?}");
    }
    for other in [
        &[][..],
        &[0xc3],
        &[0x90; 7],
        &[0xff, 0xe0],
        &[0xff, 0x15, 1],
    ] {
        assert!(!ends_with_call(other), "{other:02x?}");
    }
}

/// Watches the fixture, a process of this test.
#[cfg(all(windows, target_arch = "x86_64"))]
mod live {
    use super::*;
    use makingrest_access::NativeProbe;
    use makingrest_access::native_probe::{FridaProbe, WindowsProbe};
    use makingrest_access::roots::MemoryAccess;
    use makingrest_access::roots::process::ProcessRoot;
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

    struct Fixture {
        child: Child,
        stdin: ChildStdin,
        stdout: BufReader<ChildStdout>,
        values: HashMap<String, u64>,
    }

    impl Fixture {
        fn start() -> Self {
            let mut child = Command::new(env!("CARGO_BIN_EXE_makingrest-target-fixture"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let stdin = child.stdin.take().unwrap();
            let stdout = BufReader::new(child.stdout.take().unwrap());
            let mut fixture = Self {
                child,
                stdin,
                stdout,
                values: HashMap::new(),
            };
            loop {
                let line = fixture.line();
                if line == "READY" {
                    return fixture;
                }
                if let Some((key, value)) = line.split_once(' ') {
                    let value = match value.strip_prefix("0x") {
                        Some(hex) => u64::from_str_radix(hex, 16),
                        None => value.parse(),
                    };
                    fixture.values.insert(key.into(), value.unwrap_or(0));
                }
            }
        }

        fn line(&mut self) -> String {
            let mut line = String::new();
            assert!(self.stdout.read_line(&mut line).unwrap() > 0, "it ended");
            line.trim().into()
        }

        fn command(&mut self, line: &str) {
            writeln!(self.stdin, "{line}").unwrap();
            assert!(self.line().starts_with("OK"));
        }

        fn pid(&self) -> u32 {
            self.values["PID"] as u32
        }

        fn plan(&self, access: NativeAccess, ttl_ms: u64, hits: u64) -> NativeWatchPlan {
            let (key, size) = match access {
                NativeAccess::Execute => ("PROBE_ACCESS", 1),
                _ => ("PROBE_CELL", 4),
            };
            let ttl = Duration::from_millis(ttl_ms);
            NativeWatchPlan::new(self.values[key], size, access, ttl, hits).unwrap()
        }

        fn watch(&self, plan: NativeWatchPlan, cancelled: &dyn Fn() -> bool) -> NativeWatch {
            let modules = ProcessRoot::open(self.pid()).unwrap().modules().unwrap();
            let mut probe = WindowsProbe::new(self.pid());
            let watch = watch_native(&mut probe, plan, &modules, cancelled).unwrap();
            assert_adds_up(&watch);
            assert_eq!(watch.detach_error, None);
            assert!(watch.detached);
            watch
        }

        fn cell(&self) -> u32 {
            let root = ProcessRoot::open(self.pid()).unwrap();
            let bytes = root.read(self.values["PROBE_CELL"], 4).unwrap();
            u32::from_le_bytes(bytes.try_into().unwrap())
        }

        /// It runs on without a debugger, past the code that was watched.
        #[track_caller]
        fn assert_lives(&mut self) {
            let before = self.cell();
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(self.child.try_wait().unwrap(), None, "the target ended");
            assert_ne!(self.cell(), before, "the target hangs");
            self.command("touch");
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn assert_two_objects(fixture: &Fixture, watch: &NativeWatch) {
        assert_eq!(watch.contexts.len(), 2, "{:#?}", watch.contexts);
        for (object, caller, scale) in [
            ("PROBE_A", "PROBE_CALLER_A", 1.5f32),
            ("PROBE_B", "PROBE_CALLER_B", -2.25),
        ] {
            let this = fixture.values[object];
            let context = watch
                .contexts
                .iter()
                .find(|context| context.this == Some(this))
                .unwrap();
            assert!(context.hits > 1);
            assert_eq!(context.registers.xmm[1] as u32, scale.to_bits());
            let instruction = context.instruction.as_ref().unwrap();
            assert_eq!(instruction.at.address, fixture.values["PROBE_ACCESS"]);
            assert_eq!(
                instruction.at.rva,
                Some(fixture.values["PROBE_ACCESS"] - fixture.values["BASE"])
            );
            assert_eq!(instruction.bytes, "f041830001");
            let back = &context.callers[0];
            let start = fixture.values[caller];
            assert_eq!(back.stack_offset, 0);
            assert!((start..start + 0x80).contains(&back.return_to.address));
            assert!(back.return_to.rva.is_some());
            assert_eq!(context.stack[0], back.return_to.address);
        }
    }

    #[test]
    fn a_data_watch_tells_two_objects_at_one_instruction_apart() {
        let mut fixture = Fixture::start();
        fixture.command("probe-start");
        let watch = fixture.watch(fixture.plan(NativeAccess::Write, 5000, 50), &|| false);
        assert_eq!(watch.stop, StopReason::HitLimit);
        assert_eq!(watch.totals.kept, 50);
        assert_two_objects(&fixture, &watch);
        for context in &watch.contexts {
            assert_eq!(context.accessed_address, fixture.values["PROBE_CELL"]);
            assert!(context.accessed_exact);
            assert_eq!(context.object_bases[0].register, "r8");
        }
        fixture.assert_lives();
    }

    #[test]
    fn an_execute_watch_stops_at_the_instruction_and_goes_on() {
        let mut fixture = Fixture::start();
        fixture.command("probe-start");
        let watch = fixture.watch(fixture.plan(NativeAccess::Execute, 5000, 20), &|| false);
        assert_eq!(watch.stop, StopReason::HitLimit);
        assert_two_objects(&fixture, &watch);
        assert_eq!(
            watch.contexts[0].stopped_at.address,
            fixture.values["PROBE_ACCESS"]
        );
        fixture.assert_lives();
    }

    /// A debug register left behind would be busy the next time, and there are only four.
    #[test]
    fn watches_end_cleanly_again_and_again() {
        let mut fixture = Fixture::start();
        fixture.command("probe-start");
        for round in 0..6 {
            let polls = Cell::new(0);
            let watch = if round % 2 == 0 {
                fixture.watch(fixture.plan(NativeAccess::ReadWrite, 80, 10_000), &|| false)
            } else {
                fixture.watch(fixture.plan(NativeAccess::Write, 5000, 10_000), &|| {
                    polls.set(polls.get() + 1);
                    polls.get() > 20
                })
            };
            let stop = match round % 2 {
                0 => StopReason::Timeout,
                _ => StopReason::Cancelled,
            };
            assert_eq!(watch.stop, stop);
            assert!(watch.totals.kept > 0);
            assert_eq!(watch.coverage.threads_unarmed, 0);
            fixture.assert_lives();
        }
    }

    #[test]
    fn a_busy_target_overflows_the_ring_with_exact_counts() {
        let mut fixture = Fixture::start();
        fixture.command("probe-start");
        let watch = fixture.watch(fixture.plan(NativeAccess::Write, 10_000, 400), &|| false);
        assert_eq!(watch.stop, StopReason::HitLimit);
        assert_eq!(watch.events.len(), MAX_NATIVE_EVENTS);
        assert_eq!(watch.totals.events_dropped, 400 - MAX_NATIVE_EVENTS as u64);
        fixture.assert_lives();
    }

    #[test]
    fn a_target_that_ends_ends_the_watch() {
        let mut fixture = Fixture::start();
        let plan = fixture.plan(NativeAccess::Write, 5000, 10);
        let mut probe = WindowsProbe::new(fixture.pid());
        let sent = Cell::new(false);
        let stdin = std::cell::RefCell::new(&mut fixture.stdin);
        let watch = watch_native(&mut probe, plan, &[], &|| {
            if !sent.replace(true) {
                writeln!(stdin.borrow_mut(), "exit 7").unwrap();
            }
            false
        })
        .unwrap();
        assert_eq!(watch.stop, StopReason::TargetExited { code: 7 });
        assert!(watch.detached);
        drop(probe);
        assert_eq!(fixture.child.wait().unwrap().code(), Some(7));
    }

    #[test]
    fn a_target_that_cannot_be_attached_to_can_still_be_read() {
        let mut fixture = Fixture::start();
        fixture.command("probe-start");
        let plan = fixture.plan(NativeAccess::Write, 1000, 10);
        let root = ProcessRoot::open(fixture.pid()).unwrap();
        let mut first = WindowsProbe::new(fixture.pid());
        first.attach(&plan).unwrap();

        let mut second = WindowsProbe::new(fixture.pid());
        let error = watch_native(&mut second, plan, &[], &|| false).unwrap_err();
        assert_eq!(error.code, "NativeAttachUnavailable", "{error:?}");
        assert!(root.read(fixture.values["PROBE_CELL"], 4).is_ok());

        first.detach().unwrap();
        fixture.assert_lives();
    }

    #[test]
    fn a_dropped_probe_lets_the_target_go() {
        let mut fixture = Fixture::start();
        fixture.command("probe-start");
        let mut probe = WindowsProbe::new(fixture.pid());
        probe
            .attach(&fixture.plan(NativeAccess::Write, 1000, 10))
            .unwrap();
        drop(probe);
        fixture.assert_lives();
    }

    #[test]
    fn a_process_that_is_gone_or_this_one_is_refused() {
        let plan = plan(NativeAccess::Write);
        let mut fixture = Fixture::start();
        fixture.child.kill().unwrap();
        fixture.child.wait().unwrap();
        for pid in [fixture.pid(), std::process::id()] {
            assert!(watch_native(&mut WindowsProbe::new(pid), plan, &[], &|| false).is_err());
        }
    }

    fn never() -> bool {
        false
    }

    /// A stand-in for `frida-inject`: prints `lines`, then does what `then` says.
    fn helper(dir: &Path, lines: &[String], then: &str) -> PathBuf {
        let output = dir.join("lines.txt");
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(&output, text).unwrap();
        let script = dir.join("helper.cmd");
        let text = format!("@echo off\r\ntype \"{}\"\r\n{then}\r\n", output.display());
        std::fs::write(&script, text).unwrap();
        script
    }

    /// Waits to be asked to end, and says that the hook is out.
    fn says_bye(seen: u64, restored: bool) -> String {
        format!("set /p asked=\r\necho {{\"t\":\"bye\",\"seen\":{seen},\"restored\":{restored}}}")
    }

    fn ready() -> String {
        r#"{"t":"ready","before":"","after":"f041830001c3"}"#.into()
    }

    fn entry_line(fixture: &Fixture, object: &str, scale: f32) -> String {
        let mut general = vec!["0x0".to_string(); 16];
        general[1] = format!("0x{:x}", fixture.values[object]);
        general[4] = "0x10000".into();
        let mut xmm = vec![0u8; 256];
        xmm[16..20].copy_from_slice(&scale.to_le_bytes());
        let xmm: String = xmm.iter().map(|byte| format!("{byte:02x}")).collect();
        let rip = fixture.values["PROBE_ACCESS"];
        let back = (fixture.values["PROBE_CALLER_A"] + 9).to_le_bytes();
        let stack: String = back.iter().map(|byte| format!("{byte:02x}")).collect();
        format!(
            r#"{{"t":"hit","thread":7,"rip":"0x{rip:x}","general":{general:?},"flags":582,"xmm":"{xmm}","stack":"{stack}"}}"#
        )
    }

    fn probe_with(fixture: &Fixture, helper: PathBuf, plan: NativeWatchPlan) -> NativeWatch {
        let modules = ProcessRoot::open(fixture.pid()).unwrap().modules().unwrap();
        let mut probe = FridaProbe::new(helper, fixture.pid(), never);
        watch_native(&mut probe, plan, &modules, &|| false).unwrap()
    }

    #[test]
    fn calls_the_helper_prints_become_contexts() {
        let dir = tempfile::tempdir().unwrap();
        let fixture = Fixture::start();
        let lines = [
            ready(),
            entry_line(&fixture, "PROBE_A", 1.5),
            entry_line(&fixture, "PROBE_B", -2.25),
            entry_line(&fixture, "PROBE_A", 1.5),
        ];
        let helper = helper(dir.path(), &lines, &says_bye(5, true));
        let watch = probe_with(
            &fixture,
            helper,
            fixture.plan(NativeAccess::Execute, 1000, 100),
        );
        assert_eq!(watch.stop, StopReason::Timeout);
        assert_eq!(watch.error, None);
        assert_eq!(watch.detach_error, None);
        assert!(watch.detached);
        assert_adds_up(&watch);
        assert_eq!(watch.totals.kept, 3);
        assert_eq!(watch.totals.dropped_by_probe, 2);
        assert_eq!(watch.contexts.len(), 2);
        let first = &watch.contexts[0];
        assert_eq!(first.hits, 2);
        assert_eq!(first.this, Some(fixture.values["PROBE_A"]));
        assert_eq!(first.registers.rflags, 582);
        assert_eq!(first.registers.xmm[1] as u32, 1.5f32.to_bits());
        assert_eq!(first.instruction.as_ref().unwrap().bytes, "f041830001");
        // The first slot is the return address, whatever is before it.
        assert_eq!(
            first.callers[0].return_to.address,
            fixture.values["PROBE_CALLER_A"] + 9
        );
    }

    #[test]
    fn a_helper_that_cannot_hook_leaves_reading_alone() {
        let fixture = Fixture::start();
        let fail = |why: &str| format!(r#"{{"t":"fail","why":"{why}","message":"no luck"}}"#);
        for (lines, then, code) in [
            (
                vec![],
                "echo no luck 1>&2\r\nexit /b 4",
                "NativeAttachUnavailable",
            ),
            (
                vec![fail("attach")],
                "set /p asked=",
                "NativeAttachUnavailable",
            ),
            (vec![fail("entry")], "set /p asked=", "InvalidArgument"),
            (
                vec!["no luck".to_string()],
                "set /p asked=",
                "NativeProbeFailed",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let helper = helper(dir.path(), &lines, then);
            let mut probe = FridaProbe::new(helper, fixture.pid(), never);
            let plan = fixture.plan(NativeAccess::Execute, 1000, 10);
            let error = watch_native(&mut probe, plan, &[], &|| false).unwrap_err();
            assert_eq!(error.code, code, "{error:?}");
            assert!(error.message.contains("no luck"), "{error:?}");
            fixture.cell();
        }
        let mut missing = FridaProbe::new("gone/frida-inject.exe".into(), fixture.pid(), never);
        let plan = fixture.plan(NativeAccess::Execute, 1000, 10);
        let error = watch_native(&mut missing, plan, &[], &|| false).unwrap_err();
        assert_eq!(error.code, "NativeAttachUnavailable");
        fixture.cell();
    }

    #[test]
    fn a_hook_that_fails_or_stays_is_reported() {
        let fixture = Fixture::start();
        let fail = r#"{"t":"fail","why":"capture","message":"no luck"}"#.to_string();
        let plan = fixture.plan(NativeAccess::Execute, 5000, 10);

        let dir = tempfile::tempdir().unwrap();
        let broken = helper(dir.path(), &[ready(), fail], &says_bye(1, true));
        let watch = probe_with(&fixture, broken, plan);
        assert_eq!(watch.stop, StopReason::Error);
        assert!(watch.error.unwrap().message.contains("no luck"));
        assert!(watch.detached);

        let dir = tempfile::tempdir().unwrap();
        let lost = helper(
            dir.path(),
            &[ready()],
            "echo session gone 1>&2\r\nexit /b 1",
        );
        let watch = probe_with(&fixture, lost, plan);
        assert_eq!(watch.stop, StopReason::Error);
        assert!(watch.error.unwrap().message.contains("session gone"));

        let dir = tempfile::tempdir().unwrap();
        let lines = [ready(), entry_line(&fixture, "PROBE_A", 1.5)];
        let stuck = helper(dir.path(), &lines, &says_bye(1, false));
        let one = fixture.plan(NativeAccess::Execute, 5000, 1);
        let watch = probe_with(&fixture, stuck, one);
        assert_eq!(watch.stop, StopReason::HitLimit);
        assert!(!watch.detached);
        assert_eq!(watch.detach_error.unwrap().code, "NativeDetachFailed");
    }

    /// The helper leaves a file behind only when it was asked to end.
    #[test]
    fn a_cancel_or_a_panic_asks_the_helper_to_end() {
        let fixture = Fixture::start();
        let plan = fixture.plan(NativeAccess::Execute, 5000, 10);
        let asked = |dir: &Path| {
            let mark = dir.join("asked");
            let then = format!("set /p asked=\r\necho %asked%>\"{}\"", mark.display());
            (then + "\r\n" + &says_bye(0, true), mark)
        };

        let dir = tempfile::tempdir().unwrap();
        let (then, mark) = asked(dir.path());
        let mut probe =
            FridaProbe::new(helper(dir.path(), &[ready()], &then), fixture.pid(), never);
        let watch = watch_native(&mut probe, plan, &[], &|| true).unwrap();
        assert_eq!(watch.stop, StopReason::Cancelled);
        assert!(watch.detached);
        assert_eq!(std::fs::read_to_string(mark).unwrap().trim(), "end");

        let dir = tempfile::tempdir().unwrap();
        let (then, mark) = asked(dir.path());
        let mut probe =
            FridaProbe::new(helper(dir.path(), &[ready()], &then), fixture.pid(), never);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            watch_native(&mut probe, plan, &[], &|| panic!("on purpose"))
        }));
        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(mark).unwrap().trim(), "end");

        // Before the hook is in.
        let dir = tempfile::tempdir().unwrap();
        let (then, mark) = asked(dir.path());
        let mut probe = FridaProbe::new(helper(dir.path(), &[], &then), fixture.pid(), || true);
        let error = watch_native(&mut probe, plan, &[], &|| false).unwrap_err();
        assert_eq!(error.code, "NativeProbeCancelled");
        assert_eq!(std::fs::read_to_string(mark).unwrap().trim(), "end");
    }

    #[test]
    fn a_hook_is_only_for_entries_of_another_process() {
        let fixture = Fixture::start();
        let gone = || PathBuf::from("gone/frida-inject.exe");
        let mut probe = FridaProbe::new(gone(), fixture.pid(), never);
        let data = fixture.plan(NativeAccess::Write, 1000, 10);
        let error = watch_native(&mut probe, data, &[], &|| false).unwrap_err();
        assert_eq!(error.code, "InvalidArgument");
        let code = fixture.plan(NativeAccess::Execute, 1000, 10);
        let mut probe = FridaProbe::new(gone(), std::process::id(), never);
        let error = watch_native(&mut probe, code, &[], &|| false).unwrap_err();
        assert_eq!(error.code, "InvalidArgument");
    }

    /// `frida-inject.exe` of the payload. Run these with
    /// `MAKINGREST_TEST_FRIDA=<exe> cargo test -p makingrest-access --test native_probe -- --ignored`.
    fn frida() -> PathBuf {
        std::env::var_os("MAKINGREST_TEST_FRIDA")
            .expect("MAKINGREST_TEST_FRIDA")
            .into()
    }

    /// The code is as it was. That Frida left is part of `detached`.
    #[track_caller]
    fn assert_unhooked(fixture: &mut Fixture) {
        let root = ProcessRoot::open(fixture.pid()).unwrap();
        let code = root.read(fixture.values["PROBE_ACCESS"], 6).unwrap();
        assert_eq!(code, [0xf0, 0x41, 0x83, 0x00, 0x01, 0xc3]);
        fixture.assert_lives();
    }

    #[test]
    #[ignore = "needs the frida-inject of the payload"]
    fn a_hook_sees_what_a_debugger_sees_at_the_entry() {
        let mut fixture = Fixture::start();
        fixture.command("probe-start");
        let debugger = fixture.watch(fixture.plan(NativeAccess::Execute, 5000, 20), &|| false);
        let plan = fixture.plan(NativeAccess::Execute, 5000, 200);
        let watch = probe_with(&fixture, frida(), plan);
        assert_eq!(watch.stop, StopReason::HitLimit, "{:?}", watch.error);
        assert_eq!(watch.detach_error, None);
        assert_eq!(watch.totals.kept, 200);
        assert_adds_up(&watch);
        assert_two_objects(&fixture, &watch);
        const RESUME: u32 = 1 << 16;
        for context in &watch.contexts {
            let same = debugger
                .contexts
                .iter()
                .find(|other| other.this == context.this)
                .unwrap();
            let (hook, stop) = (&context.registers, &same.registers);
            assert_eq!(hook.rip, stop.rip);
            assert_eq!(hook.rflags, stop.rflags & !RESUME);
            // The stack pointer, and the cell in R8.
            assert_eq!(hook.general[4], stop.general[4]);
            assert_eq!(hook.general[8], stop.general[8]);
            assert_eq!(hook.xmm[1], stop.xmm[1]);
            assert_eq!(context.stack[0], same.stack[0]);
        }
        assert_unhooked(&mut fixture);
    }

    #[test]
    #[ignore = "needs the frida-inject of the payload"]
    fn hooks_end_cleanly_however_the_probe_ends() {
        let mut fixture = Fixture::start();
        let plan = fixture.plan(NativeAccess::Execute, 200, 10_000);
        // Nothing calls the function yet.
        let watch = probe_with(&fixture, frida(), plan);
        assert_eq!(watch.stop, StopReason::Timeout);
        assert_eq!((watch.totals.hits, watch.detached), (0, true));

        fixture.command("probe-start");
        assert_unhooked(&mut fixture);
        let mut probe = FridaProbe::new(frida(), fixture.pid(), never);
        let watch = watch_native(&mut probe, plan, &[], &|| true).unwrap();
        assert_eq!(
            (watch.stop, watch.detached),
            (StopReason::Cancelled, true),
            "{:?}",
            watch.detach_error
        );
        assert_unhooked(&mut fixture);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            watch_native(&mut probe, plan, &[], &|| panic!("on purpose"))
        }));
        assert!(result.is_err());
        assert_unhooked(&mut fixture);

        // In the middle of the instruction sequence of a function with unwind data.
        let inside = fixture.values["PROBE_CALLER_A"] + 4;
        let ttl = Duration::from_millis(200);
        let inside = NativeWatchPlan::new(inside, 1, NativeAccess::Execute, ttl, 1).unwrap();
        let error = watch_native(&mut probe, inside, &[], &|| false).unwrap_err();
        assert_eq!(error.code, "InvalidArgument", "{error:?}");
        assert_unhooked(&mut fixture);
    }

    #[test]
    #[ignore = "needs the frida-inject of the payload"]
    fn a_target_that_ends_ends_the_hook() {
        let mut fixture = Fixture::start();
        let plan = fixture.plan(NativeAccess::Execute, 10_000, 10);
        let mut probe = FridaProbe::new(frida(), fixture.pid(), never);
        let sent = Cell::new(false);
        let stdin = std::cell::RefCell::new(&mut fixture.stdin);
        let watch = watch_native(&mut probe, plan, &[], &|| {
            if !sent.replace(true) {
                writeln!(stdin.borrow_mut(), "exit 7").unwrap();
            }
            false
        })
        .unwrap();
        assert_eq!(watch.stop, StopReason::TargetExited { code: 7 });
        assert!(watch.detached);
        // Detaching waited for the end, and made it happen if Frida was in its way.
        let status = fixture.child.try_wait().unwrap();
        assert_eq!(status.unwrap().code(), Some(7));
    }
}
