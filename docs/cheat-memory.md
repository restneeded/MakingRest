# Cheat memory

Memory about games and their binaries: offsets, signatures, structs, working commands, and crashes.

## Games and targets

A **game profile** holds a name, install folder, engine, anti-cheat, and preferred mode. Its **targets** are the binaries, each identified by SHA-256. Every module has its own current build, so `client.dll` and `GameAssembly.dll` sit side by side.

Probing a binary links it to a game by its path, or creates a new profile. When a new build of a module appears, facts about the old one are marked stale, and runs record the new values as they find them.

Choose the game with `--game <id|name|hash>` or the **Game** selector on New run. Without it, the game is detected from the first binary probed. `--game none` turns game memory off for the run.

## What a run sees

A **game brief** of at most 500 tokens: the profile, facts about the current builds, open crashes, working commands, and lessons. It is built from stored data without a model call, and built again after a compaction or resume. `memory_search` finds the rest.

Facts are used as soon as they are recorded; none waits for approval. Each one is labeled `confirmed`, `observed`, or `inferred` by its evidence, plus `[conflict]` when sources disagree and `[stale]` when it may be out of date. Confirmed facts and facts the goal names come first, and refuted ones are left out.

During a run, successful workbench commands are kept as recipes, and findings, failures, and notes are linked to the active game.

## Looking after it

Memory needs no upkeep. The app's Memory page has three tabs for looking and correcting:

- **Games:** profiles, facts with their status, recipes, crashes, and a preview of the brief. A wrong fact can be marked stale or refuted.
- **Notes:** every record, with search and editing.
- **Runs:** what each run was shown and what it saved.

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
