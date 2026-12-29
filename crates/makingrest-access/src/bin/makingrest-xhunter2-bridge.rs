//! Configured-bridge process for MakingRest's signed xhunter2 memory provider.

fn main() {
    if let Err(error) = makingrest_access::driver::xhunter2::run_bridge() {
        eprintln!("makingrest-xhunter2-bridge: {error}");
        std::process::exit(1);
    }
}
