//! Settles game identity for a store written by an older schema: one game per install, one
//! current version per module, and facts marked stale only when their build was replaced.
//!
//! It runs once, inside the migration's transaction. Every choice depends on the stored
//! rows alone, so the same store always settles the same way.

use crate::MemoryError;
use crate::game::{
    NEWER_VERSION, game_ids, game_name_from_target, generic_profile_name, insert_game,
    matching_game, merge_game_rows, module_slots, set_current, slugify, stale_old_versions,
    unique_game_id,
};
use crate::identity::{
    install_root, is_distinctive_launcher, is_generic_module, module_name, normalized_arch,
    roots_agree, stem_of, target_role,
};
use crate::sqlite::backend;
use rusqlite::{Connection, params};
use std::cmp::Reverse;
use std::collections::BTreeMap;

struct Row {
    game: String,
    hash: String,
    path: String,
    module: String,
    root: String,
    first_seen: i64,
    last_seen: i64,
}

/// Every linked target, oldest first.
fn rows(conn: &Connection) -> Result<Vec<Row>, MemoryError> {
    let mut stmt = conn
        .prepare(
            "SELECT game_id, target_hash, exe_path, first_seen, last_seen FROM game_targets
             ORDER BY first_seen, target_hash, game_id",
        )
        .map_err(backend)?;
    let rows = stmt
        .query_map([], |row| {
            let path: String = row.get(2)?;
            Ok(Row {
                game: row.get(0)?,
                hash: row.get(1)?,
                module: module_name(&path),
                root: install_root(&path).key,
                path,
                first_seen: row.get(3)?,
                last_seen: row.get(4)?,
            })
        })
        .map_err(backend)?;
    rows.collect::<Result<_, _>>().map_err(backend)
}

struct Game {
    id: String,
    name: String,
    exe_name: String,
    install_root: String,
    created_at: i64,
}

fn games(conn: &Connection) -> Result<Vec<Game>, MemoryError> {
    let mut stmt = conn
        .prepare("SELECT id, name, exe_name, install_root, created_at FROM games ORDER BY id")
        .map_err(backend)?;
    let rows = stmt
        .query_map([], |row| {
            Ok(Game {
                id: row.get(0)?,
                name: row.get(1)?,
                exe_name: row.get(2)?,
                install_root: row.get(3)?,
                created_at: row.get(4)?,
            })
        })
        .map_err(backend)?;
    rows.collect::<Result<_, _>>().map_err(backend)
}

/// Rewrites every game and target of the store into canonical form. The caller holds the
/// transaction and has dropped the index on current versions.
pub(crate) fn canonicalize_games(conn: &Connection, now: i64) -> Result<(), MemoryError> {
    label_targets(conn)?;
    separate_name_matches(conn)?;
    settle_install_roots(conn)?;
    join_split_installs(conn, now)?;
    backfill_games(conn)?;
    rename_generic_games(conn)?;
    settle_versions(conn)
}

fn label_targets(conn: &Connection) -> Result<(), MemoryError> {
    let arches: Vec<(String, String, Option<String>)> = conn
        .prepare("SELECT game_id, target_hash, arch FROM game_targets")
        .map_err(backend)?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .map_err(backend)?
        .collect::<Result<_, _>>()
        .map_err(backend)?;
    for (game, hash, arch) in arches {
        conn.execute(
            "UPDATE game_targets SET arch = ?3 WHERE game_id = ?1 AND target_hash = ?2",
            params![game, hash, normalized_arch(arch.as_deref())],
        )
        .map_err(backend)?;
    }
    for row in rows(conn)? {
        conn.execute(
            "UPDATE game_targets SET module = ?3, role = ?4 WHERE game_id = ?1 AND target_hash = ?2",
            params![row.game, row.hash, row.module, target_role(&row.path)],
        )
        .map_err(backend)?;
    }
    Ok(())
}

