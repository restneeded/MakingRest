# Stealth Cheat Engine fork

The payload carries a patched Cheat Engine 7.5 fork built by
`scripts/build-cheat-engine.ps1` into `target/payload-build/cheat-engine/`:

- `makingrest-ce.exe` — renamed executable, neutral PE metadata/window class, starts
  hidden, opens the `makingrest-ce-bridge` named pipe and accepts the JSON ops in
  `payload/data/cheat-engine/bridge-readme.txt`.
- `DBK` driver renamed to the `MakingRestDbk` service/device, with the two buffered
  IOCTLs in `crates/makingrest-access/src/driver/ioctl.rs`; staged under
  `payload/tools/cheat-engine-driver/`.
- Registry/AppData state under `%LOCALAPPDATA%\MakingRest\ce`.

The upstream patch surface and detection vectors are listed in `docs/bundle.md` §8.
