# Cheat memory

MakingRest 1.3 makes the game and its target binary the centre of memory for cheat work. Knowledge learned about a binary lives in structured targets, facts, recipes, and crashes, and the desktop Memory page shows that knowledge, what a run will be told, and what a run actually used.

## What memory stores

There are two physical stores behind one read model:

- `memory.db` holds generic records (lessons, facts, failures, wins, decisions, preferences), their evidence and history, binary analysis facts (`re_facts`), crashes (`re_crashes`), evidence ids (`re_evidence`), and the game tables (`games`, `game_targets`).
- `binary.db` in the state folder holds versioned binary facts with revisions and source provenance, keyed by the target SHA-256.

`TargetMemory` in `makingrest-memory` reads both and merges them. A fact from `binary.db` and a fact from analysis findings about the same key are both visible with their source badge. Confirmed facts outrank observed, observed outrank inferred, and refuted facts stay visible but are not put in the brief.

The schema is **v6**. Opening an older store backs it up once, then settles game identity in a single transaction: every target gets a module name, every game gets one install root, profiles of the same install merge, and executable analysis targets that no game holds yet are linked. Records, evidence, history, and injections are kept, and old profile IDs and names continue to resolve as aliases. Later opens change nothing. Two mistakes of v5 are repaired on the way: facts it marked stale because a sibling DLL was probed are fresh again, and games it joined only because both had a file such as `GameAssembly.dll` are separated, with the records written about each binary. Non-executable probes (notes, source files) stay unlinked.

## Games, targets, scopes

A **game profile** has an id, name, executable name, canonical install root, optional engine, anti-cheat, preferred mode, and notes. A game has one or more **target versions**, each keyed by the binary SHA-256 with its path, arch, size, optional version label, target role, `is_current`, and first/last seen times. Versions are compared per module file name and architecture, so `GameAssembly.dll`, `UnityPlayer.dll`, and any other DLL of a game are all current side by side, and only a new build of the same module replaces one. The role (launcher, engine, client, server, module) is a label.

Records and candidates have `game_id` and `target_hash` links. New 1.3 scopes are:

- `Scope::Game(id)`, stored as `game:<id>`: cheat facts, recipes, menus, and lessons for a game.
- `Scope::Project(id)`: workspace records, unchanged from v2.
- `Global`: records that apply everywhere.

Cheat topics extend the original seven: `target`, `engine`, `anti_cheat`, `recipe`, `menu`, `tooling`. A recipe step is a game-scoped `Fact` record with `Topic::Recipe` and a slot (`wb.build`, `wb.launch`, `wb.verify`, `wb.menu`). No new record kind was added.

## Automatic linking and capture

When a run probes a binary (`re_probe`) or the workbench writes `session.json`, the target is linked to a game:

- The executable path matches an existing game target first, then the install root of a game. The root comes from the path: technical folders are skipped and Steam and other store libraries, Unity `<Game>_Data`, Unreal `<Project>\Binaries`, and Source and Source 2 layouts are recognized, so every module of an install lands in one profile. A folder many games share, such as Downloads, is never a root. Last, a distinctive launcher name matches when nothing says it is another install: one of the roots is unknown, or the install folder has the same name in another library. Names many games use, such as `game.exe`, and DLL names never match on their own. Otherwise a new profile is created.
- A new hash for a module and architecture becomes current for that pair. Older facts for that pair are marked stale with a reason. The game then shows in **Review** under Stale after a game update, and its facts can be confirmed again in the game profile. A build that is still current in another game keeps its facts fresh.
- A remembered recipe command from a successful `$env:MAKINGREST_WB build|launch|verify|menu` command fills the matching `wb.*` recipe slot for the game. Other helper subcommands (`ce`, `mem`, `static`, `dump`, `goal`, `db`, `session`) fill `Topic::Tooling` slots. A later successful command replaces the older slot.
- At run end, a pinned menu template fills `wb.menu`.
- Failures, wins, corrections, self-admissions, and `memory_note` calls become game-scoped or target-linked while a game is active. `memory_note` accepts the new topics and `scope: "game"` (the default when a game is active); `scope: "project"` keeps a workspace note, and `scope: "global"` keeps a preference for everywhere.
- Generic failures and wins written during the run are linked to the active game and target for the Memory page.

A game can be chosen before a run starts. The **Game** selector on New run (`--game <id|name|hash>` on the CLI) preloads the game's current target and brief. **Auto-detect from target** remains the default and injects the game brief the first time a probe or session establishes a target. Choosing **No game profile** (`--game none`) disables game brief injection and leaves notes on the workspace scope for that run. `makingrest resume --game ...` replaces the run's game; resuming without it keeps the stored one.

## What a run sees

The game brief is deterministic and rendered from stored data with no model call, capped at **500 tokens**.