/// Takes apart games that older versions joined only because both had a file of the same
/// common name, such as `GameAssembly.dll`. That join always left the game's own
/// executable name in two unrelated installs. A distinctive launcher name, or the same
/// install folder in another library, is taken as one game that moved.
fn separate_name_matches(conn: &Connection) -> Result<(), MemoryError> {
    for game in games(conn)? {
        let exe = game.exe_name.trim().to_lowercase();
        if exe.is_empty() || is_distinctive_launcher(&exe) {
            continue;
        }
        let all = rows(conn)?;
        let mut homes: Vec<&str> = Vec::new();
        for row in all.iter().filter(|row| row.game == game.id) {
            if row.module == exe && !row.root.is_empty() && !homes.contains(&row.root.as_str()) {
                homes.push(&row.root);
            }
        }
        let Some((first, others)) = homes.split_first() else {
            continue;
        };
        for root in others.iter().filter(|root| !roots_agree(first, root)) {
            let moved: Vec<&Row> = all
                .iter()
                .filter(|row| row.game == game.id && row.root == **root)
                .collect();
            let owner = all
                .iter()
                .find(|row| row.game != game.id && row.root == **root)
                .map(|row| row.game.clone());
            let owner = match owner {
                Some(owner) => owner,
                None => new_game_for(conn, &game.id, root, &moved)?,
            };
            for row in moved {
                move_target(conn, &game.id, &owner, &row.hash)?;
            }
        }
    }
    Ok(())
}

/// Makes a game for targets leaving `from`. It gets back the id it had before the join
/// when that id is still an alias of `from`.
fn new_game_for(
    conn: &Connection,
    from: &str,
    root: &str,
    targets: &[&Row],
) -> Result<String, MemoryError> {
    let lead = targets
        .iter()
        .find(|row| target_role(&row.path) == "launcher")
        .unwrap_or(&targets[0]);
    let name = game_name_from_target(&lead.path);
    conn.execute(
        "DELETE FROM game_aliases WHERE old_id = ?1 AND game_id = ?2",
        params![slugify(&name), from],
    )
    .map_err(backend)?;
    let id = unique_game_id(conn, &name)?;
    let created = targets.iter().map(|row| row.first_seen).min().unwrap_or(0);
    let updated = targets.iter().map(|row| row.last_seen).max().unwrap_or(0);
    let exe_name = crate::game::exe_name_of(&lead.path);
    insert_game(conn, &id, &name, &exe_name, root, created, updated)?;
    Ok(id)
}

/// Moves one target, with the records and candidates written about it, to another game.
fn move_target(conn: &Connection, from: &str, to: &str, hash: &str) -> Result<(), MemoryError> {
    let ids = params![from, to, hash];
    for sql in [
        "INSERT OR IGNORE INTO game_targets (game_id, target_hash, exe_path, arch, size, version_label, role, module, is_current, first_seen, last_seen)
         SELECT ?2, target_hash, exe_path, arch, size, version_label, role, module, 0, first_seen, last_seen
         FROM game_targets WHERE game_id = ?1 AND target_hash = ?3",
        "UPDATE records SET game_id = ?2,
                scope = CASE WHEN scope = 'game:' || ?1 THEN 'game:' || ?2 ELSE scope END
          WHERE game_id = ?1 AND target_hash = ?3",
        "UPDATE candidates SET game_id = ?2 WHERE game_id = ?1 AND target_hash = ?3",
    ] {
        conn.execute(sql, ids).map_err(backend)?;
    }
    conn.execute(
        "DELETE FROM game_targets WHERE game_id = ?1 AND target_hash = ?2",
        params![from, hash],
    )
    .map_err(backend)?;
    Ok(())
}

/// Gives each game the root that holds a launcher, then the most targets, then sorts
/// first. A game with no targets keeps its stored root in canonical form.
fn settle_install_roots(conn: &Connection) -> Result<(), MemoryError> {
    let all = rows(conn)?;
    for game in games(conn)? {
        let mut roots: BTreeMap<&str, (bool, usize)> = BTreeMap::new();
        for row in all.iter().filter(|row| row.game == game.id) {
            if !row.root.is_empty() {
                let entry = roots.entry(&row.root).or_default();
                entry.0 |= target_role(&row.path) == "launcher";
                entry.1 += 1;
            }
        }
        let root = roots
            .into_iter()
            .max_by_key(|(root, (launcher, count))| (*launcher, *count, Reverse(*root)))
            .map(|(root, _)| root.to_string())
            .unwrap_or_else(|| install_root(&format!("{}/-", game.install_root)).key);
        conn.execute(
            "UPDATE games SET install_root = ?2 WHERE id = ?1",
            params![game.id, root],
        )
        .map_err(backend)?;
    }
    Ok(())
}

