# Cheat memory

What MakingRest remembers about a game, so the next run starts with it: offsets, signatures, structs, working commands, and crashes. It fills itself in and needs no upkeep.

<img src="assets/app-memory.png" alt="Memory, Games tab: the Demo profile on the left, its details and the run preview on the right" width="640">

| In the app | What it shows |
| --- | --- |
| **Games** | Each game's profile, facts, commands, and crashes. Mark a wrong fact Stale or Refute it |
| **Run preview** | Exactly what the next run on this game is told, at most 500 tokens |
| **Notes** | Every note, with search and editing |
| **Runs** | What each run was shown and what it saved |
| **Clean** | Deletes every note and game profile. It cannot be undone |

## Pick the game

Name the saved game in the New run interview, or use `--game <id|name|hash>`.

| Choice | Result |
| --- | --- |
| Left alone | Detected from the first binary the run looks at |
| A saved game | Its memory is used from the start |
| `--game none` | Game memory is off for the run |

## Read the labels

| Label | Meaning |
| --- | --- |
| `confirmed`, `observed`, `inferred` | How strong the evidence is, strongest first |
| `[conflict]` | Sources disagree |
| `[stale]` | May be out of date, such as after a game update |

Facts are used as soon as they are recorded. Refuted ones are left out. Each binary is tracked by its hash, so an update to one module does not affect the others.

## Command line

| To | Use |
| --- | --- |
| List games | `makingrest memory games` |
| Show one | `makingrest memory game <id\|name\|hash>` |
| Preview what a run is told | `makingrest memory brief --game <id\|name\|hash>` |
| List what may be out of date | `makingrest memory stale` |
| Search | `makingrest memory search "player health"` |
| Add a note | `makingrest memory note "Player hp is at +0x10" --game demo --topic target` |
| Move note 12 to a game | `makingrest memory scope 12 game:demo` |

Topics are `target`, `engine`, `anti_cheat`, `recipe`, `menu`, and `tooling`.

## Files

| File | Holds | Clean deletes it |
| --- | --- | --- |
| `memory.db` | Profiles, notes, analysis findings, and crashes | Yes |
| `binary.db` | Facts from the workbench, by version | No |