- At run start with a game selected it is injected as `InjectionPhase::Game` inside the existing `[memory]` start budget: workspace card first, then game brief, then the goal briefing with the remainder.
- With auto-detect it is injected on the next request after the target is established. When the active game or target changes during a run, the brief of the one before is taken out of the conversation and the new one is shown with the next request. A change of module within a game keeps every module in the brief and puts the active one first.
- It covers the current build of every module of the game, not only the active target, so a run on the launcher still sees offsets in `client.dll`. Facts closest to the goal come first. Within equals the modules take turns, the active one leading, so one module with many facts does not use up the budget.
- Order: profile, confirmed current facts and facts the goal names, open crashes, recipe commands, game notes/lessons, other observed/inferred facts, then stale facts. Omitted counts are logged.
- Each fact and crash names its module and build, such as `[client.dll 1a2b3c4d]`, followed by `[stale]` or `[conflict]` when that applies. Facts and crashes of replaced builds are left out. Only a brief asked for by the hash of an old build shows that build, marked `[old version]`.
- After a compaction or fresh context the brief is rendered again from the store for the carry block, without stale facts and with the names of facts refuted lately. A resume takes every old brief out of the conversation, builds the carry block again, and shows the current brief once, so a value refuted while the run was stopped is not in either. The person's messages, model replies, reasoning, and tool results stay as they were, and so does the event log.
- Events record `phase: "game"`, `game`, `game_id`, `target_hash`, token count, included/omitted counts, and game-scoped record ids.

`memory_search` searches target facts and crashes first when the run has a game or target, then generic records. It covers the same modules as the brief and labels results the same way. Queries are matched by word against the key, value, kind, status, and module, so `player health` finds `Player.health`. Results rank by exact key, then how much of the query they match, status, freshness, conflicts, and the active module. The `re_evidence` query matches by word too, within one target. Retrieval adds scope weights: target-linked records 1.3, game-scoped 1.15, project 1.0, global 0.8. The active game name and workbench mode are added to retrieval text.

Token stats include a `game` phase in `MemoryTokens`, the CLI `memory stats`, the app run view, and the Runs tab of the Memory page.

## Desktop Memory page

The Memory page has four tabs:

- **Games** (default): searchable game list and game detail with editable profile, target versions, **Run preview** (the exact brief text, token count, omitted count, and old-version count), **Facts** grouped by offsets/fields/bindings, signatures, structs/symbols, findings/notes with source and version filters, conflict badges, and Confirm / Stale / Refute actions, **Recipe & lessons**, **Crashes**, and **Runs** linked to the game. Profiles can be renamed, updated, or merged.
- **Notes**: the record browser with filters for game, scope, kind, topic, retired state, and search. It keeps all record actions (pin, edit, change scope including `game:<id>`, merge, retire, restore, delete, purge, history) and exposes the workspace card editor under the Workspace filter. The **Note** button at the top of the page opens this tab, where a new note can be written.
- **Runs**: goal, game/mode/target, phase budget including Game, the injected game brief and a current preview, target facts and crashes saved, records shown with outcomes, candidates with fates, and records written. Facts and crashes open their game, and records open in Notes.
- **Review**: stale game versions, open crashes, unlinked targets (one-click assign to an existing or new game), observed/inferred facts to confirm (40 at a time, with the total and how many more remain), flagged/contradicted/misled records, global proposals, and changed imports.

The Games and Runs tabs show how many there are, and the count on the Review tab is everything it lists plus the facts to confirm that it leaves out. `memory stats` prints the store-wide totals. There, current targets, target facts, and confirmed facts cover the current build of every module, by the same rules as the game brief and the facts to confirm: refuted, stale, and outranked facts do not count, a fact whose sources conflict counts once, and so does a build that several games share. The **Preview** button shows any game's exact brief for a goal and mode you choose, and what a `memory_search` finds in its target facts and crashes. Empty and error states explain what to do next, and the Games and Notes layouts stack at narrow widths.

## CLI

New and extended commands:

```text
makingrest memory games
makingrest memory game <id|name|hash>
makingrest memory brief [--game <id|name|hash>]
makingrest memory stale [--game <id|name|hash>]
makingrest memory search <query>
makingrest memory note "Player hp is at +0x10" --game demo --topic target
makingrest memory --add "build needs the external template" --game demo --topic recipe
makingrest memory scope 12 game:demo
makingrest memory why <run id>          # now includes the game brief and target facts/crashes saved
makingrest memory stats                 # now includes games, targets, facts to confirm, stale facts, crashes, recipes, and game tokens
```

Run and resume accept `--game <id|name|hash>`.

## Safety

Memory stays data: no stored text grants permissions, changes tools, or skips checks. Recipe commands and briefs are rendered only from active/flagged records, confirmed or observed facts, and open crashes. Secrets are redacted on write as before. A missing `binary.db` is treated as an empty source, never an error. One that exists but can not be opened is reported by the app, the CLI, and `memory_search`, and a run goes on without the game brief. The **Clean** button on the Memory page deletes the `memory.db` database, including game profiles and analysis facts; `binary.db` stays on disk.
