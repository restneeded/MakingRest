# MakingRest 2.0.0 — Reliable recovery and setup

Status: nested install identity, current targets per module and architecture, read-only setup probes, and malformed task-store recovery verified in 1.6.1.

## Direction

Make every subsystem understandable and correct. Remove redundant workflows, duplicated implementations, unnecessary UI text and controls, obsolete payload content, and desktop-only dependency weight. Keep the Rest visual identity while using the full workspace.

## Completed phases

1. **Core integrity:** verified checks are reconsidered, torn logs recover, patches are atomic, parallel work is isolated, budgets span resumes, and Gemini usage includes thinking tokens.
2. **Knowledge integrity:** fact revisions, imports, provenance, crash identity, target currency, shared writes, unified search, and unreadable databases follow consistent rules.
3. **Workbench correctness:** driver PIDs, disassembly RVAs, sessions, snapshots, addresses, values, and durations are validated.
4. **Analysis execution:** cancellation, subprocess output, interior functions, dump detection, PowerShell output isolation, and stable dual-capability schemas work together.
5. **Desktop:** readiness avoids full payload hashing, memory and run reads are consolidated, images are thumbnails, polling is lightweight, and the app no longer links the full analysis stack.
6. **Interface:** New Run is goal-first, Runs is compact, Settings is grouped and protected, Memory has no dashboard cards, Menus is canvas-first, and first-run setup is one dialog.
7. **Structure:** PE parsing is unified, profiles stay coherent, executor context is preserved, and desktop feature dependencies are optional.
8. **Release:** downloads are pinned and hashed, notices are aggregated, Cheat Engine builds from hash-pinned source, CI runs frontend and live analysis checks, and both installers are uploaded.

## Final gates

A release has to pass each of these. The list is what to check, not a record of results.

- Full workspace tests, Clippy, formatting, frontend tests/build, and staged Ghidra/dnSpy checks.
- Clean payload and both installer builds with current version metadata.
- Real x64 scaffold builds; unsupported architectures fail before compilation.
- Current desktop screenshots in dark and light themes.
- No REA, Node, LIEF, or capstone payload leftovers.
