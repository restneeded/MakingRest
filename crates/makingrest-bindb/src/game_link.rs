//! Which game a binary belongs to, as the memory DB has it. Only read here: the memory
//! crate owns those tables.

use crate::facts;
use makingrest_wbcore::TypedFailure;
use rusqlite::{OptionalExtension, params};
use std::path::Path;

/// The current id of the game `game_id` names, when the memory DB at `path` links that game
/// to exactly the binary `binary_id`. An id from before games were joined names the game it
/// became. `None` also when there is no memory DB.
pub fn linked_game(
    path: &Path,
    game_id: &str,
    binary_id: &str,
) -> Result<Option<String>, TypedFailure> {
    let Some(conn) = facts::open_read_only(path)? else {
        return Ok(None);
    };
    conn.query_row(
        "SELECT game_id FROM game_targets
         WHERE game_id = COALESCE((SELECT game_id FROM game_aliases WHERE old_id = ?1), ?1)
           AND target_hash = ?2
         LIMIT 1",
        params![game_id, binary_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(|e| {
        TypedFailure::new(
            "MemoryDbError",
            format!("could not read the game's binaries from the memory DB: {e}"),
            "check that the memory DB is not corrupt, and update it by running `makingrest`",
        )
    })
}
