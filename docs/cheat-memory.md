# Cheat memory

Memory about games and their binaries: offsets, signatures, structs, working commands, and crashes.

## Games and targets

A **game profile** holds a name, install folder, engine, anti-cheat, and preferred mode. Its **targets** are the binaries, each identified by SHA-256. Every module has its own current build, so `client.dll` and `GameAssembly.dll` sit side by side.

Probing a binary links it to a game by its path, or creates a new profile. When a new build of a module appears, facts about the old one are marked stale until you confirm them again.

Choose the game with `--game <id|name|hash>` or the **Game** selector on New run. Without it, the game is detected from the first binary probed. `--game none` turns game memory off for the run.

## What a run sees

A **game brief** of at most 500 tokens: the profile, facts about the current builds, open crashes, working commands, and lessons. Confirmed facts and facts the goal names come first, and refuted ones are left out. It is built from stored data without a model call, and built again after a compaction or resume. `memory_search` finds the rest.

During a run, successful workbench commands are kept as recipes, and findings, failures, and notes are linked to the active game.

## Looking after it

The app's Memory page has four tabs:

- **Games:** profiles, facts to confirm, mark stale, or refute, recipes, crashes, and a preview of the brief.
- **Notes:** every record, with search and editing.
- **Runs:** what each run was shown and what it saved.
- **Review:** stale builds, open crashes, unlinked targets, and facts to confirm.

```
makingrest memory games
makingrest memory game <id|name|hash>
makingrest memory brief --game <id|name|hash>
makingrest memory stale
makingrest memory search "player health"
makingrest memory note "Player hp is at +0x10" --game demo --topic target
makingrest memory scope 12 game:demo
```

Topics for cheat work are `target`, `engine`, `anti_cheat`, `recipe`, `menu`, and `tooling`.

## Storage

`memory.db` holds profiles, notes, analysis findings, and crashes. `binary.db` holds versioned facts from the workbench. **Clean** on the Memory page deletes only `memory.db`. An older store is backed up once before it is upgraded.