/// Merges games that turn out to share an install root.
fn join_split_installs(conn: &Connection, now: i64) -> Result<(), MemoryError> {
    let mut installs: BTreeMap<String, Vec<Game>> = BTreeMap::new();
    for game in games(conn)? {
        if !game.install_root.is_empty() {
            installs
                .entry(game.install_root.clone())
                .or_default()
                .push(game);
        }
    }
    for mut group in installs.into_values() {
        // A name someone chose wins, then the profile named after a launcher.
        group.sort_by_key(|game| {
            (
                generic_profile_name(&game.name, &game.exe_name),
                target_role(&game.exe_name) != "launcher",
                game.created_at,
                game.id.clone(),
            )
        });
        let mut group = group.into_iter();
        let Some(keep) = group.next() else { continue };
        for other in group {
            merge_game_rows(conn, &keep.id, &other.id, now)?;
        }
    }
    Ok(())
}

/// Links executable targets that no game holds yet. Other probes stay unlinked.
fn backfill_games(conn: &Connection) -> Result<(), MemoryError> {
    struct Seen {
        hash: String,
        path: String,
        kind: String,
        arch: Option<String>,
        size: i64,
        first_seen: i64,
        last_seen: i64,
    }
    let unlinked: Vec<Seen> = conn
        .prepare(
            "SELECT hash, path, kind, arch, size, first_seen, last_seen FROM re_targets
             WHERE hash NOT IN (SELECT target_hash FROM game_targets)
             ORDER BY last_seen, hash",
        )
        .map_err(backend)?
        .query_map([], |row| {
            Ok(Seen {
                hash: row.get(0)?,
                path: row.get(1)?,
                kind: row.get(2)?,
                arch: row.get(3)?,
                size: row.get(4)?,
                first_seen: row.get(5)?,
                last_seen: row.get(6)?,
            })
        })
        .map_err(backend)?
        .collect::<Result<_, _>>()
        .map_err(backend)?;
    for seen in unlinked {
        if !crate::game::is_executable_kind(&seen.kind) {
            continue;
        }
        let game = match matching_game(conn, &seen.path)? {
            Some(game) => game,
            None => {
                let name = game_name_from_target(&seen.path);
                let id = unique_game_id(conn, &name)?;
                insert_game(
                    conn,
                    &id,
                    &name,
                    &crate::game::exe_name_of(&seen.path),
                    &install_root(&seen.path).key,
                    seen.first_seen,
                    seen.last_seen,
                )?;
                id
            }
        };
        conn.execute(
            "INSERT INTO game_targets (game_id, target_hash, exe_path, arch, size, version_label, role, module, is_current, first_seen, last_seen)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, 0, ?8, ?9)",
            params![
                game,
                seen.hash,
                seen.path,
                normalized_arch(seen.arch.as_deref()),
                seen.size,
                target_role(&seen.path),
                module_name(&seen.path),
                seen.first_seen,
                seen.last_seen
            ],
        )
        .map_err(backend)?;
        conn.execute(
            "UPDATE games SET updated_at = MAX(updated_at, ?2) WHERE id = ?1",
            params![game, seen.last_seen],
        )
        .map_err(backend)?;
    }
    Ok(())
}

/// Names a game after its install folder when it is known only by a common file name.
fn rename_generic_games(conn: &Connection) -> Result<(), MemoryError> {
    let all = rows(conn)?;
    for game in games(conn)? {
        if !is_generic_module(stem_of(&game.exe_name))
            || !generic_profile_name(&game.name, &game.exe_name)
        {
            continue;
        }
        let folder = all
            .iter()
            .filter(|row| row.game == game.id && row.root == game.install_root)
            .find_map(|row| install_root(&row.path).folder);
        if let Some(folder) = folder.filter(|folder| !folder.eq_ignore_ascii_case(&game.name)) {
            conn.execute(
                "UPDATE games SET name = ?2 WHERE id = ?1",
                params![game.id, folder],
            )
            .map_err(backend)?;
        }
    }
    Ok(())
}

/// Recomputes which build of each module is current and which facts that makes stale. A
/// fact marked by anything else, such as a person, keeps its mark.
fn settle_versions(conn: &Connection) -> Result<(), MemoryError> {
    let mut settled = Vec::new();
    for game in game_ids(conn)? {
        for (module, arch) in module_slots(conn, &game)? {
            if let Some(current) = set_current(conn, &game, &module, &arch, None)? {
                settled.push((game.clone(), module, arch, current));
            }
        }
    }
    conn.execute(
        "UPDATE re_facts SET stale = 0, stale_reason = NULL
          WHERE stale_reason LIKE ?1 || '%'
            AND target_hash IN (SELECT target_hash FROM game_targets)",
        params![NEWER_VERSION],
    )
    .map_err(backend)?;
    for (game, module, arch, current) in settled {
        stale_old_versions(conn, &game, &module, &arch, &current, None)?;
    }
    Ok(())
}
