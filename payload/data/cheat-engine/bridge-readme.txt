# Stealth Cheat Engine bridge

`makingrest-ce.exe --bridge` runs the patched Cheat Engine hidden and opens the named pipe
`makingrest-ce-bridge` (or the name in `MAKINGREST_CE_PIPE`). Requests and replies are
newline-delimited JSON:

- `{"op":"ping"}` -> `{"ok":true,"version":"7.5-mr.1"}`
- `{"op":"attach","pid":1234}` -> `{"ok":true}`
- `{"op":"script","lua":"..."}` -> `{"ok":true,"result":...}`
- `{"op":"read","pid":1234,"addr":"0x140001000","len":4}` -> `{"ok":true,"bytes":"..."}`
- `{"op":"write","pid":1234,"addr":"0x140001000","bytes":"..."}` -> `{"ok":true}`
- `{"op":"regions","pid":1234}` / `{"op":"modules","pid":1234}`
- `{"op":"trace","pid":1234,"addr":"0x140001000","size":4}` -> write site or typed failure
- `{"op":"stop"}` -> the process exits after replying

No harness component injects into the game. The bridge is an external scanner/debugger.
