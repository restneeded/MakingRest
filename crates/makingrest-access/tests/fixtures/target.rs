//! A tiny target process for access tests. It prints its PID, module base, and the RVAs
//! of known data so tests can read them by module+RVA. Commands arrive on stdin:
//! `set <health>`, `touch` (calls the writer function), and `quit`.
//!
//! With `bridge <mode>` as arguments it is a fake memory bridge instead.

mod bridge;

use std::io::{BufRead, Write};

#[repr(C)]
pub struct FixtureInner {
    pub target_id: u32,
    pub score: u32,
}

#[repr(C)]
pub struct FixtureData {
    pub magic: u32,
    pub health: u32,
    pub speed: f32,
    pub next: *mut FixtureInner,
    pub name: [u8; 16],
    pub wide: [u16; 8],
    pub counter: u64,
    pub checksum: u32,
}

static mut INNER: FixtureInner = FixtureInner {
    target_id: 0xCAFE_BABE,
    score: 777,
};

static mut DATA: FixtureData = FixtureData {
    magic: 0x1234_5678,
    health: 100,
    speed: 12.5,
    next: std::ptr::null_mut(),
    name: *b"makingrest\0\0\0\0\0\0",
    wide: [0u16; 8],
    counter: 0,
    checksum: 0xA5A5_5A5A,
};

/// Mutates the fixture's health and counter. Exported and never inlined so its RVA is a
/// stable write site.
#[inline(never)]
#[unsafe(no_mangle)]
pub extern "C" fn fixture_writer() {
    unsafe {
        let data = &raw mut DATA;
        (*data).health = (*data).health.wrapping_sub(1);
        (*data).counter = (*data).counter.wrapping_add(1);
        (*data).checksum ^= (*data).health;
    }
}

fn module_base() -> u64 {
    #[cfg(windows)]
    {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        unsafe {
            GetModuleHandleW(None)
                .map(|h| h.0 as usize as u64)
                .unwrap_or(0)
        }
    }
    #[cfg(not(windows))]
    {
        let f: extern "C" fn() = fixture_writer;
        f as usize as u64
    }
}

fn rel(addr: u64, base: u64) -> u64 {
    addr.wrapping_sub(base)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "bridge") {
        return bridge::run(&args[1], args.get(2).map(String::as_str));
    }
    unsafe {
        let data = &raw mut DATA;
        std::ptr::write_bytes((*data).wide.as_mut_ptr(), 0, 8);
        for (i, u) in "fixture".encode_utf16().enumerate() {
            (*data).wide[i] = u;
        }
        (*data).next = &raw mut INNER;
    }
    let base = module_base();
    let data_addr = &raw const DATA as usize as u64;
    let inner_addr = &raw const INNER as usize as u64;
    let writer_addr = fixture_writer as *const () as usize as u64;
    let name_addr = unsafe {
        (&raw const DATA)
            .cast::<u8>()
            .add(std::mem::offset_of!(FixtureData, name)) as usize as u64
    };
    let wide_addr = unsafe {
        (&raw const DATA)
            .cast::<u8>()
            .add(std::mem::offset_of!(FixtureData, wide)) as usize as u64
    };

    let mut out = std::io::stdout().lock();
    println!("PID {}", std::process::id());
    println!("BASE 0x{base:x}");
    println!("DATA 0x{data_addr:x}");
    println!("DATA_RVA 0x{:x}", rel(data_addr, base));
    println!(
        "HEALTH_RVA 0x{:x}",
        rel(
            data_addr + std::mem::offset_of!(FixtureData, health) as u64,
            base
        )
    );
    println!(
        "SPEED_RVA 0x{:x}",
        rel(
            data_addr + std::mem::offset_of!(FixtureData, speed) as u64,
            base
        )
    );
    println!(
        "NEXT_RVA 0x{:x}",
        rel(
            data_addr + std::mem::offset_of!(FixtureData, next) as u64,
            base
        )
    );
    println!("NAME_RVA 0x{:x}", rel(name_addr, base));
    println!("WIDE_RVA 0x{:x}", rel(wide_addr, base));
    println!(
        "COUNTER_RVA 0x{:x}",
        rel(
            data_addr + std::mem::offset_of!(FixtureData, counter) as u64,
            base
        )
    );
    println!("INNER 0x{inner_addr:x}");
    println!("INNER_RVA 0x{:x}", rel(inner_addr, base));
    println!("INNER_SCORE_RVA 0x{:x}", rel(inner_addr + 4, base));
    println!("WRITER 0x{writer_addr:x}");
    println!("WRITER_RVA 0x{:x}", rel(writer_addr, base));
    println!("READY");
    let _ = out.flush();
    drop(out);

    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let parts: Vec<&str> = line.split_whitespace().collect();
        match parts.as_slice() {
            ["set", value] => {
                let v: u32 = value.parse().unwrap_or(0);
                unsafe {
                    (*std::ptr::addr_of_mut!(DATA)).health = v;
                }
                println!("OK health={v}");
            }
            ["touch"] => {
                fixture_writer();
                let (h, c) = unsafe {
                    (
                        (*std::ptr::addr_of!(DATA)).health,
                        (*std::ptr::addr_of!(DATA)).counter,
                    )
                };
                println!("OK health={h} counter={c}");
            }
            ["quit"] => break,
            _ => println!("OK"),
        }
        let _ = std::io::stdout().flush();
    }
}
